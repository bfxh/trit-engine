# 镜头延迟预算与低延迟路线（M1.15 起点）

状态：M1.15 只做「装表」——先把每一段延迟量出来，再谈优化。
实现：`crates/trit-latency`（无依赖、无 GPU、可在 headless 与测试里跑）。

## 1. 为什么先装表

镜头延迟不是一个数，而是六段串联：

```text
输入采样 ─> tick 开始 ─> tick 结束 ─> 提交开始 ─> 提交结束 ─> GPU 开始 ─> 扫描输出结束
   input age │    sim     │  prepare   │   submit    │    queue    │    present
```

- `queue` 是放大器：队列里每多一帧，就多一整个帧时间。60Hz、深度 2 的组合很容易到 60–100ms。
- `input age` + `prepare` 是引擎自己造的：输入按 tick 批量取、相机跟 tick 走，这两段就白送一帧。
- 不测量就无法判断优化动了哪一段，也无法判断 p99 是否变差。

## 2. Marker 定义

| Marker | 语义 | 现在应该打在哪 |
|---|---|---|
| `Input` | 本帧用的最新输入样本时间 | 设备给样本打的时间戳本身（`sample_ns`），不是循环看见它的时刻；见 §5.4 |
| `SimStart` | 世界 tick 开始 | `WorldTime::advance()` 之前 |
| `SimEnd` | 世界 tick 结束 | tick 之后、`build_snapshot` 之前 |
| `SubmitStart` | 相机矩阵定稿、开始录制命令 | `ViewAdapter::build_frame` 之后 |
| `SubmitEnd` | 命令缓冲交给队列 | `ViewBackend::submit` 返回后 |
| `PresentStart` | 队列接受、GPU 可开始 | 交换链 acquire/提交完成 |
| `PresentEnd` | 该帧翻到屏幕 | 帧统计里的 flip 时间，不是 `present()` 调用返回时间 |

`PresentEnd` 必须来自平台的帧翻转统计或 GPU timestamp query；用 `present()` 返回时间会把 `present` 段算成 0，报告会骗人。

## 3. 现状的三个结构性延迟

1. **相机没有独立时基。** `ViewAdapter::build_snapshot(tick, camera, instances)` 把相机和 tick 绑在一起，`CameraState` 里 `yaw_deg`/`pitch_deg` 还是硬编码 `0.0`。相机现在拿不到「此刻」。
2. **插值作用在相机上。** `build_frame(snapshot, alpha, ...)` 的 `alpha` 是给实体的：实体在两个 tick 之间没有解析运动，插值是对的。相机有原始输入，插值等于主动制造 0–1 个 tick 的延迟。
3. **输入按 tick 批量取。** `drain_input` 一个 tick 取一次，最坏等满一个 tick 才被看见。相机需要一条绕过批次的 `latest_sample` 通道。

## 4. 报告

`TraceRing::report()` 出每段 p50/p90/p99/max 和端到端：

```rust
let mut ring = TraceRing::new(1024);
// 每帧结束时
ring.push(clock.finish()?);

// 需要时
println!("{}", ring.report().render_text());
std::fs::write("latency.csv", ring.report().render_csv())?;
```

格式演示（**合成数据**，不是测量）：

```text
cargo run -p trit-latency --example report_format_demo
```

## 5. 验收与后续

> 各节按时间顺序保留当时的证据，不回头改写。**读数字先看 §5.22**：那里有全链路总表，
> 以及“哪些旧数字已经被后面的实现改掉”的清单。

M1.15 验收：

- 六段都有人打点，`FrameTrace` 校验通过（`SimStart` 起单调；`Input` 允许晚于
  `SimStart`，但不得晚于 `SubmitStart`）。
- 连续跑 600 帧以上，报告能出 p50/p90/p99，CSV 可落盘。
- 端到端 p50 与外部测量（高速相机或 Reflex 式硬件计数器）误差在 5ms 内。

后续里程碑：

- **M1.16 队列 + 晚锁存**（引擎侧已落地，见 §5.1）：`desired_maximum_frame_latency = 1`；flip model + waitable object；相机 UBO persistent mapping，提交前最后一刻写。
- **M1.17 相机时钟**（已落地，见 §5.2）：`latest_sample` 通道，相机连续求值，不参与 `alpha` 插值。
- **M1.17b 输入时钟同源**（已落地，见 §5.4）：`TimeBase` 把 `Instant` 桥到 host 纳秒轴，`Input` 直接用 `sample_ns`。
- **M1.18 旋转 warp**（已落地数学与测试，见 §5.3）：present 前按最新相机重投影；HUD/准星钉屏幕空间。
- **M1.19 预测渲染 + guard band**：按预测位置渲染再 warp 回真实视角，压 p99；平移 warp 和 depth 补洞也在这里。数学骨架已落地（见 §5.5），真后端验证待接。

## 5.1 M1.16 落地情况

引擎侧（本仓）：

- `trit-latency::PresentPolicy`：`queue_depth` / `vsync` / `late_latch` 三项显式化，
  `LOW_LATENCY` 预设为 1 / off / on，`added_frames()` 直接算这条策略最多多送几帧；
  `render_text_with_policy()` 在报告头打印策略，非低延迟时打 `warning:`。
- `trit-view-adapter::CameraPose`：旋转与镜头从 `WorldPos` 里拆出来，`build_snapshot`
  不再硬编码 `yaw/pitch = 0`；非法 FOV 或非有限值直接 `InvalidPose`。
- `ViewAdapter::latch_camera_rotation(frame, pose)`：在 `build_frame` 之后、`submit` 之前
  替换旋转和镜头，只改 `CameraState`，不动实例列表。

**为什么只晚锁存旋转，不锁存位置**：`InstanceView::transform_m` 是相对相机**位置**算的。
位置一动，整张实例表就失效，必须重建；旋转和镜头只是视图状态，提交前改是安全的。
这和文献结论一致——只做旋转的 late warp 就拿到了大部分收益。

渲染侧（不在本仓，需要 LSSMJ 的交换链所有者执行）：

1. `SurfaceConfiguration::desired_maximum_frame_latency = 1`（wgpu 默认 2）。
2. 交换链用 flip model + `DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`，
   `SetMaximumFrameLatency(1)`；不要排 vsync 队列。
3. 相机 UBO 常驻映射（persistent mapping），在 `SubmitStart` 之后、
   第一个 draw 之前写；写完再提交 command buffer。

这三条接上之前，报告里的 `queue` 段就是队列深度的直接读数。

## 5.2 M1.17 落地情况

契约（LSSMJ `lssmj-view` v0.2.0，rev `a78f500`；M1.111 起升级到 `view-api/1`，见 §5.89）：

- `PointerSample { sample_ns, dx_px, dy_px }`：设备产生的最新位移，带单调时间戳。
- `ViewBackend::latest_pointer() -> Option<PointerSample>`：默认返回 `None`，
  不实现的后端行为完全不变，所以这是 additive 改动。
- **它是快照，不是队列**：连续两次读可能拿到同一个样本，调用方必须按
  `sample_ns` 去重。这是整个通道最容易写错的地方。

引擎侧（本仓）：

- `CameraDrive`：灵敏度换算、pitch 对称钳制（上限 89.9°）、yaw 归一化到
  `[-180, 180)`；`apply()` 按 `sample_ns` 去重，重复、回放、乱序样本一律丢弃，
  非有限位移也丢弃。
- `ViewAdapter::poll_camera(backend, drive) -> CameraPose`：读一次最新样本，
  推进 drive，返回可直接锁存的姿态。

帧内顺序固定为：

```rust
let _ = adapter.drain_input(&mut backend);      // UI / 命令，仍按 tick 批处理
// … tick、build_snapshot、build_frame …
let pose = adapter.poll_camera(&backend, &mut drive);
ViewAdapter::latch_camera_rotation(&mut frame, pose)?;
adapter.submit(&mut backend, &frame)?;
```

注意 `build_frame` 用到的 snapshot 仍然只带 tick 时的姿态，最终画面用的是
`poll_camera` 之后锁存的姿态——这正是把相机从 tick 时基里摘出来的意思。

还剩一处没接：`Marker::Input` 应该直接取 `sample.sample_ns`。这一点在 5.4 收了。

## 5.3 M1.18 落地情况（旋转 warp 的数学）

`trit-view-adapter::warp` 给出 CPU 参考实现，`WarpPlan::between(old, new)`：

```text
H = K_new * (R_new^T * R_old) * K_old^-1
```

**纯旋转是一个精确的单应，不需要深度缓冲，也不需要 inpainting。** 每条光线的
起点没变，所以没有视差、没有内部露洞；唯一的破坏在画面边缘——原本在旧视场外
的东西根本没渲染过。`guard_band()` 就是这块边缘带宽，按 NDC 给出 `[x, y]`，
渲染三维 pass 时只要多留这么多视场就够了，shader 里也可以直接用它做边缘 clamp。

实测数值（60° 垂直 FOV、16:9、yaw 12°）：`guard_band = [0.544, 0.308]`。
纵向也有 0.31，是因为转向时角落的深度在变，画面不只做水平平移。这一点如果按
"yaw 只会横移"去实现遮蔽带，角落会露底。

约定写在模块文档里，接后端时必须对齐一次：

- 相机空间右手系，`+X` 右、`+Y` 上、`+Z` 前；
- `R = Ry(yaw) * Rx(pitch)`，yaw 正为右转、pitch 正为抬头；
- `K = diag(f/aspect, f, 1)`，`f = 1/tan(fov_y/2)`，NDC 取 `[-1, 1]`、y 向上。

这三条目前只有本仓自己的测试约束，没有和 LSSMJ 的视矩阵交叉验证过——那边一旦
有真实渲染，第一件事是用同一个姿态渲染两帧，比 `WarpPlan` 的预测和一个已知
世界点的位置。对不上就改这里的约定，不要改测试去迁就。

覆盖到的测试：

- **独立 oracle**：把同一个世界方向分别用旧、新相机直接投影，验证
  `H * old_ndc == new_ndc`，横跨 yaw/pitch/FOV/aspect 四组参数。这条不依赖
  warp 自己的中间量，能抓住矩阵顺序写反。
- 反向 warp 能回到原点；FOV 变化等价于缩放；yaw 过 ±180 走最短路径；
  aspect 非法时回落到 1 且结果保持有限。
- guard band 与解析式（用角度减法推的）在 0.02 NDC 内一致。

还没做：真正的全屏采样 pass、边缘 clamp/inpainting 策略、和真实后端的对齐验证。
`UiItem` 本来就在屏幕空间，不参与 warp——HUD、准星、小地图走同一条路径就会"游"，
这是 Frame Warp 那类实现里最容易翻车的地方。相机一旦平移，上面"不需要 inpainting"
的前提就失效，平移情形的参考实现见 §5.5。

## 5.4 M1.17b 落地情况（输入时钟与帧时钟同源）

这是 M1.17 留下的那半句：`Marker::Input` 改成用样本自己的时间戳。

**为什么不能直接写。** `FrameTrace` 里所有 marker 都是 `u64` 纳秒，而
`sample_ns` 由设备侧（`QueryPerformanceCounter`、`CLOCK_MONOTONIC`、原始事件
时间戳）打，`Instant` 没有定义纪元，两者不能相加。硬用 `Instant::now()` 给
`Input` 打点，结果就是 `input age` 永远接近 0——表装上了，量的是"循环什么时候
看见样本"，不是"样本有多旧"。这是打点类工具最典型的假数据。

**桥接。** `trit_latency::TimeBase` 只需一对同时刻的 `(Instant, host_ns)`：

```rust
let base = TimeBase::new(Instant::now(), host.now_ns());
let mut clock = FrameClock::with_time_base(base);
```

每帧 `begin_frame(frame_id, now, host_now)` 重锚一次。两次锚点之间按同频处理：
100 ppm 的晶振在一个 16.7 ms 帧里漂约 2 ns，比 GPU 抖动小两个数量级，而重锚把
这点漂移也吃掉了。开环的 `FrameClock::new()` 锚在 0，行为和之前的秒表完全一致，
所以老用法不会静默变义。

**帧内顺序**变成：

```rust
clock.begin_frame(frame_id, Instant::now(), host.now_ns());
// … tick …
let poll = adapter.poll_camera(&backend, &mut drive);
if let Some(sample) = poll.sample {
    clock.mark_sample(Marker::Input, sample.sample_ns);   // 原样，不换算
}
ViewAdapter::latch_camera_rotation(&mut frame, poll.pose)?;
clock.mark(Marker::SubmitStart);
```

`poll_camera` 现在返回 `CameraPoll { pose, sample }`：`sample` 是这一帧真正
吃进去的那个样本（`None` = 没新样本 / 重复 / 非法）。没有它，调用方只能拿
`latest_pointer()` 再读一次，而那是**快照不是队列**，第二次读可能已经是下一个
样本了，`Input` 就会指向一个本帧没用过的时间戳。

**语义上的两个改动**，都在 `FrameTrace::validate` 里：

1. `Input` 允许晚于 `SimStart`。晚锁存的正常形态就是"tick 开始后才拿到样本"，
   强行要求 `Input <= SimStart` 会把最该测的那条路径判成非法。
2. `Input` 必须不晚于 `SubmitStart`，否则报 `SampleAfterSubmit`——提交都记完了，
   这个样本不可能进这一帧，是时间戳接错了。

`InputAge` 在这类帧上读到 0（结构上如此，不是丢数据），真实信息在
`FrameTrace::input_lead()` 和报告里的 `late latch: N/M frames` 一行。恒等式：
`Σ stages = end_to_end + input_lead`。`end_to_end` 仍然是
`PresentEnd - Input`，所以晚锁存不会让"输入到光子"变小，只是把重叠部分从
`input age` 挪到了 lead 上。

还没验证的：`host.now_ns()` 与 `Instant::now()` 之间那一对读数本身的误差。
真实 host 应该在同一处连续读两个钟，误差约几十纳秒；本仓只有合成时间戳的测试，
第一个真实后端接上时要先量这一项，否则 `input age` 的绝对值不可信（相对趋势仍然可用）。

## 5.5 M1.19a 落地情况（平移 warp 的数学骨架）

只要相机**平移**，单应就不成立了：一个像素移动多远取决于它的深度。这一节只写
CPU 参考实现 `DepthWarp`，不接后端。

```text
x_old = z_old * K_old^-1 * [u_old, 1]                    // 反投影回旧相机空间
x_new = R_new^T * R_old * x_old - R_new^T * delta_m      // 换到新相机空间
u_new = project(K_new, x_new)
```

**符号**：`delta_m = C_new - C_old`，即"相机从渲染这一帧到现在移动了多少"，
在渲染帧的坐标轴里。相机右移给正 `X`，图像就左移。这里写反是最常见的错误，
测试里用 `shift_ndc` 的符号直接锁住了。

**深度语义**：`depth_m` 是沿旧相机 `+Z` 的**线性**深度，不是 `z_ndc`，也不是
`1/w`。多数引擎的深度缓冲存的是 reversed-Z 的 NDC 值，接后端时必须先线性化，
否则近处会算成远处、重投影整个反向。

`border_margin_ndc(min_depth)` 给出边界需要预留的 NDC 余量：把所有探针都按
**最近**深度求值（平移的位移与深度成反比，最近处最坏），返回 `[x, y]`。
返回 `[2.0, 2.0]` 表示探针跑到了相机背后，这一帧不可救——比如相机前冲的距离
超过了最近几何的深度。

它**只覆盖边界**：画面内部因为前后景分离产生的遮挡洞（disocclusion）不在其中，
这类洞要靠上一帧的 color 补，策略（拉伸 / clamp / 双帧重投影）本轮没有做。
`WarpPlan` 那套之所以能说"不需要 inpainting"，正是因为纯旋转没有视差；一旦平移，
这句就不成立了。

测试（6 个，全部 CPU）：

- **直接投影 oracle**：相机放在 `C_old` 和 `C_new = C_old + delta`，同一世界点分别
  投影，`reproject` 的结果必须等于新相机的直接投影；覆盖近/中/远与双向离轴。
- **零平移退化为单应**：`delta = 0` 时深度必须完全抵消（0.8 m 与 250 m 结果一致），
  且与 `WarpPlan::between` 的结果在 2e-3 内一致——两套独立实现互相对账。
- **1/d 比例**：10 倍深度差给出 10 倍位移；相机右移时图像左移。
- **非法输入**：`depth <= 0`、`NaN`、跑到相机背后的点一律 `None`。
- **边界带**：覆盖最近深度的实际位移，随最近深度单调，很远时趋近 0。
- **前冲放弃**：10 m 前冲 + 1 m 最近几何 → `[2, 2]`。

没做的：真正的全屏采样 pass、深度线性化、遮挡洞填充、与真实后端的交叉验证。
这几项都必须在有交换链和深度缓冲的地方做，headless 只能验到矩阵与边界。

## 5.6 M1.19b 落地情况（整帧前向重投影的 CPU 金标）

单点公式能验矩阵，验不了两件事：**碰撞**（两个源像素落到同一个目标像素）和
**洞**（目标像素没有任何源）。`warp_cpu::warp_frame` 把整帧前向光栅化一遍，
就是为了让这两件事变成可断言的数字。

**深度测试用的是新相机空间的 `z`，不是旧深度。** 这是这个模块最容易写错的地方：
相机一平移，两个像素的前后关系可能翻转，用旧深度做 z-buffer 会保留错的那一个。
`DepthWarp::reproject_with_depth` 就是为此把新空间的 `z` 一起返回。

洞分两类，判据是反向 warp 用全帧最近深度探一次：

- 落回**旧画面外** → `Border`：那块内容本来就没渲染过（移出画面的边缘）；
- 落回**旧画面内** → `Disocclusion`：内容存在过，但当时被更近的表面挡住了。

这是个保守启发式，假设洞的边界就是帧内最近的表面。对台阶边缘这类场景是对的，
对复杂遮挡会偏向把洞判成 `Border`。

实际输出（`cargo run -p trit-view-adapter --example warp_cpu_demo`，64×24，
相机右移 1.2 m，2 m 近板 + 20 m 背景）：

```text
################ooooooooooo####################################.
```

`#` 有源、`o` 遮挡洞、`.` 边界洞。近板 2 m 移动约 12.5 px，背景 20 m 只动 1.2 px，
两者之差就是那 11 列洞——正是 `DepthWarp::shift_ndc` 预测的差值。

测试（5 个）：

- 坏 buffer（0 宽、长度不符）被拒；
- 恒等 warp：颜色逐像素相同、0 洞；
- 平面平移：**0 遮挡洞**（平面没有视差），边界掉一条，位移量与 `shift_ndc` 一致；
- 台阶边缘：出现遮挡洞，且洞的列区间落在近板移动后的右侧；
- 碰撞：构造近处 1.05 px、远处 0.19 px 落到同一目标像素，近处必须赢——
  而且循环先访问远处，赢不了就是 z 测试写错了。

这不是快路径，是**金标**：GPU pass 出来后，用同一组 `DepthFrame` + `DepthWarp`
跑一遍，逐像素比对颜色和洞掩码。比不出来就说明 shader 的约定和 §5.5 不一致。

没做的：洞填充策略（拉伸 / clamp / 双帧重投影）、真实深度格式的线性化、
以及 GPU 侧对齐。这三件仍然要等真正有深度附件的后端。

## 5.7 M1.19c 落地情况（位姿外推）

5.3–5.6 全部在回收**已知**的延迟：帧用姿态 `A` 渲染，提交时相机到了 `B`，warp 把
`A` 重投影到 `B`。要把整帧吃掉，就得反过来——用一个**预测到呈现时刻**的姿态渲染，
再 warp 回当时的真实姿态。整套把戏的地板由预测器决定，所以它单独成一项。

`PosePredictor`：

- `observe(PoseSample)`：按 `sample_ns` 排序，重复、乱序、非法姿态直接丢弃——
  一个坏样本就能把斜率带偏。
- 速度用**窗口最小二乘**拟合，不是最后两点的差分。1 kHz 的输入里，两点差分会被
  单个抖动样本摆出好几度的预测误差。
- `predict(at_ns)` 三个保护：`max_horizon_ns`（默认 50 ms）夹住外推距离、
  `max_rate_deg_s`（默认 720°/s）夹住角速度、`stale_after_ns`（默认 100 ms）
  之后**直接返回 `None`**。最后这条是刻意的：没新样本时"速度"只是记忆，
  继续外推等于拿噪声当预测。
- 不向过去外推：`at_ns` 早于最后一个样本时原样返回最后姿态。

**代价写在测试里**：窗口拟合对反转有约半个窗口的滞后。5 个上升样本后接下降，
斜率仍然为正（约 +25°/s，峰值应在 100°/s 附近），再补三个下降样本才翻负。
这是拒绝抖动样本换来的，不是 bug；`fit_lags_a_reversal_then_flips` 把这个行为
钉死，以后谁改窗口大小会立刻看到它。

8 个测试：恒速外推、按最后样本取、yaw 过 ±180 不走 360°、异常速率被夹、
horizon 被夹、陈旧后返回 `None`、乱序/非法被拒、反转滞后与翻负。

没接的：真正的预测渲染循环（用 `predict` 的姿态建帧、再用锁存姿态 warp），
以及拿真实设备量预测误差。前者要等渲染侧，后者要等硬件。

## 5.8 M1.21 落地情况（预测器校准：预测到底省了多少）

M1.19c 把外推写出来了，但没回答一个问题：**这条链上到底该不该预测、能省多少**。
warp 有两种花掉延迟预算的方式：

- **hold + warp**：用提交时刻锁存的姿态建帧，绘制完成后用"现在"的姿态 warp 回去。
  旋转精确，但 warp 距离等于整段延迟，guard band 和边缘洞都得按这个距离准备。
- **predict + warp**：用外推到"现在"的姿态建帧，warp 只补残差。洞小，但预测错了
  残差会比不预测更大。

`crates/trit-view-adapter/src/predict_eval.rs` 用固定运动曲线量这件事：1 kHz 采样、
120 Hz 帧、地平线一帧（8.33 ms）、每曲线 240 帧，跑 `PosePredictor` 与"保持锁存姿态"
两条策略，比 "residual 的角度 RMS / 像素 RMS"，并统计预测比保持更差的帧占比。

`cargo run -p trit-view-adapter --example predict_eval_demo`（本机实测）：

```
motion                              hold rms  pred rms   hold px   pred px    gain   worse
constant 90 deg/s                     0.720d    0.000d     11.8      0.0    100%    0.0%
constant 400 deg/s                    3.202d    0.000d     52.3      0.0    100%    0.0%
sine 0.5 Hz +/-30 deg                 0.533d    0.013d      8.7      0.2     98%    1.7%
sine 2.0 Hz +/-10 deg                 0.711d    0.067d     11.6      1.1     91%    6.7%
stop at 1000 ms, 120 deg/s            0.676d    0.062d     11.0      1.0     91%    0.4%
jitter +/-0.5 deg on 60 deg/s         0.626d    0.618d     10.2     10.1      1%   42.1%
```

地平线扫描（RMS 改善百分比）：

```
motion                                4.2 ms    8.3 ms   16.7 ms   33.3 ms
constant 90 deg/s                       100%      100%      100%      100%
sine 2.0 Hz +/-10 deg                    93%       91%       85%       75%
stop at 500 ms, 400 deg/s                87%       87%       85%       82%
jitter +/-0.5 deg on 60 deg/s            -5%        1%       15%       20%
```

三条能用的结论：

1. **稳态转动上预测几乎白拿。** 恒速下残差归零（线性拟合对线性运动是精确的），
   90°/s 时把 11.8 px 的 warp 距离压到 0。这就是 guard band 能收窄的量。
2. **停止不会把预测变得比不预测更差。** 窗口 8 ms、地平线 8.33 ms，停止瞬间的
   过冲上限是"8 ms 的运动量"，刚好小于"一整帧的保持误差"。实测 predict 最差
   0.96° vs hold 1.00°，240 帧里只有 1 帧更差。**这个结论依赖窗口 ≤ 地平线**；
   谁把窗口拉长或把地平线缩到半帧，就要重跑这张表。
3. **手抖把收益吃光。** ±0.5°/样本的抖动叠在 60°/s 的转身上：RMS 只改善 1%，
   42% 的帧预测比保持更差——不是灾难，但也别指望它。抖动曲线上"改善百分比"随
   地平线变大而升高是相对值效应（保持误差线性涨、预测噪声基本不涨），绝对残差
   仍然随地平线变大，别被 20% 那个数骗了。

没做的：真实的预测渲染回路（要渲染侧）、真实设备轨迹（要硬件，手抖幅度是这里
最不确定的输入，±0.5° 是拍的）。这两件之前，`PredictionPolicy::DEFAULT` 的 50 ms
地平线只是上限，实际该给多少由第一张表决定，不由拍脑袋。

## 5.9 M1.22 落地情况（洞怎么填，以及填的代价有多大）

§5.6 的整帧金标能把洞分出来（border / disocclusion），但没回答"洞里的颜色从哪来"。
`warp_cpu::fill_holes` 补上这一环，只做两件可测的事：

- `HoleFill::RowStretch`：同一行里向左右找最近一个**本来就是写过的**像素，取近的那侧复制。
  便宜、不要历史、不要额外显存；代价是洞有多宽，糊出来的条就有多宽。
  关键实现细节：被填出来的像素**不能当施主**，否则一个源像素会顺着洞一路爬过去。
- `HoleFill::Temporal`：拿上一帧**已经 warp 到当前屏幕空间**的帧，同位置取色。
  静态内容对，动的东西会带回一帧前的几何——这也是为什么必须用 warped 的上一帧，
  而不是上一帧的原图。

`FillStats` 报的"施主距离"是这个实验的主指标：填充像素的源像素离它多远（p50/p95/max，
以及 >8 px 的占比）。8 px 这个阈值不是标准，是"一眼能看出拉伸"的量级。

`cargo run -p trit-view-adapter --example hole_fill_demo`（64×24，近板 2 m + 背景 20 m，
横移 1.2 m）：

```
warp: covered 1512/1536 px, border 24, disocclusion 264
row stretch : filled 288, unfilled 0, donor mean 5.6 px, p95 11 px, max 11 px, >8 px 72
temporal    : filled 144 (144 from the previous frame), unfilled 144
```

- 11 px 宽的 disocclusion 竖条（264 px = 11×24）就是拉伸的靶子：**RowStretch 把它 100%
  填满，但 p95 与 max 都顶到 11 px，四分之一的填充像素超过 8 px**。也就是说这条带上
  出现的不是"背景延续"，而是从左右两侧各糊进来一条纯色，条纹背景会被抹平。
- Temporal 只填掉一半（144/288），因为它只有上一帧（0.6 m 位移）覆盖到的那部分；
  剩下 144 px 是 border。真实系统里这两个策略是叠加用的：先 temporal 补历史覆盖到的，
  再 stretch 兜底，兜底的 stretch 长度才是 guard band 该留多少的依据。
- 结论不是"stretch 不行"，而是**stretch 的可用性由洞宽决定，而洞宽由 guard band 决定**：
  §5.8 的预测能把 guard band 收窄，这里就少糊几像素。两条链是接上的。

没做的：颜色域的正确填充（深度感知的横向补洞、背景层的单独重投影）、以及把这套填充
搬进 GPU 侧。前者要先有分层的深度/颜色，后者要渲染侧（`lssmj-view-wgpu` 还不存在）。

## 5.10 M1.23 落地情况（相机手感的代价：平滑 vs 抖动）

`CameraDrive` 是 1:1 映射，手指抖一像素姿态就抖 0.022°。加不加滤波、加多少，是这条链上
唯一还没有实测数据的一环。`crates/trit-view-adapter/src/camera_feel.rs` 用一个合成的
"甩枪"手势量它：300 px / 250 ms 甩到位（手势本身过冲 12% 再回正），然后静止 750 ms，
叠给定 RMS 的白噪声抖动；所有指标在 120 Hz 帧上算。

`cargo run -p trit-view-adapter --example camera_feel_demo`（本机实测，0.4 px 抖动那组）：

```
filter                 settle  overshoot     tremor      cut     drift
raw                    0.0 ms     0.79 d    0.038 d       0%    0.18 d
ema a=0.700            0.0 ms     0.77 d    0.035 d       7%    0.18 d
ema a=0.500            0.0 ms     0.72 d    0.033 d      14%    0.18 d
ema a=0.300            0.0 ms     0.55 d    0.028 d      25%    0.18 d
ema a=0.150            0.0 ms     0.04 d    0.023 d      39%    0.18 d
ema a=0.080           41.7 ms     0.00 d    0.040 d      -5%    0.15 d
```

（settle = 手停后姿态稳定在 0.5° 内的时间；cut = 最后 500 ms 抖动被削掉的份额；
drift = 最终姿态误差，含残余抖动偏移，所以 raw 也不是 0，要对着 raw 那行读。）

三条结论：

1. **`alpha ≥ 0.15` 在这张表上看起来是"免费的"，但这是 settle 这个指标的盲区**：settle 在 120 Hz 下仍是 0 ms，
   却削掉 39% 的抖动，过冲也从 0.79° 压到 0.04°。**这条结论已在 §5.12 被推翻**：甩枪收尾速度归零，
   一阶滤波在零速下没有可滞后的东西；换成匀速追踪，`alpha = 0.15` 要付 46.9 ms 的稳态滞后。
   读这一节时请把 settle / 追踪滞后 / 抖动削减三个数放在一起看。
2. **`alpha ≤ 0.1` 开始买得贵**：0.08 时 settle 41.7 ms，抖动削减反而回落到 −5%~15%，
   因为姿态还没追上目标，滞后本身变成了新的误差。**别把平滑当万能药。**
3. **0.8 px 那组连 raw 都报 550 ms settle**：750 ms 的白噪声随机游走能把姿态推离目标
   0.5°，这是测量模型的问题，不是滤波器的问题——真实手抖是窄带的，不这样积累。所以
   绝对毫秒数只在 0.2 / 0.4 px 两行可信，0.8 px 那行只能看趋势。

死区（deadzone / 采样门限）先试后否：把低于门限的采样直接丢掉，丢掉的位移永远不回来，
同一手势下 1 px 门限短 0.47°、2 px 门限短 0.53° 且再也进不了 0.5° 窗口、4 px 门限短
6.60°（整次甩枪都没了，因为峰值速度只有 1.9 px/ms）。换成"累积到门限再一次性发出"更差：
随机游走会从带内漏过去，抖动只削 0–17%。**结论：门限类滤波不是"零延迟"，是把延迟换成
了永久的位置误差；要滤波就上平滑，并且别超过 alpha 0.15。**

没做的：真实人手轨迹（这仍是最不确定的输入；白噪声是高估，窄带手抖会更好看）、
把滤波接进 `CameraDrive`（要先定"滤波在锁存前还是锁存后"——在锁存后加会重新引入
§5.8 已经消掉的那部分延迟）。触控板/手柄不同采样率下的重跑已在 §5.11 做完：采样率买的是 input age，不是手感。

## 5.11 M1.33 落地情况（输入采样率：手感的账和延迟的账分开算）

§5.10 的三条结论都建立在一条 1 kHz 的合成轨迹上，而真实指针不这样报点：鼠标常见 125–1000 Hz，
手柄 60–250 Hz。这一节把同一只手放到更粗的采样网格上，看两件事各自的账 —— 手感（度）和
input age（毫秒）。

### 改动

- `Trace::aim_flick_at(..., sample_hz)`：先用原来的 1 kHz 轨迹当基准，再按 `1 kHz / k` 合并
  相邻采样并把位移求和。**手还是那双手，路径在时间轴上不变**，只是报点变粗、每步更大。
  采样网格只能取 1 kHz 的因数，所以「60 Hz」实际跑 62.5 Hz（1 kHz/16）；demo 会同时打印请求值
  和实际值，不掩盖这件事。
- `Trace` 记住自己的采样周期（`sample_ns`），`frames()` / `evaluate()` 都按它换算帧号和帧时刻。
  否则粗采样的轨迹会被算成一半长度，所有指标失真。
- 新增 `input_age_ms(trace)`：每个 120 Hz 帧锁存时，最新样本已经有多旧。返回均值与 p90。
  这是采样器自己欠下的延迟，滤波器一分都还不回来，而 §5.10 的三张表里完全看不见它。
- `camera_feel_demo` 支持 `TRIT_INPUT_HZ=1000,500,250,125,60` 扫多档；默认仍是 1000，输出不变。

### 数字（300 px / 250 ms 甩枪 + 750 ms 静持，0.4 px RMS 抖动，机位 120 Hz）

| 采样率（请求 → 实际） | 周期 | input age 均值 | input age p90 | raw 抖动 | a=0.15 settle / cut | a=0.08 settle / cut |
| --- | --- | --- | --- | --- | --- | --- |
| 1000 → 1000 Hz | 1.0 ms | **0.7 ms** | **1.0 ms** | 0.038 d | 0.0 ms / 39% | 41.7 ms / −5% |
| 500 → 500 Hz | 2.0 ms | 1.2 ms | 2.0 ms | 0.038 d | 0.0 ms / 41% | 41.7 ms / −2% |
| 250 → 250 Hz | 4.0 ms | 2.2 ms | 3.7 ms | 0.037 d | 0.0 ms / 40% | 50.0 ms / −4% |
| 125 → 125 Hz | 8.0 ms | 4.2 ms | 7.3 ms | 0.037 d | 0.0 ms / 40% | 50.0 ms / −2% |
| 60 → 62.5 Hz | 16.0 ms | **8.2 ms** | **14.3 ms** | 0.041 d | 0.0 ms / 42% | 50.0 ms / +7% |

三条结论：

1. **采样率买的是毫秒，不是度数。** 均值基本是半个周期（0.7 → 8.2 ms），p90 逼近一个周期
   （1.0 → 14.3 ms），跟着周期线性走。从 1 kHz 鼠标换到 62.5 Hz 手柄，链路预算直接多出
   **7.5 ms 均值 / 13.3 ms p90**，而且这笔钱在 `input age` 这一格里就已经付掉了，后面任何
   滤波、外推、重投影都只能减不能免。
2. **滤波器的手感结论几乎不随采样率变。** `alpha = 0.15` 在五档里都是 settle 0 ms、削 39–42%；
   `alpha = 0.08` 在五档里都要 42–50 ms 才稳住。也就是说 §5.10 的结论不是 1 kHz 的巧合，
   **没有「低采样率设备要另配一套 alpha」这回事** —— 手感指标不敏感，敏感的是第 1 条。
   按设备调 alpha 是调错了旋钮；要降延迟只有提采样率（或做预测，见 §5.8）。
3. **粗采样下 raw 本身更抖，cut 变大是 baseline 变差，不是滤波器变好。** 同样的手在更长的
   间隔里积累位移，62.5 Hz 每一步大 4 倍（√16），raw 抖动 0.038 → 0.041 d，于是同一个 alpha
   削掉的份额从 39% 抬到 42%。读 cut 一定要连着 raw 那一列读。

顺带记一个模型边界：0.8 px 那组在 62.5 Hz 下 raw 报 566.7 ms settle（1 kHz 时 550.0），
这不是滤波器变差，是 §5.10 已经写过的白噪声随机游走问题在更粗的网格上更明显 —— 那一行的
绝对毫秒数仍然只可信到趋势。

### 验证

- 新增 2 个测试：粗采样保持手部路径（每个粗采样边界上的位置等于细网格同点的位置、整段位移一致、
  帧数不变）、input age 随周期走（1 kHz 均值 < 1 ms，62.5 Hz 均值 > 3 ms 且不超过一个周期）。
- `cargo test --workspace` **171**（原 169 + 2），`sqlite` **176**，`crc-soft` **171**；
  `clippy --workspace --all-targets -D warnings` 干净；`fmt --check` 干净。
- 复跑：`TRIT_INPUT_HZ=1000,500,250,125,60 cargo run -p trit-view-adapter --example camera_feel_demo`。

没做的：真实人手轨迹（仍是这条线最不确定的输入）、把滤波接进 `CameraDrive`（要先定锁存前/后，
见 §5.10）、以及把 input age 接进 `trit-latency` 的端到端报告里（现在它只是这个模型里的一个数）。

## 5.12 M1.34 落地情况（更正 §5.10：平滑不是免费的，代价在追踪滞后）

§5.10 的第一条结论写的是「`alpha ≥ 0.15` 的平滑是免费的」——依据是 settle 在 120 Hz 下仍是 0 ms。
**这条是错的**，错在指标选错了：那条合成甩枪的手部曲线在收尾时速度归零（smoothstep），一阶滤波器
在零速输入下没有可滞后的东西，settle 当然读不出代价。真正会吃到滞后的是**匀速追踪**——平移跟枪、
提前量、追着一个横移的目标。

### 改动

- 新增 `tracking_lag_ms(filter)`：让目标以 1 px/ms（≈22°/s）匀速移动 500 ms，读稳态时
  「目标姿态 − 显示姿态」，再除以角速度，得到毫秒。500 ms 在 `alpha = 0.15` 下约 10 个时间常数，
  读的是稳态不是瞬态。
- 新增测试 `smoothing_lags_a_moving_target_by_the_textbook_amount`：一阶 EMA 跟斜坡的稳态滞后
  必须是 `(1 - alpha) / alpha` 帧，四档 alpha 全部对上（误差 < 1 ms），`Raw` 必须是 0。
  demo 末尾多打一张滞后表。

### 数字（120 Hz，目标约 22°/s 匀速）

| filter | 追踪滞后 | 削掉的抖动（0.4 px RMS，§5.10） | 每 1% 抖动削减的毫秒价 |
| --- | --- | --- | --- |
| raw | **0.0 ms** | 0% | — |
| ema a=0.700 | 3.5 ms | 7% | 0.50 ms |
| ema a=0.500 | 8.1 ms | 14% | 0.58 ms |
| ema a=0.300 | 19.2 ms | 25% | 0.77 ms |
| ema a=0.150 | **46.9 ms** | 39% | 1.20 ms |
| ema a=0.080 | 94.9 ms | −5%（追不上，见 §5.10） | — |

一阶滤波的稳态滞后就是 `(1 - alpha) / alpha` 帧：`alpha = 0.15` 是 5.67 帧 = **46.9 ms**，
`alpha = 0.5` 是 1 帧 = 8.1 ms。对照 §6 引的 Reflex 2（56 → 27 → 14 ms），46.9 ms 相当于把
整条链路里最贵的那一笔又加回去一次，只换来 39% 的抖动削减。

### 结论（替换 §5.10 第一条）

1. **`alpha = 0.15` 不是"免费"，是"用 46.9 ms 追踪延迟买 39% 抖动削减"。** 汇率约
   1.2 ms / 1%，而且越平滑越贵（0.7 时 0.5 ms / 1%）。
2. **要平滑就别低于 `alpha = 0.5`**：8.1 ms 换 14%，是一帧的代价，仍在"可解释"的量级；
   `alpha = 0.3`（19.2 ms）已经超过一整帧，除非目标是纯定点狙击、不做平移跟枪。
3. **settle 这个指标不足以给滤波器背书。** 它测的是"手停下后多久进 0.5° 框"，而手停下时速度
   本来就归零；任何一阶平滑都能过这一关。今后评价相机手感，settle、追踪滞后、抖动削减三个数
   必须一起报，单看 settle 会得出相反的结论。
4. 与 §5.11 的关系：采样率改善的是 `input age`（62.5 Hz 手柄 8.2/14.3 ms），平滑恶化的是
   **追踪滞后**，两者在同一条预算上相加。60 Hz 手柄 + `alpha = 0.15` 合计要背上约 55 ms，
   这就是为什么"手柄玩家开平滑"在跟枪类游戏里体感明显更肉。

### 验证

- `cargo test --workspace` **172**（原 171 + 1），`sqlite` **177**，`crc-soft` **172**；
  `clippy --workspace --all-targets -D warnings` 与 `fmt --check` 干净。
- 复跑：`cargo run -p trit-view-adapter --example camera_feel_demo`（末尾新增滞后表）。

没做的：把 `tracking_lag_ms` 接进 `CameraDrive` 的可选平滑（API 要先定"滤波在锁存前还是锁存后"，
本节的结论是**必须锁存前**，否则命中判定与看到的姿态不一致）、以及真实人手轨迹。

## 5.13 M1.35 落地情况（平滑接进运行时：锁存前，且比模型里那个数更贵）

§5.12 只把账算清楚了，运行时还是 1:1 直通。这一节把它接进 `CameraDrive`，并且暴露了一个新问题：
**"每帧一步"的滤波器在运行时里做不出来**，因为运行时看到的是采样、不是帧；换算成时间常数之后，
同一个 `alpha` 要贵 9–44%。

### 改动

- `CameraDrive::with_smoothing(alpha)`：`alpha` 定义为**每个参考帧**（`SMOOTHING_REFERENCE_HZ = 120`）
  收敛的比例。`apply()` 里按样本间隔换算 `tau = -frame / ln(1 - alpha)`、
  `step = 1 - exp(-dt / tau)`，所以同一组 `alpha` 在 1 kHz 鼠标和 125 Hz 手柄上走同一条曲线，
  不会出现"低采样率设备被滤得更狠"。
- **锁存前**：`pose()` 返回的就是滤过的姿态，命中判定和屏幕上看到的一致。锁存后再滤会让准星和
  命中判定错位，那是比延迟更坏的 bug，所以不提供这个选项。
- `yaw_target_deg()` 暴露未滤的瞄准值，给调试叠加层同时画"瞄准"和"显示"。
- 默认关：`new()` 与之前逐位一致；`alpha` 不在 `(0, 1)` 内即视为关闭。既有测试全部原样通过。

### 数字（120 Hz，目标 1 px/ms ≈ 22°/s 匀速，1 kHz 报点，连跑 500 ms）

| filter | 每帧一步（§5.12 的模型） | 连续化（`tau`） | 运行时实测 |
| --- | --- | --- | --- |
| raw | 0.0 ms | 0.0 ms | 0.0 ms |
| a=0.700 | 3.5 ms | 6.9 ms | 6.4 ms |
| a=0.500 | 8.1 ms | 12.0 ms | 11.5 ms |
| a=0.300 | 19.2 ms | 23.4 ms | 22.9 ms |
| a=0.150 | 46.9 ms | 51.3 ms | 50.8 ms |

三列的关系是这次的重点：

1. **§5.12 那张表的 8.1 / 46.9 ms 是"每帧恰好走一步"的理想实现。** 步长 `(1-alpha)/alpha` 帧成立
   的前提是每帧只迭代一次；运行时按 `dt` 迭代，同一个 `alpha` 对应的时间常数是
   `tau = -frame/ln(1-alpha)`，两者只在帧边界上的阶跃响应相同，斜坡响应不同。
2. **差距随 `alpha` 变大而变大**：`alpha = 0.5` 差 44%（8.1 → 12.0 ms），`alpha = 0.15` 差 9%
   （46.9 → 51.3）。想压在一帧以内，`alpha` 得取到 0.6 左右（9.1 ms），0.5 已经是 12 ms。
3. **运行时实测落在连续化那一列**（低 0.5 ms，是 1 ms 采样离散化的残差），不是理想列。
   所以预算延迟时用连续列，别用 §5.12 的模型列；两列都已进 bench，不会再混。
   **这条在 §5.14 被更正**：它只对"每个报点都 `apply` 一次"成立。真正的帧循环每帧只 `apply`
   一次（折叠后的样本），落在的是每帧一步那一列。

### 验证

- 新增 4 个测试：`alpha = 0.5` 一帧走一半、`alpha = 1` 退化为直通；同一段 0.25 px/ms 斜坡在
  1 kHz 与 250 Hz 下姿态差 < 0.5°（时间正确性）；运行时斜坡滞后 = 连续模型 ±1 ms；
  连续化比每帧一步更贵且差距落在 1.40–1.55（0.5）/ 1.05–1.15（0.15）。
- `cargo test --workspace` **176**（原 172 + 4），`sqlite` **181**，`crc-soft` **176**；
  `clippy --workspace --all-targets -D warnings` 与 `fmt --check` 干净。
- 复跑：`cargo run -p trit-view-adapter --example camera_feel_demo`（末尾新增运行时表）。

没做的：真实人手轨迹；把"是否开平滑"做成 `poll_camera` 的策略参数（现在默认关，由调用方在
建 `CameraDrive` 时决定）；以及用 §5.8 的预测器抵掉一部分 `tau`（预测能补匀速滞后，但补不了抖动，
两者在同一根轴上会互相抵消，要先测）。

## 5.14 M1.36 落地情况（游戏运行时：一帧到底怎么跑）

前十三节都是库里的零件：适配层会构帧、`CameraDrive` 会把像素变成姿态、`FrameClock` 会打点。
没有一处在回答"一帧到底谁先谁后"。这一节新建 `crates/trit-runtime`，把顺序钉死，并且第一次用
真实的 120 Hz 节奏去量它，而不是用合成时间轴。

### 帧顺序

```text
begin frame                       Marker::Input 先填成帧起点（没有样本时的兜底）
  sim start
    游戏 tick                     玩家移动 / 物理 / 动画，改的是 camera: WorldPos
    build snapshot                实例按相机位置转成相机相对视图
  sim end
  poll pointer（tick 之后）         → Marker::Input = 样本自己的时间戳
  submit start
    build frame
    latch camera rotation         把最新姿态写进这一帧
  submit end
  present start → backend submit → present end
```

两条性质由测试钉住，不是注释里的承诺：

- **锁存的是 tick 之后采到的姿态。** 把样本重新盖成 `Instant::now()` 是让 `input age` 永远读 0
  的经典做法；循环只允许用样本自带的时间戳打点（`mark_sample`）。
- **平滑只改锁存的那个姿态，不改管线。** 开平滑与不开平滑的帧数、policy、阶段划分完全一致，
  代价只出现在追踪滞后上，所以两个数必须一起报（§5.13）。

### 改了什么

- 新 crate `trit-runtime`：`Runtime::{new, with_smoothing, with_policy, with_interpolation,
  run_frame, run_frame_with, report, traces, drive, policy, camera, host_ns_now}`；
  `FrameOutcome { output, pose, sample, trace }`；`RuntimeError { Adapter, Trace }`。
- `run_frame_with(backend, instances, clear, simulate)`：`simulate` 在 sim start/end 之间跑，
  拿到 `&mut WorldPos`。这才是"游戏运行时"和"库"的区别——tick 必须在快照之前跑，否则这一帧
  渲染的是上一帧的相机。`run_frame` 就是空 tick 的它。
- `coalesce_pointer(pending, report)` + 写进 `run_frame_with` 文档的**指针契约**：
  `latest_pointer()` 只交一个样本，所以比帧更快的设备（120 Hz 循环 + 1 kHz 鼠标）必须把这一帧
  之间所有报点的 `d*` 加起来、时间戳取最新的那个。只交最后一次报点的增量会静默丢掉 7/8 的位移。
- `trit-latency`：新增 `FrameTrace::latch_age()`（`SubmitStart - Input`）。`Stage::InputAge` 在
  late-latch 帧里按设计读 0，所以"样本进帧时到底多老"这个数以前根本没人报；同时把报告的
  `p50 share` 分母从 `end to end` 改成帧内各段之和——late latch 时样本是在帧中间到的，
  各段加起来会合理地超过 `end to end`（此时那一行显示 `—`，并打一行说明）。

### 数字（Linux，240 帧，真实 120 Hz 节拍，2.0 ms tick，8 实例，1 kHz 鼠标＝每帧 8 个报点）

| 采样时机 | input age p50 | sim p50 | end to end（样本→光子） | 样本进帧时年龄 | late-latch 帧 |
| --- | --- | --- | --- | --- | --- |
| tick 之后轮询（late latch） | 0.00 ms | 2.06 ms | **1.08 ms** | 1.07 ms | 240/240 |
| tick 起点轮询（旧写法） | 0.50 ms | 2.06 ms | **2.57 ms** | 2.57 ms | 0/240 |

同一台机器、同一段运动、同样 2 ms tick：把轮询挪到 tick 之后，样本进帧时年轻了 **1.49 ms**
（2.57 → 1.08）。这就是 §5.4 那个设计的全部收益，也是对"运行时到底省了什么"的第一次实测。
Windows 复跑同一 example：2.55 → 1.05（省 1.50 ms），循环自身 0.049 ms/帧——两个平台在
0.02 ms 内一致。

另外两个数值得单独看：

- **循环自己（tick 之外）每帧只花 0.069 ms**——`sim` 段 2.06 ms 里 1.99 ms 是游戏 tick，
  构快照、锁存、提交加起来不到 0.1 ms。所以在这个循环里，延迟的钱不在引擎，而在采样率、
  tick 时长和显示端；优化循环本身是错的方向。
- 注意 `end to end` **变短不等于变好**：它的起点是样本时间戳，late latch 时样本是帧中间才到的，
  所以它天然比帧短。要跟玩家感知对齐，得加上"设备报点到被读走"的那一段（`latch age` 之外
  还有设备自身延迟），这也是为什么两个数现在都打。

### 更正 §5.13 第 3 条：平滑的账取决于 apply 的节奏

§5.13 说"运行时实测落在连续化那一列"，那是拿 `CameraDrive` 按 1 kHz 逐个喂样本量出来的。
帧循环不是那样：它每帧只 `apply` 一次（折叠后的一个样本）。实测（同样 120 Hz、同样匀速 0.25 px/ms）：

| alpha | §5.12 每帧一步 | §5.13 连续化（1 kHz 喂） | §5.14 循环内实测（每帧一次） |
| --- | --- | --- | --- |
| 0.700 | 3.5 ms | 6.4 ms | **3.6 ms** |
| 0.500 | 8.1 ms | 11.5 ms | **8.3 ms** |
| 0.300 | 19.2 ms | 22.9 ms | **19.4 ms** |
| 0.150 | 46.9 ms | 50.8 ms | **47.2 ms** |

循环内那一列和"每帧一步"的理论列对得上（0.1–0.3 ms 的差是 tick 与帧边界的抖动），因为
`alpha` 的定义就是"每参考帧收敛多少"，而循环正好每帧走一步。所以：

1. **预算用哪一列，取决于 `apply` 的节奏，不是取决于实现"连不连续"。** 每帧一次 → 每帧列；
   每个报点一次 → 连续列。`alpha = 0.5` 在循环里是 8.3 ms（约一帧），不是 11.5 ms。
2. 这也解释了 §5.13 的 44% 差价：那不是连续化本身的开销，是把 8 个报点都迭代一遍、让滤波
   吃满 8 次小步长的结果。折叠成一个样本反而更便宜，而且显示端本来也只有 120 Hz。
3. 代价是亚帧信息被丢掉了：折叠后相机每 8.33 ms 走一步。对 120 Hz 显示没有区别，但如果以后
   要做 240 Hz 或 VR，就得按报点迭代（那时用连续列）。

### 验证

- `trit-runtime` 6 个测试：一帧产出合法 trace 并推进 tick；Input marker 用样本时间戳而不是
  轮询时刻（5 ms 前的样本必须读出年龄）；平滑只改锁存姿态不改管线（第一帧 10 px、`alpha = 0.5`
  必须锁存一半：0.11°，瞄准 0.22°）；tick 在快照之前跑（改相机后这一帧就用新位置）；
  `coalesce_pointer` 累加增量、取最新时间戳（含乱序）；微秒级设备时钟超前被夹住、毫秒级失步
  仍然报错（见下）。
- `trit-latency` 新增 1 个测试：`latch_age` 同时覆盖"样本偏旧"和"late-latch 超前"两种帧。
- `cargo test --workspace` **183**（原 176 + 6 + 1），`sqlite` **188**，`crc-soft` **183**；
  `clippy --workspace --all-targets` 无警告，`fmt --check` 干净（Linux 与 Windows 各一遍）。

### 一个只在 Windows 上炸的坑：设备时间戳比循环轴快几十微秒

同一个测试在 Linux 上是绿的，到 Windows 上第一帧就 `SampleAfterSubmit { input: 172400,
submit: 142100 }`——样本比"提交开始"还新 30 µs。原因是设备用自己的时钟盖时间戳，而循环的
`TimeBase` 是另一条轴，Windows 上两条轴的量化误差能到几十微秒，于是一帧被判定"样本来自未来"。

处理不是放宽校验，而是**只夹住这一段**：`MAX_SAMPLE_SKEW_NS = 100 µs`，样本超前在窗口内就
按"现在"打点（这一帧本来就已经消费掉它了），超过窗口仍按 `SampleAfterSubmit` 硬失败——真失步
（设备时钟差 1 ms 以上）必须炸，不然 `input age` 会变成假的 0。测试两种都钉住。

附带一条工程结论：这个测试原来靠"墙钟会往前走"来造样本时间戳，在 Windows 的粗粒度时钟上
连跑 60 帧只走 200 µs，59 帧因为时间戳重复被 `apply` 当重放丢掉，"平滑应该滞后"的断言因此
失效。现在改成**不依赖墙钟**：第一帧没有前驱样本，`dt` 取一个参考帧，`alpha = 0.5` 就必然是
一半。跨平台测试不能拿真实时钟当输入。
- 复跑：`cargo run -p trit-runtime --example runtime_demo`
  （`TRIT_RUNTIME_FRAMES`、`TRIT_RUNTIME_SIM_MS`、`TRIT_RUNTIME_COMPARE=0`、`TRIT_RUNTIME_SMOOTH=0.5`）。

没做的：真实的 LSSMJ 后端 / 交换链（这里仍是 `HashBackend` 校验提交）、渲染线程与主线程分离、
固定时间步累加器（现在 `Tick` 跟着帧走，帧率变了模拟速度就变）、`drain_input` 的事件流没有
进循环（按键/UI 还没有消费者），以及把指针队列做成 LSSMJ 侧契约（现在靠后端折叠，见上文契约）。

## 5.15 M1.37 落地情况（固定时间步：让世界跟秒走，不跟帧走）

§5.14 的循环有个硬伤，写在"没做的"里：`Tick` 跟着帧走。120 Hz 下跑一秒是 120 个 tick，
60 Hz 下跑一秒只有 60 个——同一段代码，帧率一降，世界就慢一半。这一节补上累加器。

### 改了什么

- `Runtime::with_fixed_step_hz(hz)` / `with_fixed_step_ns(ns)`：开启固定步。帧时间进累加器，
  够一个步长就跑一步，余量留到下一帧。
- `simulate` 的签名从 `FnOnce(&mut WorldPos)` 变成 `FnMut(&mut WorldPos, Step)`，`Step` 带
  `tick` 和 `dt_ns`：物理必须用 `step.dt_ns`，不能再用"这一帧过了多久"。一帧可能跑 0 步、
  1 步或多步，所以是 `FnMut`。
- `run_frame_with_dt(..., dt_ns, simulate)`：显式帧间隔。游戏自己有时钟（回放、服务器 tick、
  确定性测试）时用它；`run_frame_with` 则从循环自己的时钟量间隔，两者走同一条路径。
- `with_max_steps(n)`（默认 `DEFAULT_MAX_STEPS = 8`）：一帧最多跑几步。超出的积压**丢掉**，
  由 `dropped_steps()` 计数——不丢就是死亡螺旋：一帧越慢，欠的步越多，下一帧更慢。
- `alpha()`：累加器余量占一个步长的比例，`FrameOutcome::alpha` 同值。固定步模式下循环直接拿它
  当 `build_frame` 的插值 alpha，因为那才是"世界真正处于哪两个状态之间"。
- `tick_count()`：跑过的步数，和帧数彻底解耦。`FrameOutcome::steps` 给这一帧跑了几步。

### 数字（Linux，同一段 2.00 s 墙钟时间，固定 120 Hz 步，2 ms/步）

| 渲染节拍 | 帧数 | 步数 | 相机位移 | 瞄准 | 步/帧 | 循环自身成本 |
| --- | --- | --- | --- | --- | --- | --- |
| 120 Hz | 240 | 240 | 6000 mm | 11.00° | 1.00 | 0.083 ms/帧 |
| 60 Hz | 120 | 240 | 6000 mm | 11.00° | 2.00 | 0.096 ms/帧 |

差 **0 mm、0.002°**：帧率砍一半，世界走的路一模一样。这是固定步唯一要证明的事，也是上一节
"没做"的那条的直接验收。

顺带一个观察：60 Hz 节拍下样本进帧年龄从 1.09 ms 涨到 3.10 ms——不是 late latch 退化了，
而是 60 Hz 的一帧里 tick 有 4 ms（两步 × 2 ms），样本落在 tick 中间，提交时自然更老。
**低帧率把 tick 拉长，late latch 能救回来的那一段也就变长**，两者是同一件事的两面。

### 验证

- 4 个新测试：10 ms 步长下每帧 10 ms 恰好一步、tick 连续；25 ms 的帧跑 2 步且余 5 ms
  （`alpha = 0.5`），再来 5 ms 补第 3 步、余量归零；1 s 卡顿在 `max_steps = 4` 下只跑 4 步、
  丢 96 步；不开固定步时帧间隔原样传给 `Step::dt_ns`（7 ms → 7 ms）、`alpha` 为 0。
- `cargo test --workspace` **187**（原 183 + 4），`sqlite` **192**，`crc-soft` **187**；
  clippy 无警告，fmt 干净。
- 复跑：`cargo run -p trit-runtime --example runtime_demo`
  （`TRIT_RUNTIME_HZ=60`、`TRIT_RUNTIME_STEP_HZ=120`、`TRIT_RUNTIME_COMPARE_RATES=0`）。

没做的：相机位置本身没有插值——姿态由指针驱动、跟帧无关，但位置在 60 Hz 步长下每帧跳两步；
显示帧率高于模拟步率（比如 60 Hz 步 + 144 Hz 屏）时才会看出台阶，这时要用 `alpha()` 插值位置，
接口留了、没实现。另外 `drain_input` 的事件流仍然没有进循环。

## 5.16 M1.38 落地情况（离散输入进循环：按键和指针走两条路）

§5.14/§5.15 的循环只消费指针，`drain_input` 那一路没人取——按键、滚轮、文本事件在循环里直接
丢了。这一节把它接上，并且明确它和指针**不是一条路**。

### 两条输入通道，两个时机

| 通道 | 从哪拿 | 什么时候 | 谁消费 | 代价 |
| --- | --- | --- | --- | --- |
| 指针增量 | `latest_pointer()`（快照，不消费） | tick **之后**、提交之前 | 相机（锁存） | 已有：进帧年龄 1 ms 级 |
| 离散事件 | `drain_input()`（队列，一次取空） | tick **开始**时 | 游戏 tick | 最多晚一帧（8.3 ms）才被模拟 |

分开的理由很硬：指针是**连续量**，晚一点读只有好处（更接近提交时刻的姿态）；按键是**离散事实**，
晚读不会让它更新，只会让 tick 更晚知道。所以事件在帧首取、当帧就用；指针拖到提交前。

### 改了什么

- `Step<'a>` 加 `events: &'a [InputEvent]`。这一帧 drain 到的事件交给**第一步**，同帧后续步骤
  拿到空切片——一个空格键不能因为这一帧跑了两步就被应用两次。
- `drain_input` 放在 `sim start` 之后、第一步之前：它是 tick 的一部分，成本算进 `sim` 段，
  不藏在帧缝里。
- 事件原样透传（`frame_id` / `kind` / `hit` / `text` 都在），循环不做按键映射——WASD 怎么变成
  位移是游戏的事，引擎只负责"什么时候交给你"。

### 数字

demo 每 30 帧塞一个 `Key`（"Space"）：

| 节拍 | 帧数 | 步/帧 | 按下 | 应用 | 循环自身成本 |
| --- | --- | --- | --- | --- | --- |
| 120 Hz | 240 | 1.00 | 8 | 8 | 0.075 ms/帧 |
| 60 Hz | 120 | 2.00 | 4 | 4 | 0.075 ms/帧 |

60 Hz 那行是关键：每帧跑两步，事件只应用一次。如果按"每步都交"实现，这里会是 8 而不是 4，
按住开火键的射速就会随帧率翻倍——这类 bug 在真机上很难查。

### 验证

- 2 个新测试：固定步 20 ms（两步）下一帧只把 2 个事件交给第一步、第二步为空，下一帧事件已取空；
  变步长下事件带 `frame_id` 与 `text` 原样到达。
- `cargo test --workspace` **189**（原 187 + 2），`sqlite` **194**，`crc-soft` **189**；
  clippy 无警告，fmt 干净。
- 复跑：`cargo run -p trit-runtime --example runtime_demo`，看 `events:` 那行。

没做的：文本/IME 的组词处理、`hit` 到 UI 层的路由（现在只是把命中 id 交给游戏）、以及把
键盘映射成移动的示例（demo 里按键只被计数，没有真的驱动位移）。

**§5.17 更正**：这一节的"事件交给当帧第一步"在 **0 步帧**上是错的——`drain_input` 已经把事件
取空，而没有 step 就没有人能应用它，按键会静默消失（120 Hz 帧 + 60 Hz 步时每两帧一次，demo 里
表现为 `4 pushed, 0 applied`）。§5.17 改成跨帧排队，仍然只交给第一个真正跑的 step。


## 5.17 M1.39 落地情况（相机位置插值：让相机和世界站在同一条时间轴上）

§5.14–§5.16 的循环把帧、步、输入都排好了，但相机**位置**一直是"跳"的：它每个 tick 被
`simulate` 改一次，而实体是按 `alpha` 在两次 tick 之间插值的。实体坐标是**相机相对**的
（`render_relative`），所以两者不同步时，一个静止的物体在屏幕上会随着相机抖——不是每帧匀速
移动，而是"一步的位移 + 零"交替。

### 为什么只插位置，不插旋转

这不是"给相机也插值"这么一句话，两条轴的性质相反：

| 量 | 来源 | 插值 | 理由 |
| --- | --- | --- | --- |
| 旋转 | 指针原始输入流（1 kHz） | **不插** | 有原始输入，插值等于自己造 0–1 帧延迟（§5.10 第 2 条的边界） |
| 位置 | 游戏 tick（固定步） | **插** | 没有解析输入，只有 tick；实体已经在插，相机不插就是两条时间轴 |

相机位置晚一帧读不到更准的值——它没有"更新的输入"，只有"更晚的一步"。所以位置插值不是
延迟换平滑，而是**把相机从帧时间轴搬回步时间轴**，它和实体付的是同一笔账。

### 改了什么

- 循环记住 `prev_camera`（本帧最后一个 step **之前**的位置），渲染用
  `render_camera = lerp(prev_camera, camera, alpha)`。多步帧取的是"倒数第二步"的位置，
  不是帧起点——否则 60 Hz 节拍下插值区间会宽一倍。
- 算术与 `lssmj_view::interpolate` 一致（i64 毫米，四舍五入），相机和实体落在同一根轴上。
- `frame` 变了（两次 step 之间发生 origin rebase）就不插值，直接用新位置：跨坐标系的两个点
  不可比。alpha 非有限、或等于 1（变步长模式）也直接返回当前位置。
- `FrameOutcome::render_camera` 带出这一帧的快照原点；`with_position_interpolation(false)`
  只用于对照测量，循环默认开。
- 顺带修掉 §5.16 的一个真缺陷：**0 步帧会丢按键**。事件在帧首 `drain_input` 取空，但没有 step
  就没有人能应用它，于是静默消失（120 Hz 帧 + 60 Hz 步时每两帧一次）。现在排队等下一个 step，
  上限 `MAX_PENDING_EVENTS = 1024`，超出丢最旧的并计入 `dropped_events()`。

### 数字（Linux，120 Hz 帧、60 Hz 步，120 帧，静止参照物，相机 25 mm/步）

| 版本 | 每帧可见位移 | 抖动（max−min） | 相机实际走过的距离 |
| --- | --- | --- | --- |
| 不插值（M1.38） | 0 或 50 mm，交替 | **50 mm** | 3000 mm |
| 插值（M1.39） | 25 mm，每帧一样 | **0 mm** | 3000 mm |

50 mm 就是 60 Hz 下一步的位移：不插值时整个世界每步被推一下、然后停一下。插值后每帧匀速
25 mm，走的距离一分不差——它不改变世界在哪，只改变"这一帧画在哪一刻"。

120 Hz 帧 + 120 Hz 步时两臂都是 25 mm/帧（alpha 恒为 0），说明插值在"帧率=步率"时自然退化成
恒等，不会平白引入延迟。

### 代价，说清楚

显示位置最多落后当前步 **一个 step**（60 Hz 步 = 16.7 ms，平均 8.3 ms）。这笔账必须和实体
一起算：实体本来就落后一个 step，相机跟上之后两者的**相对关系**是对的；不插值不是"零延迟"，
而是"相机零延迟、实体一个 step 延迟"，差值是那 50 mm 的抖动。要连这一笔都省，只有外推
（`cur + alpha·(cur−prev)`），代价是方向突变时过冲——这是 §5.8 预测器同一个取舍，没做。

### 验证

- `trit-runtime` **19** 个测试（原 12 + 7）：alpha 0.5 时渲染原点正好在中点、静止实体相对坐标
  正好是 −6.0 m（不插值时 −12.0 m）、多步帧取倒数第二步、0 步帧继续向最后一步靠近、`lerp`
  的 0/0.5/1 与跨 frame 回退、`lerp` 对 NaN 的处理、事件跨 0 步帧不丢、队列上限计数。
- `cargo test --workspace` **196**（原 189 + 7），`sqlite` **201**，`crc-soft` **196**；
  clippy 无警告，fmt 干净。
- 复跑：
  ```text
  cargo run -p trit-runtime --example runtime_demo
  TRIT_RUNTIME_HZ=120 TRIT_RUNTIME_STEP_HZ=60 TRIT_RUNTIME_COMPARE_TWEEN=0 cargo run -p trit-runtime --example runtime_demo
  ```
  看 `camera position interpolation:` 那段的两行 `stutter`。

demo 的合成设备模型同时改了一处：只在**确实会跑 tick** 的帧上声称"报点落在 tick 内"（自己镜像
一份累加器）。之前它无条件把最后一个报点的时间戳打到 `now + tick/2`，在 0 步帧上会跑到
`submit` 之后，触发 `SampleAfterSubmit`——那不是循环的错，是模型在说假话。

没做的：相机外推、旋转的预测分支、真实 LSSMJ 后端与交换链（循环里仍是 `HashBackend` 校验提交）。


## 5.18 M1.40 落地情况（真的画出来：把循环接到一个软件光栅化器）

§5.14–§5.17 的循环一直提交给 `HashBackend`：它把一帧揉成一个 `u64`。这能证明循环递过去的
数字**对**，不能证明这些数字**有意义**——投影错了、深度反了、插值没生效，哈希照样稳定。

先说清楚一件事：**"接真实 LSSMJ 后端"在这个 pin 上不存在**。`lssmj-view` 依赖的提交
（`a78f500`，tag `lssmj-view-v0.2.0`；M1.111 的契约在 `fe31001` / `lssmj-view-v1.0.0`）里只有 `conv-core` 和 `lssmj-view` 两个 crate，
`lssmj-view` 就是那份契约本身（`ViewBackend` / `SceneFrame` / `FrameOutput`），没有任何渲染器
或交换链可接。所以这一步只能自己写一个。

### 改了什么

新 crate `trit-swrast`，实现 `ViewBackend`：`submit(&SceneFrame)` 进来，一帧 RGBA8 出去。

- 相机基向量由 `CameraState` 的 yaw/pitch 算出（yaw 0 朝 +z），竖直 fov 决定焦距；
  实例位置是相机相对的，直接投影，不再做一次世界变换。
- 逐三角形用边函数光栅化 + `1/z` 深度缓冲（`1/z` 在屏幕空间线性，`z` 不是）；每个实例画成一个
  轴对齐立方体，边长与颜色由 asset id 决定，六个面按法线做一次方向光。
- 背景是程序化的：天空按屏幕纵向渐变，地面是与世界对齐的棋盘（`CELL_M = 1 m`），带距离雾和
  一级"最粗 mip"（格子投影小于一像素时淡入均值色，否则地平线附近会糊成莫尔条纹）。
- 契约是相机相对的，拿不到相机世界位置，所以地面锚点走带外通道
  `Swrast::set_world_anchor()`——真实渲染器同样是从游戏世界拿相机变换，不是从帧里拿。
- `write_ppm()` 写 `P6`（不引编码依赖），`stats()` 给三角形数 / 覆盖像素 / 本次耗时。

### 数字（Linux，`--release`，单线程、无 SIMD、无 GPU）

| 分辨率 | 光栅 p50 | p90 | 三角形 | 覆盖像素 | 帧预算（submit / present / e2e） |
| --- | --- | --- | --- | --- | --- |
| 960×540 | **8.42 ms** | 8.78 ms | 132 | 31 470 | 0.00 / 8.42 / 8.43 ms |
| 640×360 | **3.80 ms** | — | 132 | 10 600 | 0.00 / 3.80 / 3.81 ms |

这张表里最值得看的是最后一列：**循环自己的开销被光栅淹没了**。`submit`（构帧 + 锁存姿态）
是 0.00 ms，`present` 就是光栅本身，`end to end` 几乎等于它。注意这里的归属是循环的语义决定的：
循环在 `present start..present end` 之间调 `backend.submit`，所以软件光栅整个落在 present 窗口；
GPU 后端会拆成"submit 里录命令、present 里 flip/等垂直同步"，那时两个桶才分开。

### 插值在像素上的证据

`render_demo` 取"渲染原点离相机最远"的那一帧（alpha 0.50、偏移 25 mm），分别用插值开/关各渲一次：
**560 个像素不同，平均 |Δ| 0.10/255**。25 mm 在 3–34 m 的实例上就是边缘移动几个像素——§5.17 里
毫米级的账，在这里变成可数的像素。走得越近、cube 越大，差异越多；地面锚点两臂相同，所以地面不参与
这个差值。

### 没做的（都写在 crate 文档里）

- 没有裁剪：任一顶点在近平面之后就整块丢掉，贴脸的立方体会直接消失而不是被切开。
- 不合成 UI、不做命中测试：`FrameOutput::hits` 永远是空，因为后端看不到指针。
- 实例只有位置，没有朝向和网格（契约里没有），所以都是轴对齐立方体。
- 单线程、标量、无 GPU、无交换链、无渲染线程——`backend.submit` 在循环线程里同步执行，
  这正是下一节要动的部分：8.4 ms 的 present 会把整个循环拽到 ~119 fps 以下，而真实引擎会把
  它挪到渲染线程、用双缓冲与主线程并行。

### 验证

- `trit-swrast` 7 个测试，全部走 `ViewAdapter → SceneFrame → Swrast` 的真实路径：空场景是"天在上
  地在下"且同帧同哈希、立方体盖住中心、深度测试让近的赢（与提交顺序无关）、`alpha` 把立方体放在
  两次 step 之间（质心单调且 0.5 落在中心）、yaw 26.565° 把侧面的立方体转到正中、世界锚点只动地面
  不动天空、PPM 头与长度。
- `cargo test --workspace` **203**（原 196 + 7），`sqlite` **208**，`crc-soft` **203**；
  clippy 无警告，fmt 干净。
- 复跑：`cargo run --release -p trit-swrast --example render_demo`（`TRIT_RENDER_*` 见文件头）。


## 5.19 M1.41 落地情况（把光栅挪出循环线程：换来什么、又付出什么）

§5.18 的结论是"循环自己的开销被光栅淹没了"：960×540 上 `present` 就是 7.4–8.4 ms 的标量光栅，
而 120 Hz 的帧预算只有 8.33 ms。那不是光栅的问题，是线程的问题——真实引擎不会在读鼠标的线程上
光栅化。这一节把 `Swrast` 挪到渲染线程，并测量它到底换来了什么。

策略是最简单、也最经得起追问的一种：

- **一个待画槽。** 新帧替换还在等的那一帧，被替换的计入 `dropped`，不画。画一帧永远不会被显示的
  画面是纯延迟，不是流畅度。
- **一个结果槽。** 循环没取走上一帧、下一帧就画好了，旧的计入 `stale` 丢掉。没人取的像素显示不出来。
- **不反压循环。** `submit` 从不等待 worker：一次加锁、换一个 `Option`、发一次信号就返回。
  `RenderThread` 实现了 `ViewBackend`，所以循环代码一行不改，只换后端。

### 960×540：渲染器追得上帧率时

240 帧、真实 120 Hz 节拍、60 Hz 固定步、相机 3 m/s，两臂跑同一个场景：

| | 同步（M1.40） | 渲染线程（M1.41） |
|---|---|---|
| 循环 CPU p50 / p90 | **7.43 / 7.63 ms** | **0.04 / 0.05 ms** |
| 实际帧率 | 120.0 fps | 120.5 fps |
| 像素年龄 p50 / p90 | 7.40 / 7.59 ms | **8.35 / 8.48 ms** |
| 画出的帧 / 丢弃 / 过期 | 240 / 0 / 0 | 238 / 1 / 5 |

两臂都守住了 120 Hz，但账完全不同：同步臂把 8.33 ms 预算里的 **7.43 ms 交给了光栅**，游戏逻辑只剩
不到 1 ms；渲染线程臂只花 **0.04 ms** 交接，剩下 8.3 ms 全归游戏。代价是像素晚了 **+0.95 ms**
（p50）：帧交出去到像素可用之间隔着一次排队加一次光栅，这就是双缓冲的固有账，量级正好是一个
"半帧"，不是噪声。

### 1280×720：渲染器追不上帧率时，线程是**亏**的

同一段场景放大到 1280×720（单帧光栅 12.9 ms > 8.33 ms 预算）：

| | 同步 | 渲染线程 |
|---|---|---|
| 循环 CPU p50 | 12.89 ms | **0.03 ms** |
| 实际帧率 | 76.9 fps | **120.5 fps** |
| 像素年龄 p50 / p90 | **12.86 / 12.99 ms** | 25.00 / 25.02 ms |
| 画出的帧 / 丢弃 | 240 / 0 | 144 / 94 |

这一列必须如实说：渲染线程让**循环**回到了 120 Hz，但**像素**从"每帧都画、12.86 ms 旧"变成
"两帧画一帧、25.00 ms 旧"。因为丢弃策略永远画最新的一帧，而最新的一帧要等 worker 空出来，于是
玩家看到的画面落后了将近三个帧周期。**线程不是把慢渲染器变快的手段**：13 ms 的光栅在 120 Hz 下
就是 13 ms 的地板，换线程只是把"掉帧"改写成"掉帧 + 更旧"。要压这一项，得降分辨率、降光栅成本，
或者接受更低的显示刷新率——这三件都不在双缓冲能解决的范围内。

### 一个必须在设计里解决的细节：世界锚点跟着帧走

第一版把 `set_world_anchor` 留在 `Swrast` 上，而 `Swrast` 已经在 worker 里，循环拿不到它——地面
锚点退回原点，两臂同一帧有 **7 079 个像素不同**（哈希 226/232 不一致）。这不是测量误差，是接口
漏了一个事实：契约是相机相对的，相机世界位置必须**随帧一起**过去，不能在画的时候去读共享格子
（否则第 n 帧会拿到第 n+k 帧的锚点）。修法是把手递的 `Job` 带上 `anchor_m`，在**同一次加锁**里
连同待画帧一起取走；`FrameSink::set_anchor` 是后端的私有钩子，没有动 `lssmj-view` 契约。

修完之后：**234 帧逐帧比对，0 帧哈希不同**；同一帧（239）逐像素比，**0 个像素不同**、
平均 |Δ| 0.000/255。渲染线程改变的是**像素什么时候到**，不是**像素是什么**。

### 测试与验证

- `trit-swrast` 现在 14 个测试（7 个光栅 + 7 个线程）：交接后拿到后端给的哈希、新帧替换等待中的帧
  并计数、时间戳是交接时刻而不是取走时刻、没取走的帧计 `stale` 而不是泄漏、`try_take` 不阻塞、
  `shutdown` 会把待画的画完、锚点跟着帧走（把锚点写进哈希的假后端，循环改锚点后旧帧仍是旧锚点）。
- `cargo test --workspace` **210**（原 203 + 7），`sqlite` **215**，`crc-soft` **210**；clippy 无警告，
  fmt 干净。
- 复跑：`cargo run --release -p trit-swrast --example render_thread_demo`；换分辨率用
  `TRIT_THREAD_W` / `TRIT_THREAD_H` / `TRIT_THREAD_FRAMES`，输出 PPM 用 `TRIT_THREAD_OUT`。
- 顺带核对了 §5.18 的可复现性：同一台机器上光栅 p50 这次是 7.36 ms（§5.18 记的 8.42 ms 是当时
  负载下的数），但 `last frame hash 0xc2df86929916660e` 与 560 像素差完全一致——**时间随负载漂，
  像素不漂**。


## 5.20 M1.42 落地情况（相机外推：把插值那一步的滞后换成方向突变时的过冲）

§5.17 的插值让画面平滑了，但它是**往前看**的：`lerp(prev, cur, alpha)` 显示的是上一帧和这一帧之间
的位置，也就是**恒定的一个 step 之后**。§5.19 之后循环空出了 8.3 ms，这笔滞后才成为相机链上
唯一还没动过的大项。

M1.42 给 `Runtime` 加了 `with_camera_extrapolation(true)`（默认关）：`render_camera =
cur + alpha·(cur − prev)`，同一个 `alpha`、同一套整数算术（`extrapolate_world_pos`），只是把
"往回退一步"换成"往前推一步"。守卫与插值一致：跨 frame（rebase）、`alpha` 非有限、`alpha<=0`
或 `>=1` 都退回 `cur`；而且它依赖插值开着——没有上一个 step 就没有方向可推。

### 量法：脚本化行走，真值可以算出来

60 Hz 步（16 666 666 ns）× 120 Hz 帧，走 40 步向前（+50 mm/步）、20 步向后、10 步停住，共 141 帧。
因为行走是脚本化的，显示时刻**应该**显示的位置是已知的：`上一步位置 + alpha × 这一步的速度`。
误差 = 渲染位置 − 这个真值，单位 mm，再按 3000 mm/s 折成毫秒。

| 误差（相对真值） | 不插值 | 插值 | **外推** |
|---|---|---|---|
| 匀速段平均误差 | −12.5 mm | **−50.0 mm** | **+0.0 mm** |
| 匀速段平均 \|误差\| | 12.5 mm | 50.0 mm | **0.0 mm** |
| 折算滞后 | −4.2 ms | **−16.7 ms** | **+0.0 ms** |
| 反向时峰值 \|误差\| | 25.0 mm | 50.0 mm | 50.0 mm |
| 停下时峰值 \|误差\| | 0.0 mm | 50.0 mm | 25.0 mm |
| 全程 RMS | 16.3 mm | 45.8 mm | **5.2 mm** |

**先更正 §5.17 的一句旧结论**：那里写"显示位置最多落后一个 step（60 Hz 步平均 8.3 ms）"。实测是
**恒定的整整一个 step（16.7 ms）**，不是平均 8.3 ms——8.3 ms 是"半个 step"，只有把 `alpha` 当成
均匀分布且把"最旧"当成"平均"时才会得出这个数。实际关系是 `显示时刻 = 真值时刻 − 1 个 step`，
与 `alpha` 无关：`prev + alpha·Δ = cur − (1−alpha)·Δ`，而真值是 `cur + alpha·Δ`，两者差恒为 `Δ`。
§5.17 的"每帧 25 mm 匀速位移"讲的是平滑度，不是滞后，两个账被混在了一起。

### 代价：每次方向突变一帧的过冲

逐帧看反向那一刻（tick 39→40，帧落在 alpha 0.0 / 0.5 上，真值 = `alpha × 这一步速度`）：

| tick | alpha | 不插值 | 插值 | 外推 | 真值−cur |
|---|---|---|---|---|---|
| 39 | 0.50 | −25.0 | −50.0 | +0.0 | +25.0 |
| 40 | 0.00 | +0.0 | −50.0 | +0.0 | −0.0 |
| 40 | 0.50 | +25.0 | +0.0 | **+50.0** | −25.0 |
| 41 | 0.50 | +25.0 | +50.0 | +0.0 | −25.0 |

外推只在**方向翻转的那一帧**错：`alpha=0.5` 时它按旧速度往前推 25 mm，而真值往后退 25 mm，于是
差 50 mm；一帧之后（tick 41）它已经用上新速度，误差回到 0。理论上限是 `2·Δ`（`alpha→1` 时），
这个 120/60 的整数比下 `alpha` 只取 0 和 0.5，所以实测峰值是 50 mm ≈ 16.7 ms 的"反向过冲"，
随即归零。停住时同理，峰值 25 mm。

这笔账该怎么算：玩家的相机反向来自他自己的手，一次反向过冲 16.7 ms 的位移，换来的是**整整
16.7 ms 的恒定滞后消失**（全程 RMS 45.8 → 5.2 mm，差 9 倍）。对一个跟手程度就是产品体验的镜头，
这是划算的；对"绝对不能过冲"的场景（比如精确对准、载具仪表），它应该关掉——所以默认关。

### 像素证据（以及它为什么不够）

取匀速段 `alpha 0.50` 的一帧，插值/外推各渲一次（960×540）：**957 个像素不同，平均 |Δ| 0.19/255**；
用暴力平移搜索对齐两幅图，最佳水平位移 **−1 px**。50 mm 在 9–27 m 的方块上确实只值 1 个像素——
所以这一节的证据是毫米和毫秒，不是像素：**像素只能证明"画出来了"，不能分辨这 1 个像素的差别**。
要放大到肉眼可见，得把方块摆到 2 m 以内，那是另一个场景（也更像真实 FPS 的近景）。

### 测试

- `trit-runtime` 22 个（原 19 + 3）：外推把 alpha 0.5 的相机放到 `cur + 0.5·Δ`（10→22 m 时是 28 m，
  实例相对坐标同时从 −6 m 变 −18 m）、插值关掉时外推被忽略（退回 22 m）、`extrapolate_world_pos`
  跨 frame / alpha 0 / alpha 1 / NaN 全部退回 `cur`、alpha 0.25 精确等于 `cur + Δ/4`。
- `cargo test --workspace` **213**（原 210 + 3），`sqlite` **218**，`crc-soft` **213**；clippy 无警告，
  fmt 干净。
- 复跑：`cargo run --release -p trit-swrast --example camera_lag_demo`（同时写 `camera_extrap.ppm`）。


## 5.21 M1.43 落地情况（帧节拍：把 `sleep` 的 85 µs 换成 0.2 µs，尾巴留给调度器）

前面每一节都在量"一帧里发生了什么"，这一节量的是**一帧之间**：120 Hz 的循环必须等 8.33 ms，等法
本身就在预算里。`thread::sleep` 只保证"至少睡这么久"，不保证上限：醒来晚的那几十微秒，帧就晚交
出去几十微秒，直接进像素年龄。

M1.43 把这件事做成显式的策略 [`Pacing`]，而不是散在 demo 里的 `sleep`：

- `Sleep`：整个等待都睡。
- `Hybrid { spin_ns }`：睡到截止前 `spin_ns`，剩下自旋。默认 **300 µs**。
- `Spin`：全程自旋（只适合亚毫秒等待）。
- `Free`：不等，benchmark 与测试用。

[`Pacer`] 用**绝对网格**推进（`deadline = origin + n·period`），迟到一帧不会把后面所有帧都推后；
落后超过一个周期就**重新对齐**而不是连画三帧补课——对显示循环来说，追帧比跳帧更糟。
`PaceReport` 把两笔账分开：`wake_ns` 是"唤醒本身偏了多少"（相对 `max(进入时刻, 截止)`），
`overrun_ns` 是"进入等待时已经晚了多少"（上一帧的工作超支）。混在一起会把"定时器不准"和
"这一帧算太久"说成同一件事。

### 只等不干活：300 帧 @ 120 Hz，跑三轮

| 策略 | wake p50 | wake p90 | wake p99 | wake max | 自旋占用 |
|---|---|---|---|---|---|
| `sleep` | 64–69 µs | 80–89 µs | 106–728 µs | 0.2–1.6 ms | 0 % |
| `hybrid 100 µs` | 0.2 µs | 0.2–22 µs | 77–605 µs | 0.8–3.2 ms | 0.35 % |
| **`hybrid 300 µs`** | **0.2 µs** | **0.2–17 µs** | 27–477 µs | 0.03–3.1 ms | **2.6–2.8 %** |
| `hybrid 1000 µs` | 0.1–0.2 µs | 0.2–13 µs | 4–156 µs | 0.07–1.7 ms | 11 % |

帧间隔（显示真正看到的节拍，p99−p50）：`sleep` 115 µs，`hybrid 300 µs` **30 µs**（同一次运行）。

三件事值得单独说：

1. **定时器那一项被干净地拿掉了。**`sleep` 的 p50/p90 是 65–89 µs，这是内核对 sleep 的唤醒粒度，
   每一帧都付；`hybrid 300 µs` 把 p50/p90 压到 **0.2 µs**，代价是 2.7 % 的 CPU（8.33 ms 里的 0.3 ms）。
   这不是"平均数好看"，是把一个**恒定项**从每一帧里删掉。
2. **100 µs 的自旋不够。**它的 p90 有时反而比 `sleep` 还差（22 µs）、p99 到 605 µs——因为自旋窗口
   比唤醒粒度还窄，等于"睡到截止后又醒晚了"，白烧 CPU。300 µs 才是这个内核上的拐点。
3. **尾巴不是定时器问题，是调度器问题。**三次运行里 `hybrid 300 µs` 的 max 分别是 33 µs、3.1 ms、
   255 µs，`hybrid 1000 µs` 也没能消掉（1.7 ms）。这台机器只有 2 个 vCPU 且不是独占的，
   **一旦进程被换下 CPU，自旋多长都没用**——这部分要靠 CPU 亲和性/优先级/独占核，不在 pacing 里。
   所以文档只声称"拿掉定时器项"，不声称"消掉尾巴"。

### 没做的

- 没有把 `Pacer` 接进 `render_thread_demo`：那一节的同步臂本来就跑不满 120 Hz（一帧 8.5 ms >
  8.33 ms 预算），在它上面比 pacing 只会把"跟不上帧率"混进"唤醒精度"。等循环真的有余量时再接。
- 没有 sleep 与 `yield_now` 的中间档，也没有按帧内剩余时间自动调自旋窗口。
- Windows 的定时器分辨率（默认 15.6 ms，需要 `timeBeginPeriod`）没有测——本机 `D:` 盘满了，
  Windows 侧这一轮仍然只做 `apply → commit → push`。

### 测试

- `trit-runtime` 27 个（原 22 + 5）：`Free` 立即返回且网格照走、`hybrid` 的自旋不超过预算、
  `wake` 相对截止而不是相对上次唤醒、超支的循环不被记在 pacer 头上（`overrun` 有值、`wake` 近 0）、
  长停顿后重新对齐而不是补课。
- `cargo test --workspace` **218**（原 213 + 5），`sqlite` **223**，`crc-soft` **218**；clippy 0、fmt 干净。
- 复跑：`cargo run --release -p trit-runtime --example pacing_demo`（`TRIT_PACING_FRAMES` 改帧数）。


## 5.22 M1.44 全链路总表（把数字对齐，不加功能）

这一节不动实现，只做两件事：把 M1.36 以后散在各节的数字按“段”收进一张表；把 §5.10–§5.19 里
已经被后续实现改掉的结论逐条标出来。**旧节的原文一律不改**——它们是当时的证据，改了就看不出
哪一步推翻了自己。所有“当前值”都是 2026-12-11 在同一台 2 vCPU Linux（release、标量、无 GPU）
上复测的。

先给读法：下面两张表都**不是一次测量**。第一张表里同一行只对应一个进程、一条命令；跨行相加
只能当量级账，因为输入、相机、光栅分别在不同 demo 里驱动。

### 一条链，十一个能分别测的量

| # | 段 | 量的是什么 | 当前值（p50，另有注明除外） | 口径 | 复跑 |
| --- | --- | --- | --- | --- | --- |
| 1 | input age（晚锁存） | 样本时间戳 → 被锁存 | **0.00 ms**（样本按 tick 起点打戳，这一项按设计为 0） | 240 帧 @120 Hz | `runtime_demo` 第 1 段 |
| 2 | input age（tick 后轮询） | 同上 | **0.50 ms** | 同上 | `runtime_demo` 第 2 段 |
| 3 | sim | 一步 tick（合成负载 2 ms） | **2.01 ms** | 1 步/帧 | 同上 |
| 4 | prepare + submit | 组帧 + 提交（hash 后端） | **0.00–0.01 ms**（max 0.02） | 同上 | 同上 |
| 5 | queue | 深度 1、vsync off | **0.00 ms** | 同上 | 同上 |
| 6 | end to end（到提交完） | 样本 → 提交完 | **1.01**（晚锁存）/ **2.51**（tick 后轮询） | 同上 | 同上 |
| 7 | present（软件光栅） | `backend.submit` 整帧 | **8.55 ms**（p90 9.05；7.36–8.55 随负载） | 960×540，132 tri / 31 470 px | `render_demo` |
| 8 | 渲染线程交接 | 主循环为提交付的 CPU | **0.01 ms** | 同 7 | `render_thread_demo` |
| 9 | 像素年龄（线程） | 帧捕获 → 被取走 | **8.5 ms**（光栅追得上）/ **16.7 ms**（只画了 208/240） | 同 7 | 同上 |
| 10 | 相机滞后 | 显示位置 vs 真值 | 插值 **16.7 ms**（一个 step）/ 外推 **0**；翻转一帧过冲 50 mm | 60 Hz 步 @120 Hz 帧 | `camera_lag_demo` |
| 11 | 定时器 | 唤醒相对截止 | `sleep` **63.6 / 82.3 µs** → `hybrid 300 µs` **0.1 / 0.2 µs**，2.7% CPU | 300 帧 @120 Hz | `pacing_demo` |

**从样本到光子怎么算**（把上表几行相加，跨进程，只当量级）：

- 同步臂、960×540、晚锁存：`1.01 + 0.00 + 8.55 ≈ 9.6 ms`。
- 线程臂、光栅追得上：`1.01 + 0.01 + 8.5 ≈ 9.5 ms`；追不上就从 16.7 ms 起。
- 1280×720（光栅 12.86 ms 追不上）按 §5.19 的数，线程臂 ≈ **26 ms**，比同步还旧。

也就是说：**线程臂不改变“一帧的值”，它改变“这个值有多旧”**。同步臂在 8.5 ms 光栅下守不住
120 Hz（今天只有 116.8 fps），线程臂守住了节拍但每帧像素晚一帧；两者谁更好，取决于显示器
刷新率和玩家看的是“新”还是“不卡”。

### 被后面的实现改掉的旧数字

| 位置 | 当时写的 | 现在 | 依据 |
| --- | --- | --- | --- |
| §5.10 第一条 | `alpha ≥ 0.15` 的平滑是免费的（settle 0 ms） | **错**：settle 在零速收尾下看不到滞后；匀速追踪要付 3.5–46.9 ms | §5.12 |
| §5.12 的滞后表 | 每帧一步滤波器的滞后 | 运行时按 `dt` 连续化后贵 9–44%（a=0.5：8.1 → 12.0，实测 11.5） | §5.13 |
| §5.13 的“运行时更贵” | 运行时一定付连续列 | 只在“每帧一步”时成立；M1.36 的循环里 a=0.5 落在 **8.3 ms** | §5.14 |
| §5.14 的 input age | 2.57 / 1.07 ms（轮询在 tick 起点 / 之后） | 复测 **2.51 / 1.01**；差值来自 M1.39 修的“多步帧报点”声明 | 本节 |
| §5.14 的 end to end | 2.57 / 1.08 ms | 复测 **2.51 / 1.01** | 本节 |
| §5.16 的遗留 | 0 步帧会丢按键 | 已修：事件排队到下一个 step | §5.17 |
| §5.17 的代价 | 插值“最多落后一个 step（平均 8.3 ms）” | 恒定 **16.7 ms**（整整一个 step），与 `alpha` 无关 | §5.20 |
| §5.18 的边界 | “无渲染线程，`backend.submit` 在循环线程里同步执行” | 已有 `RenderThread`；代价是像素年龄 +0.95 ms | §5.19 |
| §5.18 的光栅 | 8.42 ms | **7.36–8.55 ms**，随负载；像素哈希与 560 px 差值不变 | §5.19 / 本节 |
| §5.19 的像素年龄 | 8.35 ms（238/240 帧） | 那是“光栅几乎追平”时的数；只画 208/240 时 p50 = **16.67 ms** | 本节 |
| §5.11 的采样率 | 采样越粗 input age 越大（1 kHz 0.7 → 62.5 Hz 8.2 ms） | **仍成立**，未被实现改动（模型层） | — |

### 复跑一遍的全部命令

```bash
cargo run --release -p trit-runtime      --example runtime_demo
cargo run --release -p trit-runtime      --example pacing_demo
cargo run --release -p trit-swrast       --example render_demo
cargo run --release -p trit-swrast       --example render_thread_demo
cargo run --release -p trit-swrast       --example camera_lag_demo
cargo run --release -p trit-view-adapter --example camera_feel_demo
```

每个 demo 的 env 开关都写在文件头；上表的数字用的是各自的默认值。

### 复跑时三个容易读错的地方

1. **`runtime_demo` 不保证拿住 120 Hz**。同一天两次运行：8.31 ms/帧那次 sim 2.01、e2e 1.01；
   16.56 ms/帧那次（机器被别的活占住）sim **4.01**、e2e **3.01**——因为 1 步/帧变成了 2 步。
   看表之前先看 `wall` 那行的 ms/frame。
2. **`render_thread_demo` 的两臂帧数不同**。今天同步臂只有 116.8 fps，因为光栅 8.5 ms 已经
   超预算；这时它的“像素年龄 8.52”是自己采样出来的，不代表它更低延迟，它只是更旧、更少。
3. **`pacing_demo` 的 p99/max 跨运行不稳**（今天 58.5 / 713.6 µs，M1.43 那次 27 / 477 µs）。
   p50/p90 稳定在 0.1 / 0.2 µs；尾巴是调度器，不是定时器。

### 没做的

- 没在 Windows 上跑任何一条（`D:` 盘 0 字节）。Windows 的定时器分辨率（默认 15.6 ms，
  需要 `timeBeginPeriod`）和 `pacing_demo` 在那边的表现仍然空着。（M1.46 跑通了：磁盘腾出了
  43 GB，`D:` 不再是阻塞项；“15.6 ms”这个假设不成立，见 §5.24。）
- 没给 demo 加“没拿住帧率就报警”的护栏——上面第 1 条那种误读，现在只能靠人看 `wall`。（M1.45 补上了，见 §5.23。）
- 没重跑 §5.1–§5.9 的模型层数字：它们没有被实现改动，重跑只会把负载噪声写进历史。
- 没把这张表做成 CI 产物：数字带负载，进 CI 只会天天红。

## 5.23 M1.45 落地情况（demo 自己说“没拿住帧率”）

§5.22 记了一个坑：`runtime_demo` 在机器被占住时跑成 16.56 ms/帧，1 步/帧变 2 步/帧，`sim`
从 2.01 翻到 4.01、`end to end` 从 1.01 翻到 3.01，而**表本身不提示**——唯一的线索是表**下面**
那行 `wall`。这一节把这个线索移到表上面，并且让它自己开口。

### 改动

- `runtime_demo`：新增 `rate_miss(frames, hz, wall)`，实际帧长超过标称 2% 就返回
  `(实际 Hz, 实际 ms/帧, 预算 ms)`；在打印表格**之前**输出一行 `WARNING: held 83.3 Hz, not
  120 Hz (12.01 ms/frame vs 8.33 ms budget): …`。放在表前是刻意的：读表的人先看到前提不成立。
- `render_thread_demo`：同样检查，紧跟表格（`wall fps` 行下面），对两臂分别判；同步臂是
  “光栅本来就超预算”的那一臂，它几乎每次都会触发。
- 阈值 2%：忙等的正常抖动在 0.3% 量级（8.31 ms 对 8.33 ms 预算），不会误报；一旦掉到
  60 Hz 就是 98% 超预算，也不会漏。
- **不 panic、不退出**：demo 的用途是让人看到“没拿住时数字长什么样”，直接中止就把证据删了。

### 数字（两次运行）

| 场景 | 报了什么 |
| --- | --- |
| `runtime_demo`，默认 | 不报；`wall 8.31 ms/frame` |
| `runtime_demo`，`TRIT_RUNTIME_SIM_MS=12` | 报 **83.3 Hz / 12.01 ms/帧**（预算 8.33）；`sim 12.01`、`e2e 6.01` |
| `render_thread_demo`，默认 | 同步臂 **116.0 fps / 8.62 ms/帧** → 报；线程臂 120.5 fps → 不报 |

第三行顺带说明了一件事：同一台机器上，同步臂**从来**没守住过 120 Hz（光栅 8.5 ms + 循环开销
已经超 8.33 ms 预算），§5.19 表里同步臂的“像素年龄 8.52”一直是“一个迟到循环的年龄”。这一行
现在会把这句话写在数字旁边。

### 没做的

- 阈值没做成 env：它是判“前提是否成立”，不是被测参数。
- `camera_lag_demo`、`render_demo` 没加：前者按帧号驱动、不按墙钟；后者只量光栅成本，不声称帧率。
- 没做成断言或 CI 门禁：这类数字带负载，CI 里只会红。

### 验证

- 上面的两种跑法各跑一遍，输出如上；`cargo test --workspace` 仍 **218**（本轮只动两个
  example 的打印，没有新测试——验证方式是“让它报”和“让它不报”各看一次）。

## 5.24 M1.46 落地情况（第一次在 Windows 上真跑：15.6 ms 的传说不成立，300 µs 的窗口也不够）

M1.40 之后 Windows 侧一直只做 `apply → commit → push`，`D:` 盘 0 字节，所有数字都是 Linux
容器里跑出来的。这轮盘上腾出了 **43 GB**（不需要删任何东西），于是第一次在真机上构建、真跑。

前提：Windows 11，rustc 1.100.1，`--release`，`-j 2`，`CARGO_INCREMENTAL=0`，增量构建
19.6 s；下面所有数字来自同一台机器、同一次构建。

### 数字（120 Hz，300 帧，只等不干活）

| 策略 | late p50 | late p90 | late p99 | late max | 自旋占用 |
| --- | --- | --- | --- | --- | --- |
| `sleep` | 292.3 µs | 497.1 µs | 580.7 µs | 598.4 µs | 0.00 % |
| `hybrid 100 µs` | 188.6 µs | 405.9 µs | 464.7 µs | 1 067.2 µs | 0.06 % |
| `hybrid 300 µs` | 0.6 µs | **197.9 µs** | 300.2 µs | 1 562.5 µs | 0.75 % |
| **`hybrid 1000 µs`** | **0.2 µs** | **0.3 µs** | **0.4 µs** | 263.3 µs | **8.42 %** |

| 策略 | 帧间隔 p50 | 帧间隔 p99 | p99−p50 |
| --- | --- | --- | --- |
| `sleep` | 8 499.0 µs | 8 626.6 µs | 127.6 µs |
| `hybrid 100 µs` | 8 485.2 µs | 8 661.7 µs | 176.5 µs |
| `hybrid 300 µs` | 8 333.7 µs | 8 633.2 µs | 299.5 µs |
| `hybrid 1000 µs` | 8 333.3 µs | 8 333.8 µs | **0.5 µs** |

### 数字（同一台机器，整条链）

| 量 | Linux（§5.22） | Windows（本节） |
| --- | --- | --- |
| `runtime_demo` 帧长 | 8.31 ms/帧 | **8.31 ms/帧** |
| sim（合成负载 2 ms） | 2.01 ms | **2.01 ms** |
| end to end（晚锁存） | 1.01 ms | **1.01 ms** |
| 丢步 | 0 | **0** |
| 光栅 960×540（同步） | 8.55 ms | **7.33 ms** |
| 同步臂 wall fps | 116.0 | **120.0** |
| 线程臂交接 | 0.01 ms | **0.01 ms** |
| 像素年龄（线程） | 16.67（只画 208/240） | **8.51**（画 239/240，stale 29） |
| 同帧像素差 | 0 px | **0 px**（211 帧比对） |

### 三件事

1. **`sleep` 不是 15.6 ms**。p50 是 **292 µs**，只比 Linux 的 65–84 µs 粗 4 倍，不是两个数量级。
   Rust 的 `thread::sleep` 在 Windows 10 1803+ 走的是高精度 waitable timer，`Sleep()` 那套
   15.6 ms 粒度不再是这条路。**先更正**：§5.21 与 §5.22 里写的“Windows 定时器分辨率默认
   15.6 ms、需要 `timeBeginPeriod`”，是没测过就写进文档的假设，现在测了，**不成立**。
2. **但 300 µs 的窗口在 Windows 上不够**。`hybrid 300 µs` 的 p90 是 **197.9 µs ≈ 窗口本身**——
   这说明有 10% 以上的帧 `sleep` 直接睡过了截止，自旋一点没帮上；p99 300.2 µs 正好等于窗口，
   是同一个事实的另一种写法。1 ms 才是拐点：p50/p90/p99 0.2/0.3/0.4 µs，帧间隔 p99−p50
   **0.5 µs**，代价 8.4% CPU（比 Linux 的 11% 还低一点，因为 Windows 的时钟更粗、自旋更少
   被浪费在无谓的轮询上）。
3. **循环本身不依赖平台**。同样 240 帧、8.31 ms/帧、sim 2.01、e2e 1.01、0 丢步——和 Linux
   逐位同量级。光栅在这台机器上 7.33 ms，比 Linux 容器快 1.2 ms，所以同步臂在这里**守得住**
   120 Hz，线程臂的像素年龄只多 1.19 ms（8.51 对 7.32）。§5.19 的 0.95 ms 与它是同一量级，
   差异来自机器，不是实现。

### 改动

- `Pacing::DEFAULT` 按平台取值：**Windows 1 ms，其余 300 µs**，注释里带上两边的实测依据，
  以及给新平台挑窗口的判据——**第一个 p90 不再跟着窗口大小走的档**（300 µs 时 p90 ≈ 窗口，
  就是没盖住；1 ms 时 p90 掉到 0.3 µs，就是盖住了）。
- `Pacer` 仍然没有接进 `Runtime`：§5.21 的取舍不变（`render_thread_demo` 的同步臂一帧 8.5 ms
  跑不满 120 Hz，在它上面比 pacing 只会把两件事混在一起）。

### 没做的

- `timeBeginPeriod(1)` 没试。现在 `sleep` 已经 292 µs，理论上还能再压，但那是全局定时器精度，
  会影响同机其它进程，要单独量、单独决定。（M1.47 量了：空操作，见 §5.25。）
- 没有 vsync / DWM 在场：这里等的是裸截止，真实交换链还要再加一帧队列。
- 只有一台 Windows 机器，没有第二台对照；720p 的“追不上”那一列这轮没跑。
- Windows 上只构建、只跑 demo，没有跑 `cargo test`（测试矩阵仍在 Linux 上跑同一份字节）。

### 验证

- Linux：`cargo test --workspace` **218**；`fmt`、`clippy` 干净。
- Windows：`cargo build --release -p trit-runtime -p trit-swrast --examples` 通过；三个 demo
  的输出即上表。
- 复跑：`pacing_demo.exe` / `runtime_demo.exe` / `render_thread_demo.exe`（release 构建）。

## 5.25 M1.47 落地情况（把 Windows 补齐：720p、相机、像素；以及两处“想当然”）

§5.24 只补了定时器和 960×540。这一节把剩下能测的都放到 Windows 上跑一遍，顺手验了两个
一直写在文档里、但没人测过的说法。结论先给：**相机链与平台无关；720p 的“线程是亏的”在
Windows 上复现；像素哈希只在本平台内可比；`timeBeginPeriod` 是空操作。**

### 720p：线程臂守住节拍，但像素晚 25 ms（与 Linux 一致）

| | 同步 | 线程 |
| --- | --- | --- |
| 循环 CPU p50 / p90 | 13.49 / 21.88 ms | **0.01 / 0.02 ms** |
| wall fps | 61.9（守不住） | **120.5** |
| 像素年龄 p50 / p90 | 13.48 / 21.87 ms | **24.86 / 25.13 ms** |
| 画出 / 丢弃 / 过期 | 240 / 0 / 0 | **143 / 95 / 0** |
| 同帧像素差 | — | **0 px**（144 帧比对） |

Linux 的 §5.19 记的是像素年龄 **25.00 ms**、144/240 帧；Windows 是 **24.86 ms**、143/240。
两台机器、两个 CRT，差 0.14 ms——这一列数字说的是渲染器的吞吐，不是平台。

### 相机：逐位相同

`camera_lag_demo` 在 Windows 上的输出与 §5.20 的 Linux 表**一个数都不差**：匀速段
−12.5 / −50.0 / +0.0 mm，反向峰值 25/50/50 mm，停下峰值 0/50/25 mm，RMS 16.3/45.8/**5.2** mm；
957 个像素不同、平均 |Δ| 0.19/255、最佳位移 −1 px。原因很朴素：这一段全是整数毫米算术，
没有超越函数。

### 像素：哈希跨平台不等，但差得很小

同一个 `render_demo`（960×540、frame 2、alpha 0.50）：

| | Linux | Windows |
| --- | --- | --- |
| 光栅 p50 | 9.74 ms（当天负载） | 7.45 ms（p90 23.24、max 44.29） |
| 插值证据 | 560 px、0.10/255 | **560 px、0.10/255**（逐位相同） |
| 末帧哈希 | `0xc2df86929916660e` | **`0x38011de76ce080a0`** |

把两张 PPM 逐像素比：**114 / 518 400 个像素不同（0.022 %）**，差异像素平均 |Δ| 7.18/255、
最大 12，全部落在 y ≥ 309 的地面与地平线一带。原因在相机基向量那四个 `sin/cos`
（`yaw`、`pitch`）：MSVC 的 CRT 与 glibc 在最后一位上不一致，投影坐标差不到一个像素，
棋盘与雾在地平线附近的覆盖就翻了面。

**结论**：哈希是“同一次构建、同一平台”内的证据（线程臂 vs 同步臂、插值开 vs 关），
**不能当跨平台的黄金值**。真要做跨平台对照，得先量化（比如 5 bit/通道）再比。

### `timeBeginPeriod(1)` 是空操作

§5.24 留了一句“理论上还能再压”。用一个 40 行的探针（`thread::sleep` 8.333 ms × 200，
绝对网格、不积累漂移）在同一台机器上量：

| | p50 | p90 | max |
| --- | --- | --- | --- |
| 默认 | 328 µs | 585 µs | 23.6 ms |
| `timeBeginPeriod(1)` | **335 µs** | 525 µs | 17.0 ms |
| `timeEndPeriod(1)` 之后 | 336 µs | 584 µs | 28.5 ms |

p50 没动。std 的 `sleep` 走的是高精度 waitable timer，`timeBeginPeriod` 调的是另一套
（老的 `Sleep` 粒度、多媒体定时器），两条路不交叉。**“要 `timeBeginPeriod`”这条也跟着
“15.6 ms”一起作废**；剩下的 17–28 ms 尖峰是抢占，不是定时器——与 §5.21 的判断一致。

### 还站着的假设（清单）

| 说法 | 状态 | 怎么验 / 为什么不验 |
| --- | --- | --- |
| 真实交换链：flip model、waitable object、vsync、DWM 合成 | **不在本仓** | 归 LSSMJ；这里所有 `present` 都是 `backend.submit` |
| 队列深度 1 ⇒ 额外 0 帧 | 策略算术，不是测量 | 同上，需要真交换链 |
| 线程优先级 / 亲和性 | 未做 | 可做：`SetThreadPriority` + 独占核，专门压 p99 |
| 真实鼠标/手柄输入流（非合成） | 未做 | 需要 OS 级钩子或录制的原始 HID 流 |
| 甩枪/方向抖动的真实输入下的外推 | 未做 | 需要回放录制轨迹；现在的证据是脚本化行走 |
| §5.8 预测器、§5.9 填洞 | 模型层结论，运行时未接 | 接回前不引用为“运行时数字” |
| 1440p / 4K | 未测 | 1440p 光栅约为 720p 的 1.8 倍（≈ 22 ms）——先有需要再测 |
| Windows 上 8 kHz 鼠标的折叠 | 未测 | `coalesce_pointer` 有单测，但没有真实 8 kHz 设备 |

### 没做的

- 跨平台像素差只在一帧上量（frame 2、单个场景），没有扫全部 120 帧。
- 没有把 `sin/cos` 换成自带的确定性实现：那会让渲染器和“真游戏”渐行渐远，收益只是哈希好看。
- 720p 只跑了 240 帧一轮，p90 21.88 ms 这种尾巴没有做多轮统计。

### 验证

- Windows：`cargo build --release -p trit-swrast --examples` 后跑
  `render_thread_demo`（默认与 `TRIT_THREAD_W=1280 TRIT_THREAD_H=720`）、`camera_lag_demo`、
  `render_demo`，输出即上表。
- Linux：`cargo test --workspace` 218（本节无代码改动）；PPM 比对用 30 行 Python 逐像素读。
- 探针源码在 `D:\cargo-target\sleep_probe.rs`（不在仓内，是一次性实验）。

## 5.26 M1.48 落地情况（优先级是十毫秒级的杠杆，亲和性是负收益）

§5.25 的「还站着的假设」第三行是线程优先级与 CPU 亲和性。这一节把它做了，结论和预期不一样：
**提优先级把 p90 从 10.9 ms 压到 0.3 µs，是整条循环上至今最大的单点收益；而钉核在本机是负收益，
钉错核甚至是灾难（p99 2.9–5.7 ms、max 289 ms）。**

先说清边界：这两件事在 std 里都没有安全封装，而六个 crate 全是 `#![forbid(unsafe_code)]`。
没有为了省事去放宽那条不变量，而是新建 `crates/trit-sched`：`#![deny(unsafe_code)]`，只有两个
平台模块 `#[allow(unsafe_code)]`，Windows 走 `kernel32`（`GetThreadPriority` / `SetThreadPriority` /
`SetThreadAffinityMask`），Linux 走 `setpriority` / `sched_setaffinity` / `getpriority`，其它平台
返回 `Unsupported`。API 全部返回 `io::Result`：失败是调用方要看见的结果，不是 `wait` 里该 panic 的事。
它不接线，只提供函数——`Pacer` 和 `RenderThread` 保持无副作用，谁在哪一层调用仍是开放问题。

### 权限：Linux 容器里这一杠杆根本不存在

`ulimit -r 0`、`CapEff 0000000000000000`、uid 1234、2 核。`above` 与 `high` 都返回
`Permission denied (os error 13)`，`pin` 则成功。所以本节的优先级数据**全部来自 Windows**，
Linux 一侧只能对亲和性发言。这不是缺陷，是这类容器的事实：任何「Linux 上延迟已经很好」的结论
都是在**没启用优先级**的前提下得到的。

### 优先级：Windows，600 帧 × 6 次，A-B-C-C-B-A 交替

起始优先级是 `0`（normal）——不是被系统降成后台类。所有臂在同一个 24 核桌面、同一批后台负载下跑，
每次一个进程，交替顺序抵消漂移。

| 臂 | late p50 | late p90 | late p99 | late max | 实测 fps |
| --- | --- | --- | --- | --- | --- |
| `default`（normal） | 0.3 µs | **10 952 / 12 327 µs** | 27.0 / 24.8 ms | 30.9 / 43.7 ms | **106.7 / 106.1** |
| `above`（+1） | 0.2 µs | **0.3 µs** | 4 970 / 7 760 µs | 12.2 / 18.8 ms | **120.0 / 119.6** |
| `high` + 钉核 1 | 0.2 µs | 0.3 µs | 928 / 1 113 µs | 50.2 / 16.1 ms | 118.3 / 120.0 |

一个 normal 线程在忙的 24 核机器上，p90 能晚 11–12 ms、帧率掉到 106；把优先级抬一档，
p90 变成 0.3 µs、帧率回到 120。**这不是把「后台类」改回「普通类」造成的**：起始值就是 0。
换进程复现三次「先测 default 后测 above」与三次反向顺序，`default` 的 p90 始终在 10.9–16.8 ms。

代价要说清：p99 即使抬到 `High` 也还有 0.9–7.8 ms，`max` 仍有 12–50 ms。优先级只是赢下排队，
赢不回被内核/驱动吃掉的时间。要压 p99 得往 DPC/中断、电源状态、`spin` 窗口那边找，不是这一层。

### 亲和性：钉对了没赚，钉错了很贵

同一份代码、同一台机器，只换 `TRIT_SCHED_PIN` 与 `TRIT_SCHED_CORE`：

| 平台 | 不钉 | 钉到核 1 | 钉到核 4 / 8 | 钉到核 0 |
| --- | --- | --- | --- | --- |
| Windows（`High`） | p99 **0.8–3.9 µs**，max 0.13–6.0 ms，120.0 fps | p99 **2.9–5.7 ms**，max **289–295 ms**，109.2–119.3 fps | 核 8：p99 1.0 µs、max 13.9 ms、120.0；核 4：p99 2.1 ms、max 12.9 ms、120.0 | — |
| Linux（无优先级，`default` 对照） | p99 **6.4–11.3 µs**，max 178–193 µs | p99 5.9–6.4 µs（≈ 不钉） | — | p99 **354–533 µs**，max 409–622 µs |

Windows 上钉核 1 是可复现的伤害：三次运行 p99 都在毫秒级、`max` 到过 295 ms，另一次到过 342 ms。
Linux 上钉核 0 同样可复现地差 50–80 倍（p99 354–533 µs vs 6–11 µs），钉核 1 与不钉持平。

解释只有一句：**迁移本身是保护**。单核上任何被同核调度的东西——DPC、驱动、别的进程——都直接
变成这一帧的迟到，而没有第二选择；不钉核时调度器可以把循环挪到空着的核上。Windows 的核 1 大概
率和别的活共享（24 核里有 P/E 混构，`core_count` 看不出哪颗是哪种），Linux 的核 0 则要接中断。

所以接线建议与直觉相反：**`set_current_thread_priority(AboveNormal)` 该在循环启动时无条件调一次，
失败就记一行日志；`pin_current_thread` 不进默认路径**，只作为诊断工具留着（它本来就是诊断工具）。

### 代价与风险

- 抬优先级不是免费：`High` 在 Windows 上等于 `THREAD_PRIORITY_HIGHEST`，长时间霸占会让同机的
  桌面交互变钝。`AboveNormal` 已经拿到 p90 的全部收益，默认就该停在那一档。
- 本机的数全在「机器有事干」的状态下取得。空闲机器上 `default` 的 p90 也很小，那时优先级什么
  都不做——它的价值只在被抢占时兑现，这也意味着**收益大小取决于玩家机器上有多少别的东西在跑**。
- 没有测「优先级 + 渲染线程」的组合：`RenderThread` 是另一个线程，同样受益，但两线程一起抬会不会
  互相挤压未测。也没测 `Pacer` 之外的线程（输入、提交）该抬到哪一档。

### 验证

- Linux：`cargo test --workspace` **222**（新增 `trit-sched` 4）；`fmt`、`clippy` 干净。
- Windows：`cargo build --release -p trit-sched --examples` 通过；上表即
  `priority_demo.exe` 在 `TRIT_SCHED_ARM` / `TRIT_SCHED_PIN` / `TRIT_SCHED_CORE` 下的输出。
- 复跑顺序建议：`default, above, high, high, above, default`，每次一个新进程。
## 5.27 M1.49 落地情况（两个线程都抬优先级不挤压；p99 归因没做成）

§5.26 把「提优先级有效、钉核有害」量出来了，但只量了循环线程一条线。这一节回答紧跟着的两个
问题，结论一正一反：

1. **渲染线程抬优先级是有效的，而且比循环线程有用得多**：240 帧里画出的从 186–191 变成
   223–228，像素年龄 p90 从 25.0 ms 掉到 17.0 ms。
2. **两个线程一起抬不互相挤压，也没有额外收益**。循环线程单抬几乎没用——它每帧自己只花
   0.01 ms，从来不是瓶颈。
3. **p99 那几百微秒到几毫秒的尾巴，这一节没归因成功**。自旋窗口从 1 ms 扫到 8 ms，600 帧和
   2400 帧都试了，同一配置两次运行能差 200 倍——尾巴来自机器上别的活，不是定时器唤醒。

### 接线：一个新钩子，一条新规则

线程优先级只能在线程内部设（`std` 不给外部句柄），所以 `RenderThread` 加了
`spawn_with_setup(backend, setup)`：`setup` 是新线程跑的第一件事，`spawn` 就是传一个空闭包。
`setup` 的返回值被丢弃，拒绝要由闭包自己记录——demo 里就打印一行。测试
`setup_runs_on_the_worker_before_the_first_frame` 把两半都钉住了：跑在 worker 上、且在第一次
作画之前。`Runtime` 不动：循环线程是调用方自己的线程，直接调 `set_current_thread_priority` 即可。

「谁调用」的答案因此定为：**宿主在启动时调一次，失败打印一行、不致命**。库不替调用方决定，
因为抬优先级会影响同机其他进程，这不该由渲染器的构造函数偷偷做。

### 两线程：240 帧、960×540、120 Hz 循环 + 60 Hz 步，八次交替

`TRIT_TP_LOOP` / `TRIT_TP_RENDER` 各一个开关，一个组合一个进程，顺序 `00,10,01,11,11,01,10,00`。

| 循环 | 渲染 | 循环 CPU p50/p90 | 像素年龄 p50 | 像素年龄 p90 | 画出 / 240 | 丢弃 | 过期 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 继承 | 继承 | 0.009 / 0.017 ms | 16.61 / 16.54 | **25.05 / 25.01** | 186 / 191 | 52 / 47 | 7 / 5 |
| 抬 | 继承 | 0.009 / 0.016 | 16.55 / 16.53 | 24.72 / 25.00 | 197 / 196 | 41 / 42 | 3 / 2 |
| 继承 | 抬 | 0.010 / 0.016 | 16.51 / 16.52 | **17.03 / 17.04** | **227 / 228** | 11 / 10 | 13 / 15 |
| 抬 | 抬 | 0.009 / 0.017 | 16.53 / 16.52 | 17.04 / 17.02 | 223 / 226 | 15 / 12 | 7 / 13 |

读法：像素年龄 p50 一直是 16.5 ms（一帧的节拍，谁也没能改变它）；p90 才是分水岭——渲染线程
抢不到 CPU 时，本该 8.3 ms 交出的帧拖到 25 ms（整整三个节拍），抬上去就回到 17 ms（两个节拍）。
循环线程的增益只有 5–6 帧，因为它的 CPU 是 0.01 ms，优先级再高也没有可抢的时间。

`过期` 那一列在「渲染抬」之后反而变大（7→13–15），不是退化：worker 画得太快，结果槽里的帧
等循环来取，等不到就被下一帧顶掉。它说明瓶颈已经移到收取那一步，而不是渲染。

### p99 归因：扫了自旋窗口，扫不出来

`priority_demo` 加了 `TRIT_SCHED_SPIN_US`（只改 `Hybrid` 的窗口）。`High`、不钉核，600 帧：

| 自旋窗口 | late p99 | late max |
| --- | --- | --- |
| 1 000 µs | 0.9 µs / 310 µs | 1.1 ms / 362 µs |
| 4 000 µs | 0.7 / 296 µs | 177 µs / 574 µs |
| 8 000 µs | 0.7 µs | 24.6 µs |

同一档两次能差两个数量级，换 2400 帧再配对跑一次（1 000 / 8 000 / 8 000 / 1 000），p99 仍是
296 µs、1.5 µs、0.9 µs、1.3 µs，max 从 132 µs 到 13.8 ms。**加宽自旋窗口不能让尾巴变小**，但也
不能说尾巴与唤醒无关——这组样本分不开「外部负载」与「定时器精度」，因为机器自己的负载在跑。
要归因得上内核计数器（DPC / 中断时间 / 每线程被剥夺的次数）。本仓没有这条路，记为未决：
**p99 的 0.3–1 ms 目前只能说是"不是自旋窗口造成的"。**

### 代价与风险

- `AboveNormal` 只调了渲染线程和循环线程各一次；`High` 在两个线程上的组合没测，多线程一起用
  `High` 更容易把桌面交互压钝。
- 720p（渲染 13 ms，本来就追不上 120 Hz）没测：那时抬优先级救不了吞吐，只会改变谁等谁。
- 三线程（输入、提交、渲染）的优先级分配没测；现在只证明了「两个」不打架。

### 验证

- Linux：`cargo test --workspace` **223**（新增 `spawn_with_setup` 1 项）；`fmt`、`clippy` 干净。
- Windows：`cargo build --release --examples -p trit-swrast -p trit-sched` 通过；
  `thread_priority_demo.exe` 与 `priority_demo.exe` 的输出即上表。
- 复跑：`TRIT_TP_FRAMES=240 TRIT_TP_LOOP=… TRIT_TP_RENDER=…`，一个组合一个进程；
  `TRIT_SCHED_SPIN_US` 扫窗口时同样一档一个进程。
## 5.28 M1.50 落地情况（场景检查：一帧画出来了，不等于这一帧是对的）

到 §5.27 为止，这套引擎能说清楚的事情是"这一帧花了多久""像素对不对""延迟链路每一段多少"。
它一句话也说不出来的是"这一帧本身是不是错的"。哈希会通过、帧时间会通过、像素比对会通过——
只要渲染器照着错的场景画，三者全都通过。一个方块陷进地面 5 cm、两个道具重合在一处、一个快
物体一帧飞过整面墙、镜头掉到近裁剪面以下，这四种情况在这套指标体系里是完全隐形的。

所以新增 `crates/trit-check`：不看像素，只看位置；零依赖；整数毫米；调试构建里对着生成这一帧
的实例表调一次。

```text
let report = trit_check::check(&bodies, Some(&camera), &CheckConfig::default());
debug_assert!(report.is_clean(), "{}", report.summary());
```

### 六项检查，各自的理由

| 检查 | 级别 | 判据 | 为什么存在 |
| --- | --- | --- | --- |
| `interpenetration` | error | 两个 AABB 在三个轴上重叠都超过 `overlap_eps_mm`（默认 1 mm），深度取**最小**重叠轴 | 视觉上最严重：接缝处 z-fighting，而且其中一个在玩家看不见的几何里，通常意味着刷新点或合并逻辑错了 |
| `sunk` | error | 底面低于地面超过 `sunk_eps_mm`（5 mm） | 最廉价的回归：它能在每次回放、每次哈希里活下来，直到有人走到那个角落 |
| `floating` | info | 底面高出地面超过 `float_mm`（50 mm） | 引擎没有"支撑"概念，悬空的东西可能本来就该悬空，所以只报 info |
| `tunneling` | warning | 一步位移超过自身宽度的 `tunnel_widths` 倍（默认 2） | 本引擎没有任何 sweep，一帧走一整个身位就可能穿过薄墙；正因为没实现才要报 |
| `teleport` | warning | 一步位移超过 `teleport_mm`（5000 mm） | 帧号算错、reset 没重置、插值吃到旧位置，都会长这样 |
| `camera-low` | error | 眼高低于地面 `min_eye_mm`（300 mm ≈ 近裁面 0.15 m + 余量） | 低于近裁面时渲染器会照画，画出来的世界看着像翻过来了 |

明确不做的：**NaN 检查**——位置是 `i64` 毫米，非有限值在这个类型里表示不出来，这一类 bug 是靠
类型排掉的，不是靠检查。**旋转/OBB**——盒子按轴对齐、三轴对称（`half_mm`）处理，和参考光栅器
画的一致；带旋转的网格要 OBB/SAT，那属于知道自身朝向的资产。**跨空间比较**——两个 `space` 不同
的实体只计数、不比较：帧局部的坐标跨帧没有意义，而帧图不归这个 crate 管。

### 第一次运行就抓到场景里一个真错

用 240 帧、11 个方块的行走场景跑干净档，报出来每帧 5 条 `interpenetration`、最深 2400 mm。
原因是这批 demo 从 M1.40 起就把 11 个方块放在**6 个不同坐标**上（`i % 6` 的六个分支），后 5 个
和第 1 圈完全重合——五对同位置的方块，画出来只是 z-fighting，而此前所有指标都在测帧时间，没人
注意。`health_demo` 把第二圈沿 z 挪开 12 m 之后干净通过；M1.40–M1.47 的 demo 保持原样不动
（那里的数字是历史记录，改了几何就等于改了那些证据），这个缺陷只在这里记一笔。

### 干净档与注入档的数字

Linux 云主机（2 vCPU，release）：240 帧、11 个实体、**13 200** 次配对测试、0 次跨空间跳过；
单帧检查开销 **p50 1.4 µs、p90 1.5 µs**——相对 8.33 ms 的帧预算约万分之一点七；Windows 桌面同一份代码是 **p50 0.2 µs**，两平台差 7 倍，说明这个数只跟机器有关，不能当常数。

注入档每个缺陷一帧，全部被检出且深度对得上：

| 注入 | 检出 | 数值 |
| --- | --- | --- |
| 第 3 个方块下沉 250 mm | `sunk` | 250 mm（底面 −250） |
| 两个 1 m 方块错开 120 mm 叠放 | `interpenetration` | 880 mm（x 轴是最省分离轴，不是共享的 1 m） |
| 一步走 3 m（自身半宽 500 mm） | `tunneling` | 3000 mm |
| 一步走 8 m | `tunneling` + `teleport` | 8000 mm |
| 眼高 150 mm | `camera-low` | 150 mm（需要 300） |

demo 里每个用例都 `assert`，检查器退化成恒真会当场失败——"从没触发过的检查"和"没有检查"在
输出上是一回事。

### 代价、边界、下一步

- 配对是 O(n²) 且带 x 轴早退。11 个实体 55 对，1.4 µs；一千个道具就会到毫秒级，那时必须先上
  宽相位（网格/BVH），这条现在就写清楚，免得以后把 1.4 µs 当成能线性放大。
- 只检查"当前帧的静态几何"。没有速度、没有 sweep、没有连续碰撞：`tunneling` 报的是"这一步
  太大了"，不是"它真的穿过去了"。
- 还没接进 `Runtime`：现在由调用方把 `InstanceSpec` 转成 `Body`（尺寸规则在调用方，因为
  `trit-swrast` 的 `0.5 + (asset%3)*0.35` 是参考光栅器的约定，不该被检查器复制一份）。
- 与延迟链路的关系：`Health` 只吃 `Report`，不知道 marker；如果以后要在"掉帧的那一帧"额外
  跑一次全量检查，是 `Runtime` 的策略问题，不是这个 crate 的。

### 验证

- Linux：`cargo test --workspace` **233**（新增 `trit-check` 10）；`--features trit-store/sqlite`
  **238**；`fmt`、`clippy --all-targets` 干净。
- Windows：`cargo build --release -p trit-check --example health_demo` 通过；输出见上两表。
- 复跑：`cargo run --release -p trit-check --example health_demo`。

## 5.29 M1.51 落地情况（空间索引与剔除：先算清它在哪一层赚钱）

§5.28 结尾自己留了一句"配对是 O(n²)，一千个道具就到毫秒级，那时必须先上宽相位"。这一节就是
那句的兑现，另外补上渲染侧一直在缺的一件事：视锥剔除。新增 `crates/trit-spatial`，零依赖、
整数毫米、12 个测试：

| 类型 | 作用 | 关键约定 |
| --- | --- | --- |
| `Aabb` | 整数毫米轴对齐盒 | `overlaps` 触碰面**不算**重叠（严格 `min < max`），和 `trit-check` 的 `overlap_eps_mm` 是同一套语义 |
| `Grid` | 均匀网格宽相位 | 格子边长 = 两倍最宽盒；插入按 id 有序，`pairs()` 结果稳定；`bounds()` 记住整体范围 |
| `AabbM` | 米制盒（渲染侧） | `cube(center_m, half_m)` + `corners()` |
| `Frustum` | 保守视锥 | 只有 8 个角**全在同一个面外**才判不可见；基向量与 `trit-swrast::basis` 逐行相同 |

### 宽相位：交叉点在两三千个盒子，不在几百个

`spatial_demo`（`TRIT_SPATIAL_N=1000,10000`，`best of 7`，Linux 2 vCPU）：

| 盒子数 | 可能配对 | 候选 | 占比 | 实际重叠 | 建网格 | `pairs()` | 窄相位 | 全配对 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 000 | 499 500 | 161 | 0.032 % | 33 | 1.25–1.33 ms | 1.29–1.36 ms | 0.002 ms | 1.33–1.43 ms |
| 10 000 | 49 995 000 | 19 804 | 0.040 % | 4 324 | 5.1–5.5 ms | 8.07–8.17 ms | 0.073 ms | 177.5–178.3 ms |

一千个盒子时网格**不赚**（1.25 + 1.34 ≈ 2.6 ms 对 1.4 ms）：建表和遍历空桶的钱正好等于省下的
配对钱。一万个盒子时 `pairs()` 比全配对便宜 **22 倍**，加上建网格和窄相位总共 13.3 ms 对 178 ms，
**13 倍**。所以 `trit-check` 的阈值定在 24 个实体：小场景走朴素双循环，代码路径少一条，微秒级
差别看不出来；大场景才建网格。这个数字也说明下一步该做什么——`pairs()` 的开销跟**格子数**
（25 525 个桶）走而不是跟候选数（19 804）走，真要上一万道具得换 BVH 或分块网格，不是调格子大小
能解决的。

### 剔除：72% 的实例被挡掉，像素一个都没变

`cull_demo` 把 3 000 个方块撒在相机四周（3–200 m 环带），相机每帧转 3°，同一帧提交两次——
一次开剔除一次关，逐帧比像素：

| 分辨率 | 剔除数 | 开 (ms) | 关 (ms) | 比 | 像素差 |
| --- | --- | --- | --- | --- | --- |
| 960×540 | 2 167 / 3 000 | 35.63–35.75 | 35.86–35.89 | 1.01× | 0 |
| 64×36 | 2 167 / 3 000 | 1.27 | 1.44–1.45 | 1.14× | 0 |

30 000 个实例时同样：960×540 **1.00×**、320×180 1.04×、64×36 **1.16×**（12.04 对 13.94 ms）。
结论要说清楚，否则这行数字容易被当成"剔除没用"：它省掉的是**每个实例的投影/近裁剪工作**，大约
0.08 µs/实例；这一层的大头是光栅化（9492 个三角形铺像素），所以画面越大剔除越看不见。换成
GPU 后端——每个实例一次 draw call——这笔账会完全不同。这里能给的证据只有"CPU 参考光栅器里，
剔除是 1.00–1.16×，且**不改变任何一个像素**"，后者才是这一节真正要证明的东西：保守判定的
8 角测试不会把该画的东西裁掉，60 帧 × 960×540 共 3 千万像素级比对，差 0。

### 测量上又踩了一个坑：0.00 ms 不是快，是被优化掉了

`spatial_demo` 第一版打出来的全配对耗时是 **0.00 ms**——50M 次配对不可能跑进 0 ms。原因是
`all_pairs_overlaps` 是纯函数、入参没变，优化器把三次调用合成一次、把结果复用，`Instant::now()`
被挪到工作之外，量到的只是两次取时间的间隔。修法是 `black_box` 住**结果**（只 `black_box` 入参
不够，时间戳仍会被下沉）。这跟 §5.23 的"没拿住帧率"是同一类问题：**先问这个数是不是在量它声称
在量的东西**。现在的规则是：纯函数计时一律 `best of 7` + `black_box(结果)`。

### 接进 `trit-check`：同一份结论，更少的配对

`check()` 现在按 `grid_min_bodies`（默认 24）分流：小场景双循环，大场景建网格。`Report` 多了
`possible_pairs()`，`tested_pairs()` 的含义不变（真正送进窄相位的对数）。60 个方块的格点场景：
**1 770 → 350** 次配对，重叠结论逐条相同（新测试 `the_grid_finds_the_same_findings_as_all_pairs`
把两条路径的 findings 排序后逐项比对）。跨 `space` 的配对数改成算出来的
（`n(n−1)/2 − Σ nᵢ(nᵢ−1)/2`），两种宽相位给出同一个数。

### Windows 复跑（24 核桌面，同一份代码）

| 场景 | Linux 2 vCPU | Windows |
| --- | --- | --- |
| 1 000 盒子：建网格 / `pairs()` / 全配对 | 1.25–1.33 / 1.29–1.36 / 1.33–1.43 ms | 0.60 / 0.61 / 0.67 ms |
| 10 000 盒子：建网格 + `pairs()` + 窄相位 | 13.3 ms | 9.4 ms（4.07 + 5.32 + 0.037） |
| 10 000 盒子：全配对 | 177.5–178.3 ms | 93.78 ms |
| 剔除 960×540 / 64×36 | 1.01× / 1.14× | 1.01×（20.04 对 20.34）/ **1.22×**（0.87 对 1.07） |
| 剔除像素差 | 0 | 0 |

结论不变：两头都只在"省掉的每实例投影"上赚钱，宽相位和剔除的收益方向一致、幅度按机器的
内存与光栅速度浮动；交叉点仍然在千级到万级之间。

### 明确更正 §5.28 的两句话

- **"零依赖"不成立了**：`trit-check` 现在依赖 `trit-spatial`（`Aabb`/`Grid`），不再是零依赖
  crate。仍然没有第三方依赖，但"零依赖"这个说法以后只对 `trit-spatial` 本身成立。
- **"配对是 O(n²)"要加条件**：小场景仍是 O(n²)；24 个实体以上走网格，实测 60 个实体 1 770 → 350。
- 单帧检查开销从 1.4 µs 变成 **1.7 µs**（11 个实体，Linux 2 vCPU）：多出来的是 M1.52 的 swept
  扫描，不是网格——11 个实体还在朴素路径上。

### 验证

- `cargo test --workspace` **248**、`--features trit-store/sqlite` **253**、`crc-soft` 248；
  `fmt`、`clippy --workspace --all-targets` 干净。
- 复跑：`cargo run --release -p trit-spatial --example spatial_demo`、
  `cargo run --release -p trit-swrast --example cull_demo`。
- 新增测试：`trit-spatial` 12（重叠语义、网格候选无重复且与朴素一致、200 个散布盒子上网格 ==
  O(n²)、`query` 只回真相交、可见/身后/超远/侧面/跨面保守、yaw 45°）、`trit-swrast` 1（剔除不改
  像素、`culled` 计数）、`trit-check` 1（网格与全配对同结论）。

## 5.30 M1.52 落地情况（碰撞查询与 sweep：把"这一步太大"升级成"它真的穿过去了"）

§5.28 的 `tunneling` 是**预筛**：一步位移超过自身宽度就报。它分不清"走得快但前面是空的"和
"真的穿过了墙"。这一节补上查询与连续碰撞，`trit-check` 因此多了一项实证检查。

### 三个新 API，都在 `trit-spatial` 里

- `Ray { origin: [i64;3], dir: [f32;3] }`：slab 求交，`dir` 不必归一化，`t` 的单位跟 `dir` 一致；
  `Ray::through(origin, target)` 归一化后 `t` 就是毫米。起点在盒内返回 `Some(0.0)`。
- `Grid::raycast(&ray, max_t)`：3D DDA 逐格走，带 `bounds()` 边界，走出网格就停；最近命中比
  "当前格出口"还近时提前退出。空关卡里长射线的代价是**穿过的格子数**，不是盒子数。
- `sweep_toi(a, delta, b) -> Option<f32>`：闵可夫斯基和——把 `b` 按 `a` 的半宽胀开，拿 `a` 的
  中心当射线打过去，`t ∈ [0,1]` 是这一步里第一次接触的时刻。旋转不支持，只做平移。

### 一帧走 1.8 m 穿过 0.5 m 厚的墙：逐帧重叠是 0，sweep 是 2000

`sweep_demo`：2000 个 300 mm 的方块，500 面 500 mm 厚、4 m 高的墙排在 4 m 格点上，每个方块从
墙前 900 mm 起步、一帧走 1800 mm，正好停在墙后 900 mm——**两端都不与墙重叠**。

| 口径 | 结果 |
| --- | --- |
| 逐帧重叠（现在游戏循环能拿到的答案） | **0 对** |
| swept（网格宽相位 + `sweep_toi`） | **2 000 次穿越**，2 000 次候选墙测试，**0.54 ms** |
| swept（全配对，1M 次 `sweep_toi`） | 2 000 次穿越，**12.19 ms**（22.6×） |

这个场景就是"检测不到"的教科书例子：哈希通过、帧时间通过、像素也通过，因为穿过去的东西
在两端都不存在。

### `trit-check` 第七项：`pass-through`

`Kind` 从 6 项变 7 项（`Health` 的计数/最深数组同步 6 → 7），新增：

| 检查 | 级别 | 判据 |
| --- | --- | --- |
| `pass-through` | error | 用上一步到这一步的扫掠体做宽相位（`Aabb::union`），`sweep_toi` 给出 `0 < t < 1`，且**两端都不重叠** |

两端有重叠的情况不重复报：起点重叠交给 `interpenetration`，终点重叠也是。`amount_mm` 是撞上
那一刻已经走过的毫米数，不是穿透深度——`sweep_toi` 只回答"什么时候碰上的"。`health_demo` 的
注入档新增一例：3 m 位移 + 半路一面 40 mm 薄墙，报 `pass-through` **979 mm**（理论 980，`i64`
截断差 1）、id 6 撞 id 999，5 项变 6 项注入全中。

### Windows 复跑

同一份 `sweep_demo`：2 000 次穿越、2 000 次候选测试不变；网格 **0.39 ms**、全配对 **5.14 ms**
（Linux 0.54 / 12.19 ms，13.2× 对 22.6×——全配对在 24 核桌面上更快，比例因此缩小，穿越数一致）。

### 边界

- 只有**平移**：`delta` 是直线，旋转体、绕轴甩动的武器都不算。
- 只做**检测**，不做响应：没有 TOI 夹紧、没有"停在墙前"、没有反弹。真解算要么在 tick 里按
  TOI 分段，要么把这一步拆小——两者都会动 `Runtime`，这一节不碰。
- 逐 tick 线性扫掠，不是多 tick 的连续碰撞；掉帧时一步跨两帧的距离，仍然只是"一步"。
- `Grid::raycast` 打的是 AABB，不是网格三角形：射线-三角形、射线-高度场都还没有。
- `pairs()`/`raycast` 都是单线程；10 万盒子级别的场景需要分块或 BVH，这一节给的是"能用且可
  复跑"，不是"能上开放世界"。

### 验证

- `cargo test --workspace` **248**（`trit-spatial` 12、`trit-check` 12、`trit-swrast` 16）、
  `--features trit-store/sqlite` **253**；`fmt`、`clippy --all-targets` 干净。
- 复跑：`cargo run --release -p trit-spatial --example sweep_demo`、
  `cargo run --release -p trit-check --example health_demo`。
- 新增测试：射线打近面/背向/偏移/起点在盒内、0.45 时刻穿薄墙、旁边经过不命中、500 个随机盒子上
  `Grid::raycast` 与暴力全测同解（40 条随机射线）、`pass-through` 检出与"空跑不误报"。

## 5.31 M1.53 落地情况（多场景：同时开着的关卡，和只有它们才有的缺陷）

§5.28–§5.30 的 `check()` 都收一个 `&[Body]`，隐含"全世界在一个坐标系"。流式关卡一开这个前提
就碎了：`body.space` 不再统一，`check()` 只会把这些 body 记进 `cross_space_pairs` 然后跳过——
那不是"检查通过"，是"根本没有两个场景的概念"。这一节补容器和三类只有多场景才存在的判定。

### `Scene` 与 `World`

- `Scene { space, origin_mm, bodies, camera, enabled, dirty, cached, bounds }`：`origin_mm` 把
  场景局部坐标搬到世界（`world_box = body 的盒 + origin`）。`enabled=false` 是"在内存里但没开"，
  不参与任何判定；`dirty` 是"自上次 `check()` 之后改过"；`cached` 是上一次的 `Report`。
- `World { scenes, config, grid, last_space }`：一个 `CheckConfig` 管所有场景。`add` 按 `space`
  覆盖——同一个关卡重复加载不会叠成两份；`remove` 卸载并**保留** id→space 的记忆。
- `World::check()` 四段：① 建 id→space 表，检测跨场景跳转；② 重复 id；③ 逐场景 `check()`，
  只算 `dirty` 的，其余直接克隆缓存；④ 跨场景宽相位（场景包围盒 → body）。

### 三类新判定

| 判定 | 级别 | 判据 | 单场景为什么报不出来 |
| --- | --- | --- | --- |
| `ghost-overlap` | error | 两个场景的世界包围盒相交，且两边各有一个 body 的 AABB 在**世界坐标**里互相嵌入（`Aabb::penetration > overlap_eps_mm`），`amount_mm` 是最省分离轴深度 | 两边 `space` 不同，`check()` 把它们从宽相位里剔掉了 |
| `duplicate-id` | error | 同一个 `id` 出现在两个 `enabled` 场景；三处冲突报两次（`windows(2)`），不藏在第一对后面 | 单场景里 id 唯一是前提，没人验 |
| `scene-hop` | info | 上一帧 id 在 A、这一帧在 B（`last_space` 里有记忆） | 没有"另一个场景"可跳 |

`scene-hop` 是**信息**不是缺陷：过场、传送门、关卡切换都会让 id 换场景。它存在是为了让第 ③ 段
知道要**丢掉这个 body 的 `prev_center_mm`**——不清的话，A 的旧位置会跟 B 的新位置相减，60 m 的
位移立刻变成 `teleport` + `tunneling` 两条假警报。有一条测试专门证明"不清会报 1 次 teleport"。

### 两级宽相位：先比场景，再比盒子

8 个 50 m 的场景放在 60 m 格点上，两两包围盒都不相交（28 对）。第一级 28 次盒测试就把 4 000 个
body 的跨场景比较全部否掉：

| 口径 | 耗时 |
| --- | --- |
| 场景包围盒两两比较（8 场景） | **0.038 ms** |
| 两级之前（每个 body 直接跟别的场景比） | ≈2.0 ms |

第二级只在包围盒真的相交时跑：`bodies_a × bodies_b ≤ 4 096` 走朴素双循环，更大的走复用 grid
（`mem::replace` 把 `World.grid` 取出来，用完放回），用 `index_a < a_count ≤ index_b` 认跨场景
对。`Grid::clear` 保留空桶（上限 `2 × len`、至少 256，超了整表丢弃），所以这张跨场景 grid 每帧
不重新分配哈希表；`occupied_cells` 只数非空桶，与 §5.29 的口径一致。

### 一帧只重查动的那个场景

`scene_demo`：8 场景 × 500 body = 4 000 body，60 帧，只有一个场景在 3 000 mm 内来回走。

| 口径 | p50 |
| --- | --- |
| 每帧世界检查（1 个场景 dirty） | **1.16–1.32 ms**（三次跑） |
| 全部 8 个场景 dirty | 8.1–10.7 ms |
| 同样 4 000 body 塞进一个场景 | 7.5–8.4 ms，且跨场景判定**根本不存在** |

结论不绕：**流式只在"大部分场景是静态的"时候赚**。1.2 ms 里几乎全是那个 500 body 场景自己的
一次检查（与 §5.29 的 1k 盒子 2.5 ms 同阶），多场景本身的账只有 0.04 ms；全量重载时逐场景检查
反而比合并成一坨慢（8 份网格 + 8 份固定开销），这也符合预期。最差帧 10.5–11.2 ms 是首帧 8 个
场景全 dirty。

### 卸载再回来，不能变成传送

`remove` 不删 `last_space` 里的记忆（只在超过 `4 × 存活 body` 时整表收缩）。所以"关卡 3 走了
再回来"是同一个 space、同一个 id：不报 hop，也不报 teleport；回来时 id 落到别的 space 才报 hop
并丢掉旧位置。demo 里跑通：`unload scene 3 -> 7 scenes, reload -> 8 scenes, 0 hops, clean: true`。

### 注入验证

`scene_demo` 在干净世界上分别注入三种缺陷，每次只 `check()` 一次：

```
ghost-overlap    120 mm  scene 1 id 100001 vs scene 2 id 200001  [error]
duplicate-id   id 100001 in scene 1 and scene 2  [error]
scene-hop      id 100001 left scene 1, old position dropped; scene 2 teleports 0  [info]
```

### Windows 复跑

同一份 `scene_demo`：稳态 **1.02 ms**（Linux 1.16–1.32 ms）、全 8 dirty **8.39 ms**
（8.1–10.7 ms）、合并成单场景 **6.77 ms**（7.5–8.4 ms）。方向一致：稳态约 1 ms，合并场景
恒定 7 ms 上下且做不了跨场景判定，稳态比约 6.6×（Linux 6.4–7.0×）。

### 边界

- **没有流式调度**：谁决定加载哪个关卡、优先级、预算，这一节不管；给的是"多开了几个场景之后，
  检查怎么算"。
- **只做轴对齐包围盒**：场景包围盒是 body 的并集，不含相机；旋转、LOD、高度场都不算。
- 跨场景只查"实体互穿"和"id 冲突"，**不查** pass-through（A 场景的墙 + B 场景的高速物体）：
  sweep 要两边各自的位移历史，现在仍在场景内部做。
- `ghost-overlap` 的前提是包围盒相交。一个 1 mm 的薄片穿到 3 km 外的场景里，包围盒不相交就查
  不到——这是有意的取舍：包围盒都不相交的场景对不可能是"叠在一起的两个关卡"。
- 逐场景检查仍是单线程；dirty 场景多的时候是串行的 8 份。

### 验证

- `cargo test --workspace` **256**（`trit-check` 19、`trit-spatial` 13、`trit-swrast` 16），
  `--features trit-store/sqlite` **261**；`fmt`、`clippy --all-targets` 干净。
- 复跑：`cargo run --release -p trit-check --example scene_demo`
  （`TRIT_SCENE_COUNT` / `TRIT_SCENE_BODIES` / `TRIT_SCENE_FRAMES` 可改规模）。
- 新增测试：静态场景不重查、一个 dirty 只重查一个、跨场景 100 mm 嵌入、拉远 100 mm 变干净、
  同 space 重复加载是覆盖不是叠加、卸载后重进是 hop 不是 teleport、hop 后不误报 teleport。

## 5.32 M1.54 落地情况（关掉渲染，逻辑继续跑）

§5.19 之后，渲染一直在循环里：`submit` + `present` 是每帧最贵的一段，光栅 9 ms 就把 120 Hz
的 8.33 ms 预算吃掉。这一节给循环一个开关：**不画帧，但照常 tick、照常收输入、照常对时**。
用途是加载屏、后台/服务器档、排查"慢渲染是不是把逻辑拖垮了"，以及一个正在被光栅拖到掉帧的
场景里先把帧率救回来。

### API：一个开关，两个入口

- `set_render_enabled(bool) -> bool`：翻一个 bool，返回"是否真的变了"（按键切换时只在按下那帧
  打日志）。不等待在飞的帧，每帧调也不花钱。
- `frame_with(...) -> Result<Option<FrameOutcome>>`：游戏循环该调的那个。渲染开着就渲染，
  关着就跑逻辑并返回 `None`。`frame_with_dt` 是同一件事的显式帧长版。
- `advance_with` / `advance_with_dt(...) -> LogicOutcome`：只有逻辑，连接口参数里的
  `instances` / `clear_rgba` 都没有——给服务器档或不需要渲染器的测试用。
- `run_frame_with` 仍然是"永远渲染"的那条路（关着渲染也能拍一帧截图），`render_enabled()`
  只影响 `frame_with`。
- 计数：`rendered_frames()` / `skipped_frames()`。

两条路共用同一段 tick 代码（`advance_world`），不是两份拷贝，所以不会漂移。

### 关掉的是什么

| 关掉 | 还在 |
| --- | --- |
| `build_snapshot`（快照构建，原本算在 `sim` 阶段里） | `drain_input`，事件排队 |
| `build_frame` + `paste_pose`（submit） | 固定步长累加器与 `simulate` |
| `backend.submit`（present，光栅全在这里） | 晚锁存 `poll_camera`：鼠标照常转视角 |
| `clock` 的帧标记与 `TraceRing` 入队 | 帧 id 照样消耗（跳号 = 没画，不是没发生） |

最后一条是故意的：`report()` 的分位数只统计画出来的帧，跳过帧不会用一堆 0 把 p50 稀释掉。

### 数字：同一段脚本走，只差画不画

`render_toggle_demo`：180 帧、960×540、120 Hz 帧 / 60 Hz 步、每步前进 50 mm；gap 臂在第
60–119 帧关渲染。

| 臂 | 画出 | 跳过 | tick | 走过 | ring 里的帧 | 循环 ns/帧 | 末帧哈希 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 一直画 | 180 | 0 | 89 | 4450 mm | 180 | 9.466 ms | `0x94db4037d53b3a40` |
| 关 60 帧再开 | 120 | 60 | 89 | 4450 mm | 120 | 6.239 ms（均值） | 同上 |
| 从不画 | 0 | 180 | 89 | 4450 mm | 0 | **57–84 ns** | — |

- gap 臂恢复后的那一帧与"一直画"**逐像素相同**（0 px 差、哈希相同），走过的距离与 tick 数
  也一致：跳过渲染没有动世界状态、没有多吃/少吃一步。
- 这个 ns 级数字是"循环本身"的账（多次跑 57–84 ns）（这个 demo 的 tick 只是一次相机加法）；真实 sim 的 2 ms 要另加。
- gap 臂的 6.24 ms 是均值：120 帧里 60 帧付 9.4 ms、60 帧付 0.06 µs。

### 节拍：把光栅从预算里拿掉

同一份 demo 的 paced 臂，按 120 Hz 自旋对时、模拟 2 ms 的 tick：

| 臂 | 持帧 | tick | 丢步 |
| --- | --- | --- | --- |
| 渲染开 | 93.6–94.0 Hz（10.6–10.7 ms/帧，超预算） | 115 | 0 |
| 渲染关 | **120.7 Hz**（8.29 ms/帧） | 90 | 0 |

把 sim 调到 14 ms（已接近 16.7 ms 的步长）就露出死亡螺旋：渲染开时 9.4 + 14 ms 的帧让 dt 变长、
dt 又要更多步、每步 14 ms——自锁到 **17.5 Hz**、180 帧里跑了 615 个 tick（sim 时间没丢，但画面
只剩 17.5 fps）；关掉渲染回到 **119.5 Hz / 90 tick**。这不是新问题（§5.15 的螺旋守卫），
只是说明渲染器就在这个环里，关掉它是最直接的解法。

### Windows 复跑

桌面上同一份 demo：一直画 **7.26 ms/帧**（Linux 2 vCPU 9.46）、关 60 帧那臂均值 4.89 ms、
纯逻辑 **30 ns/帧**；gap 臂恢复后同样 **0 px 差**、哈希与一直画相同（`0xe553d8b5e8ab4c67`，
跨平台不可比，见 §5.25）。

paced 臂在 Windows 上**看不出收益**：光栅 7.26 ms 本来就塞得进 8.33 ms 预算，渲染开也是
**120.0 Hz**，关掉只有 120.5 Hz。这条要在“渲染比预算慢”的机器上才有意义（Linux 那台 96 →
120.7），或者等 §5.15 的螺旋真的出现（sim 14 ms 那档）。

### 边界

- 只有"全关/全开"，没有"降分辨率""隔帧渲染""只跳 present 保留快照"。后两者是不同的问题：
  降分辨率仍然出帧，隔帧渲染要处理双缓冲的呈现节奏。
- 关渲染时**不建快照**，所以那一帧的 `sim` 阶段也少了快照成本；两种模式的 `sim` 数字不可直接
  对比（`report()` 里本来也只有画出来的帧）。
- `RenderThread` 作为 backend 时，关渲染 = 不投帧，渲染线程没有活干（阻塞等下一帧）。这条路径
  没在 thread demo 里接，属未验证；同步臂与 `HashBackend` 已验证。
- 没有"暂停渲染但仍推进像素年龄"的语义：不画就是没有帧，像素年龄自然停在最后一帧。
- `run_frame_with` 无视开关。这是有意的（关着也能截一张图），但调用者要清楚自己用的是哪个入口。

### 验证

- `cargo test --workspace` **259**（`trit-runtime` 29、`trit-swrast` 16 + 1 集成）、
  `--features trit-store/sqlite` **264**；`fmt`、`clippy --all-targets` 干净。
- 新增测试：`rendering_off_keeps_the_ticks_and_never_submits`（tick 继续、后端提交数不变、
  `report().frames` 只数画出来的）、`a_logic_only_frame_still_latches_the_pointer`（关渲染时
  鼠标仍改视角）、`tests/render_toggle.rs`（gap 臂与一直画臂的 tick / 距离 / 逐像素相同）。
- 复跑：`cargo run --release -p trit-swrast --example render_toggle_demo`
  （`TRIT_TOGGLE_{FRAMES,W,H,OFF_FROM,OFF_TO,SIM_MS}`）。

## 5.33 碰撞响应：move_and_slide（M1.55）

§5.30 的 sweep 只回答“这一步先撞哪里”，不回答“撞了之后人在哪”。运行时里如果还是
`pos += v * dt`，1800 mm 的一步会整步穿过 500 mm 的薄墙；`trit-check` 的 `pass-through`
能看到它（sweep 预筛 + 实证），但帧循环里没有任何东西让它停下。这一节补的就是那一步。

### 接口

```text
move_and_slide(&grid, start: Aabb, delta: [i64; 3], max_slides: u8) -> MoveResult
    MoveResult { from, to, delta, slides, pushed_mm, hit }
Slider::new() / slider.slide(&grid, start, delta, max_slides)   // 复用查询缓冲
SKIN_MM = 1                                                     // 停在墙面前 1 mm
```

全整数毫米，与 `Aabb`/`Grid` 同一套坐标；`to` 就是这一帧该写回去的位置。

### 算法

一个循环，最多 `max_slides` 次接触：

- **扫**：把 `pos` 与本步终点并起来、外扩 1 mm，拿到“这一整步扫过的盒子”，用 Minkowski
  放大后的 `Ray::hit_axis` 取最近命中（`t <= 1`），同时拿到命中的是哪条轴。
- **吃轴**：把那条轴的位移砍到接触前 `SKIN_MM`，其它两条轴原样保留，继续下一轮。
- **目的地守卫**：如果本步终点已经和某个 AABB 重叠，即使 sweep 没命中（贴着面平行移动、
  或已经被推到了面里），也把最短分离轴砍掉。少了这一条，沿贴合面滑动会一寸寸蹭进墙。
- **角落**：两条轴在同一刻接触时，`park_flush` 把每个贴合面各退 1 mm、并把该轴从剩余位移
  里清零，避免下一轮在角落里来回抖。
- **起点就在里面**：`depenetrate` 最多 4 轮沿最短分离轴推出来，推了多少记在 `pushed_mm`。
- **防死循环**：某条轴的剩余位移为 0 就放弃该轴；`max_slides` 用尽就带着剩余位移停在原地。

### 数字：2000 个 mover 冲 500 面薄墙

`slide_demo` 场景 A：2000 个 150 mm 立方体、500 面 500 mm 厚墙、一步 1800 mm，起点与终点
都在空处。

| 做法 | 穿到墙后 | 终态重叠 | 一步耗时 | 放弃的步长 |
| --- | --- | --- | --- | --- |
| 直接积分 | **2000 / 2000** | 0 | — | 0 |
| `move_and_slide` | **0** | 0 | **630 ns/mover**（复用缓冲；新缓冲 672） | 1051 mm / 1800 |

第二列是这一节最该记住的一行：**直接积分之后逐帧检查一个都查不出来**，因为 mover 已经
落在墙后面、和墙不再重叠。§5.30 说的“sweep 才看得见”在运行时这一侧同样成立，只是换成了
“响应才防得住”。

### 数字：贴着墙滑 60 帧

场景 B：200 个 body 每帧推 `[600, 0, 500]` mm，沿 40 m 长的墙（墙面 x = 3000）。

- 60 帧里 **0 帧有 body 在墙内**，`pushed_mm` 总计 0（没有一次是靠事后推出去了事）。
- z 方向 **30000 / 30000 mm** 全走到 —— 被吃掉的只有 x。
- x 停在 **2999**，墙面 3000：差的 1 mm 就是 `SKIN_MM`。
- **84.1 µs/帧**（200 body，≈420 ns/body），含宽相位查询。

### 顺手把 query 做成无分配

`Grid::query` 原本每次调用都新建 `Vec` + `HashSet`。移动 2000 个 body 就是每帧 2000 次查询，
这部分比几何本身贵。M1.55 拆出 `Grid::query_into(&self, Aabb, &mut Vec<u32>)`：内部按
`cell_range` 就地三重循环、末尾 `sort_unstable` + `dedup`，不再有中间的 set 和二次收集；
`query` 变成它的薄包装，语义（排序、去重、只返回真重叠）不变。同一场景实测
**1370 → 630 ns/mover（2.2×）**，`Slider` 再省掉每次调用的一次分配（672 → 630）。

这条改进对既有调用点也生效，但 §5.29/§5.31 里记的那些毫秒数**没有复测**，口径可能变好而
文档仍是旧的——按 §5.25 的规矩这里只说明，不改旧数字。

### 两个被测试固化的几何事实

- 一步对角线 `(1800, 1800)` 会从短墙的端头**绕过去**（`a_diagonal_can_slip_around_the_end_of_a_short_wall`）。
  这是对的：sweep 保证“不穿墙”，不保证“整步必须停在第一次接触处”。
- 角落对角线两端同刻到达时，一次 sweep 会同时解决两条轴，所以 `slides` 数的是**接触次数**
  而不是轴数；角落那条测试只断言 `slides >= 1`。

### Windows 复跑

桌面同一份 demo：一步 **296 ns/mover**（复用缓冲；新缓冲 358，Linux 630）、滑墙 **44.5 µs/帧**（Linux 84.1）。语义完全一致：0 穿墙、0 帧在墙内、x 停在 2999、z 30000/30000、放弃的步长同样是 1051 mm。

### 边界

- 只处理轴对齐 AABB；没有 OBB、没有胶囊、没有三角网格。斜坡/台阶不在这一层。
- 不是物理解算器：没有摩擦、没有弹跳、没有质量与冲量。它只保证“不穿过去，并沿面滑”。
- 没有子步进：一步 1800 mm 靠 sweep 一次解决，不靠把步长切碎。要更细的接触（比如薄板
  边缘）得加子步或换形状。
- `max_slides` 由调用方给（demo 用 4），没进 `CheckConfig`、也没接进 `Runtime` 的 tick；
  `pushed_mm > 0` 目前只是记账，没有在引擎层报警。
- `Slider` 复用单个缓冲，多线程要各自持有一个。
- 与 `trit-check` 的关系只是“同一个 `Grid`、同一套 sweep”：`pass-through` 仍是预筛+实证，
  没改成“响应后必为 0”的断言。

### 验证

- `cargo test --workspace` **267**（`trit-spatial` 21，新增 8 条 slide 测试）、
  `--features trit-store/sqlite` **272**；`fmt`、`clippy --all-targets` 干净。
- 复跑：`cargo run --release -p trit-spatial --example slide_demo`
  （`TRIT_SLIDE_{MOVERS,WALLS,FRAMES}`）。

## 5.34 响应接进 tick，再用 check 收口（M1.56）

§5.33 的 `move_and_slide` 能自己跑，但没人知道它在真实帧循环里是否还成立：`Runtime` 的 tick
是从 `Step` 拿 `tick`/`dt`/事件的闭包，世界不在它手里；`trit-check` 的 `pass-through` 也一直
是“预筛 + 实证”，从没有一条断言说“加了响应之后它应该为 0”。这一节把这两头接上。

### 接缝在哪

`Runtime` 不拥有 body 集合，也不该拥有：`run_frame_with`/`advance_with` 给的是 `&mut WorldPos`
和 `Step`，移动由调用方在闭包里做。所以“接进 tick”的准确含义是——**同一个 step 闭包里，
把 `pos += delta` 换成 `slider.slide(...)`**，其余（固定步长、累加器、丢步守卫、晚锁存）一行
不改。demo 和测试都走这条路：120 Hz fixed step、`with_rendering(false)`、每帧恰好 1 步
（`LogicOutcome::steps == 1` 被断言）。

### A：正面撞墙，check 怎么判

300 个 mover、一人一面 500 mm 墙、每 tick 1799 mm（216 m/s / 120 Hz）、6 tick：

| 臂 | x 终点 | 墙后 | pass-through | 终态重叠 |
| --- | --- | --- | --- | --- |
| naive `pos += delta` | 10 794 | 300 / 300 | **300**（最远 1 125 mm） | 0 |
| `Slider::slide` | 2 924 | 0 | **0** | 0 |

2 924 是“盒子右边 2 999、墙面 3 000”：差的那 1 mm 就是 `SKIN_MM`。两臂 tick 数相同（6），
响应成本 **319 ns/body-tick**（含宽相位查询，双核 Linux）。

第三、四列要一起看：naive 的 300 条 pass-through 是**真的跨过去了**（M1.52 的预筛只是说
“可能”），而终态重叠是 0 —— 只做重叠检查的引擎在这一帧什么都看不见。

### B：沿墙滑，被挡的轴不能收另一个轴的过路费

200 个 mover 每 tick 推 `[700, 0, 500]`，沿 80 m 墙（160 个 500 mm 立方体首尾相接）跑 60 tick：

| 臂 | x 终点 | z 走过 | pass-through | 重叠 |
| --- | --- | --- | --- | --- |
| naive | 42 000 | 30 000 / 30 000 | 160 | 280 |
| `Slider::slide` | 2 924 | 30 000 / 30 000 | **0** | **0** |

墙做成 80 m 是故意的：mover 在 z 上要走 30 m，墙短了就会有人从端头绕出去，x 的“终点”就不再
是同一件事。响应 **407 ns/body-tick、81.4 µs/帧**（200 body，双核）。

naive 的 pass-through 只有 160/200，是因为“进入墙内”那一 tick 有一端重叠，被算成
interpenetration（280 条，一个 body 可能同时压两个立方体）；这正是“穿过去”和“停在里面”两种
失败的区别，不是漏报。

### `tunnel_widths` 为什么调大

demo 与测试都把 `tunnel_widths` 从默认 2 调到 64。理由不是把告警关掉：tunneling 是**预筛**，
它的语义是“这一步大得可疑，除非你扫过”；本场景每 tick 1 799 mm 是设计值，而响应确实扫了。
预筛阈值应跟着实际步长走，证据仍然是 pass-through —— 它一条都没少。

### Windows 复跑

桌面上语义逐项一致（300/300 穿、0/0、2 924、z 30 000）：A 臂 **186 ns/body-tick**（Linux 319）、B 臂 **292 ns/body-tick、58.3 µs/帧**（Linux 407、81.4）。差异来自单核频率与缓存，不是算法。

### 边界

- `Runtime` 仍不拥有世界：body 表、`Grid`、`Slider` 都在调用方。要不要做一个“拥有世界、
  每 tick 重建网格、多线程分块”的 runtime，是另一个决定，没做。
- 墙体在 check 里是静态 `Body`（`prev_center_mm = None`）。真关卡几何不该每帧塞进 body 列表；
  这里是为了让同一个 `check()` 能看见“mover vs 墙”，不是推荐做法。
- 单场景、单线程：M1.53 的 `World`（多场景）和 `RenderThread` 都没接响应。
- 响应后 `pass-through == 0` 是**这个场景**的断言；它不是定理——如果 tick 里有人绕过
  `Slider` 直接改坐标，check 照样会报。

### 验证

- `cargo test --workspace` **271**（`trit-runtime` 33 = 29 + 4 条 `tests/collision_in_tick.rs`）、
  `--features trit-store/sqlite` **276**；`fmt`、`clippy --all-targets` 干净。
- 新增测试：naive 臂 64 mover 全部 pass-through 且终态 0 重叠、响应臂 0/0 且盒子右边恰为
  2 999、沿墙臂 z 走满 40 × 500 mm 而 x 停在 skin、同一世界跑两遍位置逐位相同。
- 复跑：`cargo run --release -p trit-runtime --example collision_demo`
  （`TRIT_COL_MOVERS`、`TRIT_COL_FRAMES`、`TRIT_COL_ALONG`、`TRIT_COL_ALONG_FRAMES`）。

## 5.35 拥有世界的 Sim：多空间、网格只重建一次（M1.57）

M1.56 的接法要求调用方自己拿着 body 表、`Grid` 和 `Slider`。一个场景还好，M1.53 的八个
`Scene` 同时跑就没人回答“space 1 的墙会不会挡住 space 2 的 body”了——数值上两边都用同一套
局部毫米，撞上了也不报错。这一层收在 `trit-spatial::Sim`。

### 接口

```text
Sim::new(cell_mm)
Sim::space_mut(space)            // 按需创建（M1.53 的 scene id 直接进来）
SpaceSim::{add_static, set_statics, add_body(id, aabb, v_mm_s), set_velocity, remove_body}
SpaceSim::{statics, movers, mover(id), rebuilds, space}
Mover::{id, body, prev, velocity, asked, last, was_blocked}
Sim::step(dt_ns) -> StepStats { spaces, bodies, slides, pushed_mm, blocked }
```

`step` 是唯一推进世界的地方：每个 space 先确保静态网格是最新的，再对每个 mover 做一次
`Slider::slide`，把 `prev`、`asked`、`last` 一起记下来，供 check 的 swept 通道用。

### 三个决定

**静态网格只在地形改动时重建。** 我原本写的是“每 tick 重建”，测量之后改成按需：墙不动，
每帧重建就是把宽相位的收益原路退回去。`rebuilds()` 暴露出来，测试直接断言“十次 step，
一次重建；加一面墙，变成两次”。

**空间之间不建跨空间宽相位。** 跨空间的正确性归 `trit-check::World`（`ghost-overlap` /
`scene-hop`，M1.53）。`Sim` 只保证同一 space 内的 body 看不见别人的墙——这条由一个测试
守着：同样的局部坐标、空 space 里那个 body 一步都没被挡。

**速度是 mm/s，`step` 里按 dt 换整毫米，四舍五入。** 截断会让 120 Hz 和 60 Hz 在同一堵墙
时间里差出距离：120 mm/s 跑一秒，截断版差 60 mm。四舍五入之后，只要每步距离是整毫米，
两种频率逐位一致。

### 数字：8 个空间一起跑

每个空间 60 个 mover + 一面由 122 个 500 mm 立方体接成的墙，120 Hz、5 tick、关渲染：

| 项 | 值 |
| --- | --- |
| 每个空间 | 60/60 被挡、parked max x 2 999、pass-through 0、重叠 0 |
| 对照空间（naive，不进 `Sim`） | pass-through **60** |
| 每空间网格重建 | **1**（5 个 tick） |
| 响应成本 | **409 ns/body/tick**，196 µs/帧（480 body） |
| 世界报告 | 跨空间 pair 0、hop 0、9 个场景 clean、duplicate-id 0 |

对照那行是必要的：如果只报“八个空间都是 0”，读者没法区分“响应真的管用”和“检查根本没看见”。
naive 空间用的是同一套几何、同一套 `check()`，它必须被抓到。

### 一个具体的坑

墙在 `Sim` 里是“x 3 000–3 500、y 0–2 000、z 很长”的板，但 `check::Body` 的 `half_mm` 是
各轴相同的立方体。第一版把板当成一个 500 的立方体塞进 check，结果只有 z≈0 附近的那一个
mover 被抓到（pass-through 1，不是 60）。改成“墙就是一排首尾相接的 500 立方体，`Sim` 和
check 用同一批盒子”之后才对上。同一段代码里还有第二个坑：每帧 `check()` 只描述最后一 tick，
穿墙发生在第二 tick、第五 tick 时早就过去了——所以 demo 用 `Health` 逐帧累计，而不是看最后一帧。

### Windows 复跑

桌面同一份 demo：语义逐项一致（60/60、2 999、0/0、control 60、重建 1 次/空间），响应 **244 ns/body/tick、117.3 µs/帧**（Linux 409、196.2）。

### 边界

- **mover 之间不碰撞**：`Grid` 只装静态几何。要让 mover 互相挡，得每 tick 把 mover 也塞进
  网格，那就回到了“每帧重建”的成本，是另一层的决定。
- 单线程顺序推进。分块多线程会破坏“同输入同输出”，要先定合并顺序，没做。
- 没有旋转、斜坡、胶囊、子步；`max_slides` 固定 4，没暴露。
- `space_mut` 只创建不回收；空 space 要显式 `remove_space`。
- id 重复不报错（`mover(id)` 返回第一个）；跨场景 id 唯一性仍是 check 的事。

### 验证

- `cargo test --workspace` **281**（`trit-spatial` 27 = 21 + 6 条 `sim` 测试；`trit-runtime` 37
  = 33 + 4 条 `tests/spaces_in_tick.rs`）、`--features trit-store/sqlite` **286**；
  `fmt`、`clippy --all-targets` 干净。
- 复跑：`cargo run --release -p trit-runtime --example spaces_demo`
  （`TRIT_SPACES`、`TRIT_SPACE_MOVERS`、`TRIT_SPACE_TICKS`）。

## 5.36 把上一轮的五件欠账一次收掉（M1.58）

这一节不讲新算法，讲四件“知道有问题、一直留着”的事，以及一次复测。

### 1. mover 互压：步末重叠消解，不是 swept 碰撞

`Sim` 原来只处理 body vs 静态墙。两个 mover 挤到一起会叠着走，`check` 报 interpenetration
也没人管。M1.58 加了 `resolve_pushes`：每步走完，用 mover 网格取重叠对（`Grid::pairs`），沿
`Aabb::separation` 给的最省轴各退一半（余数给后者，保证两边都动），最多 `push_passes`（默认 2）
轮；被推过的 mover 再做一次零位移 `slide`，防止被推进墙里。

**它是步末消解，不是互穿检测。** 一步之内完全交叉的两条（`fast()` 对撞）结束时分居两侧、
根本不重叠，`pushed` 是 0——测试把这个边界写死成一条用例，免得以后有人把它当碰撞用。
代价：`StepStats::pushed` 数的是“被分开的 mover 数”，不是接触证明。
`with_push_passes(0)` 可以关掉（关掉后重叠就留着，也有用例）。

### 2. `max_slides` 不再写死 4

`Sim::with_max_slides(n)`，默认 4（一个角落要 2 次），`max_slides()` 读回。角落/楔形里不够
时，mover 会停在原地而不是穿过去——这是原有语义，现在至少可配。

### 3. `Scene::set_bodies`：把“赋值但忘了 mark_dirty”消灭掉

M1.53 留的坑：帧循环里 `scene.bodies = ...` 之后必须记得 `mark_dirty()`，忘一次报告就一直是
旧的“干净”。新增 `Scene::set_bodies(Vec<Body>)` 一次做完两件事；`spaces_demo` 与
`spaces_in_tick` 全改用它，`mark_dirty` 只留给“只动相机”的场景。

### 4. `RenderThread` + 关渲染：验证了，不是“应该没问题”

M1.54 写着这条路径未验证。新增 `tests/render_off_thread.rs`：真实 `RenderThread` 作 backend、
关渲染跑 20 帧——`stats().rendered == 0`、`pending() == 0`、`try_take()` 空、tick 照常 20、
`skipped_frames == 20`；随后打开渲染投两帧，`rendered + dropped == 2`（worker 可能用后一帧替换
pending 的前一帧，所以账要这样记）。

### 5. 复测：旧数字没坏，但有一次离群

同一台 2 vCPU 上重跑 `scene_demo` 三次：稳态 **1.15 / 1.30 / 1.32 ms**、8 场景全 dirty
**8.11 / 10.36 / 27.27 ms**。前两次与 §5.31 记录的 1.16–1.32、8.1–10.7 完全重合，第三次 27 ms
是离群（同一次里单场景 1.35 ms 正常，只有全 dirty 那一档变慢，判断是机器争用），**不记成回归**，
也不改 §5.31 的数字。`spatial_demo` 同理：1k 盒子建网格 + `pairs()` 今天 0.70 + 0.73 ms、
全配对 1.52 ms，比 §5.29 记录的（1.25–1.33 / 1.29–1.36 / 1.33–1.43）整体快一档，结论“1k 盒子
网格不赚”不变（1.43 对 1.52）。

这类绝对值只在“同一台机器、同一时段”内可比，跨会话比较没有意义；比值才是结论。

### Windows 复跑

桌面 `scene_demo`：稳态 **0.974 ms**、8 个场景全 dirty **8.02 ms**、合并单场景 6.18 ms（§5.31 记录 1.02 / 8.39 / 6.77），复测结论一致。

### 验证

- `cargo test --workspace` **286**（`trit-spatial` 30 = 27 + 3 条 push 测试；`trit-swrast`
  16 + **3** 集成 = 原 1 条 + 2 条 `render_off_thread`）、`--features trit-store/sqlite` **291**；
  `fmt`、`clippy --all-targets` 干净。
- 复跑：`cargo test -p trit-spatial sim::`、`cargo test -p trit-swrast --test render_off_thread`、
  `cargo run --release -p trit-check --example scene_demo`。

## 5.37 M1.59：两个 mover 迎面而来，swept 看见的是路径

**结论**：`Sim::step` 在静态响应之前多了一道 body-vs-body 的 swept 宽/窄相位——对每一对用相对
运动求 TOI，把请求在接触时刻截断。§5.36 写死的那个边界（一步内完全对穿、`pushed` 为 0）现在被
真正修掉：测试 `a_full_crossing_inside_one_step_is_not_pushed_back` 改名
`a_full_crossing_inside_one_step_is_stopped`，断言从"它们换了边"翻转成"谁也没过去、间隙 1–2 mm"。

| 400 body / 200 对 / 5 tick / 每步 1 800 mm | 穿过去的对 | 终态重叠 | ns/body/帧 |
| --- | --- | --- | --- |
| 不做 swept（M1.58 行为） | **200 / 200** | 0 | 323–335 |
| swept（M1.59） | **0** | 0 | 761–768 |

2 000 body 的同构场景：323–384 → **755–757 ns/body/帧**，2.0–2.3×，随 body 数持平（窄相位配对
数线性长，宽相位被网格压住）。

### 怎么算的

`sweep_toi_axis`（`sweep_toi` 的带轴版本）：闵可夫斯基和把"扫 a 撞 b"变成"a 的球心沿相对位移去
射 b 的膨胀盒"，slab 法顺带给出穿进的是哪个面。`Sim::step` 因此拆成四段：

1. 每个 mover 记 `prev = body`、`asked = round(v·dt)`、`plan = asked`；
2. `swept_pass`：宽相位拿 `prev ∪ prev+plan` 建网格取候选对，窄相位用 `rel = plan_a − plan_b`
   求 TOI，每个 mover 取最小 t，按比例截断 `plan`（**截断**不是四舍五入，再沿命中轴退 1 mm，
   所以停下时留的是 skin 不是重叠）；
3. 静态 `move_and_slide` 拿 `plan` 走；
4. 步末互压消解保留，降级成兜底——只处理"出生就重叠"和"被别人顶进墙里"。

### 三个必须写下来的判断

- **`t = 0` 有两种意思**。贴着时 TOI 也是 0，那是硬停；已经互相陷进去时也是 0，那个不能停——
  停住等于把重叠永久冻结。用 `prev.overlaps()` 区分：重叠的交给消解，贴着的算挡住。少了这条，
  队列静止后的第一帧就会整体穿进去（第一版就是这么错的）。
- **相对速度为零的对，swept 看到的是"没有相对运动"，不是"没有威胁"**。同速同向的两台车间距不变，
  本来就不会撞；队列压缩靠的是前车停下、后车还在走，所以 `swept_pass` 必须迭代：一趟只传播一个
  链节，默认 3 趟（`with_sweep_passes`）。
- **TOI 量的是直线请求，不是 `move_and_slide` 之后的路**。那条路要等静态响应算完才知道，所以贴墙
  滑动的 body 会被它其实滑得过去的东西挡住——保守，但不循环依赖。

### 一趟只传播一个链节

| 队列（领队静止，i 号 follower 速度 (n+1−i)×8 000 mm/s，20 tick，1 800 mm 上限） | 越过领队 | 最小间隙 | `clamped` |
| --- | --- | --- | --- |
| 8 follower / 3 趟 | 0 | 0 mm | 71 |
| 32 follower / 3 趟 | **1** | **−58 mm** | 296 |
| 32 follower / 32 趟 | 0 | 0 mm | 299 |

32 链在默认预算下会漏一个、并在堆里留 58 mm 重叠：这是"趟数 = 链长"的直接后果，不是另一处
bug。要么按链长给预算，要么接受它多花几帧收敛（后续帧继续 clamp 会把重叠吃掉）。

### 代价与边界

- 400 body 稳态是不做 swept 的 **2.0–2.3×**；2 000 body 仍持平，说明代价跟着"候选对数"而不是
  body 数走。
- 只有停下，没有动量传递：迎面撞上静止 body，静止那个不动、撞的那个停在 skin 外；两个都在动就
  各停在接触位置，不是各让一半速度。推箱子、被挤压加速要另做（真正的顺序冲量）。
- 仍然只轴对齐、没有旋转和斜面法线，也没有子步：一步内被 clamp 之后沿墙滑走的那段不再参与第二次
  swept。
- 2000 个 body 挤在同一个 cell 里会退化成全配对；`with_swept(false)` 是应急开关，也是这张表里
  "M1.58 行为"的来源。

### Windows 复跑

桌面 `swept_demo`：400 body **251 → 491 ns/body/帧**（1.96×），穿越对数 200/200 → 0；队列三行与 Linux 逐字相同（同一份整数计划，没有浮点分叉）。

### 验证

- `cargo test --workspace` **291**（`trit-spatial` 30 → **35**）、`--features trit-store/sqlite`
  **296**；`fmt`、`clippy --all-targets` 干净。
- 复跑：`cargo run --release -p trit-spatial --example swept_demo`
  （`TRIT_SWEPT_N`、`TRIT_SWEPT_TICKS`）。
- 新增测试 8 条：迎面停住、静止体挡人且不动、z 方向错开不挡、关掉 swept 回到旧行为、45° 斜向
  停在被撞的面、出生重叠交给兜底、队列压缩不重叠（含 naive 对照）、`clamped` 计数。改写的 3 条
  在 §5.36 写过名字：对穿、出生重叠、只动一个的那条各归其位。

## 5.38 M1.60：碰到不是终点，动量得传下去

**结论**：位置仍然是硬截断（谁都不重叠，§5.37 那条不倒退），速度上多了一次**沿接触面的完全
非弹性交换**，按质量加权。于是"推"这件事第一次成立：推手撞上箱子，箱子拿到速度往前走，推手
跟着它一起走。

| 120 Hz、每步 1 800 mm、30 tick | 位移 | 稳定速度 | 接触间隙 |
| --- | --- | --- | --- |
| 推手（m=1）→ 箱子（m=1） | **26 100 mm** | 108 000 mm/s（900/步） | 1 mm |
| 推手（m=1）→ 箱子（m=9） | **5 220 mm** | 21 600 mm/s（180/步） | 1 mm |
| 1 推手 + 4 箱，impulses 开 | 链尾 **6 325 mm** | 五分之一速度 | 0 mm |
| 1 推手 + 4 箱，impulses 关（M1.59） | 链尾 **0 mm** | — | 1 mm |

m=9 那一行正好是 m=1 的五分之一（900 → 180），质量比在结果里能对上，不是"大概变慢了"。

### 怎么算的

- **位置**：还是 §5.37 的按比例截断——两边各丢自己那份，所以 1 kg 挡 9 kg 和反过来一样好。
  这一半刻意不看质量，它的职责是"不重叠"，不是"符合动量"。
- **速度**：接触对上算 `common = (m_a·v_a + m_b·v_b) / (m_a + m_b)`，两边法向分量都置成它；
  `mass = 0` 是无限大，由它定 `common`（等于"一堵由 body 装成的墙"）。
- **只在正在接近时交换**：`(v_a − v_b)·sign > 0` 才算。分离的对跳过，这条同时防止同一个接触在
  多次 pass 里被重复交易（第二次 pass 时两边速度已经相等）。
- **静态挡住的轴把速度清零**：这是这一节顺带补的一个真 bug——不补的话，贴在墙上的 body 会一直
  报告它一步也花不出去的速度，下一次推动从假数据开始。M1.56/§5.35 的测试因此改了断言：
  `was_blocked()` 在停稳后是 false（它不再申请移动），位置和零速度才是证据。

### 边界

- **只有法向，没有摩擦**：沿面滑动的分量不受影响，也推不出"侧面被带着走"。
- **没有恢复系数**：全非弹性，撞完不会弹开。要弹性只需把 `common` 换成带 restitution 的公式。
- **静态墙不在配对里**：墙那一端的接触不会在同一 tick 回传给推手，贴墙后速度清零、推手靠后续
  tick 收敛（每 tick 折半），不是一次到位。
- **一步只传 `sweep_passes` 个链节**：4 箱链在默认 3 趟 + 30 tick 下能走通，是因为链节在多个
  tick 里逐段建立，不是一趟传完。
- 没有旋转、没有斜面法线，仍然只轴对齐。

### 代价

200 对（400 body）：impulses 开 **530–540**、关 546 ns/body/帧；400 对（800 body）开 527、关 652。
交换本身在一次乘加的量级，测不出来——**但这一轮绝对值比 §5.37 的 761 低，不能当成"变快了"**：
跨会话的机器状态不同，只有开/关这一对在同一次进程里可比。

### Windows 复跑

桌面 `push_demo`：位移三行与 Linux **逐位相同**（26 100 / 5 220 / 6 325 / 0 mm，整数计划的又一次证据）；200 对 **330 vs 352 ns/body/帧**，同样在噪声里。

### 验证

- `cargo test --workspace` **294**（`trit-spatial` 35 → **38**）、`--features trit-store/sqlite`
  **299**；`fmt`、`clippy --all-targets` 干净。
- 复跑：`cargo run --release -p trit-spatial --example push_demo`
  （`TRIT_PUSH_TICKS`、`TRIT_PUSH_PAIRS`）。
- 新增测试 3 条：推手推走箱子（含"接触间隙 1 mm、箱子下一 tick 才动"）、m=9 只拿五分之一速度、
  关掉 impulses 回到 M1.59 行为；另外把"静止 body 挡人且不动"改成 mass 0 版本，并新增
  `a_pusher_moves_the_body_it_hits` 的反面：默认质量 1 的"静止箱子"现在会被推走，这是行为变更，
  不是回归。

## 5.39 M1.61：把层立起来，而不是再加一个特性

**结论**：这一轮没加物理。做的是把已经长出来的东西切开，并用测试把切法固定住：几何（`trit-spatial`）
只留 AABB / 网格 / 视锥 / 射线 / sweep，动力学（新的 `trit-sim`）拿走 body 表、扫掠响应与动量交换；
渲染器（`trit-swrast`）从此只依赖**契约 + 几何**，不再和求解器共用一张 crate 图；帧循环（`trit-runtime`）
新增状态机，把"这一帧该不该发生"从散落的 bool 变成可检查的迁移表。完整规则见
[`docs/LAYERS.md`](LAYERS.md)。

| 依赖 | 之前 | 现在 |
| --- | --- | --- |
| `trit-swrast` → | `trit-view-adapter`、`trit-spatial`（含 Sim/Slider） | `trit-view-adapter`、`trit-spatial`（纯几何） |
| `trit-sim` → | 不存在 | `trit-spatial` |
| `trit-runtime` → | kernel · latency · view-adapter | 同上（sim / check 只在 dev-dependencies） |
| 检查 | 无 | `crates/trit-runtime/tests/layers.rs` 两条，`cargo test` 即生效 |

### 拆完之后的样子

- `trit-spatial` **13** 个测试（几何 + 空间结构），`trit-sim` **25** 个（响应 + 动量）。合计仍是 38，
  一行逻辑没改：`use crate::{...}` 换成 `use trit_spatial::{...}`，`SKIN_MM` 跟着 `slide.rs` 走。
- 全量 **307**（`--features trit-store/sqlite` **312**）：294 旧 + 6 状态机单元 + 5 状态集成 + 2 分层。
- `trit-runtime` 的 dev-dependencies 才有 `trit-sim` / `trit-check`：出厂链接里没有它们，测试里才把
  逻辑与响应接起来——这正是 `collision_in_tick` 在做的事。

### 状态机的实测

`cargo run --release -p trit-runtime --example state_demo`（120 Hz 固定步、空场景、HashBackend、
每 tick 相机走 25 mm）：

| 阶段 | 帧 | ticks | drawn | skipped | us/帧 |
| --- | --- | --- | --- | --- | --- |
| running | 40 | 40 | 40 | 0 | 0.408 |
| paused | 30 | 0 | 0 | 30 | 0.005 |
| running（恢复 1 帧） | 1 | 1 | 1 | 0 | 0.328 |
| headless | 60 | 60 | 0 | 60 | 0.016 |
| running | 20 | 20 | 20 | 0 | 0.293 |

（同上，一次实测；`us/帧` 抖 ±0.1，计数三列逐位可复现。）

三件事对得上：暂停 30 帧 tick 一个没动、相机 x 停在 1 000 mm；恢复那一帧走 25 mm 而不是补 30 帧；
headless 60 帧零提交但仍然走了 1 500 mm。暂停帧 5 ns —— 一次计数加一次帧号自增，连指针都不轮询。

`Paused → Headless` 被拒绝（`illegal state transition: paused -> headless`）：暂停不是"顺便不渲染"，
两者对世界的承诺不同。`Shutdown` 之后再来一帧返回 `frame refused: the loop is shutdown`，不是静默
`Ok(None)`。

### 更正

- **§5.35–§5.38 里的 `trit_spatial::Sim` / `trit_spatial::move_and_slide` 已经搬家**：现在是
  `trit_sim::Sim`、`trit_sim::move_and_slide`，`SKIN_MM` 同去 `trit-sim`；行为与那几节的数字都不变。
- 对应的复跑命令要加 `-p`：`cargo run --release -p trit-sim --example push_demo`（`swept_demo`、
  `slide_demo` 同）。`spatial_demo` / `sweep_demo` 仍在 `trit-spatial`。

### 还没做的

见 `docs/LAYERS.md` §7：渲染线程仍在 `trit-swrast` 内部（同进程、同步提交，解决的是"别占循环"而不是
进程隔离）；`trit-store` 与引擎同进程；输入还只是轮询契约，没有独立的一层。这些是缺口，不是承诺。

### Windows 复跑

桌面同一个 demo：`ticks` / `drawn` / `skipped` 三列与 Linux 逐位相同（121 / 61 / 90），相机 x 也相同
（3 025 mm）；`Paused` 帧 **0.003 µs**、`Headless` 帧 **0.008 µs**（Linux 0.005 / 0.016）。整数计数跨平台
逐位一致——这一层没有浮点，差异只在微秒列的噪声里。

### 验证

- `cargo test --workspace` **307**、`--features trit-store/sqlite` **312**；`fmt`、`clippy --all-targets`
  干净；`crates/trit-runtime/tests/layers.rs` 在 CI 的 Linux 与 Windows 两趟都跑。
- 新增 `crates/trit-runtime/src/state.rs`（6 个单元测试）、`tests/state_machine.rs`（5 个）、
  `tests/layers.rs`（2 个）、`examples/state_demo.rs`、`docs/LAYERS.md`。

## 5.40 M1.62：输入从渲染后端里分出来

M1.61 之后 `trit-sim` 已经不认识帧了，但输入还挂在渲染器上：想跑一帧就得有一个 `ViewBackend`，想喂一段脚本输入就得实现一个假后端。这一节把输入做成一层。

**结论：能做，代价是一个 crate 加三个入口，`ViewBackend` 契约一个字段没改。**

### 5.40.1 三个入口

| 入口 | 输入从哪来 | 用途 |
| --- | --- | --- |
| `frame_with` / `frame_with_dt` | `backend.drain_input()` + `backend.latest_pointer()` | 真设备，行为与 M1.61 完全一致 |
| `frame_with_input(_dt)` | 调用方直接递一个 `InputFrame` | 回放、网络、测试 |
| `frame_with_source` | `InputSource::poll(host_ns_now())` | 脚本源（`QueueInput`/`NullInput`） |

给了输入，这一帧就**不问后端要**：`drain_input` 与 `latest_pointer` 都不被调用；没给就完全走原路。所以"输入成层"不是把设备通道删掉，而是让它成为一个可替换的来源。

`InputFrame{events, pointer, dropped}` 是值语义的：事件是 `Vec<InputEvent>`，指针是折叠后的一个 `PointerSample`。

### 5.40.2 折叠：1 kHz 喂 120 Hz

`QueueInput` 按时间戳出队，事件按序全给，指针"delta 相加、时间戳取最新"。这样一帧只看见一个样本，`CameraDrive` 的灵敏度不会被帧率放大：

```text
120 帧 × 8 报告/帧 × 0.5 px = 480 px → 10.5600 deg（0.022 deg/px）
实测 10.5597 deg
```

3e-4 度的差是 f32 逐帧累加，不是丢样本：`queue.folded()` 恰好 960 份报告，每帧的 `outcome.sample` 都是 `Some`。

### 5.40.3 实测（`cargo run --release -p trit-runtime --example input_demo`）

120 帧 @120 Hz、固定步 120 Hz、8 报告/帧：

| arm | ticks | steps | events | yaw_deg | 折叠报告 |
| --- | --- | --- | --- | --- | --- |
| queue 1 kHz pointer | 120 | 120 | 0 | 10.5597 | 960 |
| nothing supplied | 120 | 120 | 0 | 0.0000 | 0 |
| 2 keys/frame，2 steps/frame | 120 | 240 | 240 | 0.0000 | 0 |

第三行是关键：每帧 `2 × STEP_NS` 的 dt 跑两个固定步，240 个事件落在 240 个步里，一个不多一个不少——事件进的是"这一帧的第一个步"，而不是每一步都重放。

### 5.40.4 写测试时踩到的两件事

- **设备时间戳必须落在循环的时间轴上**。第一版脚本把样本打在 `f * FRAME_NS`（毫秒级），trace 立刻报 `SampleAfterSubmit { input: 7_291_662, submit: 6_504 }`：一个输入样本不能比它被提交的那一帧更新。这不是测试的毛病，是 marker 顺序检查在正确地拒绝一张假时间表。改成 `rt.host_ns_now()` 打点就对了。
- **`with_fixed_step_hz(60)` 的步长是 16_666_667 ns 而不是 16_666_666**：用 `2 * (1e9/60)` 当帧 dt 只会跑 1 步，因为累加器差 1 ns 不够。想稳定跑两步就用 120 Hz 步长 + `2 * (1e9/120)`。

### 5.40.5 诚实缺口

- `InputSource` 是拉取式，设备线程模型没定；真设备仍走 `drain_input`，`trit-input` 现在服务的是回放/脚本/测试。
- 没有按键重复、IME 组字、多指/触摸、手柄轴，也没有"本帧按下"的边沿查询。
- `dropped` 计数只有 `QueueInput` 在容量不够时增加，运行时目前只把它带过去、不报警。
- 没有录制/回放格式：`InputFrame` 能序列化，但没定 schema，也没写往返测试。

## 5.41 M1.63：输入能写下来，世界归运行时

两件事一起做，因为它们是同一个问题的两端：上一节把输入变成了值，这一节先把值存成文件，再把"世界"从调用方移到循环里。

### 5.41.1 录制格式：给人看的文本

```text
trit-input 1
frame 0 dropped=0 pointer=1200000,0.5,-0.25
event key 7 - -
event text 7 - hello world
frame 8333333
```

`frame <at_ns>` 起一帧（`dropped=` / `pointer=` 可选、顺序无关），`event <kind> <frame_id> <hit|-> <text|->` 往上加事件；`text` 一直到行尾，所以空格不用引号，只有 `\\`、`\n`、`\t` 三个转义，空串写成 `\0`。选文本不选二进制，是因为"这段输入改了哪个键"应该能在 diff 里看见。

`Replay` 实现 `InputSource`：一次 `poll(now_ns)` 交出自上次以来所有到期的帧，折叠规则与设备完全一致（事件按序拼接、delta 相加、时间戳取最新、`dropped` 相加）。

### 5.41.2 往返实测

`cargo test -p trit-runtime --test record_replay`，两条：

| 测试 | 断言 |
| --- | --- |
| `a_text_recording_replays_into_the_same_session` | 60 帧、120 事件、60 个指针样本 → 文本 → 解析：结构体相等；回放（**按回放循环自己的时钟 poll**）120 个事件一个不少，yaw 与原运行差 < 1e-4 |
| `changing_one_recorded_byte_changes_the_replay` | 把记录的 delta 全清零再回放，yaw 必须是 0.0 —— 防"回放其实什么也没读"的假通过 |

不比较 `ticks`/`steps`：回放循环按自己的时钟能跑多快跑多快，直到录制放完，帧数本来就和录制那次不同；该逐位相同的是**输入本身**（事件数与 yaw）。第一版想连 ticks 一起比，结果是把"回放"当成了"重演同一次执行"——那不是这条链能保证的事。

不过这条测试在 Windows 上第一次跑就红了：`Trace(SampleAfterSubmit { input: 139_500, submit: 37_500 })`。原因是回放的时间戳属于**录制那台机器的轴**——录制进程已经跑了 139 µs，而回放进程才 37 µs，于是"输入比提交它的帧还新"。这不是测试的毛病，是回放语义缺了一条：`Replay` 现在在第一个到期帧上定一个偏移（`loop_ns − recorded_ns`），之后交出的每个样本都按这个偏移平移，**录制内部的间隔保留，绝对时间归回放的循环**；样本还会被钳到交付它的那次 poll，因为回放可能跑得比录制时的墙钟快。

修完仍红了一次，原因更基础：测试拿**录制里的时间戳**去 poll 回放（`replay.poll(at_i)`），那些时刻属于另一台进程的轴，永远大于本进程的 submit marker。正解不是再改 `Replay`，而是改用法——**回放必须用正在播放的循环的时钟 poll**（`rt.host_ns_now()`），录制按自己的节奏放出来。测试因此不再比 ticks，只比"事件一个不少 + yaw 差 < 1e-4"。Linux 上恰好顺序对所以先绿，两次都是跨平台才暴露。

另外 8 条单元测试在 `trit-input` 里：字段往返、二次写出字节稳定、坏 header 带行号、"回放从第一次 poll 开始"、掉帧时折叠、时间戳重定基、样本不新于交付它的那次 poll、`dropped` 累加。

### 5.41.3 世界归运行时（`trit-world`，L2）

之前每个 demo 自己拿着 body 表、自己 `Sim::step`、自己重建网格，再把手搓的实例列表交给循环。`World` 把这件事移到 L2：

- **zone 就是场景**：每 zone 自己的 statics、bodies、grid，zone 之间互不可见，id 由调用方给、按需创建。
- **网格每 tick 重建**，不做增量修补：一个过期的宽相位是"看起来像物理 bug"的错误答案，重建的代价是可测的。
- **它不知道帧是什么**：没有快照、没有绘制实例、没有时钟；`tick(dt_ns)` 进，`Body` 出。
- 运行时的 `frame_owned` / `frame_owned_dt` / `advance_owned_dt` 每固定步 tick 一次世界，并按 body 生成实例；`frame_owned` 不存在的世界返回 `RuntimeError::NoWorld`，不是画一个空场景。

`Body` 里同时存 `center_mm` 与 `prev_center_mm`：交给渲染器的是这一对，插值由渲染器做，延迟正好一帧——这是刻意的，不是漏了同步。

### 5.41.4 实测（`cargo run --release -p trit-runtime --example world_demo`）

| 形状 | tick 均值 | 最差 | 说明 |
| --- | --- | --- | --- |
| 8 zone × 16 body = 128 | 115–128 µs | 222–809 µs | 默认 |
| 1 zone × 128 body = 128 | 139 µs | 186 µs | 和 8 zone 打平：zone 数量不是成本 |
| 8 zone × 4 body = 32 | 21 µs | 69 µs | 体数才是成本，约 0.9 µs/body/tick |

循环侧（同一 demo）：120 帧 @120 Hz → 120 步、world ticks 720（600 次无头 tick + 120 帧）、submits 120；暂停 30 帧后 world ticks **仍是 720**、grid rebuilds 5 760（= 720 × 8 zone）、skipped 30。也就是说"暂停时世界不动"是结构保证，不是约定。

### 5.41.5 这一节新抓到的两个 bug

- **静态体只进了 zone 列表，没进求解器**：`add_static` 忘了给 `sim.space_mut(...)` 也塞一份，结果墙测试里 body 直接穿过去跑到 3 400 mm。修好后停在 699 mm（700 − `SKIN_MM` = 1）。测试叫 `a_wall_stops_a_body_and_the_solver_reports_it`。
- **body id 是 zone 内的**：一开始每 zone 都从 1 开始编号，8 个 zone 一起画时 id 全撞。改成 world 全局自增，并加了一条"实例 id 去重后仍是 128 个"的断言。

### 5.41.6 诚实缺口

- **网格每 tick 全量重建**：128 体 115 µs 里有一半是这件事；真正的引擎会做睡眠体、脏区增量，这里没做。
- **只有盒子**：没有球、胶囊、凸包、三角网格；`Body` 只有半长和中心。
- **单线程**：8 个 zone 串行 tick；要并行得先给 `Sim` 分片，没做。
- **没有 zone 流式加载**：zone 按需创建，但不会卸载，也没有"离相机太远就休眠"。
- **录制格式没有版本迁移**：`trit-input 1` 之外没有 reader，改格式就是改断点。
- **世界与渲染仍是同进程**：`trit-world` 只保证"渲染器看不到 body"，不保证"渲染器在另一个进程"。

## 5.42 M1.64：体检接上循环拥有的世界

`trit-check` 从 M1.50 起就只认一份 `&[Body]`，而 M1.63 之后 body 表只存在于 `trit-world::World` 里。这一节把两者接上——但**不是**让 `Runtime` 依赖 `trit-check`：那会把 `runtime → check → spatial` 变成帧循环的一部分，分层表当场破。方向只能是 check 认识 world，调用方在帧后调一次。

### 5.42.1 桥的形状（`crates/trit-check/src/owned.rs`）

- `bodies_of(&World) -> Vec<Body>`：按 zone 顺序把世界体翻译成检查体，`zone.id()` 直接当 `space`。
- `check_world(&World, Option<&Camera>, &CheckConfig) -> Report`：adapter + 原有 `check`，一行接上，不改七项判定的任何一行。
- **单向**：没有"把检查结果写回世界"的 API。检查器观察，不参与求解。
- 不给 `Runtime` 加 `check()` 方法：分层表里 `runtime` 的允许依赖是 `kernel·latency·view-adapter·input·world`，`trit-check` 不在其中，且不该在。

### 5.42.2 两处必须写在纸上的不精确

1. **`trit-check::Body` 是立方体，世界体是三轴半长**。adapter 取三轴最小半长——薄板被当成"能塞进去的那个立方体"，方向是**低报**重叠而不是凭空造一个。测试 `a_thin_slab_is_checked_as_the_cube_that_fits_inside_it` 把这个行为钉住，改它会红。（M1.103 已改：`Body` 保留三轴半长，测试改为 `a_thin_slab_keeps_all_three_half_extents`，见 §5.81。）
2. **zone id 就是 space**。两个 zone 在同一坐标上不会被当成互穿，而是记进 `cross_space_pairs`——这是 M1.53 多场景语义的直接延续，不是这一层的新规则。

### 5.42.3 实测（`cargo run --release -p trit-runtime --example world_health_demo`）

4 zone × 8 body = 32 体，250 mm 间距（相邻体共享网格格，宽相位真的会访问配对），120 帧每帧体检一次：

| 项 | 数字 |
| --- | --- |
| 干净跑 | `clean over 120 frames`，每帧 20 次配对（合计 2 400），跨空间跳过 46 080 |
| 注入重叠（两体 150 mm、半长 100） | 1 条 `interpenetration`，深度 **50 mm** |
| 注入速度（100 m/s、16.7 ms 一步） | 1 条 `tunneling`，**833 mm** |
| `check_world` 本身（35 体） | Linux **41–74 µs/帧**：0 配对时 41，20 配对/帧时 74（adapter 每帧分配一个 `Vec`，占大头）；Windows 36.4 µs |

demo 里每个缺陷都 `assert`，干净档也 `assert!(health.is_clean())`。Windows 复跑同结构：`2400 pair tests`、50 mm、833 mm、36.4 µs，缺陷读数逐位相同（深度是整数毫米算术）。

### 5.42.4 这一节撞出来的两件"看起来像 bug、其实不是"

- **tick 之后再查，看不到重叠**：求解器在同一个 step 里已经把重叠推开了（第一次跑注入重叠时读数是 0 条互穿、却多了 1 条 `sunk`——被推开的那一方沉进了地面 85 mm）。所以 demo 的注入重叠**在 tick 之前查**；体检接在帧后，本来看到的就是"修好之后的世界"，想抓"谁造成了重叠"得查 tick 前或看 `pushed` 计数。
- **`pair tests` 可以是 0 而体检仍在跑**：32 体排成 400 mm 间距、半长 100 时，任意两体都不共享 200 mm 的网格格，宽相位一次配对也不访问——`Health` 的 `0 pair tests` 只说明"没有候选对"，逐体的 `sunk`/`floating`/`tunneling` 照跑。demo 因此把间距改成 250 mm，让这个数字有内容。

### 5.42.5 缺口

- **每帧一个 `Vec`**：`bodies_of` 全量分配，没有复用的缓冲；74 µs 里至少一半是它。
- **立方体近似**：见 §5.42.2，薄板/长条会低报。（M1.103 已补：检查体保留三轴半长，见 §5.81。）
- **没有 tick 前的入口**：想抓"求解器修之前"的状态，目前只能自己在 `world_mut()` 前手动调一次，没有 `pre_tick` 钩子。
- **检查不进渲染线程**：`check_world` 跑在调用方线程，帧后的几十 µs 算在循环账上；要藏起来得给它一个自己的线程，没做。


## 5.43 M1.65：体检该怎么做才不贵——先修门槛，再加看门狗

M1.64 的全量体检是 35 体 41–74 µs、131 体 **395 µs**。继续往下有两条明显的路：把 adapter 的 `Vec` 换掉，或者把体检扔到自己的线程。两条都不对——前者省的只是 0.4 µs 的分配，后者要复制一份快照、报告晚一帧，为几十微秒加一个线程不划算。真正的问题是**体检自己在做无用功**，以及**它的宽相位门槛错了 30 倍**。

### 5.43.1 门槛：24 是错的，实测交叉点在 ~700

`grid_min_bodies` 默认 24，来自 M1.51 的"网格 vs 全配对"微基准——但那一节自己写着"一千个盒子时网格是**不赚**的（2.6 ms 对 1.4 ms）"，门槛却定在 24，前后矛盾。M1.65 把两条路都强制跑一遍（250 mm 间距的立方体行、半长 100，Linux 2 vCPU，`check()` 单次）：

| 体数 | 网格路径 | 双循环 | 比值 |
| --- | --- | --- | --- |
| 24 | **39.5 µs** | 0.96 µs | 41× |
| 32 | 48.2 | 1.79 | 27× |
| 64 | 112.8 | 6.50 | 17× |
| 128 | 197.2 | 26.2 | 7.5× |
| 256 | 422.4 | 97.4 | 4.3× |
| 512 | 859.5 | 436.4 | 2.0× |
| 768 | 1 256.0 | 1 129.4 | 1.1× |
| 1 024 | **1 538.9** | 2 130.6 | 0.72× |

结论：**24–512 体的场景，网格路径比双循环慢 2–41 倍**；交叉点在 700 上下（本形状）。默认因此改成 **768**。这不是"调参"，是修正一个与自身证据相反的默认值——体检在小场景里多付了 30 倍的钱，而小场景正是帧后体检的常态。

改完后同一 demo：35 体的全量体检 **59.7 → 1.6 µs**，131 体 **394.9 → 14.2 µs**（28×）。

### 5.43.2 看门狗：一帧一区，scratch 复用

门槛修好后，全量体检已经不贵；但"每帧全量"在千体以上仍会回到毫秒级，而且它每次都要重建一份体表。`Checker` 换的是形状，不是常数：

- `observe(&World, …)` — 全量审计，保留给测试和手动审计。
- `observe_next(&World, …)` — 只查**下一个 zone**，游标轮转；`z` 个 zone 连续调用覆盖全世界，一个缺陷最迟在它那一区的回合被看到（≤ 一个循环）。
- **scratch 复用**：体表 `Vec` 归 checker 所有，稳态不再每帧分配；`scratch_capacity()` 公开，demo 断言 600 次调用后容量不变。
- **相机只在循环的第一区查**：相机不属于任何 zone，每区都查会把一条 `camera-low` 乘成 `z` 条。
- `Health` 照旧累计；`zone_checks()` / `full_sweeps()` / `cycles()` 把"查了多少"和"覆盖了几遍"分开。

### 5.43.3 实测（`--example world_health_demo`，Linux）

| 形状 | 全量体检 | 看门狗（逐区） | 倍率 | 缺陷检出 |
| --- | --- | --- | --- | --- |
| 4 zone × 8 体（35 体含缺陷） | 1.56 µs（adapter 0.12 + checks 1.43） | 0.24 µs 均值 / 1.01 最差 | 6.6× | 第 3 回合（共 4） |
| 8 zone × 16 体（131 体） | 14.19 µs（adapter 0.44 + checks 13.75） | 0.59 µs 均值 / 5.35 最差 | 24.2× | 第 7 回合（共 8） |

`TRIT_WORLD_ZONES` / `TRIT_WORLD_PER_ZONE` 控制形状；demo 同时断言 `zone_checks == 601`、`cycles == 150`、scratch 容量不变。Windows 复跑：35 体全量 **1.14 µs**、看门狗 0.21 µs 均值 / 0.70 最差（5.4×），缺陷仍第 3 回合、深度 50 mm。

### 5.43.4 更正与缺口

- **更正 §5.29 / §5.51（M1.51）**："`trit-check` 的阈值因此定在 24 个实体"是错的，且与同节的 1 000 体数据矛盾；M1.65 实测交叉点 ~700，默认改为 768。
- **更正 M1.64 的 41–74 µs / 395 µs**：那是门槛错误下的数字，不是体检的固有成本；修正后 35 体 1.6 µs、131 体 14.2 µs。
- **看门狗是采样，不是证明**：一个只活一帧的重叠，如果发生在它那一区没被轮到的帧，就会漏。要"每帧都证明"只能全量，或者让求解器把 `StepStats::pushed` 当第一证人（已在 sim 里计数，还没接到体检的报告里）。
- **checker 仍每次新建 `Report`**（通常 0 条 finding，小分配）；`Grid` 也是每次新建——门槛 768 之后，小场景根本不建网格。
- **没有后台线程**：逐区体检已经便宜到不值得为它加线程；千体以上的全量审计才需要，等真出现那个形状再说。
- **`pair tests` 的数会变**：门槛改回双循环后，同一 demo 的干净跑从 20 对/帧变成 **112 对/帧**（一个 zone 里 8 个体两两都测），`cross-space skipped` 仍是 384/帧——数变了，语义没变；§5.42 里的 2 400 是网格路径下的旧值。


## 5.44 M1.66：让"干净"有歧义可查——Gate，以及它抓出的解算器振荡

### 5.44.1 问题：零重叠可以是两件完全不同的事

M1.65 的体检只会说"有没有重叠"。可一个世界每帧都以零重叠结束，可能因为**什么都没发生**，也可能因为**求解器在 tick 内把错误悄悄推开了**——后者在账上更危险：位置看起来合法，代价（谁被推了、推了多远）没人记。`StepStats` 里其实一直有 `pushed` / `pushed_mm`，但从没和几何对上过。

M1.66 加的 `trit_check::Gate` 就是这张对账单：`observe(&World, &WorldStats)`，每 tick 一次，四态。

| 判定 | 几何 | 求解器 | 含义 |
| --- | --- | --- | --- |
| `clean` | 无重叠 | 没推 | 什么都没发生 |
| `resolved` | 无重叠 | 推了 | 干净，但是求解器挣来的 |
| `residual` | 有重叠 | 推了 | 推了还没推开——**失败** |
| `unexplained` | 有重叠 | 没推 | 叠着却没人认账——**失败** |

`Gate` 自己累计 `ticks` / `resolved` / `residual` / `unexplained` / `worst_residual_mm` / `worst_unexplained_mm`，`is_ok()` 要求后两类**一次都没出现过**——它是 CI 闸门，不是快照。体表 `Vec` 复用，`scratch_capacity()` 可以断言不增长。

### 5.44.2 这一步撞出的两个真问题

拿 10 个半长 100、初生即互叠（间距 10 mm）的体做探针，一次 tick 一步：

1. **`pushed_mm` 一直是 0**：`resolve_pushes` 只把墙夹持的毫米计入 `pushed_mm`，体对之间的分离从不记账。于是 10 体堆报 `pushed = 10, pushed_mm = 0`——计数说推了，毫米说没推。
2. **逐对施力会振荡，堆永不收敛**：原实现（Gauss-Seidel）每找到一对就立刻改两个体的位置，后面的对会把前面的成果推翻。10 个初生重叠的体，6 tick 后仍残留 99 mm；`passes=16` 也卡在 **4 mm**，永远 `resolved` 却永远不干净；n=3/4 甚至每 tick 都报"推了"（推完又叠回去）。

修复两件：`resolve_pushes` 改成 **Jacobi**——整轮把位移累积到 `delta`，一轮结束才一次性施加；`step` 把累积位移加进 `stats.pushed_mm`，语义从"墙夹持毫米"变成"本步实际施加的去穿透毫米"。

### 5.44.3 收敛：Jacobi + 默认 16 轮

同一条 10 体堆（间距 10 mm，半长 100，`passes = 16`），每 tick 后的 Gate 序列：

```
r23 r11 r5 r3 R R C C C C C C ...
```

第 4 tick 残差归零，第 7 tick 起完全 `clean` 且不再推。n=8 是 `r12 r4 R R`，n=2/3/4 一轮就 `R C C C`。

代价是每步需要更多轮才清零：同一段"队列撞停"场景（4 体，步末不允许任何重叠），默认轮数 vs 步末最大残差：

| `push_passes` | 2 | 4 | 8 | 16 | 32 |
| --- | --- | --- | --- | --- | --- |
| 逐对施力（旧） | 0（但堆会振荡） | — | — | 堆仍 4 mm | — |
| Jacobi，关闭 swept | 25 mm | 6 mm | 1 mm | **0** | 0 |
| Jacobi，开启 swept | 0 | 0 | 0 | 0 | 0 |

所以默认 `push_passes` 从 2 提到 **16**：不是"更贵"，而是 2 轮的 Jacobi 只完成一半的扩散。没有重叠时第一轮就 `break`，只付一次宽相位——128 体（8 zone × 16）实测 **122.4 µs（passes 2） vs 119.2 µs（passes 16）**，差别在噪声里。

### 5.44.4 实测（`--example world_health_demo`，Linux 2 vCPU）

| 形状 | Gate 每 tick | 同一份 check | 备注 |
| --- | --- | --- | --- |
| 4 zone × 8 体（37 体） | **1.68 µs** | 1.51 µs | 1.2×，全量体检 |
| 8 zone × 16 体（133 体） | **12.97 µs** | 11–14 µs | 1.1× |

demo 里断言的东西：12 tick 的序列逐 tick 分类（2 resolved / 4 residual / 6 clean，`unexplained = 0`）；把 `with_push_passes(0)` 打开关掉分离，同一个 50 mm 重叠立刻变 `Unexplained { pairs: 1, depth_mm: 50 }`；Gate 的 scratch 容量在重复调用后不变。

Windows 复跑（同一 demo）：37 体 Gate **1.11 µs/tick**、同一份 check 1.01 µs（1.1×），10 体堆的序列逐 tick 相同（`r23 r11 r5 r3 R R C …`）——整数毫米算术，跨平台应逐位一致，这里也确实一致。

### 5.44.5 更正与缺口

- **更正 §5.43.4 的最后一条**："让求解器把 `StepStats::pushed` 当第一证人（已在 sim 里计数，还没接到体检的报告里）"——M1.66 接上了，就是 `Gate`；而且接上第一件事就发现那个计数本身是错的（见 §5.44.2）。
- **更正 M1.56 / §5.33 以来的解算器行为**：逐对立刻施加位移（Gauss-Seidel）在链式/堆叠重叠上会振荡，`passes` 再多也不收敛；M1.66 起改为 Jacobi。旧节里"mover 步末重叠消解"的结论仍然成立（队列场景两种算法都不重叠），但"多给几轮就能推开"是错的。
- **`pushed_mm` 语义变更**：以前只算墙夹持，现在算本步施加的总去穿透毫米（体对分离 + 墙夹持）。`Mover::last().pushed_mm` 只保留墙夹持那部分，`StepStats::pushed_mm` 才是总数——两个字段不再同义，读的时候看清是哪一个。
- **Gate 是历史，不是快照**：一个出生即重叠的堆会在头几 tick 记下 `residual`，之后即使全 `clean`，`is_ok()` 仍为 false。这是闸门该有的行为（一次失败就是失败），但别拿它当"当前世界健康"的读数——那是 `Checker`。
- **Gate 每 tick 全量体检**：1.1–1.2× 单次 check 的开销，只适合 CI/调试；线上仍用 `Checker::observe_next` 轮转。
- **n=10 的堆仍要 4 tick 才收敛**：Jacobi 的扩散速度与链长成正比。再压下去要么提高默认轮数（16 已经够），要么加松弛因子——没有证据需要，先记着。
- **仍是立方体近似**：Gate 的深度上限受 `Body` 单一半长限制，与 §5.42.2 同一个缺口。（M1.103 已补：Gate 的检查体也保留三轴半长，见 §5.81。）

## 5.45 M1.67：体检器不该接别人递来的账本

### 5.45.1 问题：`observe(world, stats)` 无法证明两个参数属于同一 tick

M1.66 的 `Gate::observe` 要调用方把 `world.tick(..)` 的返回值再递回来。这个签名在 demo 里没问题，在引擎里是个坑：谁都可以把上一 tick 的 `WorldStats` 传进来，Gate 没有任何办法发现。判定结果会错，而且错得很安静——账本和几何对不上，`resolved` / `unexplained` 的结论就是假的。

### 5.45.2 形状：账本由世界自己出，观测量由 Gate 自己数

- `Gate::observe(&mut self, &World) -> Option<GateVerdict>`：stats 从 `World::last_stats()` 读，tick 号从 `World::ticks()` 读。没有 stats（世界还没 tick）返回 `None`；同一个 tick 再调一次也返回 `None`，不重复计数。
- `Gate::judge(&mut self, &World, &WorldStats)`：保留给**真正刚 tick 完、手里就握着那次返回值**的循环；文档里写明它是逃生口，不是默认入口。
- **跳过的 tick 会记账**：两次观察之间世界前进了 `n` 个 tick，`skipped += n - 1`。`is_ok()` 现在要求 `residual == 0 && unexplained == 0 && skipped == 0`——一个没看全每一 tick 的闸门不能宣布通过；`summary()` 把 skipped 一起打出来。
- Gate 在运行中途创建时不追溯历史：第一次观察只记下当前 tick，`skipped` 从 0 开始。

### 5.45.3 区归属：`residual` / `unexplained` 现在说得出是哪个 zone

`GateVerdict::Residual` 与 `Unexplained` 新增 `zone: Option<u64>`，`Gate` 另记 `worst_residual_zone()` / `worst_unexplained_zone()`。映射方式是把 finding 的 body id 在 Gate 自己的体表里查回 zone——世界发的 id 全局唯一，所以这一查是准的；`judge` 如果被喂了跨空间重复 id 的手工体表，会取第一个匹配，文档里写明了这个前提。

### 5.45.4 实测（`--example world_health_demo`，Linux 2 vCPU）

- 12 tick 每 tick `observe`：序列不变（`r23 r11 r5 r3 R R C C…`），`skipped = 0`。
- 接着连跑 3 tick 只观察 1 次：`skipped = 2`，`is_ok()` 立刻为 false——闸门红着，而不是把两次漏看当作没发生。
- 区归属：10 体堆全在 zone 1，报 `23 mm in zone 1`；关掉分离的 50 mm 重叠同样报 `zone 1`。
- 成本：`judge` 37 体 **1.77–1.85 µs/tick**（同一份 check 的 1.1×）；`observe` 只多两次比较和一次 tick 号读取，量不出来。

Windows 复跑：37 体 `judge` **1.17 µs/tick**（1.1×），12 tick 的序列、`skipped = 2` 与 `zone 1` 的读数逐项相同——整数毫米算术，跨平台一致。

### 5.45.5 更正与缺口

- **更正 §5.44 的签名**：`observe(&World, &WorldStats)` 已拆成 `observe(&World)`（推荐）与 `judge(&World, &WorldStats)`（逃生口）。§5.44 的四态表、序列和成本仍然有效，改的只是入口。
- **跳过的 tick 不能补判**：Gate 只记 `skipped`，没有能力回头重放；要"每一 tick 都证明"只能每一 tick 真的调 `observe`。
- **仍是一次全量 check**：`observe` 判全世界所有 zone，不做逐区 verdict；区归属只标出最深的那一条，不是每区一份报告。千体以上仍应使用 `Checker::observe_next`。
- **`judge` 仍可被喂错**：这是有意保留的逃生口，签名本身不防呆；默认路径（`observe`）防住了。

## 5.46 M1.68：逐区判定——账本要按区对，顺带把体检变便宜

### 5.46.1 问题：一个全球 `pushed` 说不清是哪个区推的

M1.66/67 的 Gate 一次 `check` 全世界，`pushed` 用的是 `StepStats` 的全球汇总。两个 zone 同时有情况时结论会错得很难查：

- zone A 的求解器推了，zone B 叠着没推 → 全球 `pushed > 0`，Gate 报 `residual`（标签对，但会把 B 的问题算成"推了没推开"）；
- zone A 叠着、zone B 推了，同样报 `residual`，可 A 其实一次都没被推过，应该是 `unexplained`。
- 更常见的是：想知道"8 个区里哪个区在抖"，只有一个 `worst ... zone` 的 max，没有每区一份。

### 5.46.2 形状：每区一份账本，每区一次 check

- `trit_sim::SpaceSim` 记住自己最后一步的 `SpaceStats`（`last()`）；`Sim::step` 照旧汇总 `StepStats`，但汇总不再是唯一出口。
- `trit_world::World::zone_solve(zone) -> Option<ZoneSolve>`，`ZoneSolve { pushed, pushed_mm }`。**`ZoneSolve` 定义在 `trit-world`**，所以 `trit-check` 不需要认识 `trit-sim`——层表仍是 `check → spatial · world`。
- `Gate::judge(&World)` 改为逐 zone：`push_zone` → `check` → 用**本区**的 `zone_solve` 判四态 → 存进 `ZoneGate { zone, verdict }`。`zones()` 给出这一 tick 每区的判定，`dirty_zones()` 数其中不干净的。
- 世界整体 verdict = **最坏的区**：`unexplained > residual > resolved > clean`，同类比深度；`residual` / `unexplained` 里的 `zone` 就是那个区。`residual()` / `unexplained()` 仍按 **tick** 计数（一个 tick 里多个脏区也只算一次），不是按区累加。

这轮把 `judge` 的签名从 `judge(&World, &WorldStats)` 改成 `judge(&World)`——账本现在按区从世界里取，全球 `WorldStats` 在 Gate 里已经没有用途。**这是对 §5.45 的明确更正**，`observe(&World)` 不变。

### 5.46.3 意外收获：逐区 check 比整世界 check 便宜

8 zone × 16 体（133 体）的 Gate：

| 版本 | 每 tick | 相对同一份全量 check |
| --- | --- | --- |
| M1.66/67（全世界一次 check） | **12.97 µs** | 1.1× |
| M1.68（逐区 check） | **4.73 µs** | 0.3× |

原因不是算法变快，而是宽相位不再生成跨区对：整世界 133 体的双循环要过 8 700 对，8 个 16 体区各过 120 对，合计 960 对。37 体的 4 zone 形状同样从 1.58 → **0.96 µs**。单区世界不会变便宜（等价于一次 check），而"一个 zone 塞一千体"也照样贵——省钱来自 zone 划分，不是来自 Gate。

### 5.46.4 实测（`--example world_health_demo`，Linux 2 vCPU）

新增第 7 相位，两个 zone：zone 1 两个体重叠 50 mm（一轮就被推开），zone 2 十个体初生互叠（一轮后仍残留 23 mm）：

```
  zone 1: resolved
  zone 2: residual, 23 mm left
per-zone gate: overall residual in zone 2, 1 zone(s) dirty
```

断言：`zones()[0] == Resolved`、`zones()[1] == Residual`、整体落在 zone 2、`dirty_zones() == 1`、`residual() == 1`（一个 tick 只计一次）。

Windows 复跑：37 体 Gate **0.79 µs**（0.8× 同一份 check）、133 体 **3.28 µs**（0.2×），区归属与计数逐项相同。

### 5.46.5 更正与缺口

- **更正 §5.45.2 / §5.45.5**：`judge(&World, &WorldStats)` 已改为 `judge(&World)`；§5.45 的"逃生口"论述仍成立（只是不再需要递 stats），`observe` 的 skipped 语义不变。
- **`zone_solve` 只有两个字段**：`pushed` 与 `pushed_mm`。判定只用 `pushed > 0`；`pushed_mm` 目前只是账本，没有参与"推得够不够"的判断。
- **同区多个缺陷只报最深的一条**：`pairs` 数是该区所有互穿 finding，`depth_mm` 是最大值；没有逐对清单。
- **跨区仍不比较**：zone 是独立空间（§5.42），两个 zone 坐标重合也不会被判互穿——这是 `trit-check::scene::World`（M1.53）的职责，不是 Gate 的。
- **`zones()` 是最后一次 judge 的快照**：`observe` 跳过 tick 时不会更新，读它之前先看 `skipped`。

### 5.47. 一个开关，三种体检（M1.69）

#### 5.47.1 问题：三个入口，调用方得自己记住

到 M1.68 为止，`trit-check` 有三种"看世界"的方式，各有各的入口：

- `Checker::observe` —— 每帧全量；
- `Checker::observe_next` —— 每帧一个区，游标轮转；
- `Gate::observe` —— 每 tick 一次，逐区读求解器账本。

三者的前置条件、覆盖周期、能回答的问题都不一样，但选择它们的地方在调用方：demo 里就是三段手写代码。选错不会报错，只会看到不一样的东西——拿 `Gate` 在 tick 之前调，得到 `None`；拿 `observe_next` 当全量用，一个区要等一轮才被看见。策略散在调用方，等于没有策略。

#### 5.47.2 形状：`Inspector` 收口，模式只是开关

- `InspectionMode { Audit, Rotate, Gate }`；`Inspector::new(config)` 默认 `Audit`，另有 `with_mode` 与 `set_mode`。
- 每帧一次 `frame(&World, Option<&Camera>) -> FrameInspection`：
  `FrameInspection { mode, zone, report: Option<&Report>, gate: Option<GateVerdict> }`。`report` 借的是 checker 自己那份，不复制、不分配；`findings()` 与 `is_clean()` 是两个便捷判断。
- **切进 `Gate` 时重建 gate**：gate 的 `skipped` 按"它看见的 tick"计，别的模式里过去的帧不是 tick，原样带过来只会制造假的 skipped。切出去时保留上一份 gate，`Inspector::gate()` 仍可读。
- 门面**不合并语义**：`Audit` / `Rotate` 仍走 `Checker`（相机只在 rotate 的 cycle 首帧查），`Gate` 仍不看相机、只判互穿 + 本区账本。

#### 5.47.3 三种策略本来就不等价

| 模式 | 一帧看什么 | 完整覆盖 | 能回答"求解器修过吗" | 相机 |
| --- | --- | --- | --- | --- |
| `Audit` | 全世界 | 1 帧 | 否 | 每帧 |
| `Rotate` | 一个区 | z 帧 | 否 | 每轮一次 |
| `Gate` | 一个 tick 的全部区 | 1 tick | 是 | 不看 |

把三者塞进同一个返回类型，是为了让"换策略"只改一个枚举；不是为了假装它们等价。上表就是调用方换模式时接受的交易。

#### 5.47.4 实测（`--example world_health_demo` 第 8 相位）

4 个 zone、每区 2 体，zone 1 与 zone 3 各叠 50 mm：

```
inspector audit: 2 findings in one frame over 4 zones
inspector rotate turn: zone Some(1), 1 findings
inspector rotate turn: zone Some(3), 1 findings
inspector rotate: 4 zones covered in 4 frames, 2 dirty turn(s)
inspector gate: unexplained in zone Some(2), gate skipped 0
```

断言：`audit.findings() == 2`（两个脏区一次看见）；rotate 4 帧的 `zone` 依次为 0/1/2/3、只有两个 turn 有 finding、`cycles() == 1`；gate 跑在 `push_passes = 0` 的两体世界上（叠着推不动），报 `unexplained in zone 2`，且切进 gate 后只经过 1 个 tick，`skipped == 0`。Windows 复跑第 8 相位，四行输出与断言逐项相同。

#### 5.47.5 缺口

- `FrameInspection::report` 是借用，不能跨帧持有；要留存得自己 clone。
- `Gate` 模式不看相机：相机体检只在 `Audit` / `Rotate` 里发生。
- 切进 `Gate` 会丢掉之前的 gate 计数；`Checker::health` 里的审计历史与 gate 历史仍是两本账。
- 没有自动降级（例如 rotate 发现脏区后对该区加审）；模式仍是人选的，只是入口收成了一个。

### 5.48. 触发器：世界告诉游戏谁进了哪个区（M1.70）

#### 5.48.1 问题：几何体检不是游戏事件

`trit-check` 能说“这两个 body 叠了 50 mm”，但游戏要的是“谁进了检查点、谁离开了伤害区、门什么时候该开”。这类问题不该由游戏每帧自己遍历所有 body 的包围盒——那是把空间查询又写一遍，而且每个游戏都会写错一次。

#### 5.48.2 形状：非实心体积 + 两相位差分

- `trit-world::Trigger { id, zone, aabb }`：**不进求解器**、不是静态体、不阻挡任何东西。`World::add_trigger(zone, aabb) -> u64`，`remove_trigger`，`triggers()` / `trigger(id)`。
- `World::tick` 在重建 zone 网格之后，对每个 trigger 用 `zone.grid.query(trigger.aabb)` 取附近的 body，再做严格重叠判定，与上一 tick 的 inside 集合求差：新进去的报 `Enter`，出去的报 `Exit`。只报变化，不报“还在里面”。
- `trigger_bodies(id)` 给出这一 tick 之后的 inside 集合（按 body id 排序）；`trigger_events()` 给出最近一次 tick 的 [`TriggerEvent`]，**读取不清空**——没有 tick 的帧保留上一 tick 的事件，读两次看到同一份。
- 顺序是确定的：trigger 创建顺序，先 Exit 后 Enter，同一类里 body id 升序。宽相位用的 `zone.grid` 是每 tick 已重建的 body 网格，所以一个 trigger 只付附近 body 的钱，不是全 zone。
- 严格重叠：body 正好贴在 trigger 边界上算**外面**。`Body` 被 `despawn` 时，下一 tick 自然产生 `Exit`；`remove_trigger` 则不产生 exit（调用方主动拆了体积，不该再收到它的事件）。

#### 5.48.3 为什么没有 `Stay`

每 tick 给每个仍在里面的 body 发一条 `Stay`，事件量会随“体积里的人数 × 帧率”增长，而信息量为零——`trigger_bodies` 已经给出当前集合。`Enter` / `Exit` 是状态变化，集合是状态本身；要 `Stay` 的游戏拿集合自己判。这是有意的取舍，不是漏了。

#### 5.48.4 实测（`--example trigger_demo`）

一个 trigger 跨 `[-100, 100]`，body 从 `-200` 出发、每 100 ms tick 走 100 mm：

```
trigger 1 on body 1: 100 mm per tick
  tick 1: body 1 entered trigger 1
  tick 1: inside [1], x = -100
  tick 2: inside [1], x = 0
  tick 3: inside [1], x = 100
  tick 4: body 1 left trigger 1
  tick 4: inside [], x = 200
  tick 5: inside [], x = 300
```

断言：`(enters, exits) == (1, 1)`，第 5 tick 后 inside 为空。6 条测试覆盖：进出各一次、边界算外面、两个 body 按 id 排序、`despawn` 产生 exit、跨 zone 不可见、`remove_trigger` 后无事件。

#### 5.48.5 缺口

- 只有轴对齐盒；没有球、胶囊、多边形。
- 没有 layer / mask / 只测某类 body 的过滤，所有 body 一视同仁。
- 不检测静态体（静态体是关卡，不是演员）。
- 每个 trigger 每 tick 一次 `query`，返回 `Vec` 会分配；trigger 少时无所谓，上千个时要改成复用缓冲。
- 没有 debug draw：`trigger` 目前只是数据，渲染层要自己决定画不画。

### 5.49. 接触事件：求解器说“谁停在了谁旁边”（M1.71）

#### 5.49.1 问题：知道“在体积里”不等于知道“撞上了”

M1.70 的触发器回答“谁进了哪个区域”，但它对碰撞一无所知：一个 body 可以穿过触发区而从未碰过任何东西，也可以在触发区外面撞上墙。伤害、音效、门、拾取需要的是后者——**这一步结束时，谁和谁贴在一起**。求解器已经把这些 body 推到了确定的位置，但除了 `pushed` / `blocked` 两个计数，没有把“和谁”说出来。

#### 5.49.2 形状：tick 之后观察一次，不参与求解

- `Sim::with_contacts(true)` / `World::with_contacts(true)`，**默认关**。关着时这条路径一步都不跑，`contacts()` 为空。
- 每个 space 在 `resolve_pushes` 之后重建一次 mover 网格（每个 box 按接触容差放大），静态体走原有的静态网格；宽相位之后用 `Aabb::contact` 在**真实 box** 上做窄相位。
- `Contact { space, body, other: ContactOther, depth_mm, axis }`；`ContactOther::{Body(u64), Static(u64)}`。`space` 就是 world 的 zone id，`Static` 是静态体的 id（当时是 `Zone::statics` 的插入下标，M1.74 改成稳定 id）。
- `depth_mm`：正数是互穿，0 是贴面，负数是求解器留的 skin 间隙（body 对最多 −2 mm，body 对静态体最多 −1 mm）。`axis` 是最小重叠轴。
- 每个 pair 只报一行：body 对以 id 较小的一侧为 `body`；结果按 `(body, Body 先于 Static, other id)` 排序。
- **只是观察**：测试用同一个世界开/关 contacts 各跑一步，逐 body 比对 `center_mm` 与 `velocity_mm_s`，必须完全相同。开 contacts 不能改变求解结果。

这是**步末状态**，不是 `Enter` / `Exit` 事件：一个每 tick 都在墙边的 body 每 tick 都会出现在列表里，调用方自己跟上一步的列表求差。它也和 sweep 的 TOI 不同——一个“穿过去又落在空处”的 body 不会出现在这里，因为 swept 本来就不该让它穿过去。

#### 5.49.3 实测（`--example contact_demo`）

```
wall: body 1 -> Static(1), depth -1 mm on axis 0
pair: body 1 <-> Body(2), depth -2 mm on axis 0
```

一面墙前停住的 body 报 `Static(1)`、间隙 1 mm（M1.74 起静态体 id 从 1 开始；当时是插入下标 0）；两个对撞的 body 报一次 `Body`、各留 1 mm，共 2 mm。5 条测试覆盖：墙、body 对、默认关闭、远距离不报、排序且不改变步进。

#### 5.49.4 缺口

- 只有“步末还贴着”的 pair；没有 `Begin` / `End` 边沿，也没有接触点、法线向量、冲量大小——`axis` 只说是哪根轴。
- `Static` 当时是 `Zone::statics` 的下标；M1.74 已改成稳定 id 并补上删除（§5.52）。
- contacts 开着时每步有分配（mover 网格 + 每个 mover 一次静态查询 + 结果 `Vec`），默认关就是为了不替不关心接触的游戏付这笔钱。
- 不报告 body 与 trigger 的关系（那是 M1.70 的 `Enter` / `Exit`），也不报告接触双方的质量/材质。

### 5.50. 接触的边沿：第一次碰上只报一次（M1.72）

#### 5.50.1 问题：每帧一份快照，游戏每帧自己求差

M1.71 的 `contacts()` 是“这一步结束时谁贴着谁”。伤害、音效、开门只想要**第一次贴上**，不要每帧都触发；而 End 又需要知道“上一次贴到什么程度”。让每个调用方各自保存上一帧的列表、自己比对，等于把这个语义复制到每个系统里，而且很容易把 `Begin` 判成每帧都发生。

#### 5.50.2 形状：world 保留上一 tick 的 pair 表，tick 时合并

- `ContactPhase { Begin, Stay, End }`、`ContactEvent { contact, phase }`。
- `World` 多存一份 `prev_contacts`；每 tick 把 solver 的当前 pair 按 `(space, body, other)` 全序排好，与上一份做归并：只在当前 → `Begin`，两边都有 → `Stay`，只在上一份 → `End`。
- `End` 没有当前状态，`contact` 用**最后一次看到**的 depth / axis，不伪造 0。
- 一条 pair 每 tick 最多一个事件；顺序按 `(space, body, other)`。和触发器事件一样是“最近一 tick 的”，读不清空，没 tick 就保留上一份。
- `with_contacts(false)` 会清掉历史；再打开时，即使一直贴着也报 `Begin`——没有历史就没有 `Stay` 可言。
- 关闭 contacts 时三个列表都清空，不会留下半份边沿。

#### 5.50.3 实测（`--example contact_lifecycle_demo`）

```
tick 1: Begin body 1 -> Static(1) depth -1 mm
tick 2: Stay body 1 -> Static(1) depth -1 mm
tick 3: End body 1 -> Static(1) depth -1 mm
```

5 条测试：墙的 Begin/Stay/End 与 End 保留最后深度、两体只 Begin 一次、关闭后重开重新 Begin、despawn 产生 End、两对按 `(space, body, other)` 排序。

#### 5.50.4 缺口

- 第一次 tick 对任何已贴着的 pair 都报 `Begin`——它不知道“上一帧之前”的历史，这跟触发器第一次 tick 的语义一致。
- pair 的身份是 body id + 静态体下标；静态体没有稳定 id，重排会让 End/Begin 认错对象。
- 没有接触点、法线、冲量；`depth_mm` 只是最小重叠轴上的深度。
- 事件表没有容量上限；一个 body 同时压在很多静态体上时，每 tick 的边沿数等于 pair 数。

### 5.51. 世界查询：盒子里有什么、这条线先打到谁（M1.73）

#### 5.51.1 问题：碰撞之外，游戏还要“问空间”

触发器回答“谁进了这个体积”，接触回答“谁贴着谁”，但爆炸要问“这个球里有哪些 body”，射击/视线要问“这条射线先打到谁”。之前这些只能由调用方自己遍历 `bodies()` 和 `statics()`，既拿不到网格，也没法只查一个 zone。`trit-spatial` 的 `Grid::query` / `Grid::raycast` 已经有了，缺的是世界这一层的入口。

#### 5.51.2 形状：两张网格，各查各的

- `World::overlaps(zone, query) -> ZoneOverlap { zone, bodies, statics }`。body 走 zone 的 body 网格（tick 重建、`spawn` 插入、`despawn` 立即重建），static 走 zone 自己的 static 网格（`add_static` 当场插入，不等 tick）。返回的是 body id 与 static 下标，不复制盒子；未知 zone 返回空且带上 `zone`。
- `World::raycast(zone, &Ray, max_t) -> Option<RayHit { zone, target: HitTarget::Body/Static, t }>`。两张网格各走一次 3D DDA，取更近的一侧；`t` 相等时算 body——站在墙面上的 body 仍然是先被打到的东西。
- 修了 `Grid::raycast` 的一个真 bug：射线起点在网格包围盒外面时，DDA 在第一个格就因“越界”退出，返回 `None`。现在先把射线裁到包围盒，从进入点开始走；从天上往下打、从隔壁房间看过来都成立。
- `despawn` 原来只从 body 表删、不重建 zone 网格，查询会把死 body 的下标继续发出来，直到下一 tick。现在删除后立刻重建。

#### 5.51.3 实测（`--example query_demo`）

```
overlap body: bodies [1] statics []
forward: Body(1) at t = 950 mm
backward: Static(1) at t = 700 mm (body 1 is behind it)
```

7 条 world 测试：body/static 分开、跨 zone 隔离、最近命中（正反两个方向）、`max_t` 与未知 zone、tick 前就能打静态体、despawn 后查询立刻为空、tick 后射线跟着 body 走；另加 1 条 spatial 单测锁住“从网格外进入”。

#### 5.51.4 缺口

- 静态体在 M1.74 之前没有删除 API、也没有稳定 id；现在两者都有（§5.52）。
- 每次查询分配一个 `Vec`，没有 `query_into` 或迭代器；高频 AI 视线查询需要复用缓冲。
- 没有 layer / mask 过滤，也不分 solid / sensor；触发器仍然是单独一套。
- 只支持 AABB，没有三角形网格或高度场；`t` 是 `f32`，毫米级大坐标下精度有限。

### 5.52. 静态体有了 id，也能离开（M1.74）

#### 5.52.1 问题：门打不开，墙拆不掉，接触还会认错人

到 M1.73 为止，静态体只是 `Vec<Aabb>` 里的一个位置：没有 id，没有删除 API，`ContactOther::Static(u32)` / `HitTarget::Static(u32)` 拿的是插入下标。关一扇门只能重建整个 zone；拆掉第一面墙，后面每面墙的下标都会往前挪，上一 tick 的接触、存档里的引用、调用方手里的句柄全部指错对象。

#### 5.52.2 形状：id 在 sim 里生成，world 透传

- `trit-sim`：`StaticBox { id, aabb }`，`SpaceSim::statics()` 返回 `&[StaticBox]`。`add_static` 自动分配 id，`add_static_id` 接受调用方 id，`remove_static(id)` 删除并标脏，`set_statics` 按 `0..n` 重新编号。
- 求解器的网格仍然用插入下标（`Grid` 的 item id），但 `observe_contacts` 在生成 `Contact` 时把下标翻成 `StaticBox::id`；所以 `ContactOther::Static(u64)` 从“下标”变成“稳定 id”。
- `World::add_static(zone, aabb) -> u64` 分配世界级 id（从 1 开始，跨 zone 唯一，删除后不复用）。`World::remove_static(zone, id)` 同时改三处：zone 的静态表、zone 的查询网格（当场重建）、求解器的静态表（下一步生效）。
- `World::overlaps` 的 `statics` 与 `World::raycast` 的 `HitTarget::Static` 都改成返回稳定 id，不再暴露网格下标。
- 接触的生命周期沿用 M1.72：删掉一面还贴着的墙，下一 tick 会为这个 id 产出 `End`，`contact` 里保留最后一次看到的 depth/axis。

这更正的旧说法：§5.49 / §5.50 / §5.51 里“`Static(u32)` 是插入下标、静态体没有删除 API / 稳定 id”已经过时；当时的 demo 输出 `Static(0)` 是因为下标从 0 开始，现在同样的 demo 输出 `Static(1)`（世界 id 从 1 开始）。

#### 5.52.3 实测（`--example static_demo`）

```
door 1 stops body 1 at x = 149
before: Static(1) at t = 1200 mm
after removing 1: Static(2) at t = 1500 mm
body walks through the open door to x = 449, then wall 2 stops it
```

5 条测试：id 唯一且留在 zone 表；删门后查询立刻消失、下一 tick body 能过去；删第一面墙后第二面墙 id 不变、射线仍命中它；删掉正贴着的墙下一 tick 报 `End`；删除后的 id 不复用。

#### 5.52.4 缺口

- 静态体仍是“不可动”的：没有 kinematic / moving platform，移动的门要每 tick 删了重加，id 会变。
- `remove_static` 是 `Vec::retain` + 重建查询网格，O(静态体数)；几百面墙没问题，几万面需要空闲表或分块。
- sim 允许重复 id（`add_static_id` 不去重），`remove_static` 会把同 id 的全删掉；world 分配器不会生成重复 id。
- 没有 per-static 的用户数据（材质、伤害、开关状态），gameplay 侧还得自己维护 id → 数据的表。

### 5.53. 静态体可以移动，但 id 不动（M1.75）

#### 5.53.1 问题：门每开一次就换一个 id

M1.74 给了静态体 id 和删除，但“开一扇滑门”仍只能先删再加：id 变了，上一 tick 的 `Contact` 里的 id 失效，调用方手里的门句柄也失效，接触会先报 `End` 再报一个 `Begin` 到新 id。门、电梯、活动平台需要的是**同一个 id 的盒子换位置**。

#### 5.53.2 形状：一次 teleport，查询立刻、求解下一步

- `SpaceSim::set_static_aabb(id, aabb)`：找到 id，改盒子，标脏；下一步 `ensure_grid` 重建静态网格。
- `World::move_static(zone, id, aabb) -> bool`：替换 zone 静态表里的 `StaticBox`，当场重建 zone 的查询网格，再更新求解器。查询（`overlaps` / `raycast`）立刻看到新位置，求解器下一步才用新盒子。
- id 不变，也不重新分配；接触的生命周期照旧——门滑走，下一 tick 为同一个 `Static(id)` 报 `End`；门滑回来报 `Begin`。
- 这是 **teleport，不是 kinematic**：盒子没有速度，不会带动站在上面的 body；如果新盒子把一个 body 包进去，下一步的去穿透会把它推出来。
- 4 条测试：移动后 id 不变且射线跟着走；滑门让 body 过旧槽位并报 `End`；把墙移进 body 会把它推出去；未知 id / 错 zone 返回 false。

#### 5.53.3 实测（`--example sliding_door_demo`）

```
door 1 stops body 1 at x = 149
contact Begin with Static(1)
door 1 slid to x = 800; body walks to x = 449
contact End with Static(1)
ray hits Static(1) at t = 1800 mm (far wall is 2)
```

#### 5.53.4 缺口

- 移动是瞬移：一帧把门从 200 挪到 800，中间没有 swept 检测；如果门扫过 body，去穿透只能按最终重叠把它推到某一侧，方向未必是“门推的”。
- 没有平台速度：站在门上的 body 不会跟着走，需要 gameplay 侧自己加。
- 每次移动重建整个 zone 的静态查询网格，O(静态体数)；频繁移动的门需要增量更新或独立网格。
- 没有移动路径/插值，`move_static` 只接受目标盒子；动画曲线是上层的事。

### 5.54. 体检终于看得见关卡几何（M1.76）

#### 5.54.1 问题：最典型的穿模，体检根本没看

M1.50–M1.75 的七项判定全部只认识 **body**。可是“穿模”在真游戏里最常见的样子不是两个道具互插，而是一个道具长在墙里、一个高速体落到墙的另一侧。这两种情况里，另一侧没有 body，旧体检给出的结论是 `clean`：2 000 平米的关卡里一个箱子插进承重墙，报告只有“1 bodies, 0 pairs”。

这不是阈值问题，是**视野问题**：检查器的输入里从来没有关卡几何。

#### 5.54.2 形状：几何是另一种东西，不是慢速的 body

- 新类型 `StaticBody { id, space, aabb }`：不带质量、不带速度、不参与 tick；盒子保留三轴半长，**不折成立方体**。`Body` 那条把三轴折成最小轴的规则对道具是可以接受的“低报”，对 100 mm 厚的门是灾难：折成 50 mm 立方体后，门里站着的箱子会被判干净。
- 两个新判定，不并进 `interpenetration`：
  - `static-overlap`（error）——body 与几何共享体积，深度取最省分离轴；
  - `static-pass-through`（error）——两 tick 之间穿过几何，两端都不重叠，只有 sweep 能看见。
  - 理由有三条：窄相位不同（三轴 vs 立方体）、修法不同（墙不会让开，这通常是出生点或关卡加载的问题）、读 `interpenetration x0` 的人不该误以为墙也被查过了。
- 入口：`check_with(&bodies, &statics, camera, &config)`；`check()` 保留为“无几何”入口并委托给它，所以几十个老调用方的语义一个字节没变——它们仍然看不见墙，这一点写在文档里而不是悄悄改掉。
- 接到世界上：`trit-check::statics_of(&World)` 把 zone 的 `StaticBox` 原样翻成 `StaticBody`；`check_world`、`Checker::{observe, observe_zone, observe_next}`、`Gate::judge` 都逐 zone 带上几何。`Gate` 把 `static-overlap` 与 `interpenetration` 一起算作“重叠”，所以“body 在墙里且一次没推”会被判 `unexplained`，而不是因为旧判定为 0 就通过。
- 多场景：`Scene` 新增 `statics` 字段与 `with_statics` / `set_statics`（后者顺手 `mark_dirty`），每个场景用自己那份几何查；几何卸载后缓存不会继续说“有 body 在墙里”。

#### 5.54.3 实测（`--example wall_demo`，Windows release）

```
spawned inside wall 1: static-overlap x1
  static-overlap body 1 vs geometry Some(1) by 200 mm
gate: unexplained — 1 overlap(s), 200 mm, no push to account for it
tick 1: 1 geoms, pushed 200 mm, clean: 1 bodies, 0 pairs, 1 statics, 1 static pairs, 0 cross-space pairs skipped
crossed: static-pass-through body 2 through geometry Some(1), first contact at 300 mm
128 bodies: 6.4 us without geometry, 7.6 us with 32 boxes (+1.29 us)
```

- 一个 200 mm 的箱子以墙心为心生成：`check_with` 报 `static-overlap`，深度 200 mm——箱子整个在墙里；同一个体表喂给旧入口 `check(&bodies, …)` 仍然判干净（`the_body_only_entry_stays_blind` 把这条语义差异钉在测试里）。
- 同一帧 `Gate::judge` 判 `unexplained`：几何叠着，求解器一次没推。tick 一次后 `pushed = 200 mm`，报告变干净——干净的原因是推力，不是“本来就没叠”。
- 一个 200 mm 的体从 x = −500 一步走到 +500：两端都不与墙重叠，`static-pass-through` 报“首次接触在 300 mm 处”（墙被体的半长撑大后的面在 −200）。
- 几何这一遍的成本：128 body × 32 盒子（8 zone × 4 面墙）**+1.2–1.3 µs**，best-of-5 × 2 000 次，三跑同值；单跑不取最好值时是 ±3 µs 的噪声，量不出这 1 µs。约 0.3 ns / body-box 测试，没有宽相位，也不值得有（见缺口）。

同一个里程碑的测试账：默认 **411**、`--features trit-store/sqlite` **416**（+7 条 `crates/trit-check/tests/statics.rs`）。

#### 5.54.4 缺口

- **没有几何宽相位**：一遍是 body 数 × 盒子数。128 × 32 只值 1.3 µs，但 2 000 个静态盒子的关卡会变成 128 × 2 000；那时要么给 zone 的 `static_grid` 开一个“查正确盒子”的入口，要么在体检里自建一层。
- **跨场景只比 body**：几何已经属于场景，但跨场景那一遍（`ghost-overlap`）仍然只看 body 包围盒；两个关卡之间的几何互插检测不到。场景包围盒也只由 body 决定，几何伸到包围盒外时那一圈不算进跨场景粗筛。
- **几何与几何不互相查**：两面墙插在一起是关卡美术的事，这里不判。
- **不判“薄壁穿透余量”**：`static-pass-through` 只看这一 tick 的起点与终点连成的直线，不是真实轨迹；一帧内拐弯的体会被当成直线穿过。
- **没有旋转几何、没有三角网格**：盒子，轴对齐，和引擎其它部分一致。
- **`Checker` 的几何表每帧重建**：`Vec<StaticBody>` 复用了容量，但内容是逐 zone 逐盒子拷贝；静态几何不变时这是纯浪费，等有增量脏标记再说。

### 5.55. 门穿过玩家：把 M1.75 的缺口变成一条检测（M1.77）

#### 5.55.1 问题：瞬移的几何没有任何人看得见

M1.75 明确写了 `move_static` 是 teleport、不是 kinematic：盒子没有速度、不会带动站在上面的 body、也没有 swept。那条“缺口”在游戏里有一个非常具体的名字——**滑门从玩家身上穿过去**。两端都不重叠：开门前门在玩家左边，开门后门在玩家右边，中间那一下没人记录。逐帧重叠检测在两端都是 0，`Gate` 也只看见“没重叠、没推力”，于是整个引擎对这起事故的结论是干净的。

#### 5.55.2 形状：历史留在世界，判定留在体检

- `StaticSweep { zone, geometry, body, travelled_mm }`：一次编辑穿过了谁、走到第几毫米碰上它。
- 记录点在 `World::move_static`：**只有编辑同时握着旧盒子和新盒子**。用 `sweep_toi(old, delta, body_box)` 问“盒子沿这条位移扫过去时，有没有碰到这个 body”；`sweep_toi` 会把目标按扫掠体的半长撑大，所以答案正是“门的表面什么时候碰到 body 的表面”。
- 两端任一端就重叠的 body 直接跳过：那是 `static-overlap` 的事，一条缺陷只报一次。
- `World::static_sweeps()` 是**一个 tick 的快照**：`tick` 顶部把 `pending_sweeps` 取走，和 `contact_events` 同一节拍。两次 tick 之间做十次编辑，下一次 tick 一起交账；没有编辑的 tick 报空。
- 体检端是第 10 项 `Kind::StaticSweep`（error），只能由世界桥接产生：单帧的检查器没有旧盒子，`check_with` 永远不会给出这一类。`check_world` / `Checker` 用 `Report::record` 把它折进同一份报告、同一个条数上限；`Scene` 那一层没有对应概念（几何属于场景，编辑发生在世界里）。
- `Gate` 不参与：它判的是“这 tick 结束时有没有重叠、求解器有没有推”，而扫过恰恰可以以零重叠收尾；硬塞进四态里会让 `clean` 变得含糊。要覆盖它就得用 `check_world`/`Checker`。

#### 5.55.3 实测（`--example door_sweep_demo`，Windows release）

```
door 1 stands at x = 0, body 1 stands at x = 500
sweep: geometry 1 crossed body 1 after 300 mm of travel
check after the edit: static-sweep x1
  static-sweep body 1 vs geometry Some(1), first contact at 300 mm
door stops inside the body: 0 sweeps, 1 overlaps
```

- 门一次编辑从 0 跳到 800：body 站在 400–600，两端都不重叠，`sweep` 报“走了 300 mm 后首次接触”（门被半长撑大后的面在 300）。
- 同一次移动改成停在 300–500（把 body 包住一半）：**0 条 sweep、1 条 `static-overlap`**——两类缺陷不重复计。
- 5 条世界测试 + 1 条桥接测试：穿过的距离、停在身上不算扫过、空移不算、记录只活一 tick、几何只扫本 zone。

测试账：默认 **417**、`--features trit-store/sqlite` **422**（+5 世界 + 1 体检）。

#### 5.55.4 缺口

- **一个 tick 内多次编辑各记各的**：门先移到 A 再移到 B，报告两条各自的直线，没有“这一 tick 的真实折线”。
- **body 也在动时用编辑时刻的位置**：真正的连续碰撞需要把 body 的位移也扫进去；现在是“门相对静止的 body”。
- **不判夹击**：门把 body 推到另一面墙上（两墙夹住）不是 sweep 能表达的，得看去穿透的反复推挤。
- **`travelled_mm` 是首次接触距离，不是穿透深度**；要知道“穿进去多深”得记终态重叠，那是另一个判定。
- **没有旋转几何**：盒子沿直线移动，仅此。
- **Gate 看不见 sweep**：用 `Gate` 的循环需要在帧后自己多调一次 `check_world` 或 `Checker` 才能覆盖这一类。

#### 5.56 M1.78：碰撞层——两层掩码都要过，才叫“会碰”

到 M1.77 为止，世界里的一切都会碰一切：子弹会停在墙上，摄像机碰撞体被自己的触发器挡住，掉落物和玩家互推。这不是“少一个开关”，而是**求解器和体检各自都缺同一条规则**。

**规则只有一条，双向都过才算互动**：

```text
(a.layer & b.mask) != 0 && (b.layer & a.mask) != 0
```

单向下滤（只要一方愿意就碰）看起来更省事，但结果取决于求解器先访问哪一方：同一对物体，换个插入顺序就换一个答案。所以两边都得同意。默认 `layer = 1`、`mask = u16::MAX`，没设过滤的调用方行为逐位不变。

**改动集中在三处，各管一段**：

- `trit-sim`：`LayerFilter<'a> { statics, layer, mask }` 只持静态盒列表（网格只存盒子，层在盒子上，插入顺序一致），`Slider::slide_filtered` 走它；`slide_with` / `park_flush` / `depenetrate` 的每个 `grid.query_into` 候选都先问 `allows(id)`。`Mover` / `StaticBox` 各加 `layer/mask` 与 `interacts_with`，`set_body_filter` / `set_static_filter` 下一步生效。`swept_pass`、`resolve_pushes`、`observe_contacts` 的 pair 循环都加了同一个判断——**只过滤滑动而不过滤推挤和接触，等于半条规则**（子弹会被“推”出墙）。
- `trit-world`：`Body`/`StaticBox` 带同样的字段；`spawn_filtered` / `add_static_filtered` / `set_body_filter` / `set_static_filter`；`overlaps_filtered` / `raycast_filtered`（网格只能回答“最近的全体”，过滤后要重投，射线擦面会让第二次投射从盒子内部出发，所以过滤版走线性扫描，结果精确、代价 O(zone)）；`move_static` 重建盒子时**保留原层与掩码**，`collect_sweeps` 只对会互动的 body 记账。
- `trit-check`：`Body` / `StaticBody` 加 `with_filter`，`check_with` 的 body-body、swept、body-static 三个循环都跳过不互动的对。`check_world` / `Checker` / `Gate` 从世界体与几何复制层和掩码——否则求解器放行、体检照报，报告立刻失去可信度。

**实测（`--example platform_demo`，Linux release）**：

```text
bullet inside a wall it ignores: static-overlap x0 (static pairs 0)
```

同一对盒子去掉过滤就是 1 条 `static-overlap`，`static_pairs` 也从 0 变 1：不是“报浅了”，是这一对根本没进入窄相位。

**测试账**：+5 sim（穿过、被挡、单方愿意不算、不接触、不互推）、+5 world（穿墙、被挡、单方、过滤查询、移动静态体保层）、+3 check（忽略层不互穿、子弹在墙里不算、`check_world` 携带世界过滤），默认 **417 → 430**。

**缺口与取舍**：

- **层是 16 位**，够用但不是无限；需要“组”时由调用方自己分配位。
- **过滤器不参与宽相位**：网格仍按几何把对拉出来，层只决定窄相位要不要算。密度极高的分层场景（大量互相忽略的体堆在一格）仍会付候选成本。
- **`raycast_filtered` 是线性的**；每帧成百上千条射线时才需要按层建第二张网格，现在没做。
- **触发器没有层**：`Trigger` 是非实心体积，本来就不参与碰撞，加层等于加一个没人问的维度。

#### 5.57 M1.79：越界——唯一一条“几何之外”的检查

穿模检查的都是“两个东西占了同一块体积”。但游戏里最常见的一种坏局面不是重叠：**东西掉出了关卡**。地板有缝、传送坐标写错、出生点在墙外——这些场景里没有任何一对盒子重叠，`clean` 是诚实的，也是没用的。

- 世界侧新增 `World::set_bounds(zone, Option<Aabb>)` / `bounds(zone)` / `bounds_all()`。边界**不是几何**：求解器不会对它施力推挤，所以一个越界的 body 会一直越界，直到玩法层自己处理。这正是它需要独立检查的原因。
- 体检侧新增第 11 项 `Kind::OutOfBounds`（error），入口 `check_bounded(bodies, statics, bounds, camera, config)`；`check_with` 委托给它并传空 bounds，旧调用方语义不变。判定是“body 的盒子不完全在边界内”，`amount_mm` 取三轴上最大越界距离。
- `Gate` 新增 `GateVerdict::OutOfBounds { bodies, zone }`，优先级高于 residual / unexplained：**没有任何一次推挤能解释越界**，把它混进重叠四态会让 `unexplained` 的含义变脏。`Gate::out_of_bounds()` 计次，`is_ok` 要求为 0。

**实测（同一 demo）**：

```text
body past the edge: out-of-bounds x1 (400 mm out)
gate: out-of-bounds
```

**测试账**：+2 world（存取/清除、按 zone 排序）、+4 check（越界距离、贴边不算、跨 zone 不算、Gate 判名），默认 **430 → 436**。

**缺口**：

- **边界不阻挡**：这是有意的分层——边界是关卡规则，挡人是几何的活。要“掉不下去”就放一块真地板。
- **只按轴对齐盒子判**，没有“形状边界”或凸包。
- **`Scene` 那层还没有 bounds**：多场景的每场景边界得等 `Scene` 拥有自己的世界配置时再加，现在只有 `World` 有。

#### 5.58 M1.80：kinematic 平台——第一件“不被推也会动”的东西

`move_static`（M1.75）是瞬移：没有速度、不载人、穿过谁只记一条 sweep。电梯、移动地板、横向平台都需要另一件事——**按速度连续移动，并且把站在上面的人带走**。

- `World::add_platform(zone, aabb, velocity_mm_s, layer, mask)` 返回静态盒 id；`set_platform_velocity` / `platform(id)`。平台就是静态盒（可查询、可删除、有层），只是多了一条速度。
- `tick` 第一步 `advance_platforms(dt)`：按 `velocity * dt` 求位移（i128 中间量，避免大速度乘大 dt 溢出），以**旧盒子**找乘客——底面贴平台顶面 2 mm 内（`RIDE_SKIN_MM`）、footprint 有重叠、且层上会互动；乘客按同一位移平移。随后才进求解器：先载人再积分，否则每次上升都从“身体陷进地板一个 delta”开始，整个 step 花在去穿透上。
- **载人是位置搬运，不是速度**：`SpaceSim::place_body` 只改盒子、不改速度，求解器之后仍按 body 自己的速度积分。世界侧的 `prev_center_mm` 保留搬运前的位置，所以体检仍能看见“这一 tick 被搬了多远”——载人没有被伪装成“没动”。
- **乘客不记 sweep**：被载是平台的本意，不是穿过。`collect_sweeps` 接一个 `except` 列表；非乘客被平台扫过仍照常记 `StaticSweep`（门撞人依旧是一条缺陷）。
- 顺序上，平台位移写进 `pending_sweeps` 后才 `take`，所以平台这一 tick 的扫过**当 tick 就能被 `static_sweeps()` 读到**，与手动 `move_static` 的一 tick 延迟不同——平台是 tick 自己产生的编辑，不是外部编辑。

**实测（同一 demo）**：

```text
lift after 100 ms at 1 m/s: body bottom 140 mm, platform top 140 mm, sweeps 0
platform through a body: sweeps x1, first contact after 160 mm
check after the pass: static-sweep x1, interpenetration x0
```

第一行：平台顶 40 → 140，乘客底面 40 → 140，同一位移、零 sweep。第二行：同一平台改为向上穿过一个悬空 body，首次接触在 160 mm（平台顶到 body 底面），体检把它记成 `static-sweep` 而不是重叠。

**测试账**：+5 world（上升载人、横向载人、高处不载、穿过记 sweep、普通静态体不能设速度且删除会注销平台），默认 **436 → 441**。

**缺口**：

- **没有摩擦、没有转矩、没有“平台抽走后人留在原地”的惯性**：乘客严格跟随位移；平台横向加速时人不会滑。
- **乘客判定只看上一 tick 的站位**，平台一 tick 移动超过自身宽度时，站在落点上的新乘客不会被载（也不会被“扫”到，因为 sweep 已记）。
- **多个平台同时载同一个 body**：按平台 id 顺序各搬一次，会叠加；正常关卡里不该出现，代码没有断言。
- **平台速度不参与接触冲量**：撞到人时只记 sweep，不施加动量。


#### 5.59 M1.81：相机在墙里

`camera-low` 只问“眼高够不够”，从不问“眼在哪”。相机被推到墙面里时，那一帧不是穿模，是整面墙的背面——开了背面剔除就整堵墙消失。这属于另一类缺陷：身体在墙里是 `static-overlap`（该修碰撞体或出生点），眼睛在墙里该修的是相机。

- 第 12 项 `Kind::CameraInside`（error）：眼是一个点，落在任一静态几何内部就报，`other` 是几何 id，`amount_mm` 是“到最近的面还有多远”——也就是相机至少要移动多少才能出来。
- 严格内部才算：正好贴在面上（`eye == face`）不报，和 `static-overlap` 的“贴面不算重叠”同一口径。
- 只看同 `space` 的几何：多场景里另一关卡的墙不会误判这一关的相机。
- 相机不是 body，所以没有走 `Body` 的盒子检查；一个点测试比把相机折成 1 mm 盒子更直接，也不会在近裁面附近产生假阳性。

**实测（`--example stuck_demo`，Linux release）**：

```text
camera inside a wall: camera-inside x1 (400 mm to the nearest face)
```

**测试账**：+3（内部报最近面、外面与贴面不报、跨 space 不判），默认 **441 → 444**。

**缺口**：只判静态几何，不判 body（第一人称相机本来就在角色碰撞体里）；只判点，不判近裁面那一段线段——真正的“部分穿墙”需要沿视线做一次短扫掠，现在没做。

#### 5.60 M1.82：卡住——一条需要历史的检测

“停住”和“卡住”在单帧里长得一模一样：速度为零、位置不动。区别只在历史：卡住是**连续多 tick 都想要动、却一点没动**。所以这条检测不能放在 `check_with` 里，计数只能由求解器维护。

- 求解器侧：`Mover::blocked_ticks`。每个 step 开始时算出 `asked`（本 tick 想走多远），步末若 `asked != 0` 且实际 `delta` 的平方和 ≤ 1 mm²，计数 +1，否则清零。玩家松开按键、速度被墙吃掉后不再重新施加，都会让计数归零——**只有持续表达移动意图才算卡住**。
- 世界侧：`Body::stuck_ticks` 每 tick 从 mover 复制；`World::stuck_bodies(min_ticks)` 按 `(zone, body)` 排序返回。
- 体检侧：第 13 项 `Kind::Stuck`（warning，不是 error——顶着墙推箱子可能是有意设计），只能由世界桥接产生（`check_world` / `Checker`），`amount_mm` 是已卡住的 tick 数；`CheckConfig::stuck_ticks` 默认 30（60 Hz 下半秒）。
- `Gate` 不覆盖：它判的是“这一 tick 有没有重叠、求解器推没推”，卡住是跨 tick 的意图问题。要看它得用 `check_world` 或 `Checker`。

**同一轮抓到并修掉一个真 bug**：body 起始位置**正好贴着**墙面时，`sweep_toi` 报 `t = 0`，旧代码把 `t <= 0` 一律当作“已经贴着、交给去穿透”，于是跳过这面墙；而“终点是否已经重叠”的兜底也查不到——终点已经在墙的另一侧了。结果是一个 6 m/tick 的 body 从贴面位置直接穿过去。修法是：`t == 0` 时看运动方向是否指向障碍物内部（`remaining[axis]` 与 `pos.min[axis] < obstacle.min[axis]` 的关系），指向里面就当作硬停，背离就放行。两条回归测试钉住：贴面不能穿过、贴面可以走开。

**实测（同一 demo）**：

```text
tick 29: stuck for 29 ticks
tick 30: stuck for 30 ticks
check after half a second: stuck x1, floating x0
flush body after 35 ticks: x 2150..2750 (wall face 2750)
```

**测试账**：+2 求解器（贴墙计数递增、松开归零）+ 2 滑动（贴面不能穿过、贴面可以走开）+ 3 世界（阈值/重置/排序）+ 2 体检（桥接报出、裸列表看不见），默认 **444 → 453**。

**缺口**：

- **计数只看“想动却没动”**，分不清“被墙挡住”（合理）和“卡在几何里”（缺陷）；后者要看 `static-overlap` 同时成不成立。
- **阈值是全局的**：不同角色（玩家/ NPC / 推车）该有不同门槛，现在共用一个 `CheckConfig::stuck_ticks`。
- **平台载人时速度为 0 且被搬运**：`asked == 0`，不会被误判成卡住；但“站在移动平台上顶着墙”这种组合没有专门测试。

#### 5.61 M1.83：每一行裁决带上它自己的求解账，以及回放必须“一帧还一帧”

**逐区裁决已经不是新东西**（`Gate::zones` 从 M1.7x 起就有），缺的是**每行的求解账**：只知道“zone 2 residual”，还得回头去问世界“这一 tick zone 2 推了多少”，而世界可能已经又 tick 过一次。`ZoneGate` 现在直接带 `solve: ZoneSolve`（`pushed` / `pushed_mm`），于是“geometry 脏、求解器 0 mm”这种最该报警的形状一眼可见；`Gate::worst_zone()` 给出整体裁决落在哪一区，`Gate::zone(id)` 取单行。8 个场景并排时，日志不必再靠猜。

**回放的不确定性是测试里抓出来的，不是理论担心**：`record_replay` 在 Windows CI 上偶发 `yaw 1.3200836 vs recorded 1.3201904`，差 1e-4 量级。根因不是时钟，是**折叠**：`Replay::poll` 把一次 poll 里所有到期的记录帧合并成一份报告（和真实设备一样），而录制侧是每帧 4 个 0.25 px 报告。`(4 × 0.25) × 0.022` 与 `4 × (0.25 × 0.022)` 在 f32 下不是同一个数，累计 60 帧就差出 1.5e-5。实时播放合并没有错，错的是拿它去做“逐位复现”的断言。

- 新增 `Replay::poll_one`：每次最多交出一帧记录，其余即使到期也留在队列里；未到期的帧返回空帧，所以比录制跑得快的循环只是空转几帧，不会吞输入。
- `record_replay` 改用 `poll_one`，并对**原始 yaw 目标**做**逐位相等**断言（平滑后的 pose 仍按 0.01° 容差，因为平滑滞后取决于两边的 tick 数）。Windows 上连跑 10 次全过。
- 语义边界：`poll` 是“像设备一样播放”，`poll_one` 是“像录像机一样逐帧播放”。要复现，用后者。

**测试账**：没有新增用例（断言加在既有用例里），默认仍 **453**、sqlite **458**。

**缺口**：`poll_one` 的 rebase 仍以第一次 poll 的循环时钟为锚，两次回放跨进程不可能逐位对齐设备时间戳——对齐的是**输入序列**，不是时间戳；`ZoneGate` 的求解账是“这一 tick”的，不是历史累计。
#### 5.62 M1.84：世界拥有多场景——一次 tick、一份总账、每场景一行

多场景在体检侧早就有了（`trit-check::scene`，靠 `origin_mm` 把不同关卡搬进同一坐标系），但那是**检查器**在拼坐标；真正跑游戏的是每帧一个 `World`，八个场景得调用方轮流 `tick`、轮流 `Gate::observe`。问题不在性能，在**相位与总账**：轮流 tick 的八个世界没有“同一帧”的概念，Gate 每个 tick 只看到一个场景，漏掉的 tick 还会记成 `skipped`。

- `trit-world::WorldSet`：拥有若干 `World`（场景），`tick(dt)` 把每个场景各推进一次，`ticks()` 是**游戏 tick 数**，不是各场景之和；`SetStats` 汇总 scenes / zones / bodies / grid_rebuilds 与 `StepStats` 的九个计数。`add_scene(cell_mm)` 新建，`add(world)` 收养已有世界（保留它的 tick 历史）。
- **场景不合并空间**：两个场景在相同坐标是两局游戏，不是互相嵌套的物体。测试钉住：两场景各一个原点 body，tick 后 `solver.pushed == 0`。
- `Gate::observe_set` / `judge_set`：一次判完整个 set，每个 zone 仍用它**本场景**的 `zone_solve`，一个场景的 push 不能替另一个场景的重叠记账。`ZoneGate` 增加 `scene`（zone id 跨场景重复，只有 `(scene, zone)` 唯一），新增 `SceneGate` 每场景一行：worst verdict、zones、dirty_zones、pushed、pushed_mm；`Gate::worst_at()` 返回 `(scene, zone)`，`Gate::scenes()` / `scene(i)` 取行。`observe` / `judge` 仍是单世界入口（scene 0），内部走同一个 `SceneSource` trait。
- `Checker::observe_set`：一次全量审计所有场景，**每场景一份 Report**。不合并是故意的：finding 的 `space` 就是 zone id，八个世界都从 1 编号，合并会把 A 场景的 “zone 1 body 7” 和 B 场景的同名对当成一对。相机不进 set（眼属于某一个场景），要判 `camera-inside` 就单独审那个场景。
- `Gate` 的全局计数仍按**整体裁决**计一次（一个 set tick 算一 tick，不是八 tick）；每场景的细账在 `SceneGate` 里。

**实测（八场景 demo，scene 5 十体堆）**：

```text
8 scenes, one tick: 24 bodies in 8 zones, solver pushed 24 bodies / 4623 mm
  scene 0: resolved (1 zones, 0 dirty, pushed 2 bodies / 50 mm)
  ...
  scene 5: residual (1 zones, 1 dirty, pushed 10 bodies / 4273 mm)
  ...
overall residual: worst in scene 5 zone 1, 1 zone(s) dirty across the set
checker: 8 reports in one pass, dirty scenes [5]
```

**测试账**：+4 世界（每场景各 tick 一次、空 set 计数、同坐标不互相推、收养保留历史）+ 3 体检（脏场景点名、跨场景不互相豁免、Checker 每场景一份报告），默认 **453 → 460**、sqlite **465**。

**缺口**：`WorldSet` 还没有和 `Runtime` 接上（帧循环仍只拥有一个 `World`）；`Checker` 的轮转入口 `observe_next` 仍只覆盖单世界，多场景轮转要做 `(scene, zone)` 游标；`SceneGate` 的“每场景预算”（时间/内存）没有，只有计数；场景装卸（`remove_scene`）会打乱索引，现在没有。

#### 5.63 M1.85：帧循环拥有场景集——逻辑全 tick，渲染只画一个

M1.84 让世界能拥有多场景，但 `Runtime` 仍只有一个 `World`：八个场景要由调用方轮流喂，帧循环没有“同一帧”的概念。这一节把所有权换掉，而不是加一个并行入口。

- `Runtime` 的 `world: Option<World>` 换成 `scenes: WorldSet` + `active_scene: usize`。`with_world(world)` 仍然可用（等于只有一个场景，scene 0）；新增 `with_scenes(set)` / `attach_scene(world) -> usize` / `scenes()` / `scenes_mut()` / `scene(i)` / `scene_mut(i)` / `scene_count()` / `active_scene()` / `set_active_scene(i) -> bool`。`world()` / `world_mut()` 保留为“当前 active 场景”的名字，单场景代码逐字不变。
- **一次 step，所有场景各 tick 一次**：`frame_owned_dt` 与 `advance_owned_dt` 都把 `WorldSet` 取出来，step 闭包里调 `set.tick(step.dt_ns)`，再放回。`set.ticks()` 与每个场景的 `ticks()` 相等（测试钉住 30 帧后 8 个场景都是 30）。
- **渲染只画 active 场景**：`owned_instances` 从 active 场景建实例；`set_active_scene` 越界返回 `false`、不改选择，下一条渲染走 `get(active).or(get(0))` 兜底。逻辑从不跳过任何场景——关渲染走 `advance_owned_dt`，120 帧后 8 个场景各 120 tick、`rendered_frames == 0`、backend 一次 submit 都没有。
- 空集仍是 `RuntimeError::NoWorld`（文案改成 `with_world or attach_scene`）。
- 这不是合成八个场景：渲染器一次只看到一个场景的实例。真正的多场景合成（分屏、画中画、过场预览）需要视图层，属于下一层的事。

**测试账**：+3 runtime（每帧所有场景各 tick 一次且只画 active、logic-only 全 tick 零提交、逐个 attach 与越界切换），默认 **460 → 463**、sqlite **468**。

**缺口**：没有 `remove_scene`（删场景会打乱索引，active 与外部持有的 index 都会失效）；`Gate`/`Checker` 已能一次判完 set，但 `Runtime` 仍不依赖 `trit-check`，帧后那次调用还是调用方的；一个场景一套相机，`Runtime` 只有一个 `camera`，渲染非 active 场景时相机语义未定义。


#### 5.64 M1.86：场景装卸与每场景相机

M1.85 让循环拥有八个场景，但只给了一个 `active_scene: usize`——删一个场景，后面所有索引移位，`active` 与调用方手里的索引会同时指向错的场景，而且没有任何 API 能删。

- `WorldSet::remove(index) -> Option<World>`：移除并返回世界，后面的场景前移。集合的 `ticks` 不回退；被删的世界保留自己的 tick 历史（它不是被销毁，只是不再被这个循环推进）。
- `Runtime` 改成句柄：`SceneId(u32)` 单调递增、永不复用，`attach_scene(world) -> SceneId`，`remove_scene(id) -> Option<World>`，`scene(id)`、`scene_at(index)`、`scene_ids()`、`active_scene() -> Option<SceneId>`、`set_active_scene(id) -> bool`。索引仍可用于遍历（`scene_at`），但不再是身份——一个过期句柄只会“查不到”，不会悄悄指到滑进槽位的另一个场景。
- **每场景相机**：`SceneView { camera, prev_camera }` 在切走时保存、切回时恢复。位置是场景状态（不同场景可能在不同原点），朝向仍是输入状态（一个玩家一个视线方向），所以朝向不按场景拆。新建场景从当前相机开始；删掉 active 场景时同槽位的下一个接管（否则新的最后一个），并恢复它自己的相机。
- 删除是幂等失败：过期句柄 `remove_scene` 返回 `None`，`set_active_scene` 返回 `false` 且不改选择。删空后帧循环仍报 `NoWorld`。

**测试账**：+1 世界（删除移位、时钟不回退、被删世界保留历史）+ 2 runtime（删场景后其余句柄仍有效、切场景恢复各自相机），默认 **463 → 466**、sqlite **468 → 471**。

**缺口**：只按场景保存相机位置，朝向仍全局；没有场景存档 / 从磁盘装卸；`Checker::observe_next` 的轮转仍是单世界；`Runtime` 仍不依赖 `trit-check`。


#### 5.65 M1.87：多场景看门狗——一帧一区，逐场景轮转

`Checker::observe_set` 一次审完整个 set，适合“这一帧到底干不干净”；但八个场景每帧全量审计不是看门狗，是一笔固定税。单世界的 `observe_next` 早就会轮转，只是它的游标只认一个 `World`。

- `Checker` 增加 `scene_cursor` 与 `last_audit: Option<(usize, usize)>`；`observe_next_set(set, config)` 每次审一个场景的一个 zone，`s` 个场景各 `z` 区时 `s·z` 次覆盖整个 set。`scene_cursor()` 与 `cursor()` 给出下一次的位置，`last_audit()` 说出这一次审的是谁。
- **空场景不消耗回合**：跳过没有 zone 的场景时不清空已审目标；整个 set 都没有 zone 时返回空报告、游标归零。
- **相机不在这里**：眼属于某一个场景，set 轮转没有“当前眼”的语义，所以 `camera-inside` 仍由调用方在拥有眼的场景上单独跑。
- **`cycles` 是完整覆盖数**：八个场景各一区时八次是一轮；只有一个活区时每一次都是一轮（测试把这个语义钉死，避免“轮转次数”与“覆盖次数”混为一谈）。
- demo：八场景各一区，前五回合干净，第 6 回合（scene 5）报 residual——脏区在自己的回合被看到，不靠全量审计。

**测试账**：+2 体检（四回合逐一访问 `(0,0) (0,1) (1,0) (1,1)` 且脏区在轮到时报出、空场景跳过不耗回合），默认 **466 → 468**、sqlite **471 → 473**。

**缺口**：轮转只按当前 set 的形状走，场景增删后游标可能落在一个已经被移走的槽位（下一次会 clamp，但这一轮覆盖不完整）；没有“每场景预算”（时间/内存）；`Runtime` 仍不依赖 `trit-check`，看门狗仍由调用方每帧调。


#### 5.66 M1.88：场景存档与装卸——id 写下来，不重新猜

到 M1.87，八个场景已经能一起 tick、能删、能轮转体检，但它们只活在内存里：关掉进程，关卡就得靠调用方重新搭一遍。这一节补的是世界的出入口，不是又一个内存结构。

- **`trit-world 1` 文本**：`cell_mm` / `ticks` / `next` 三行头，之后每行一条记录——`body`（zone、id、三轴半长、中心、上一位置、速度、质量、层、mask、stuck）、`static`（zone、id、min/max、层、mask）、`platform`（zone、id、速度）、`trigger`（zone、id、min/max）、`bounds`（zone、min/max），最后 `end`。记录按 `(zone, id)` 排序，同一世界永远产生同一串字节。
- **id 是身份，必须写下来**：加载不重新分配 id，触发器、平台、调用方手里的引用都还对得上。`next` 三个计数器也写进文件；如果文件里 `next` 不大于最大的活 id，解析直接失败——否则下一次 `spawn` 会复用一个还活着的 id。
- **`trit-scenes 1`**：顶层 `ticks` 加若干个 `scene` 块，每块就是一个完整的世界文本。场景顺序就是加载顺序，空场景也保留（一个 `scene` 块、零 body）。
- **触发器加载不伪造边沿**：`trigger_inside` 在加载结束时按当前几何重算，已经站在触发器里的 body 算“本来就在”，下一 tick 不会凭空报 `Enter`。
- **文件接口**：`World::save_scene` / `load_scene`，`WorldSet::save_scenes` / `load_scenes`；`Runtime::attach_scene_file` 把单场景文件接成带句柄的场景，`save_scenes_file` 把循环当前拥有的场景集写回去。文本层在 `trit-world`，`Runtime` 只做适配，没有多出新依赖。
- **实测**：八场景、48 body、8 面墙、8 个触发器，先跑 30 tick 再落盘，4 135 字节；读回后文本逐字节相同，再各跑 10 tick，逐场景逐 body 位置/速度/上一位置全部相同；scene 0 的触发器加载后仍看到 2 个 body，`trigger_events` 为空。

**测试账**：+5 世界（完整状态往返并在 5 tick 后逐 body 相同、三场景含空场景的 set 往返、真实文件读写、缺 `end` / 重复 id / 平台找不到静态体、`next` 会复用 id 时拒绝）+ 1 runtime（场景文件接进循环再写回），默认 **468 → 474**、sqlite **473 → 479**。

**缺口**：纯文本全量快照，没有压缩、增量或版本迁移；只存世界层，相机 / 输入 / 帧历史按分层不进来；加载不校验 body 是否互叠（存档保真优先，体检负责判）；触发器只存 inside 集合，不存上一 tick 的事件流，所以读档不会重放 `Enter` / `Exit`。



#### 5.67 M1.89：关卡包与版本迁移——包是目录，升级在解析器

M1.88 让一个世界能存成文件，但一个关卡通常不止一个场景，外部资源也不该被塞进世界文本；同时“格式 v1”一旦发出去，就必须有读旧文件的路。

- **世界格式 v2**：新增 `zone <id>` 记录，把没有 body、只有触发器或只有边界的空场景也写下来。`trit-world 1` 仍然能读（旧文件没有 `zone` 行，实体出现时隐式建 zone），下一次保存写 `trit-world 2`。迁移发生在解析器里，调用方不需要知道版本。
- **包是目录**：`level.manifest` 是 `trit-pack 1`，记录 `name`、包级 `ticks`、若干 `asset <name> <relative path>` 和按顺序排列的 `scene <relative path>`。场景文件仍是独立的世界文本，可以单独 `World::load_scene`。
- **路径只许在包内**：manifest 里的场景和资源路径必须是相对路径、用 `/`、不含 `.` / `..` / 绝对路径，也不能是 manifest 自身；读取时先校验，再碰文件。`save` 拒绝写进非空目录——覆盖旧包会留下 manifest 不再引用的旧场景文件，失败比悄悄留垃圾好。
- **资源是引用，不是字节**：`LevelPack::missing_assets(dir)` 按包目录检查哪些引用不存在，`asset_path` 给出绝对路径；复制、导入、流式加载属于编辑器/资源层，包层不搬字节。
- **接进循环**：`Runtime::with_level_pack(pack)` 等价于 `with_scenes(pack.into_worlds())`，包只负责把场景集准备好，帧循环仍按原来的规则 tick 全部、只画 active。
- **demo**：三场景、12 body、3 个场景文件、manifest **147 字节**；写资源前 `missing_assets` 报 1，补上占位文件后归 0；载入后包 tick 与每个世界自己的 tick 分开保留，再跑 10 tick 逐场景逐 body 相同。

**测试账**：+6 世界（v1 读入后升到 v2 且空 zone 保留、包往返场景/资源/包 tick、旧包里的 v1 场景载入后升级、路径逃逸/重复资源名拒绝、非空目录拒绝保存、坏路径在落盘前拒绝）+ 1 runtime（`with_level_pack` 后场景集照常 tick），默认 **474 → 481**、sqlite **479 → 486**。

**缺口**：资源引用只在包级，body / 静态体还没有逐实体 asset 字段；manifest 只有 v1，场景只有 v1→v2 这一条迁移；保存不是事务，写一半失败会留下半个包；没有二进制 / 压缩 / 资源导入。



#### 5.68 M1.90：玩家规则是一条预 tick 的边，不是循环里的 if

引擎已经能 tick、能碰、能画，但没有任何东西"想走"。这一节补的不是渲染，也不是物理，而是 **gameplay 写速度的时机**。

- **两个钩子，不是一个**：`Runtime::frame_owned_dt_with(before_tick, after_tick)`。`before_tick` 在每个固定步的 `World::tick` **之前**拿到整个 `WorldSet`，这是玩家/AI/脚本写 velocity 的唯一正确位置；`after_tick` 在 tick 之后拿到 `&WorldSet`，相机跟随放这里。原来的 `frame_owned_dt` 仍是 `before = 空`、`simulate` 放 after，逐字保持旧顺序。
- **玩家是普通 AABB**：`trit-game::PlayerController` 在 `PLAYER_LAYER`（2）上 `spawn_filtered`，mask 只认 `WORLD_LAYER`（1）。走路是 `vx/vz = input * speed`，重力是 `vy -= g·dt`，跳跃只消费 `jump` 的上升沿；墙、地板、箱子都是求解器的答案。
- **落地是查询**：脚下 2 mm 的薄盒用 `overlaps_filtered(PLAYER_LAYER, WORLD_LAYER)` 查。玩家自己的 body 因 mask 不匹配被排除；站上墙顶、站上箱子、走下楼沿都走同一条查询。没有 `Body::grounded` 字段，也没有让求解器回写玩法标志。
- **两场景一帧**：`before_tick` 可以按场景顺序驱动两个玩家，两个世界各自 tick；相机只跟随 active 场景的玩家。玩家不拥有循环，循环也不认识玩家。
- **实测**（`cargo run --release -p trit-game --example player_demo`，120 Hz）：

```text
fall: 90 frames, centre y 451, grounded true, submits 90
jump: peak centre y 1509 (+1058 mm), landed y 451, grounded true
walk: centre x 2850, front x 3000 (wall face 3000), grounded true
render off: x 2850 -> 450 (-2400 mm), submits 391 -> 391, camera x 450
runtime: 511 ticks, 391 rendered frames, 120 skipped frames
```

**测试账**：+5 `trit-game`（落地、撞墙不穿且不爬、跳跃单边沿并落回、`Runtime` 钩子先于 tick 且相机后于 tick、两场景同帧各驱动一个玩家），默认 **481 → 486**、sqlite **486 → 491**。

**缺口**：只有 AABB，没有胶囊/台阶自动上台/斜坡；输入映射（按键→`PlayerInput`）仍在调用方，`InputFrame` 没有"按住"语义；相机跟随是 demo 的 `after_tick` 接线，不是运行时的内建策略；没有动画、没有角色状态机（走/跑/蹲），也没有网络预测。（台阶、坡道、走/跑/蹲、持键与内建相机已在 §5.69–§5.70 补上；胶囊与动画仍缺。）

#### 5.69 M1.91：玩家先有状态，才谈得上动画

上一节的玩家只有"走"和"跳"，落地就写速度。这一节把**意图**和**姿态**分开：`PlayerMotion` 是规则层算出来的状态，不是渲染层猜出来的。

- **状态不是输入**：`PlayerMotion { Idle, Walk, Run, Crouch, Air }` 每个 step 从 `grounded / moving / input.run / input.crouch` 重新推导。`Air` 优先；落地后蹲优先于走跑；没有位移是 `Idle`；按住 run 且移动是 `Run`，否则 `Walk`。输入只描述"想干什么"，状态描述"现在是什么"，动画图以后只读状态。
- **蹲是换盒子，不是换速度**：站立半长 `[150,450,150]`、蹲伏 `[150,250,150]`（300×500×300 mm）。`World::set_body_half_keep_feet` 保持脚底 y 不变，改半长、中心与 `prev`；站起来前先用 `overlaps_filtered(PLAYER_LAYER, WORLD_LAYER)` 查头顶，650 mm 净空下站不起来就继续蹲，不会把头顶进墙里。
- **跑和蹲各有速度**：walk 2 400、run 3 600、crouch 1 200 mm/s；`PlayerController::with_run_speed / with_crouch_speed / with_step_height` 可改，状态和速度同一条路径。
- **自动上台是几何查询**：只在"在地面、没跳、有水平意图"时，把当前盒朝移动方向探 2 mm 进唇口、向上抬 `step_height`（默认 300 mm），命中后按 10 mm 步进找最低净空，`World::teleport_body` 把 body 与 `prev` 一起搬过去。2 mm 不是随手写的：`Aabb::overlaps` 是严格小于，body 停在 `face - 1` 时 1 mm 探针正好落在面上、什么也看不到；贴脸 900 mm 高墙仍会被"抬高后仍重叠"拒绝。
- **斜坡是台阶，不是假斜面**：`add_stair_ramp(world, zone, from, to, width, rise_mm)` 把轴对齐的一段坡拆成不超过 `rise_mm` 的静态盒（1.2 m 高、300 mm 一级就是 4 级），玩家用同一套 step-up 走上去。AABB 求解器没有斜面形状；把斜面表达成它有的形状，比在窄相位里塞一个假法线诚实。
- **实测**（`cargo run --release -p trit-game --example player_demo`，120 Hz）：

```text
step: centre y 751, feet y 301, motion Walk, x 2552
ramp: 4 steps, centre x 4421, feet y 1201, grounded true
crouch: half y 250, motion Crouch, x 1050
crouch release under ceiling: half y 250 (still crouched: true)
```

**测试账**：玩家 5 → 13 条（新增 300 mm 台阶、650 mm 净空蹲/站、跑比走快、持键连走、内建相机、纯逻辑相机、坡道、owned 持键循环），world 新增 3 条 `teleport_body` / 保脚底换高。全量默认 **486 → 505**、SQLite **491 → 510**（M1.91–M1.93 合计）。

**缺口**：这一刻玩家还是 AABB；M1.94 起玩家已是真胶囊，见 §5.72。动画仍不在引擎里——引擎只给 `PlayerMotion`，clip、骨骼、混合属于视图层。

#### 5.70 M1.92：按住是一个值，相机跟随是一条运行时策略

- **held 是状态，不是事件**：`InputFrame.held: Vec<u32>` 排序去重，`InputFrame::held(iter)` 构造；`QueueInput::push_key(at_ns, key, down)` 记的是绝对按下集合，poll 时按时间应用变化并返回当前全量。`is_empty` 把 held 算进去，只有 held 的帧不会被当成空帧丢掉。
- **每个固定步都拿到同一份 held**：`Step` 新增 `held: &'a [u32]`，`events` 仍只给当帧第一步——边沿只发生一次，状态每个 step 都在。60 Hz 两步帧里按住 W 不会第二步就"松手"。
- **录制格式向后兼容**：文本仍是 `trit-input 1`，`frame` 行多一个可选 `held=65,87`；旧记录没有 held 解析为空；`Replay` 折叠多帧时 held 取最后一帧，释放后为空。
- **相机跟随进 Runtime**：`CameraFollow { scene, zone, body, eye_mm }`，`with_camera_follow / set_camera_follow`。`frame_owned_dt_with` 在 `scenes.tick` 之后、`after_tick` 之前把 camera 设到 `body.center + eye_mm - half_y`；`frame_owned_with_input_dt` 先把输入交给 `supply` 再走同一条路；纯逻辑的 `advance_owned_dt` 也走同一个 `apply_camera_follow`，关渲染时相机不会掉队。scene/body 消失就不动，不制造瞬移。
- **实测**：`held W: z 150 -> 1350 (1200 mm), held keys [87]`；`render off` 段相机 x 跟到 450，submits 391 → 391。
- **缺口**：按键到 `PlayerInput` 的映射仍是 `PlayerKeyMap::wasd` 这一张固定表，没有重映射 UI；没有网络预测/回滚。

#### 5.71 M1.93：资源引用下放到实体，保存要有事务边界

- **实体有 asset id**：`Body.asset` 为 0 表示"用帧默认"，非 0 时渲染用这个 id。`spawn_filtered_asset(..., asset)` 与 `set_body_asset` 是入口；世界只存 id，不存路径——路径表归 `LevelPack`。
- **场景 v3**：`SCENE_VERSION = 3`，头 `trit-world 3`，body 行 20 字段，末尾多 asset；v1/v2 的 19 字段照样读，asset 补 0，下次保存写 v3。`WorldSet` 的 `trit-scenes 1` 头不变，body 行按 19/20 字段兼容。
- **manifest v2**：`trit-pack 2` + `asset <id> <name> <path>`；`add_asset` 返回 id，`asset_path_by_id` 查路径，`unknown_asset_refs` 找出场景里引用了但 manifest 没有的 id，`load` / `save` 都拒绝悬空引用并返回 `PackError::UnknownAsset`。`trit-pack 1` 仍可读，按出现顺序补 id 1..。
- **保存是临时的，不是半成品**：`LevelPack::save` 先写同级 `.<leaf>.tmp-<pid>-<nanos>`，场景与 manifest 全写完后，目标不存在或为空才 `rename(temp, root)`；任何失败清理 temp，目标保持原样。仍拒绝覆盖非空目录——那是"合并旧包"的产品决定，不是事务能解决的。
- **实测**：三场景 12 body 的包 manifest **178 字节**，资产 id `crate=1` / `lamp=2`，缺资源 2 → 0，10 tick 后逐 body 相同；八场景 48 body 的场景文件 **4 287 字节**（v2 是 4 191，v3 每个 body 多一个 asset 字段）。
- **缺口**：资源只到引用，包不复制字节、不做流式加载；manifest 还没有 v3；静态体还没有逐实体 asset；`rename` 不是 fsync 级持久性。

#### 5.72 M1.94：胶囊是求解器形状，不是盒子的别名

- **形状在 L1**：`trit-spatial` 新增 `Capsule { radius_mm, half_height_mm }` 与 `Shape { Box, Capsule }`。胶囊是竖直 Y 向线段加半径，AABB 半长恒为 `[r, half_height + r, r]`；`half_height = 0` 时退化成球，不能为负。
- **窄相位是真正的距离场**：`capsule_box` 把胶囊看成线段，求线段到盒子的最近点，返回有符号距离和法线；线段点落进盒子时用 AABB 最便宜分离轴给出稳定的推开方向。`capsule_toi` 用保守推进（最多 24 次、目标间隙 1 mm），每步按当前法线算剩余距离与接近速度，永远不越过接触点，所以高速也不会穿薄墙。
- **滑动与去穿透**：`capsule_slide_with` 循环最多 `max_slides`，命中后移到接触点、沿法线推到 1 mm skin、去掉剩余速度的法向分量，可沿墙滑；开始和结束各做最多 4 次去穿透，处理出生即重叠与角落挤压。`Slider::capsule_filtered` 是公开入口，宽相位仍用胶囊 AABB，窄相位才用圆角。
- **求解器按形状分派**：`Mover.shape` 默认 `Box`；`add_capsule` / `add_capsule_mass` / `teleport_capsule` 建立胶囊 mover；`SpaceSim::step` 对 `Capsule` 走 `capsule_filtered`，对 `Box` 走原 `slide_filtered`，盒子路径逐位不变。
- **AABB 的 body 对 body 通道对胶囊关闭**：`swept_pass` / `resolve_pushes` / `observe_contacts` 遇到任一侧是胶囊就跳过。拿盒子的接触去近似圆角会报出实际不存在的深度；宁可暂时没有胶囊-对-body 的接触，也不输出假接触。胶囊目前只与静态几何碰撞。
- **World 存形状**：`Body.shape` 与 `half_mm` 并列，`half_mm` 永远镜像形状包络，插值与绘制不必分支；`spawn_capsule_filtered[_asset]` 建胶囊，`teleport_body` 按形状调 `teleport_capsule`，`set_body_capsule_keep_feet` 保脚底换胶囊（蹲/站）。
- **场景 v4**：`SCENE_VERSION = 4`，头 `trit-world 4`，body 行 21 字段，末字段为 `box` 或 `capsule:<r>:<hh>`；token 必须与 half extents 一致，不一致是坏文件而不是猜。v1/v2/v3 的 19/20 字段仍读成盒子，下次保存写 v4。
- **玩家是胶囊**：站立 `Capsule(150, 300)`（900 mm 高）、蹲伏 `Capsule(150, 100)`（500 mm 高），蹲/站分别走 `set_body_capsule_keep_feet`；`PlayerState.shape` 直接给出形状。`try_step_up` 仍是 AABB 几何查询，300 mm 台阶与 4 级坡的实测不变。
- **实测**（`cargo run --release -p trit-game --example player_demo`）：

```text
fall: centre y 451, grounded true
jump: peak centre y 1509 (+1058 mm), landed y 451
walk: centre x 2849, front x 2999 (wall face 3000)
step: centre y 751, feet y 301, motion Walk, x 2551
ramp: 4 steps, centre x 4421, feet y 1201
crouch: half y 250, motion Crouch
```

- **测试账**：sim +5（撞墙按半径停、落地在下半球、600 m/s 不穿 50 mm 薄墙、层过滤、100 mm 矮台阶上圆角外探 10 mm 而盒子会停在 850）、world +4（世界胶囊落地、v4 往返、v3 旧行仍是盒子、token 与半长不一致被拒）、game +1（站立/蹲伏形状），默认 **505 → 515**、SQLite **510 → 520**。
- **缺口**：胶囊只对静态几何；胶囊对 body、胶囊接触事件、摩擦/冲量都没有。`trit-check` 仍把胶囊当 AABB，圆角外的空间可能被保守地判成重叠。`SceneFrame` 契约只有盒子，软件光栅画出来的仍是包络盒——物理是胶囊，画面还没跟上。没有胶囊斜面/台阶自动上台之外的贴地吸附。

## 6. 依据

- Kim et al., *Post-Render Warp with Late Input Sampling Improves Aiming Under High Latency Conditions*, HPG 2020：只做旋转 warp 就能消掉 80ms 额外延迟带来的约 80% 瞄准性能损失。
- NVIDIA Reflex 2 / Frame Warp：低延迟模式 + 提交前重投影，实测 56ms → 27ms → 14ms。
- UE *Low-Latency Frame Syncing*：队列与线程同步不当，30Hz 下最坏可到 130ms。
- VR late latching：72Hz 下省 2–5ms，做法就是提交前最后一次写 view UBO。

#### 5.73 M1.95：胶囊对 body 走同一条圆角窄相位

- **接触法线是精确值**：`Contact` 在 `depth_mm` / `axis` 之外新增 `normal: [i64; 3]`，单位向量乘 1000，方向从 `other` 指向 `body`。盒对盒仍是六向轴之一；胶囊对盒、胶囊对胶囊是圆角最近点的真实法线。`axis` 保留为法线主轴，旧读法不用改，新读法不必从轴反推角度。
- **扫掠按平面裁剪**：`swept_pass` 原来只记“撞到哪个面”，现在每侧多一个 `plane: Option<[f64; 3]>`。盒对盒仍走 `clamp_to` 的轴裁剪；任意一侧是胶囊时用 `capsule_pair_toi` 求首次接触，`clamp_to_normal` 去掉进入分量、留 1 mm skin，再沿切向继续走。`t == 0` 的贴面帧保留切向计划，不会把沿墙滑动冻住。
- **冲量沿任意法线交换**：`apply_impulse_normal` 只改法线分量，切向速度原样保留；质量 0 视为无限大，质量相等时两边取共同法向速度。胶囊推盒、盒推胶囊、胶囊对胶囊都用同一条公式，不再因为形状不是盒子而跳过。
- **去穿透按形状分派**：`resolve_pushes` 遇到胶囊用 `capsule_pair_distance` 算 `SKIN_MM - distance`，沿法线把两边分开；盒对盒仍是原来的 Jacobi。推挤后回夹静态几何时，盒子走 `slide_filtered`，胶囊走 `capsule_filtered`，所以“被 box 挤到墙上”不会把胶囊当盒子塞回去。
- **接触观察也走圆角**：`observe_contacts` 对胶囊-盒、胶囊-胶囊用最近点距离，`depth_mm = -round(distance)`；对胶囊-静态体用同一个 `capsule_box`。不再整类跳过胶囊，也不会把包络盒的角报成接触。
- **胶囊对胶囊**：两个竖直胶囊的线段距离只需水平偏移与 Y 向间隙，`capsule_capsule_distance` 给出有符号距离和法线；`capsule_capsule_toi` 用同一套保守推进。两胶囊现在会互相停住，而不是穿过。
- **实测**（`cargo run --release -p trit-game --example player_demo` 逐项不变）：

```text
fall: centre y 451, grounded true
jump: peak centre y 1509 (+1058 mm), landed y 451
walk: centre x 2849, front x 2999 (wall face 3000)
step: centre y 751, feet y 301, motion Walk, x 2551
ramp: 4 steps, centre x 4421, feet y 1201
crouch: half y 250, motion Crouch
runtime: 511 ticks, 391 rendered frames, 120 skipped frames
```

- **测试账**：sim 胶囊 5 → 10（胶囊推 box、box 推胶囊、高速胶囊不穿薄 body、圆角法线、两胶囊互停；前 3 条同时断言等质量交换后的速度）、game 14 → 15（玩家把动态 box 推走且不重叠）。默认 **515 → 521**、SQLite **520 → 526**、`crc-soft` **521**。
- **缺口**：只有平动，没有角速度/滚动；没有摩擦、接触点、冲量大小，法线只用于分离与法向速度；胶囊对胶囊假定两段都竖直，倾斜胶囊不在契约内。`trit-check` 仍按 AABB 体检，`SceneFrame` 仍画包络盒。

#### 5.74 M1.96：胶囊从求解器走进画面，但不把身体塞进渲染器

- **契约没有形状槽**：LSSMJ v0.2 的 `InstanceView` 只有 `id / asset / transform_m / prev_transform_m / flags`。不改外部仓，也不把 `Body` 塞进渲染器；`trit-view-adapter::shape_hint` 把可选胶囊压进 `flags` 的高 24 位：bit 8–9 是 kind，bit 10–20 是半径（毫米），bit 21–31 是半高（毫米）；低 8 位原样留给后端（bit 0 仍是 `trit-swrast` 的 hot tint）。
- **11 位是故意的有损上限**：半径/半高各 0–2047 mm。玩家 150/300 在范围内；更大的胶囊返回 `None`，`flags` 不写 hint，渲染器继续画包络盒——宁可退回旧画面，也不画一个缩小的假胶囊。
- **运行时只写 hint，不做渲染决定**：`Runtime::owned_instances` 读 `Body.shape`，`Shape::Capsule` 调 `shape_hint::with_capsule(0, r, h)`，`Shape::Box` 保持 0。`trit-game`、`trit-world` 都不知道 hint 存在；换一个后端，hint 被忽略，实例仍有正确的相机相对位置。
- **软件光栅真的画圆角**：`trit-swrast` 解码 hint 后生成 20 段圆柱 + 两端各 6 圈半球（480 三角形），把每个三角形投到屏幕、按面法线做平面着色、写同一张 z-buffer。盒子路径一行未改，旧场景的像素哈希不变。
- **实测**（`cargo run --release -p trit-swrast --example capsule_demo`）：

```text
capsule 480x270: 480 triangles, 4016 covered px, hash 25941f3ea3563c38
```

  画面里上下两端是圆的，不是包络盒的直角；`capsule_demo` 输出 `capsule.ppm`（已加 `.gitignore`）。Windows 上三角形数与覆盖像素相同，像素哈希是 `7bfeb1aedf087142`——`f32` 三角函数在两边有末位差，着色跟着差一点，不是形状不同。
- **测试账**：view-adapter +3（hint 往返/低 8 位保留、超限拒绝、0 半径不是胶囊）、runtime +1（胶囊 body 的 `flags` 到帧里仍是 `(150,300)`，盒子没有 hint）、swrast +1（同一帧的胶囊中段比顶帽宽，证明走的是圆角网格而不是盒子）。默认 **521 → 526**、SQLite **526 → 531**、`crc-soft` **526**。
- **缺口**：盒子仍按 asset 派生尺寸画，没有真实半长；hint 是渲染提示不是权威形状，后端可忽略；没有旋转、没有近平面裁剪（跨近平面整三角形丢弃）；LSSMJ 的 `InstanceView` 仍未拥有形状，正式契约要等外部仓加字段。

#### 5.75 M1.97：体检也认识胶囊，但保持第二双眼睛

- **形状进检查体，不进求解器**：`trit-check::Body` 多一个 `shape: Shape`，默认 `Box`；`with_capsule` 只换窄相位，不改位置、速度或层。`aabb()` 对盒子在 M1.97 时仍是 `half_mm` 立方体（M1.103 起按三轴半长），对胶囊用 `Capsule::half_extents()` 的真包络；地面、越界、粗相位、扫掠粗筛都读这个包络。
- **胶囊对盒**：`capsule_box_depth` 把竖直胶囊看成一条线段，算线段到 AABB 的最近距离 `d`，深度是 `radius - d`。包络在圆角外重叠、实际距离仍大于半径时，深度为 0——这正是旧 AABB 体检会误报的角。
- **胶囊对胶囊**：`capsule_capsule_depth` 只算两个竖直段的水平轴距与 Y 向间隙，再和两半径之和比较。两个胶囊斜着放、包络在 x/z 各叠 50 mm 但轴距 353 mm 时，不再报重叠。
- **盒子对盒子没变**：仍走 `Aabb::penetration` 的最薄轴；粗相位改成 `contact(eps)` 只做“可能相交”的筛，最终深度仍由原公式给。
- **world 桥接保留形状**：`bodies_of` / `Checker` 从 `trit_world::Body.shape` 复制 `Shape::Capsule`，盒子在 M1.97 时仍按 `smallest_half` 折成内切立方体（M1.103 起直接复制三轴半长）。世界不参与判定，检查器也不回写世界。
- **实测**（`cargo test -p trit-check`，新增 4 条单元 + 1 条 world 桥接）：
  - 胶囊与盒子包络在 x/z 各叠 10 mm、圆角最近点 198 mm：旧 AABB 报 10 mm，新窄相位报 0。
  - 胶囊轴到盒子面 120 mm、半径 150 mm：报 30 mm。
  - 两胶囊斜放、包络各叠 50 mm、轴距 353 mm：报 0；轴距 250 mm 时报 50 mm。
- **测试账**：check 74 → 79（+4 胶囊窄相位 +1 world 桥接），默认 **526 → 531**、SQLite **531 → 536**、`crc-soft` **531**。
- **缺口**：`pass-through` / `static-pass-through` 仍用包络扫掠，圆角切过薄墙的角仍可能保守报；体检的窄相位是独立实现，和 `trit-sim` 的圆角公式不共享代码，二者可能各自漂移（这是有意的第二双眼睛，不是复用）；只支持竖直胶囊，静态几何仍只有盒子。

#### 5.76 M1.98：穿模判定也走胶囊窄相位

- **盒-盒仍是精确 slab**：`pair_sweep_toi` 在两侧都是盒子时直接调 `sweep_toi`，公式、数值和旧报告一行未改；胶囊只在“任一侧是胶囊”时接管，所以这次没有把已经稳定的盒子扫掠换成近似求根。
- **胶囊对盒是距离求根**：把胶囊看成竖直线段，`capsule_box_axis_distance` 给出线段到 AABB 的最近距离；碰撞条件是 `distance - radius <= 0`。沿线性路径这个间隙是凸函数（到凸集的距离是凸的），`swept_distance_toi` 先用 80 步三分找最小值，若最小值仍大于 0 就判无接触；否则在 `[0, t_min]` 上 60 步二分找首次过零，返回的 `toi` 再乘路径长度就是首次接触前的位移。
- **胶囊对胶囊同一条路**：`capsule_capsule_axis_distance` 算两竖直段水平轴距与 Y 向间隙，阈值是两半径之和；盒对胶囊则反过来把胶囊固定、盒子中心沿路径走，仍用同一个 `capsule_box_axis_distance`。三种组合共用一个 `swept_distance_toi`，没有为每种组合各写一套 TOI。
- **起点判定改成形状判**：旧代码用 `start.overlaps(&target)` 跳过“起点已重叠”，胶囊的包络在圆角外可能重叠而实际形状没有；这会挡住一次真实的穿越。现在 body-body 用 `pair_depth_at`，body-static 用 `body_aabb_depth_at`，只有形状真的叠了才跳过。终点仍由逐帧 `interpenetration` / `static-overlap` 负责，sweep 不会重复报。
- **静态几何也分派**：`static-pass-through` 的盒子路径继续 `sweep_toi`，胶囊路径走 `swept_capsule_box_toi`；静态入口没有“另一个 body”的宽相位，逐 body 循环不变。
- **实测**（`cargo test -p trit-check`，新增 5 条单元）：
  - 胶囊斜着切过盒角：路径到最近角 170 mm，胶囊半径 150 mm，包络扫掠跨 212 mm；旧包络会报穿越，新距离判 0 条 `pass-through`。
  - 胶囊正面穿 20 mm 薄墙：轴从 −500 到 +500，首次接触在墙面前 150 mm，报 **340 mm** 位移，与解析值一致。
  - 两胶囊斜着擦过：最近轴距 354 mm，半径和 300 mm；包络在斜向跨 424 mm，旧判会报，新判 0 条。
  - 同一胶囊穿静态薄墙报 **340 mm** `static-pass-through`；斜切静态盒角报 0 条。
- **测试账**：check 79 → 84（+5 条扫掠胶囊），默认 **531 → 536**、SQLite **536 → 541**、`crc-soft` **531 → 536**；`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **缺口**：只支持竖直胶囊；胶囊-胶囊扫掠假定另一个胶囊在整段路径上静止（与旧 body sweep 只挑一个 mover 的限制一致）；每对候选最多 140 次 `f64` 距离求值，只发生在通过宽相位的少数 pair 上；没有旋转胶囊，也没有把 `trit-sim` 的保守推进 TOI 搬过来——体检仍是独立实现，保留第二双眼睛。

#### 5.77 M1.99：两边都动时，扫掠要在相对帧里算

- **旧扫掠只挑一个 mover**：`swept_pairs` 产生候选后，旧代码取第一个有 `prev_center_mm` 的体当 mover，另一个体用**当前**位置当靶。两个体相向而行时，各自只扫到对方的新位置，两个扫掠都可能停在空处——两端不重叠，报告却是 `clean`。
- **相对位移**：`a_prev = a.prev.unwrap_or(now)`、`b_prev` 同理，`a_delta = now - prev`。取位移较大的体当报告主体，扫掠位移是 `a_delta - b_delta`，另一个体固定在 `other_prev`。盒-盒仍用 `sweep_toi`；胶囊仍用 `swept_distance_toi`，只是另一个胶囊/盒的中心取起始位置。
- **起点和终点都在形状层判**：`pair_depth_at(mover, mover_prev, other, other_prev)` 查起点，`pair_depth_at(..., now, ..., now)` 查终点；只有两头都不叠才扫。包络角仍然只用于宽相位和 `tunneling` 门槛。
- **`amount_mm` 的口径**：单动时相对位移等于原位移，旧数字逐位不变；双动时它是**相对接近距离**（`|a_delta - b_delta| * toi`），不是某一个体自己走过的路。这样“首次接触前还差多少”在双动场景里仍然可读；文档和测试都按这个口径写。
- **实测**（`cargo test -p trit-check`，新增 2 条）：
  - 两个 20 mm 盒子各走 200 mm 相向而行：旧扫掠的 mover 只走 200 mm，靶在对方的新位置，扫不到；相对扫掠闭合 400 mm，在 **180 mm** 处首次接触，报 1 条 `pass-through`（id 1 / other 2）。
  - 两个半径 10 mm 的胶囊同样各走 200 mm：半径和 20 mm，相对闭合 400 mm，同样在 **180 mm** 处首次接触，报 1 条。
- **测试账**：check 84 → 86（+2 双动），默认 **536 → 538**、SQLite **541 → 543**、`crc-soft` **536 → 538**；`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **缺口**：仍只支持竖直胶囊；静态几何没有“两边都动”的问题，路径不变；双动时报告只点名位移较大的体，另一个只在 `other` 里；没有旋转、没有角速度，也没有把求解器的保守推进 TOI 搬过来。

#### 5.78 M1.100：胶囊的 tunneling 门槛用窄宽度，不用包络半高

- **旧门槛被身高带偏**：`Body::widest_half_mm` 返回包络的最大半长，玩家胶囊是 `Capsule(150, 300)`，包络 y 半长 450。`CheckConfig::tunnel_widths` 默认 2，旧式 `2 × 450 × 2` 得到 **1800 mm**，一个 600 mm 的快速步进看起来仍然“没超过两个身位”，`tunneling` 预筛不会响。可它的实际横向宽度只有 300 mm，600 mm 已经能跨过一堵薄墙。
- **拆成两个半长**：`widest_half_mm` 继续服务宽相位格（格要覆盖整个包络，避免漏 pair）；新增 `tunneling_half_mm`：盒子取 `half_mm`，胶囊取 `radius_mm`。`check` 的 tunneling 条件改用后者，公式不变，仍是 `tunnel_widths × half × 2`。
- **实测**（`cargo test -p trit-check`，新增 1 条）：胶囊从 x=0 移到 x=700，默认门槛 600，报 1 条 `tunneling`、`amount_mm = 700`；同样形状走 599 mm 不报。旧实现两种都不报。
- **测试账**：check 86 → 87，默认 **538 → 539**、SQLite **543 → 544**、`crc-soft` **538 → 539**；`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：只改诊断门槛，不改 `Body::aabb()`、粗相位、`sunk`/`floating`、越界或扫掠；胶囊仍是竖直的，没有旋转。

#### 5.79 M1.101：Gate 也要看见“穿过去后终点干净”

- **旧账本漏项**：`Gate::judge_source` 只统计 `Interpenetration` / `StaticOverlap` 和 `OutOfBounds`，完全不看 `PassThrough` / `StaticPassThrough`。一次真实穿越可以以“两端都不重叠”收尾，Gate 于是返回 `clean` 或 `resolved`——这正是 Gate 要防的“干净是假象”。
- **新裁决 `Crossed`**：`GateVerdict::Crossed { crossings, travel_mm, zone }`，`crossings` 是两类 pass-through finding 的条数，`travel_mm` 是最长一次首次接触前的位移，`zone` 是区号。`Gate::crossed()` 计次，`worst_crossed_mm()` / `worst_crossed_zone()` 记住最深一次；`is_ok()` 要求 `crossed == 0`，`summary()` 多一段 `N crossed (worst M mm)`。
- **优先级**：越界 > 穿越 > 重叠四态。越界仍最高，因为边界不是几何；穿越高于 residual / unexplained，因为终点干净会掩盖它，而重叠至少留下证据。`severity` 同步为 Crossed 4、OutOfBounds 5。
- **入口收成纯函数**：`verdict_for(zone, &Report, pushed)` 只做台账映射，`judge_source` 只负责逐区收集报告与更新 worst。新增 2 条单元：同一报告里 30 mm `Interpenetration` + 340 mm `PassThrough` + 420 mm `StaticPassThrough` → `Crossed { crossings: 2, travel_mm: 420 }`；再加 12 mm `OutOfBounds` → 仍是 `OutOfBounds`。
- **测试账**：check 87 → 89，默认 **539 → 541**、SQLite **544 → 546**、`crc-soft` **539 → 541**；`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：只改 Gate 的台账，不改 `check_bounded` 的穿越判定；`Gate` 仍逐区调用 `check_bounded`，所以 `StaticSweep` 仍不在这场账里（它由世界桥接单独折进报告）。穿越只是“报告里已有 finding”的聚合，不新增几何检测。

#### 5.80 M1.102：Gate 也读静态扫掠，移动的墙不能靠“终点干净”溜过去

- **旧盲区**：M1.77 把 `StaticSweep` 留给世界桥接，`Gate` 有意不覆盖；M1.101 的 `Crossed` 也只收 `PassThrough` / `StaticPassThrough`。于是一个平台从身体里穿过去、最后两端都不重叠，Gate 仍可能判 `clean`。
- **逐区折进同一份报告**：`judge_source` 在 `check_bounded` 之后调用已有的 `record_sweeps(world, Some(zone.id()), &self.config, &mut report)`。sweep 本来就由编辑记录、只活一 tick；这里只是把它放进本区的报告，和 M1.76 的 `check_world` / `Checker` 用同一个桥接。
- **`StaticSweep` 进 `Crossed`**：`verdict_for` 的穿越分支从两类 pass-through 扩成 `PassThrough | StaticPassThrough | StaticSweep`；`crossings` 是条数，`travel_mm` 是最大位移，`zone` 是本区。它不新增几何算法，也不改变世界里的 sweep 记录。
- **实测**（`cargo test -p trit-check --test gate`，新增 1 条集成）：40 mm 平台在 250 ms 内上移 500 mm，穿过 200..400 的 200 mm 身体；世界记录 1 条 sweep，Gate 返回 `Crossed { crossings: 1, travel_mm: sweep.travelled_mm, zone: Some(1) }`，`crossed()` / `worst_crossed_mm()` / `worst_crossed_zone()` 同步，`is_ok()` 为 false。
- **测试账**：check 89 → 90，默认 **541 → 542**、SQLite **546 → 547**、`crc-soft` **541 → 542**；fmt 与 clippy 通过。
- **构建目录**：Windows 本地 `target-dir` 从已写满的 D: 换到 E:（`E:/cargo-target/trit-engine`），已有 2.83 GB 构建缓存已拷入；`scripts/dev-env.ps1` 的候选盘顺序改为 E > D > C。CI 仍用 `CARGO_TARGET_DIR=target` 覆盖。


#### 5.81 M1.103：检查体保留三轴半长，薄板不再被折成立方体

- **旧近似**：`trit-check::Body` 只有一个 `half_mm: i64`，`aabb_at` 用 `Aabb::cube`。世界桥接 `push_zone` 先取 `smallest_half(body.half_mm)`，所以一个 1000×20×1000 的薄板变成 20×20×20，一个 100×1000×100 的立柱变成 100×100×100。方向是低报：Gate 看不见薄板远端的重叠，也看不见立柱上半段的墙。
- **新形状**：`half_mm` 改成 `[i64; 3]`，与 `trit_world::Body` 同名同形。`Body::new` 仍收一个值并展开成三个相等半长，旧调用逐位不变；新增 `Body::new_box(id, space, center, [hx, hy, hz])` 和 `Body::with_half_extents`。负半长在构造时夹到 0，避免倒置 AABB。`with_capsule` 把三个半长都设成半径，胶囊包络仍由 `Capsule` 决定。
- **三轴进所有窄相位**：`aabb_at` 用 `Aabb::new` 按三个半长建包络；box-box 重叠继续走 `Aabb::penetration`，现在拿到的是真实三轴；body-static 的 `body_aabb_depth_at` 也看到真实包络；盒-胶囊扫掠分支原来用 `mover.half_mm` 建立方体，现在按 `[hx, hy, hz]` 建盒。
- **world 桥接不再折**：`push_zone` 改成 `Body::new_box(..., body.half_mm)`，删除 `smallest_half`；胶囊随后由 `with_capsule` 覆盖。盒子、胶囊、层、上一位置、形状的搬法不变。
- **tunneling 门槛取三轴最小**：盒子从单一半长改成 `min(hx, hy, hz)`。这不是新口径：M1.100 已经把“身宽”从包络半高改成窄宽度，三轴盒只是把同一个原则落到每个轴；宽相位格仍用 `widest_half_mm` 的最大包络。
- **实测**（`cargo test -p trit-check`，新增 3 条单元 + 改写 1 条桥接）：
  - 100×1000×100 的高盒（中心 y=500）与 40 mm 立方体（y=800）在 x 上叠 30 mm：旧 50 mm 立方体只到 y=550，判 0；新体报 1 条 `interpenetration`、深度 30 mm。
  - 同一高盒与 y=800 的 40 mm 静态盒：旧体判 0；新体报 1 条 `static-overlap`、深度 30 mm。
  - 高盒沿 x 走 600 mm 穿过 y=700..900 的胶囊：旧立方体从胶囊下方走过，判 0；新体在 **300 mm** 处首次接触，报 1 条 `pass-through`。
  - 世界桥接的 1000×20×1000 薄板保留 `half_mm = [500, 10, 500]`，`aabb()` 与源 `Aabb` 逐位相同。
- **测试账**：check 90 → 93，默认 **542 → 545**、SQLite **547 → 550**、`crc-soft` **542 → 545**；`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **没破的边**：仍只支持轴对齐盒和竖直胶囊，没有旋转/OBB；`trit-check` 仍不依赖 `trit-sim` / `trit-game`；`trit-world` 不依赖 `trit-check`；`Gate` 的入口与 `Crossed` 语义未改；场景存档里的 body `half_mm` 本来就是三轴，格式不需要升级。
- **历史更正**：§5.42.2 / §5.44.5 / §5.75 里“检查体只有立方体半长”“world 桥接取最小轴”的描述，自本节起不再成立；那几节保留原文作为当时记录，缺口已在本节闭合。


#### 5.82 M1.104：静态扫掠也按形状算，胶囊的圆角不再被包络代替

- **旧近似**：`collect_sweeps` 把 `body.aabb()` 同时用于两件事——判断起点/终点是否已经重叠，以及作为 `sweep_toi` 的靶。对盒子这是精确的；对胶囊，`aabb()` 是 300×900 的包络，圆角外的空间也被算进去。结果是双向错：擦过圆角会多记一条扫掠；终点只在圆角外、包络却叠了 10 mm 时，整条路径会被“已经重叠”跳过，真穿越反而丢失。
- **端点改形状判**：新增 `body_overlaps_box`：盒子用 `body.aabb().overlaps(boxed)`，胶囊用 `capsule_box_gap(...) < 0`。起点或终点真的叠了才跳过，包络不再有投票权。
- **扫掠按形状分派**：`body_sweep_toi` 对盒子保持 `sweep_toi(old, delta, &body.aabb())`，数值与旧实现逐位一致；对胶囊把墙固定在 `old`，让胶囊走反向位移 `-delta`，用 `capsule_box_gap` 沿路径求首次过零。胶囊到盒的距离沿直线路径是凸函数，所以先 80 步三分找最小值，最小值仍大于 0 就判无接触，否则在 `[0, t_min]` 上 60 步二分找第一个根。
- **两条入口共用**：`World::move_static` 和 `World::advance_platforms` 都调用 `collect_sweeps`，所以滑门、电梯、移动平台三条历史记录同时改口径；`StaticSweep.travelled_mm` 仍是“路径长度 × 首次接触比例”，没有换单位。
- **实测**（`cargo test -p trit-world --test static_sweeps`，新增 2 条集成）：
  - 100 mm 盒子沿 x 从 −500 走到 +500，y = −50..50、z = 130..230；胶囊包络在 y/z 都与它叠，但真实最近距离是 **164 mm**（半径 150），旧包络扫掠会记一条，新实现 0 条。
  - 160 mm 盒子从 x = −500 走到 +220，y = 0..160、z = 140..300；终点包络与胶囊在 x/z 各叠 10 mm，真实间隙 **198 mm**。旧代码因终点包络重叠直接跳过整条路径；新实现记录 1 条扫掠，首次接触在 **366 mm**（盒子右沿碰到胶囊圆角）。
- **测试账**：默认 **545 → 547**、SQLite **550 → 552**、`crc-soft` **545 → 547**；`trit-check` 仍是 93 项（这次只动 L2 的历史记录，不动体检）；`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **代价**：每个胶囊候选在通过端点判后最多做 140 次 `f64` 距离求值；只发生在一次几何编辑/平台移动的路径上，不是每 tick 的宽相位。盒子候选仍只做一次 slab 扫掠。
- **缺口**：只支持竖直胶囊，没有旋转/OBB；`capsule_box_gap` 在段完全进入盒子时只返回一个负数，不提供分离法线（历史记录只需要符号和过零点）；平台的“乘客搬运”仍按包络 footprint 判定，不在这次口径里；`trit-check` 仍保留自己的独立胶囊距离实现，不调 L2 的这份。


#### 5.83 M1.105：平台乘客按形状判，胶囊的包络角不再算“站着”

- **旧近似**：`advance_platforms` 找乘客只看 `body.aabb()`：底面与平台顶面差在 `RIDE_SKIN_MM`（2 mm）内，且 x/z 包络与平台 footprint 相交，就判为站立并整箱平移。对盒子这是精确的；对胶囊，300 mm 宽的包络会在平台边缘与顶面相交，而真实底部球面离平台还有 7.7 mm，结果是把一个斜靠在边缘的胶囊当乘客带走。
- **形状分派**：新增 `World::rides_platform(body, platform)`。垂直条件共用——包络底边与平台顶面差 ≤ 2 mm；水平条件按形状分：盒子保持原来的 AABB footprint 相交，胶囊要求**底部点**（即 `center_mm` 的 x/z）落在平台顶面矩形内（含边）。胶囊的包络仍用于垂直底边和搬运平移，但不再用它决定“踩没踩到”。
- **搬运不变**：乘客仍是把原 AABB 平移平台 delta 后 `space.place_body`，只改位置、不改速度，`prev` 仍是搬运前的位置；非乘客继续由 `collect_sweeps` 记录。胶囊被搬运后求解器仍可能因接触 skin 把它再推 1 mm，测试因此用 140..=142 的区间，而不是逐位相等。
- **实测**（`cargo test -p trit-world --test platforms`，5 → 7 条）：
  - 半径 100、半高 100 的胶囊，中心 y=240、底边 40，站在顶面 40 的 200×40×200 平台上；平台以 1 m/s 上升 100 ms，胶囊底边到 140（求解器接触后 141），`static_sweeps()` 为空。
  - 同一胶囊中心 x=140，平台 x = −100..100：包络伸到 40..240，旧 footprint 判会相交；真实最近点是平台顶角 (100, 40)，到底部球心 (140, 140) 距离 107.7 mm > 半径 100。平台横移 500 mm 后胶囊 x 仍是 140，不被带走。
- **测试账**：默认 **547 → 549**、SQLite **552 → 554**、`crc-soft` **547 → 549**；world 87 → 89，`trit-check` 仍 93。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：只处理竖直胶囊；胶囊中心在顶面外但球面真的搭在顶角上，也算“没站在顶面”，不搬运——这是有意的保守规则，避免把边缘擦碰当成乘坐。平台仍只搬位置，不给乘客加速度或摩擦；旋转胶囊、斜坡顶面、平台上的相对滑动都还没有。


#### 5.84 M1.106：盒子也把真实三轴半长送进画面

- **旧画面**：`trit-swrast` 对没有胶囊 hint 的实例一律画立方体，半边长是 `0.5 + (asset % 3) * 0.35` 米。这是按 asset id 编出来的尺寸，和世界里的 `Body.half_mm` 无关：1000×20×1000 的薄板、100×1000×100 的立柱都会画成同样的 1.0–2.4 m 立方体。
- **第三个 hint kind**：`shape_hint` 新增 `KIND_BOX`。22 位 payload 放三个 7 位半长（bit 10..30），剩下 1 位（bit 31）是 coarse。细档 20 mm 单位、最大 2540 mm；任一轴超过 2540 mm 时整盒切到粗档 40 mm 单位、最大 5080 mm。编码按最近单位四舍五入，0、低于半个单位或超出 5080 mm 的盒子不写 hint，继续走后端回退；负半长在 `with_box` 里按 0 处理。
- **运行时写入**：`Runtime::owned_instances` 对 `Shape::Box` 调 `shape_hint::with_box(0, body.half_mm)`，胶囊分支不变。`InstanceSpec.flags` 的低 8 位仍留给后端，两种 kind 不重叠。
- **光栅分派**：`trit-swrast` 在胶囊分支后读 `decode_box`。有 hint 时用三个半长建 `AabbM` 做视锥剔除，`project_box` 按每轴半长投八个角，`draw_cube` 仍画六个面；没有 hint 的实例保持原来的 asset 立方体回退。`project_cube` 因此改成接受 `[f32; 3]` 的 `project_box`。
- **实测**（新增 4 条 hint 单测 + 1 条渲染）：
  - `[500, 20, 1000]` 细档往返为原值，低 8 位 backend flags 保留，`decode_capsule` 不认它。
  - `[10, 11, 29]` 都落到 20 mm；`[9, 500, 500]` 因有轴不足半个单位不写 hint；`[2530, 500, 500]` 读到 2540。
  - `[5000, 100, 5000]` 走 coarse，读回 `[5000, 120, 5000]`；超过 5080 的轴返回无 hint。
  - 同一相机下，`[500, 100, 100]` 薄盒的 covered pixels 小于 `[500, 500, 500]` 的一半，证明画面用的是三轴而不是 asset 立方体。
- **测试账**：默认 **549 → 554**、SQLite **554 → 559**、`crc-soft` **549 → 554**；view-adapter 61 → 65，swrast 20 → 21，world 仍是 89、check 仍是 93。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **代价与边界**：20/40 mm 量化是给参考光栅看的，不是权威几何；超过 5080 mm 半长的盒子仍没有 hint，回退仍是 asset 立方体。只处理轴对齐盒，旋转、OBB、网格和每实例材质都没有；LSSMJ `InstanceView` 契约未改，仍只借 `flags` 的保留位。


#### 5.85 M1.107：静态几何也进帧，地板和墙不再只存在于碰撞世界

- **旧画面**：`Runtime::owned_instances` 只遍历 `world.bodies()`。`World` 的 `StaticBox`（地面、墙、门、平台）只进求解器和体检，不进 `SceneFrame`；一个只有静态几何的场景在画面上是空的。M1.106 把盒子的真实半长送进画面后，这个缺口更明显：尺寸对了，但没有实例可画。
- **静态实例**：`owned_instances` 在 body 之后按 zone 追加 `zone.statics()`。位置取 `Aabb::center()`，半长取 `Aabb::half(0..2)`，`asset` 用帧默认值（静态体还没有逐实体 asset），`prev_position` 为 `None`（静态体没有上一姿态，移动平台因此不做位姿插值），`flags` 用 `shape_hint::with_box`。
- **id 命名空间**：body id 是世界级、静态 id 是 zone 级，直接混用会撞。新增 `static_instance_id(zone, id)`：bit 63 标记 static，bit 32..63 放 zone，bit 0..31 放静态 id；两个 zone 的同号静态因此不同。超出 32 位的 zone/id 会被截断，当前 id 范围远小于此。
- **large box kind**：`shape_hint` 的第三个 kind 用 100 mm 单位、3×7 位，覆盖到 12 700 mm；`box_hint` 按最大轴自动选 20 mm（≤2540）、40 mm coarse（≤5080）或 100 mm large（≤12 700）。地板、长墙这类超过 5 m 半长的静态盒终于有真实尺寸，不再一律回退 asset 立方体。
- **实测**：
  - 两个 zone 各一个静态盒（500³ 与 500×100×100），帧里正好两个实例；id 分别等于 `static_instance_id(0, id0)` / `static_instance_id(1, id1)`，`decode_box` 读回真实三轴，asset 是帧默认 42，`prev_transform_m` 为 `None`。
  - `world_in_loop` 的 8 个 zone 各有一面 200³ 墙：实例数从 64 变成 **72**（64 body + 8 static），id 集合仍有 72 个不同值，asset 全是 42。
- **测试账**：默认 **554 → 556**、SQLite **559 → 561**、`crc-soft` **554 → 556**；view-adapter 65 → 66，runtime 72 → 73，world 仍是 89、check 仍是 93。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：静态体没有逐实体 asset、没有旋转/OBB、没有上一姿态；半长超过 12 700 mm 的静态盒仍无 hint，回退仍是 asset 立方体。静态实例只影响画面，不改变碰撞、平台搬运、`Gate` 或场景格式。

#### 5.86 M1.108：静态体有 asset，移动平台有上一姿态

- **旧画面**：M1.107 把静态几何送进帧，但 `Runtime::owned_instances` 给所有静态体都用帧默认 asset；地板、墙、门、平台无法各自指向一个资源。移动平台又把 `prev_position` 固定成 `None`，120 Hz 画面里的平台只能跟着 60 Hz 的 tick 一跳一跳，不能像 body 那样插值。
- **asset 不进求解器**：`World` 在 `StaticBox` 旁边维护 `static_assets: HashMap<u64, u64>`，键是世界级静态 id（M1.74 起不再复用）。`StaticBox` 仍由 `trit-sim` 拥有，不知道包、文件或渲染器；查询和碰撞逐位不变。新入口是 `add_static_asset` / `add_static_filtered_asset`，旧 `add_static` / `add_static_filtered` 仍写 0；`set_static_asset(zone, id, asset)` 校验 zone，`static_asset(id)` 只按世界级 id 查，`0` 会清掉而不是存一个假资源。
- **场景格式 v5**：`SCENE_VERSION = 5`，static 行从 11 字段变 12，末尾多一个 asset。v1–v4 的 11 字段仍读，asset 补 0；下次保存写 v5。body 行不变，v4 的 shape token 仍按原规则解析。
- **平台上一姿态**：`World` 另存 `static_prev: HashMap<u64, Aabb>`，只由 `advance_platforms` 写入。每个平台 tick 都记录移动前的盒子，包括 `delta == [0, 0, 0]` 的那一 tick——平台停下时上一帧和当前帧必须是同一个盒子，不能重放上一 tick 的运动。`move_static` 是瞬移，会清掉该 id 的上一姿态，滑门不会被插值抹成一条轨迹。
- **运行时只复制**：`owned_instances` 用 `static_asset(id)` 覆盖帧默认 asset，用 `static_prev_aabb(id)` 填 `prev_position`；没有上一姿态的墙仍是 `None`。`trit-swrast` 不需要新代码，它原本就按 `prev_transform_m` 和 `alpha` 插值。
- **实测**：
  - 两个 zone 的静态盒，近处设 asset 7、远处不设：帧里分别是 7 和帧默认 42；普通静态的 `prev_transform_m` 仍为 `None`。
  - 1 m/s 的横移平台，第一帧没有上一姿态；第二帧的 `prev_transform_m` 存在，且与当前 `transform_m` 的距离大于 1 mm，证明上一盒子确实来自 tick 前而不是当前盒子。
  - `statics.rs` 的 asset 生命周期：设置、清零、按错误 zone 设置失败、删除后清空；场景往返保留 asset 9。
- **测试账**：默认 **556 → 558**、SQLite **561 → 563**、`crc-soft` **556 → 558**；world 89 → 90，runtime 73 → 74，view-adapter 仍 66、swrast 仍 21、check 仍 93。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：asset 是视图元数据，不参与碰撞、求解器或 `Gate`；平台只做位置插值，仍不给乘客摩擦、加速度或相对滑动；静态体仍没有旋转/OBB、没有逐实体材质和动画；`SceneFrame` 与 LSSMJ `InstanceView` 契约未改，仍用既有的 `prev_transform_m` 与 `asset` 字段。

#### 5.87 M1.109：关卡包也校验静态体的 asset

- **旧缺口**：M1.108 让静态体能写 `asset`，但 `LevelPack::unknown_asset_refs` 只遍历 `zone.bodies()`。一个 manifest 只声明了箱子资源、地板却指向 id 99 的包，保存和加载都会放行；运行到画面时才发现这个 id 没有路径。
- **同一条规则覆盖两类实体**：`unknown_asset_refs` 现在同时扫 body 和 `zone.statics()`，静态体通过 `world.static_asset(wall.id())` 读 id。两类实体共用 manifest 的 asset id 空间，所以“地板和箱子一样要声明”不是新增契约，而是把 M1.93 的规则补全。
- **错误文案改成中性**：`PackError::UnknownAsset` 从“body references”改成“scene references”，不再暗示只有 body；`save` 与 `load` 继续在写文件/返回包之前拒绝，并保持排序去重。
- **实测**：
  - 一个静态体指向 99、manifest 没声明：`unknown_asset_refs()` 返回 `[99]`，`save` 返回 `UnknownAsset(99)`，目标目录不存在。
  - manifest 声明 wall 资源（id 1）、静态体也写 1：引用为空，保存后重新加载仍为空；说明静态 asset 与 body asset 走同一张表。
- **测试账**：默认 **558 → 560**、SQLite **563 → 565**、`crc-soft` **558 → 560**；world 90 → 92（关卡包 9 → 11），runtime 仍 74，view-adapter 仍 66、swrast 仍 21、check 仍 93。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：这里只校验“id 有没有声明”，不检查文件是否存在——后者仍是 `missing_assets` 的职责；也不把静态 asset 写进求解器或 `Gate`。场景 v5 的格式与 M1.108 相同，没有 v6。

#### 5.88 M1.110：跑起来的循环能把场景集写回关卡包

- **旧缺口**：`Runtime::with_level_pack` 把包拆成 `WorldSet` 之后就把包丢了。循环能 tick、能 `save_scenes_file`，但写出来的是单场景文本：manifest 的名字、asset 表和场景路径全部消失。一个已经加载了资源引用的关卡跑过之后，反而不能原样存回包。
- **包头与场景分离**：`LevelPack::meta()` 返回 `PackMeta`（名字、asset 表、场景路径），不复制世界；`LevelPack::save_set(&meta, &WorldSet, dir)` 借用场景集，复用 `LevelPack::save` 同一条 staged-rename 写入路径。`save` 仍走自己的 `self`，两者只在私有 `save_package` 汇合，校验、临时目录、失败清理和 `rename` 没有第二套。
- **运行时只记住包头**：`Runtime` 新增 `pack: Option<PackMeta>`；`with_level_pack` 在把世界交给 `with_scenes` 之前取出 meta，随后放回循环。`save_level_pack(dir)` 用这份 meta 和当前 `scenes` 写包，`pack_meta()` 让调用方看见包的来源；`with_world` / `with_scenes` 清空 meta，所以裸世界不会被冒充成某个包。
- **场景数变化时路径回退**：包头里的场景路径只在“路径数 == 当前场景数”时沿用；装卸过场景后回退到 `scenes/scene-NNN.trit`。包名与 asset 表仍保留，因为资源 id 是实体字段，不随场景路径变化。
- **实测**：
  - 一个包声明 wall / crate 两个 asset，静态体写 wall、body 写 crate；交给 `Runtime` 后 tick 2 次，`save_level_pack` 到新目录，再 `LevelPack::load`：名字、两个 asset、`worlds().ticks() == 2`、静态 asset 与 body asset 都还在，`unknown_asset_refs()` 为空。
  - 裸 `Runtime::with_world` 保存后以 `runtime` 为名、asset 表为空、场景数与 tick 保留；说明没有包头时不会凭空造资源。
  - `save_set` 的未知静态 asset 99 在任何目录创建之前被拒；场景数从 1 改成 2 时 manifest 写 `scene scenes/scene-000.trit` / `001.trit`。
- **测试账**：默认 **560 → 565**、SQLite **565 → 570**、`crc-soft` **560 → 565**；world 92 → 95（关卡包 11 → 14），runtime 74 → 76（新增 2 条包往返），view-adapter 仍 66、swrast 仍 21、check 仍 93。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：`save_set` 不复制 `assets/` 文件，资源仍是 manifest 里的引用；场景路径在装卸后会被规范化，不保留原包的自定义文件名；包格式仍是 `trit-pack 2` / `trit-world 5`，没有新版本；渲染、求解器和 `Gate` 都没有读 `PackMeta`。

#### 5.89 M1.111：形状从 `flags` 量化 hint 升级成正式契约槽

- **旧上限**：`InstanceView` 只有 `flags`，盒子和胶囊塞在 8..32 位。盒子最高 12 700 mm 半长、胶囊最高 2 047 mm 半径/半高；再大就没有 hint，后端只能画 asset 立方体或包络。20/40/100 mm 的量化也意味着画面尺寸不是世界尺寸。
- **契约升级**：LSSMJ `lssmj-view` 从 `view-api/0` 升到 `view-api/1`（tag `lssmj-view-v1.0.0`，commit `fe31001`）。`InstanceView::shape: Option<ShapeView>`，`ShapeView { Box { half_m: [f32; 3] } | Capsule { radius_m, half_height_m } }`，单位米、轴对齐、胶囊竖直；`None` 保留旧的 asset/envelope 回退。`SceneFrame::validate` 拒绝零/负/非有限尺寸；`ViewError::InvalidShape` 给出字段名。这是结构体字段的不兼容变更，所以 major 从 0 升到 1；`flags` hint 仍可读，但不再权威。
- **引擎侧整数形状**：`trit-view-adapter::ShapeSpec { Box { half_mm: [i64; 3] } | Capsule { radius_mm, half_height_mm } }` 让 `InstanceSpec` 保持 `Eq`，避免在引擎权威层先过一遍 f32。`build_snapshot` 校验后换算成米，非法形状返回 `AdapterError::InvalidShape`；`Runtime::owned_instances` 给每个 body 和静态盒填 `Some(shape)`，静态体仍是盒。
- **光栅优先级**：`trit-swrast` 先读 `instance.shape`：`Some(Box)` 走 `project_box`，`Some(Capsule)` 走 480 三角形的圆柱+半球，`None` 才 `decode_box` / `decode_capsule` 读旧 hint。两者同时存在时形状槽胜出，所以一个带 capsule hint 的盒实例不会被画成胶囊。
- **实测**：
  - adapter：`ShapeSpec::Box { half_mm: [20_000, 500, 500] }` 得到 `ShapeView::Box { half_m: [20.0, 0.5, 0.5] }`；胶囊 4 000/12 000 mm 得到 4.0/12.0 m；零半长返回 `InvalidShape`。
  - swrast：40 m 宽、20 m 高的墙在 30 m 处覆盖超过半帧，三角形仍是 12；半径 4 m、半高 12 m 的胶囊走 480 三角形网格；同一实例同时带胶囊 hint 与盒形状槽时三角形为 12，证明槽优先。
  - runtime：胶囊 body 与 40 m 宽静态墙的 `InstanceSpec.shape` 分别是 `Capsule(4_000, 12_000)` 与 `Box([20_000, 500, 500])`。
  - LSSMJ 自身 6 条测试通过：新增 1 条覆盖盒/胶囊尺寸、零尺寸与 NaN 拒绝，`VIEW_API_VERSION == "view-api/1"`。
- **测试账**：默认 **565 → 571**、SQLite **570 → 576**、`crc-soft` **565 → 571**；view-adapter 66 → 68，swrast 21 → 24，runtime 76 → 77，world 仍 95、check 仍 93。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过；LSSMJ `crates/lssmj-view` 的 `cargo test` / `fmt` / `clippy -D warnings` 同样通过。
- **边界**：仍然只有轴对齐盒和竖直胶囊，没有旋转/OBB、角速度或斜面；形状槽只进画面，不改变 `trit-sim` 的碰撞、`trit-check` 的判定或场景格式；旧 `flags` hint 仍写入以兼容 view-api/0 后端，超范围时 hint 仍会缺失，但精确槽不受影响。

#### 5.90 M1.112：包时钟不得落后于场景，收养已跑世界会抬高集合时钟

- **旧缺口**：`LevelPack::load` 先 `parse_manifest` 把 `ticks` 写进 `WorldSet`，再逐个 `World::load_scene` + `add`，从不比较 manifest tick 与场景自己的 tick。于是 `ticks 2` 的包可以装一个已经跑到 3 的场景；`save_set` 也只写集合 tick，不检查场景是否已经跑到前面。`WorldSet::add` 不抬时钟，`ticks()` 的文档却写着“等于每个场景”，两者矛盾。
- **集合时钟是上界，不是等号**：`WorldSet::add` 现在执行 `self.ticks = self.ticks.max(world.ticks())`。收养一个已经跑过 1 tick 的世界，集合 tick 从 0 抬到 1；再 `set.tick` 一次，集合与场景都到 2。后挂的场景仍可以从 0 开始，集合只保证“不落后于任何场景”，不强迫每个场景同 tick——严格相等会拒绝合法的增量装卸。
- **一个错误，三个入口**：`PackError::TickMismatch { manifest, scene, scene_ticks }` 文案是 `pack tick 2 is behind scene scenes/old.trit at tick 3`。`LevelPack::load` 在 `add` 之前比较，避免 `add` 的抬钟把坏包悄悄修好；`save_package`（`save` 与 `save_set` 共用）在写任何文件或创建目录之前比较；`manifest_text` 也在返回文本之前比较，所以直接 tick 过场景的包不会生成一份“自己都读不回来”的 manifest。
- **实测**：
  - manifest `ticks 2` + 场景 `ticks 3`：`LevelPack::load` 返回 `TickMismatch { manifest: 2, scene_ticks: 3 }`，不再接受。
  - 新建场景集后绕过 `set.tick` 直接 `World::tick` 一次：集合仍 0，场景 1；`save_set` 返回 `TickMismatch { manifest: 0, scene_ticks: 1 }` 且目标目录不存在；`LevelPack::manifest_text` 对同样的包返回同一错误。
  - 收养一个已经跑过 1 tick 的世界：`set.ticks() == 1`，保存出的 manifest 写 `ticks 1`，重新加载后集合与场景都是 1。
  - 既有的 manifest 7 / 场景 3 的 v1 升级测试仍通过：包时钟领先是合法的，不强行改成相等。
- **测试账**：默认 **571 → 575**、SQLite **576 → 580**、`crc-soft` **571 → 575**；world 95 → 99（关卡包 14 → 18），runtime 仍 77、view-adapter 仍 68、swrast 仍 24、check 仍 93。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：包格式仍是 `trit-pack 2` / `trit-world 5`，不记录逐场景 tick，也不新增 manifest v3；规则只查“场景是否跑到包前面”，不证明场景与包从同一 tick 开始。`WorldSet::get_mut` 仍允许调用方直接 tick 一个场景，保存/`manifest_text` 会拒绝这种不一致，但读取方在内存里仍能看见集合落后于场景的瞬时状态。

#### 5.91 M1.113：静态几何也拥有真实形状

- **旧缺口**：求解器从 M1.94 起就有竖直胶囊，但那只属于 mover。`trit-sim::StaticBox` 只有盒，`add_static` / `add_static_filtered` 只收 `Aabb`；关卡场景 v5 的 `static` 行没有形状 token；`Runtime::owned_instances` 给每个静态实例填 `ShapeSpec::Box`；`World::overlaps` / `raycast` 只读 `static_grid` 的包络；`trit-check::StaticBody` 也只有 `aabb`。于是一个胶囊形的柱子可以在碰撞里是圆的、在画面里是方的、在体检里是方的。
- **静态体双形状**：`StaticBox` 变成 `StaticBody { id, aabb, shape: Shape, layer, mask }`，`StaticBox` 保留为别名，`StaticBox::new` 仍建盒。新增 `new_capsule` / `new_capsule_filtered` / `shape()` / `capsule()`；`aabb` 明确是包络，`shape` 是权威碰撞形状。`SpaceSim` 新增 `add_static_capsule_id[_filtered]`，`set_static_aabb` 遇到胶囊返回 `false`，不再允许把胶囊偷偷改成盒。`World::add_static_capsule_asset` / `_filtered_asset` 分配世界级 id、写入 `zone.statics`、把包络插进 `static_grid`、记录 asset，并调用求解器；`move_static` 对胶囊返回 `false`，静态胶囊仍是只读关卡几何，不是平台。
- **四种窄相位组合**：`slide.rs` 的 `LayerFilter` 改持 `&[StaticBody]` 并新增 `shape_at`；`static_gap` 覆盖 Box/Box、Box/Capsule、Capsule/Box、Capsule/Capsule，盒-盒有重叠时取最小重叠轴，分离时取最近轴负 gap；`static_toi` 对盒-盒走精确 `sweep_toi`，胶囊-盒走 `capsule_toi`，胶囊-胶囊走 `capsule_capsule_toi`，盒-胶囊走 24 次保守推进。盒 mover 只在空间含胶囊静态时改走 `slide_filtered_shapes` / `box_shape_slide_with`，全盒场景仍走原路径，行为不变；胶囊 mover 的滑墙、去穿透、接触法线都读 `static_gap`。
- **场景 v6**：`SCENE_VERSION` 从 5 升到 6，`to_scene_text` 写 `trit-world 6`，static 行从 12 字段扩到 13：`static zone id minx miny minz maxx maxy maxz layer mask asset shape`，`shape` 是 `box` 或 `capsule:<radius>:<half-height>`。解析接受 11–13 字段：11 字段是 v1–v4 的盒，12 字段是 v5 的盒 + asset，13 字段才读形状；胶囊 token 必须与 AABB 的三轴半长和中心一致，否则报 `static capsule does not match its box`。v1–v5 仍读成盒，下次保存写成 v6。
- **查询不再只看包络**：`trit-spatial` 新增 `Capsule::overlaps_aabb(center, &Aabb)`（竖直线段到盒的距离）与 `Capsule::ray_hit(center, &Ray)`（圆柱侧面 + 两端半球解析求根，起点在内报 0）。`World::overlaps_inner` 对静态胶囊用 `overlaps_aabb` 复查；`raycast_filtered` 对静态与 body 都按形状求交；`raycast` 在 zone 含胶囊静态时退回线性扫墙，因为网格只能返回一个候选，无法在“包络命中、形状未命中”后继续。盒-only 的 zone 仍走原 DDA。
- **画面与体检**：`Runtime::owned_instances` 从 `wall.shape()` 生成 `ShapeSpec::Box` 或 `ShapeSpec::Capsule`，旧 `flags` hint 同步写胶囊编码，`trit-swrast` 已有的形状槽路径直接画出圆柱 + 半球。`trit-check::StaticBody` 新增 `shape`，`new_capsule` / `with_shape`；`body_static_depth` 覆盖四种组合，静态重叠和“起点已在几何里”都用它；静态穿越对盒-盒走 `sweep_toi`、胶囊-盒走 `swept_capsule_box_toi`、其余走 80 步采样 + 40 步二分。
- **实测**：
  - sim：静态胶囊中心 x=3 000、半径 200、半高 300，mover 胶囊半径 150 从 x=0 以 60 m/s 前进，90 tick 后 AABB `max[0]` 停在 2 800 附近；盒 mover 半长 100 同样停在 2 800。
  - world：场景 v6 往返保留 `capsule:200:300` 与 asset 7；圆角包络内的查询盒 `[65,180]..[95,210]` 不再算重叠；射线 `x+y=250` 包络命中而胶囊不命中；盒 body 在静态胶囊前停住；胶囊静态 `move_static` 返回 `false`；关卡包保存/加载保留胶囊。
  - runtime：静态胶囊实例的 `InstanceSpec.shape` 是 `Capsule(1_500, 2_500)`，asset 10；静态盒仍是 `Box([20_000, 500, 500])`，asset 9。
  - check：圆角外盒体不报 `static-overlap`，贴圆柱的盒报 30 mm；穿过静态胶囊的盒报 `static-pass-through`；胶囊 body 在胶囊墙里报 30 mm。
  - 画面：`cargo run --release -p trit-swrast --example static_capsule_demo` 输出 640×360，972 三角形、36 514 covered px，像素哈希 `c4483cfe70169ee6`；左侧 body 胶囊与右侧静态胶囊都走 `ShapeSpec::Capsule`，圆角上下端不再是盒子直角，地面仍是盒。
- **测试账**：默认 **575 → 589**、SQLite **580 → 594**、`crc-soft` **575 → 589**；sim 47 → 49（胶囊 10 → 12），spatial 14 → 17（新增 3 条胶囊形状），world 99 → 103（新增 3 条静态胶囊 + 1 条关卡包），check 93 → 98（新增 5 条静态胶囊），runtime 仍 77（改 1 条既有形状测试），view-adapter 68、swrast 24、game 15、input 15 不变。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：仍是轴对齐盒 + 竖直胶囊，没有旋转/OBB、角速度或斜面；静态胶囊不能 `move_static`、不能当平台，平台仍只搬盒；`raycast` 的线性回退只在含胶囊静态的 zone 生效，没有为它重建第二套网格；体检的 Box/Capsule 与 Capsule/Capsule 静态穿越是 80+40 采样，极快/极薄的路径仍可能漏；胶囊静态没有逐 tick 上一姿态，画面插值只对平台盒有效；场景是 `trit-world 6`，包仍是 `trit-pack 2`，没有 manifest v3。

#### 5.92 M1.114：胶囊平台、乘员与形状感知扫掠

- **旧缺口**：M1.113 的静态胶囊只是“能挡人”的关卡几何。`World::advance_platforms` 每 tick 用 `StaticBox::new_filtered` 按新 AABB 重建盒，胶囊平台一旦移动就会静默变盒；`move_static` 也只接受盒；扫掠历史 `SweepEdit` 没有形状，移动几何判起点/终点时一律按包络，移动胶囊穿过盒或胶囊时要么漏报、要么把包络角当成真接触。
- **静态胶囊可平移、不可改包络**：`trit-sim::StaticBody` 新增 `moved_to(center)`（盒按中心差平移并保留半长；胶囊用 `capsule.aabb(center)` 生成新包络，`shape` 仍是胶囊）与 `with_filter(layer, mask)`（换层保留形状）。`SpaceSim::set_static_aabb` 对胶囊只在“新 AABB 与 `capsule.aabb(center)` 完全一致”时接受，改尺寸返回 `false`；盒仍可任意 resize。`World::move_static` 对胶囊先比三轴半长，再走 `previous.moved_to`；`set_static_filter` 不再用 `new_filtered` 重建，避免把胶囊静默变盒。
- **平台按形状分派**：`World::add_capsule_platform(zone, center, capsule, velocity_mm_s, layer, mask)` 复用盒平台的 `install_platform`，asset 为 0，可在返回 id 上调 `set_static_asset`。`advance_platforms` 把 `previous.moved_to(new.center())` 写回 `static_prev`，所以平台移动后形状和旧包络都还在。`rides_platform` 的盒平台路径保持原 footprint 规则；胶囊平台的可乘坐面是 **AABB 顶部圆盘**：乘员中心 x/z 到平台中心距离 ≤ `capsule.radius_mm`、底面贴顶面 2 mm 内，盒乘员和胶囊乘员都按这条判。不是半球曲面，这是轴对齐引擎里的保守近似。
- **扫掠历史带形状**：`SweepEdit` 新增 `shape: Shape`，`move_static` 与 `advance_platforms` 都传移动前的形状；`collect_sweeps` 用 `geometry_overlaps_body` 判起点/终点是否真的重叠，盒 body 走 `capsule_box_gap`、胶囊 body 走 `capsule_capsule_gap`。`geometry_sweep_toi` 对移动盒仍走 `body_sweep_toi`；移动胶囊走 `swept_capsule_shape_toi`，gap 沿直线路径凸，80 次三分找最近点 + 60 次二分找首次接触。两个竖直胶囊的 gap 是 `sqrt(dx² + dy_gap² + dz²) - (r1+r2)`，`dy_gap` 取两条竖直线段区间之间的空隙。
- **抓到的真 bug**：`a_capsule_platform_carries_a_capsule_rider` 第一次跑时，乘员被平台推到中心 y=845（AABB 645..1045），不是抬到约 1100。根因在 `capsule_capsule_distance`：`a` 在 `b` 上方（`b_max < a_min`）时 normal 的 y 返回了 `-1`，方向从 `b` 指向 `a` 反了；平台向上移动时求解器把乘员往下推。改为 `a` 在 `b` 下方 → `-1`、`a` 在 `b` 上方 → `+1`，并新增回归 `a_capsule_rests_on_a_static_capsule_without_sinking`（静态胶囊顶面 y=900，mover 底面 900，tick 后 `min[1]` 仍 900±1）。
- **实测**：
  - 胶囊平台 r200/hh100 以 1 m/s 上升 100 ms，胶囊乘员（r100/hh100）随平台抬高 100 mm，脚底仍贴平台顶；盒乘员同样被抬 100 mm，中心 x/z 超出半径的盒不被带走。
  - 胶囊平台场景 v6 往返后 `platform(id)` 仍在，`static_body(id).shape()` 仍是 `Capsule(200, 100)`；runtime 帧里 `ShapeView::Capsule { radius_m: 0.3, half_height_m: 0.1 }` 与 `prev_transform_m` 都在。
  - 移动胶囊穿过盒：首次接触约 550 mm；穿过胶囊：约 450 mm；两条都只记一次扫掠，终点不重叠。
  - `cargo run --release -p trit-swrast --example capsule_platform_demo`：640×360，972 三角形，28 397 covered px，像素哈希 `51b67a25d70048ba`；绿色胶囊平台托住紫色胶囊乘员，盒地面不变。
- **测试账**：默认 **589 → 599**、SQLite **594 → 604**、`crc-soft` **589 → 599**；sim 49 → 51（胶囊 12 → 14），world 103 → 110（新增 7 条胶囊平台），runtime 77 → 78（新增 1 条胶囊平台帧），check 98、spatial 17、view-adapter 68、swrast 24、game 15、input 15 不变。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：平台乘员仍只被位置平移，没有摩擦、加速度、相对滑动或速度继承；胶囊平台顶面是 AABB 顶部圆盘，不是半球真实曲面；静态胶囊只能平移、不能改尺寸或旋转；`World::raycast` 的 body 通道仍只取 `grid.raycast` 的 AABB 结果，只有 `raycast_filtered` 对 body 胶囊做解析求交；LSSMJ `view-api/1` 与 `trit-world 6` 都没有改。

#### 5.93 M1.115：平台乘员拥有并继承平台速度

- **旧缺口**：M1.114 的平台把乘员“搬”到新位置，但乘员自己的 `velocity_mm_s` 一直是原值。站在横向 1 m/s 的平台上，画面在动、求解器速度是 0；跳下或走下平台时，动量凭空消失。若直接把平台速度每 tick 加进乘员速度，搬运位移和 solver 位移会叠成双倍移动。
- **瞬时支撑速度**：`Body` 新增 `support_velocity_mm_s: [i64; 3]`。注释明确它是瞬时状态、不进入场景数据：`spawn` / `spawn_capsule_*` 清零，场景加载清零，`teleport_body` 与 `set_body_shape_keep_feet` 也清零。乘员站在平台上时该值是当前平台速度，非乘员为零。
- **先收旧账，再搬，再重算**：`World::tick` 在 `advance_platforms` 前无法知道谁会离开，所以 `advance_platforms` 先把所有 `support_velocity_mm_s != 0` 的旧乘员收进 `riding_before: HashMap<(zone, body), [i64; 3]>`；随后按平台 id 升序搬运、把当前乘员映射到当前平台速度。平台为空或 `dt_ns == 0` 时直接返回这张旧账。`tick` 在 `sim.step`、body 位置/速度回写、网格重建之后调用 `rebuild_support(riding_before, dt_ns > 0)`：按平台的新位置重算 `after`，写回 `Body::support_velocity_mm_s`；如果 `before` 有旧支撑而 `after` 没有，说明这一 tick 内真的离开了平台，才把旧支撑速度 `saturating_add` 进 `body.velocity_mm_s`，并同步 `SpaceSim::set_velocity`。只加一次，下一 tick 的 `before` 里已经没有它。
- **停止与零时长**：平台从 1 m/s 改为 0 后，乘员仍满足 `rides_platform`，`after` 仍有这条支撑，于是支撑速度写成 0，乘员自身速度也仍是 0，不会被“发射”。`tick(0)` 传 `inherit=false`：零时长 tick 不凭空产生动量；`advance_platforms` 在 `dt_ns == 0` 时也不搬运。
- **语义选择**：平台搬运期间 `Body::velocity_mm_s` 仍是乘员自己的速度，不显示“自身 + 平台”的合速度；平台速度只在 `support_velocity_mm_s` 里。这是为了不让“记录”变成“再移动一次”。离开平台的那一 tick 才把旧支撑速度并入自身速度，之后按普通 body 积分。
- **实测**：
  - 乘员自身速度 0，平台 +500 mm/s 横移 1 s：乘员 x 从 0 到 500，`velocity_mm_s` 仍 `[0,0,0]`，`support_velocity_mm_s` 为 `[500,0,0]`。
  - 乘员自身 -500 mm/s，平台 +1000 mm/s：第一 tick 后 x=500、速度 `+500`、支撑速度清零；第二 tick 只再走 500 mm 到 x=1000，不重复继承。
  - 平台从 +500 改为 0：乘员仍在平台上，x 保持 500，自身速度与支撑速度都为 0。
  - 平台被 `remove_static` 删除后 `tick(0)`：乘员支撑速度清零、自身速度仍 0，零时长 tick 不凭空产生动量。
  - 平台被删除后正常 `tick(1s)`：乘员不再被搬运，x 保持 500，自身速度变为 `[500,0,0]`，支撑速度清零；继承只发生一次。
  - 胶囊平台上的胶囊乘员与盒乘员都记录 `[0,1000,0]`；M1.114 的位移搬运断言不变。
- **测试账**：默认 **599 → 604**、SQLite **604 → 609**、`crc-soft` **599 → 604**；world 110 → 115（平台 7 → 12；胶囊平台仍 7，只补速度断言），runtime 78、check 98、sim 51、spatial 17、view-adapter 68、swrast 24、game 15、input 15 不变。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：没有摩擦、加速度、相对滑动或持续速度求解；平台停止不会保留乘员动量；平台被 `remove_static` 删除后，乘员下一 tick 会把旧支撑速度继承一次，这是“支撑消失即离开”的设计选择，已有测试锁定；`support_velocity_mm_s` 不写进场景文本，存档往返后乘员从零支撑开始；`trit-world 6`、`trit-pack 2`、LSSMJ `view-api/1` 都没有改。

#### 5.94 M1.116：查询与体检的胶囊窄相位

- **查询侧的旧缺口**：`World::overlaps` 的 body 通道之前直接把网格返回的索引收下，胶囊体的 AABB 在圆角外和 query 相交也会被当成命中；未过滤 `World::raycast` 的 body 通道只取 `grid.raycast` 的最近包络候选，射线擦过胶囊顶角时 DDA 会停在包络上，既不是真命中，也没法“跳过这个候选继续往后走”。
- **overlaps 改成两段**：grid 仍是宽相位，返回候选 body 后再按形状做窄相位——盒体用 `query.overlaps(&body.aabb())`，胶囊体用 `Capsule::overlaps_aabb(body.center_mm, &query)`。查询 `Aabb` 完全落在胶囊包络角内、但与竖直胶囊段距离大于半径时不返回；真正碰到圆柱或半球时仍返回。静态侧本来就走 `overlaps_aabb`，这次不改。
- **raycast 的 body 通道**：zone 内没有胶囊体时继续用 3D DDA；只要有一个胶囊体，就退化为遍历 body 表，对盒体 `ray.hit(aabb)`、对胶囊体 `capsule.ray_hit(center, ray)`，再和静态侧的最早命中比较。这样圆角未命中时不会挡住后面的墙，命中时也仍是最近的实体表面。代价是含胶囊体的 zone 每条射线 O(body 数)，和 M1.113 对胶囊静态侧的处理一致；全盒 zone 不受影响。
- **camera-inside**：`trit-check` 之前把相机点塞进静态 `Aabb` 判“在墙里”，静态胶囊的包络角因此会误报。新增 `Capsule::contains_point(center, point)`（点视为零尺寸 AABB，仍用圆角距离），`camera-inside` 对胶囊静态改用它；盒静态和相机深度仍按最近 AABB 面计算，所以“在胶囊角外”不再报，“在胶囊内部”仍报，`amount_mm` 仍是包络面距离。
- **静态扫掠**：`trit-check` 的静态穿透以前只对“胶囊体 vs 盒静态”用精确圆角根，其余组合走 80 采样 + 40 二分。M1.116 把 Box/Capsule、Capsule/Capsule 也接到 `swept_distance_toi`：盒动 / 胶囊静用 `capsule_box_axis_distance`，胶囊动 / 胶囊静用 `capsule_capsule_axis_distance`，减去半径或半径和后在路径上找首次过零。薄胶囊对薄胶囊不再可能整段落在 12.5 mm 的采样间隔里。
- **实测**：
  - 胶囊体 `r=100, hh=300`，query `[80,370,80]..[95,390,95]` 在包络内、离顶部半球 133 mm：`overlaps` 为空；query 贴住圆柱 `[80,0,0]..[95,10,10]` 返回该 body。
  - 同胶囊，射线 `[-1000,390,95] → +x` 在包络内但离顶部半球 131 mm：旧路径命中包络，新路径穿过胶囊并命中 x=500 的墙（`t=1500`）；射线 `[-1000,0,95]` 命中胶囊侧面（`t≈968.78`）。
  - 静态胶囊 `r=100, hh=300`，相机 `[90,380,90]` 在包络内、离顶部半球 155 mm：不再报 `CameraInside`；相机在中心仍报，`amount_mm=100`。
  - 两个 `r=1, hh=1` 的胶囊，一个从 -500 扫到 +500，静态胶囊在 x=6：旧 80 采样每步 12.5 mm 会跳过 2 mm 的相交窗口，新距离根报 `StaticPassThrough=1`。
- **测试账**：默认 **604 → 610**、SQLite **609 → 615**、`crc-soft` **604 → 610**；world 115 → 117（查询 7 → 9），check 98 → 101（相机 3 → 5、静态胶囊 5 → 6），spatial 17 → 18（胶囊形状 3 → 4），runtime 78、sim 51、view-adapter 68、swrast 24、game 15、input 15 不变。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：`overlaps` 的查询形状仍是 `Aabb`，没有新增“胶囊形 query”API；它对盒 query 与胶囊 body 是精确的，但调用方若把胶囊自己的 AABB 当 query，圆角外仍可能包含盒体。`raycast` 只在 zone 含胶囊体时退化为线性遍历，全盒 zone 仍走 DDA；body 间同 `t` 的排序按表顺序，不额外按 id 打破平局。`swept_distance_toi` 仍是 80 次三分 + 60 次二分，不是闭式解；静态扫掠只是换了距离函数和根搜索，不改变 `swept_distance_toi` 的收敛预算。`camera-inside` 的 `amount_mm` 仍是包络面距离，不是胶囊真实表面的最近距离。`trit-world 6`、`trit-pack 2`、LSSMJ `view-api/1` 都没有改。

#### 5.95 M1.117：查询也有胶囊形入口

- **旧缺口**：M1.116 让 `World::overlaps` 的 body 通道按 body 形状过滤，但 query 仍是 `Aabb`。调用方要问“这个竖直胶囊碰到了什么”，只能把胶囊包络当 query：圆角外的盒体会被返回，胶囊对胶囊也会把包络角当成命中。查询侧缺的不是目标形状，而是 query 自己的形状。
- **几何先落在 L1**：`Capsule::overlaps_capsule(center, other, other_center)` 取两个竖直胶囊段的 y 区间，算出竖向间隙 `dy`，再用 `dx² + dy² + dz² <= (r1 + r2)²` 判重叠；`dx` / `dz` 是中心差。全部转 `i128`，表面接触（等号）算重叠。它就是两条竖直线段的最近距离加半径和，不引入旋转或 OBB。
- **世界层先宽后窄**：`World::overlaps_capsule` / `overlaps_capsule_filtered` 用 `query.aabb(center)` 查 body grid 和 static grid；body 盒体走 `query.overlaps_aabb(center, &body.aabb())`，body 胶囊走 `query.overlaps_capsule(center, &other, body.center_mm)`；静态盒体走同一个圆角距离，静态胶囊用 `wall.aabb().center()` 取回中心再走线段间隙。层过滤与 `overlaps` 一致：body 用 `interacts(body.layer, body.mask, layer, mask)`，静态用 `wall.interacts_with(layer, mask)`。返回顺序仍是 body 表 / 静态表顺序。
- **实测**：
  - 盒体在胶囊包络角里：`r=100, hh=300` 的 query 对中心 `[80,370,80]`、半长 10 的盒，包络相交但圆角距离 116 mm，`overlaps_capsule` 为空；同一 query 对 `[80,0,0]` 的盒返回它。
  - 胶囊体在包络角里：两个 `r=100, hh=100` 的胶囊，一个在原点、一个在 `[180,290,0]`，包络在 x 90..100、y 190..200 相交，但线段距离 `sqrt(180² + 90²)=201.2 > 200`，返回空；query 移到 `[100,180,0]` 后命中。
  - 静态侧同样分形状：盒静态 `[80,370,80]..[95,390,95]` 不返回，盒静态 `[80,0,0]..[95,10,10]` 返回；静态胶囊 `[180,290,0]` 在原点 query 下不返回，在 `[100,180,0]` 下返回。
  - 层过滤：body A `layer=1, mask=2`、body B `layer=2, mask=1`，query `layer=1, mask=2` 只返回 B；未过滤查询返回 A、B。
- **测试账**：默认 **610 → 615**、SQLite **615 → 620**、`crc-soft` **610 → 615**；world 117 → 121（查询 9 → 13），spatial 18 → 19（胶囊形状 4 → 5），check 101、runtime 78、sim 51、view-adapter 68、swrast 24、game 15、input 15 不变。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：query 仍是竖直胶囊，不支持旋转/OBB；宽相位仍用 query 的 AABB，圆角外的候选会在窄相位被过滤，不改变索引；没有胶囊形 raycast；M1.117 时 `overlaps_capsule` 还没有接进 `trit-check` / `trit-runtime` / `trit-game`（`trit-game` 的接入在 M1.118）；`trit-world 6`、`trit-pack 2`、LSSMJ `view-api/1` 都没有改。

#### 5.96 M1.118：玩家探针改问胶囊形状

- **站起**：旧路径用 `box_at` 造站立 AABB，再 `World::overlaps_filtered`。AABB 的顶角比胶囊半球宽，天花板只在包络角里时，玩家会一直蹲着。新路径 `capsule_hits_at` 把脚底位置换成 `[x, feet + half_y, z]` 的胶囊中心，调 `overlaps_capsule_filtered`；层仍是 `PLAYER_LAYER` / `WORLD_LAYER`，自己的 body 被 mask 排除。测试里方块占 x 290..300、y 880..900，站立 AABB 在 x 290..300 命中，胶囊顶半球最近点 191 mm > 150 mm，站起成功。
- **地面**：旧路径是脚底上方 2 mm 的整块 AABB 薄片，AABB 四角下的几何会报 grounded。新路径 `probe_grounded` 取 `body.shape.capsule()`，用半径 `r - 1` 的零半高胶囊（球）做探针，球心在 `feet + (r - 1) - 2`，球底比脚底低 2 mm。测试在 `[290, -10, 290]..[300, 0, 300]` 放一个只压 AABB 角的小方块，球心到角点 246 mm > 149 mm，不报 grounded；真实地板仍在球底 2 mm 内，落地测试通过。
- **step-up**：旧路径把 body AABB 的 x/z 各探 2 mm、y 抬到 `feet + step_height`；新路径把同一个 x/z 探针交给 `capsule_hits_at`，抬起循环也按胶囊查。初始探针从 `feet + 1` 开始，避免把“脚陷进地板 1 mm”当成台阶；抬起中心仍比最终 teleport 低 1 mm，保持保守。300 mm 台阶、楼梯坡道、蹲伏、推箱测试都通过。
- **成本**：站起每次释放蹲伏一次 query；地面每次 `state()` 一次 query；step-up 最多 30 次抬起 query（10 mm 步长 × 300 mm）。都是单玩家、单 zone 的小常数，宽相位仍由 body/static grid 裁剪。
- **测试账**：默认 **615 → 617**、SQLite **620 → 622**、`crc-soft` **615 → 617**；game **15 → 17**，其余 crate 计数不变。`fmt` / `clippy -D warnings` 通过。
- **边界**：地面探针只覆盖脚底正下方，不覆盖脚底外沿；半径内缩 1 mm 是为了避免贴墙时把墙面当 ground，代价是足底边缘 1 mm 不敏感；step-up 初始探针会看到台阶上方的天花板，但抬起检查同样会拒绝，只是多几次 query；`trit-check` / `trit-runtime` 还没有用 `overlaps_capsule`；场景格式、`trit-pack`、LSSMJ 契约未动。

#### 5.97 M1.119：胶囊平台乘员踩的是球冠，不是包络平盘

- **旧行为**：`rides_platform` 对胶囊平台只看 `body_center.x/z` 是否落在半径盘内，垂直方向比较 body 底部与 `platform.aabb().max[1]`。`max[1]` 是包络最高点 `center_y + half_height + radius`，只在平台正中央成立；偏心乘员会被按最高点抬走，脚底和真实表面之间出现几十到几百毫米的悬空。
- **盒乘员**：胶囊平台的顶面是球冠 `y(d) = center_y + half_height + sqrt(r² - d²)`；平底盒子的最高支撑在 footprint 离平台轴最近的点，`d` 取 box AABB 与平台中心的 x/z 最近距离。中心仍必须落在盘内，避免“箱子搭在边缘”被当成站在平台上。
- **胶囊乘员**：底部半球半径 `rb`，平台顶部半球半径 `rp`，两者中心水平距离 `d` 时，垂直中心距是 `sqrt((rp + rb)² - d²)`；脚底支撑高度再减 `rb`。中心可以落在盘外，只要 `d <= rp + rb`，因为底部球仍可能碰到球冠。
- **整数实现**：球冠高度用 `i128::isqrt` 向下取整；`RIDE_SKIN_MM = 2` 吸收不足 1 mm 的取整差。`advance_platforms` 仍按平台 delta 搬运乘员，不新增速度或摩擦。
- **实测**：
  - 平台 `Capsule(200,100)` 中心 y=500，顶部球心 600；胶囊乘员 `Capsule(100,100)` 在 x=200，垂直中心距 `sqrt(300² - 200²)=223`，脚底 723，而不是包络顶 800；平台上升 100 后乘员中心从 923 到 1022..1024，并记录平台速度。
  - 盒乘员半长 50、中心 x=150，最近 footprint x=100，支撑高度 `600 + sqrt(200² - 100²)=773`；上升 100 后中心 922..924。
  - 原“盒中心超出半径不抬走”的负例仍通过；平台居中时 `d=0`，球冠高度退化成原包络顶，原测试逐位不变。
- **测试账**：默认 **617 → 619**、SQLite **622 → 624**、`crc-soft` **617 → 619**；world **121 → 123**（胶囊平台 7 → 9），其余 crate 计数不变。`fmt` / `clippy -D warnings` 通过。
- **边界**：只改 `rides_platform` 的支撑判定，不改求解器的胶囊窄相位、平台速度继承或扫掠历史；球冠高度取整向下，边缘最多低 1 mm；乘员被水平搬运时仍按平台 delta 平移，球冠上的横向滚动/摩擦没有建模；场景格式、`trit-pack`、LSSMJ 契约未动。

#### 5.98 M1.120：球冠的横向支撑速度，不是平台速度的复制

- **旧行为**：`support_velocity` 对任何平台都直接记录 `platform.velocity_mm_s`。胶囊平台的顶面是球冠，偏心乘员的接触法线是斜的；把平台水平速度原样记成“可继承速度”，等于把球冠当成平顶，离开时会带着一个指向表面内部/外部的法向分量。
- **新规则**：`World::support_velocity(body, platform, velocity)` 先看平台形状。盒平台平顶，速度原样返回；胶囊平台且水平速度非零时，把水平分量投到接触切平面：
  - 胶囊乘员：法线取平台顶部球心到乘员底部球心的向量；底部球心是 `center_y - half_height`。
  - 盒乘员：法线取平台轴到 box footprint 最近点的方向，竖直分量是该点的球冠高度 `sqrt(r² - d²)`。
  - 投影是 `v_t = v_h - (v_h · n / |n|²) n`，整数除法；垂直平台速度不参与投影，仍作为抬升保留。
- **两个入口同一条规则**：`advance_platforms` 搬运前写 `riding_before` 时用它，`rebuild_support` 求解后写 `after` 时也用它。乘员还在台上时记录切向速度；刚离开时 `rebuild_support` 继承的也是这个切向速度，而不是原始平台速度。
- **搬运仍是位置式**：`place_body` 仍只加平台 delta，`support_velocity_mm_s` 不进入 `velocity_mm_s`；所以台上的字面位置不会因为切向投影而多滑一段。变化只在“记录/离开”这条动量路径上。没有角速度、转动惯量或摩擦系数，因此这不是带自转的滚动。
- **实测**：
  - 平台 `Capsule(200,100)` 中心 y=500、速度 `[500,0,0]`；胶囊乘员 `Capsule(100,100)` 在 `[200,923,0]`，法线 `[200,223,0]`、`|n|²=89 729`，支撑速度约 `[278,-248,0]`；平台横移 50 mm 后乘员 x 250..252，支撑速度仍按新位置计算。
  - 同一平台的盒乘员中心 `[150,823,0]`、半长 50；footprint 最近点 x=100，球冠高 173，支撑速度约 `[375,-216,0]`，乘员 x 200..202。
  - 居中乘员 `d=0` 时法线竖直，投影不改变水平速度，仍是 `[500,0,0]`；纯垂直平台速度仍记录 `[0,v,0]`，M1.115/M1.119 的原有断言不变。
  - 删除平台后再 tick 一次，胶囊乘员继承 `[278,-248,0]`，横向分量小于平台 500，竖直分量为负，说明它沿球冠切平面离开而不是从平顶飞出。
- **测试账**：默认 **619 → 622**、SQLite **624 → 627**、`crc-soft` **619 → 622**；world **123 → 126**（胶囊平台 9 → 12），其余 crate 计数不变。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：只投影水平平台速度；垂直速度仍原样抬升，不区分“平台推”与“表面法向推”。没有摩擦系数、切向相对速度、静摩擦阈值、角速度或扭矩；台上的位置仍是平台 delta，切向速度只在支撑记录和离开继承里可见。场景格式 `trit-world 6`、`trit-pack 2`、LSSMJ `view-api/1` 都没有改；`trit-check` / `trit-runtime` 仍不知道“乘员”概念。

#### 5.99 M1.121：平台侧向摩擦参数，仍不是带自转的滚动

- **旧缺口**：`advance_platforms` 对乘员的横向搬运一直是“平台 delta 全量复制”，`support_velocity` 也把平台水平速度原样记录后再投球冠切平面。平台没有“抓不住脚”的表达：无摩擦冰面、半抓地传送带都只能靠调用方在 tick 后改 body 位置，且离开平台时仍会继承完整的平台横向速度。
- **参数**：`Platform` 新增 `friction_permille: u16`，默认 `1_000`；`1_000` 表示横向 delta 完整传给乘员，`0` 表示平台从乘员脚下滑走、乘员不被横向搬运。`World::set_platform_friction(id, value)` 只接受平台 id，值大于 `1_000` 时夹到 `1_000`。垂直运动不受影响，始终全量搬运。
- **搬运**：`advance_platforms` 的乘员 AABB 位移从 `delta` 改成 `[delta.x * f / 1000, delta.y, delta.z * f / 1000]`；平台自身的位移仍是完整 `delta`。所以半摩擦平台走 50 mm，乘员只走 25 mm；零摩擦平台走 50 mm，乘员 x 不动，但仍站在平台上。
- **支撑速度**：`support_velocity(body, platform, velocity, friction_permille)` 先把平台水平速度乘同一个比例，再走 M1.120 的球冠切平面投影；垂直平台速度仍原样保留。这样无摩擦平台离开时不会把平台横向速度继承给乘员，胶囊平台也只继承“抓得住的那一半”再投影。
- **场景格式**：`SCENE_VERSION = 7`，头 `trit-world 7`；platform 行从 6 个字段变成 7 个，末尾是 `friction:<permille>`。解析器接受 6 或 7 字段：6 字段旧行按 `1_000` 读，7 字段必须是 `friction:` 且值不超过 `1_000`，未知 token 或超界都是解析错误；写文件总是 v7。`trit-pack 2`、LSSMJ `view-api/1`、`SceneFrame` / `InstanceView` 未改。
- **实测**：
  - 盒平台 500 mm/s、100 ms、friction 500：平台走 50 mm，乘员从 x=0 到 25，支撑速度 `[250,0,0]`；垂直 40 mm 仍完整搬运。
  - 同一平台 friction 0：平台走 50 mm，乘员 x 仍 0，支撑速度 `[0,0,0]`，下一 tick 仍满足 `rides_platform`。
  - 胶囊平台 `Capsule(200,100)` 中心 y=500、速度 `[200,0,0]`、friction 500；胶囊乘员 `Capsule(100,100)` 初始 `[200,923,0]`。平台 delta 20 mm，乘员中心 x 落在 210..220，支撑速度 x 50..65、y −55..−45：半摩擦后仍保留球冠下坡分量。
- **测试账**：默认 **622 → 625**、SQLite **627 → 630**、`crc-soft` **622 → 625**；world **126 → 129**（平台 12 → 14、胶囊平台 12 → 13），其余 crate 计数不变。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：这是“平台横向 delta 传给乘员的比例”，不是 Coulomb 静 / 动摩擦：没有法向力、摩擦系数 μ、静摩擦阈值，也没有切向相对速度求解。仍在台上的乘员只按缩减后的平台 delta 平移，不会因为摩擦在台上多滑一段；`support_velocity_mm_s` 仍是瞬时状态，不进入场景文本。`Body` 仍没有角速度、朝向、转动惯量或扭矩，因此这不是带自转的滚动。旧 v1–v6 场景缺省 `1_000`，下次保存自动写 v7；`trit-pack 2` 与 LSSMJ `view-api/1` 未改。

#### 5.100 M1.122：球体角速度、朝向与视图旋转槽

- **为什么只让球体转**：盒和竖直胶囊的碰撞体是轴对齐 / 竖直的，给它们一个非单位朝向，画面会画出求解器根本没有的形状。`Body::is_sphere()` 把“球”定义为 `Shape::Capsule` 且 `half_height_mm == 0`；只有它接受 `set_body_spin`、只有它会积分 `orientation_q30`。`set_body_shape_keep_feet` 把非球体换形时把朝向和自旋一起清零，`integrate_spins` 每 tick 也把非球体钉回 identity。
- **整数 Q30 四元数**：新增 `QUAT_ONE = 1 << 30`、`IDENTITY_ORIENTATION_Q30`、`quat_is_unit` / `normalize_quat` / `quat_mul` / `integrate_orientation`。积分把 `spin`（mrad/s）乘 `dt_ns` 再除 `1e9` 得到本子步角度，每子步最多 50 mrad，四元数增量用 `[θx/2, θy/2, θz/2, 1]` 的小角近似；没有 `sin/cos`，避免跨平台浮点差异。`normalize_quat` 把 `w < 0` 翻成正，保证场景文本符号稳定。
- **滚动规则是运动学，不是刚体动力学**：球体在平台上时 `rolling_spin` 取有效中心速度 `body.velocity_mm_s + support_velocity_mm_s`，投到接触切平面得到 `v_t`，再用 `ω = (n × v_t) / R` 转成 mrad/s。盒平台法线是 `[0,1,0]`；胶囊平台法线是平台顶部球心到球体中心。自由飞行保留最后一次自旋，不衰减；没有角动量、转动惯量、扭矩、角冲量或 Coulomb 摩擦。
- **场景 v8**：`SCENE_VERSION = 8`，头 `trit-world 8`；body 行从 21 字段扩到 23 字段，`shape` 后追加 `spin:<x>:<y>:<z>` 与 `quat:<x>:<y>:<z>:<w>`。球体写可读的 `sphere:<radius>`，解析时校验 `half_extents == [r,r,r]` 并映射成 `Capsule::new(r, 0)`；旧 `capsule:<r>:0` 仍可读。v1–v7 的 body 行缺省零自旋 / identity；非球体带非零 spin 或非 identity 朝向直接报错“only a sphere may carry orientation or spin”。
- **LSSMJ view-api/2**：`lssmj-view` 新增 `InstanceView.rotation` / `prev_rotation: Option<[f32;4]>`（单位四元数 `[x,y,z,w]`），`interpolate_rotation` 用短弧 nlerp（dot<0 先翻转），`SceneFrame::validate` 新增 `ViewError::InvalidRotation`。`VIEW_API_VERSION` 从 `view-api/1` 升到 `view-api/2`，crate 版本 `2.0.0`；commit `35fc345`、tag `lssmj-view-v2.0.0`。引擎两个 pin 已指向该 rev。
- **适配器与运行时**：`trit-view-adapter::InstanceSpec` 新增 `rotation_q30` / `prev_rotation_q30: Option<[i32;4]>`，保持 `Eq` 和整数精度；`q30_to_view` 转 f32，并校验单位长度容差 0.1%，否则 `AdapterError::InvalidRotation`。`build_snapshot` 映射到 `InstanceView`；`Runtime::owned_instances` 只对球体填 `Some(...)`，盒 / 竖直胶囊仍是 `None`。帧哈希把插值后的 rotation 也混进去，旋转变化不再只改位置哈希。
- **swrast 的可见性**：球体轮廓在任何角度都一样，只画圆看不出滚。`draw_capsule` 接受可选旋转，对 `half_height == 0` 的球体把三角形局部方向反旋到 body 空间，在 `|local.x| < 0.18` 与 `|local.y| < 0.18` 两条正交带上涂黄 / 青色，重叠处近白。没有增加三角形或新的深度 pass，色带就在球面三角形上，深度仍由同一个球体写入。
- **实测**：
  - 自由球 `r=100`、自旋 `[0,0,5000]` mrad/s、100 ms：`orientation` 的 `z≈+0.2656e9`、`w≈+1.0404e9`，对应约 +500 mrad；`prev` 是 identity。
  - 胶囊平台 `Capsule(200,100)` 中心 y=500、速度 `[500,0,0]`、friction 1000；球 `r=100` 在 `[0,900,0]`。100 ms 后球 x 在 45..55，`support_velocity=[500,0,0]`，`angular_velocity=[0,0,-5000]`，`orientation.z≈-0.2656e9`：跟着平台走的那 50 mm 变成了滚动，不是纯平移。
  - 同一平台 friction 0：球 x 仍 0、支撑速度为 0、自旋为 0、朝向 identity：平台从脚下滑走。
  - 场景往返：`sphere:100 spin:0:0:5000 quat:...` 读回后 `orientation` / `prev_orientation` / `spin` 逐位保留，`to_scene_text()` 与原文本相同；盒行带 spin 报“only a sphere”，非单位 quat 报“not unit length”。
  - swrast 64×48 下，同半径球转 45° 后与 identity 帧有超过 10 个像素不同，色带确实随朝向移动。
- **测试账**：默认 **625 → 635**、SQLite **630 → 640**、`crc-soft` **625 → 635**；world **129 → 137**（新增 8 条 `sphere_roll.rs`），runtime **78 → 79**，swrast **24 → 25**，其余 crate 计数不变。`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：没有 OBB、角动量、转动惯量、扭矩、角冲量或摩擦系数；滚动是 `ω=(n×v_t)/R` 的运动学规则，不是刚体求解。球体在平台上时位置仍由平台 delta 搬运，自旋由支撑速度事后推导；自由飞行自旋不衰减。`InstanceView.rotation` 只对球体有值，盒 / 竖直胶囊仍是 identity；`trit-check` / `trit-game` 还没有读 `orientation_q30`，体检与玩法仍把球当各向同性形状。`trit-pack 2` 不变。

#### 5.101 M1.123：球体接触冲量，让滚动反向影响平动

- **为什么不是再加一个角动量字段**：M1.122 的 `ω` 是从平台支撑速度事后算出的，球体的速度与自旋没有交换。只把 `Iω` 存下来、不处理接触点，滚动仍然不会推动球。M1.123 把平台支撑点当成一次切向冲量：速度、角速度由同一个 `J` 更新，这才有“滚动反向影响平动”。
- **平台参数**：`Platform` 新增 `rolling_grip_permille: u16`，默认 `0`；`set_platform_rolling_grip` 越界夹到 `1000`。`0` 完全走 M1.122；`grip>0` 且 `friction_permille>0` 才进入冲量路径。`friction_permille` 仍先缩放平台切向速度，因此 friction 0 时不会把球拉停，而是回到旧搬运。
- **接触几何**：`contact_normal_millionths` 给单位法线（1e6 定点）：盒平台是 `[0,1,0]`；胶囊平台取平台顶部球心到球体中心的向量并归一化。接触点 `r = -R n`，球体接触速度 `v_c = v + ω × r`，相对平台切向速度 `v_slip = v_c - v_platform_t`，再投到切平面。
- **冲量**：球体 `I = 2/5 m R²`，切向有效质量 `2m/7`；`J = -(2m/7)·(grip/1000)·v_slip`。`v += J/m`，`ω += (r × J)/I`（mrad/s），角速度仍夹在 `MAX_BODY_SPIN_MRAD_S`。这是每 tick 一次的理想切向冲量，不是 Coulomb 法向力求解：世界没有重力、法向冲量或 μN 上限。
- **搬运补偿**：带 grip 的球体仍由平台搬运，但只补 `delta - v_new·dt` 的剩余水平位移，避免“平台搬一次 + solver 再走一次”。平台水平 delta 为 0 时不补任何位移，所以静止平台上的自旋能把球推走；垂直 delta 始终全量搬运，升降台不会给球竖直速度。
- **支撑与自旋**：带 grip 球体的 `support_velocity_mm_s` 为 0，因为冲量已经把平台运动并进自身速度，离开时不能再继承一次；`rebuild_support` 也不再调用 `rolling_spin` 覆盖冲量算出的自旋。`grip=0` 或 friction 0 仍走 `rolling_spin`。
- **场景 v9**：`SCENE_VERSION = 9`，头 `trit-world 9`；platform 行从 7 字段扩到 8，末尾追加 `grip:<permille>`。解析器接受 6–8 字段：6 字段旧行 `friction=1000 / grip=0`，7 字段必须是 `friction:`，8 字段再读 `grip:`；两个值都不得超过 1000。v1–v8 仍读，写文件总是 v9。
- **实测**：
  - 盒平台 500 mm/s、100 ms、grip 1000：球中心 x=50，`velocity=[142,0,0]`，`angular_velocity=[0,0,3550]`，`support=[0,0,0]`；接触速度约 500，冲量把滑移消掉。
  - 同平台 grip 500：`velocity=[71,0,0]`、`angular_velocity=[0,0,1775]`，中心仍 x=50（剩余位移由搬运补）。
  - 同平台 friction 500、grip 1000：`velocity=[71,0,0]`，证明 friction 只缩放支撑速度一次，没有把 grip 再平方一次。
  - 盒平台 `[0,500,0]`、grip 1000：球中心 y≈351，`velocity=[0,0,0]`、自旋 0；升降仍是位置搬运。
  - 胶囊平台 `Capsule(200,100)` 中心 y=500、速度 `[500,0,0]`，球 `r=100` 在 `[0,900,0]`：中心 x=50，`velocity=[142,0,0]`、`angular_velocity=[0,0,3550]`。
  - 静止盒平台、球自旋 `[0,0,-5000]`、grip 1000：球中心 x 落在 10..20，`velocity=[142,0,0]`、`angular_velocity=[0,0,-1450]`；自旋确实把球推走。
  - v9 往返保留 `grip:600`；`grip:1001` 解析报 “exceeds 1000”；setter 把 4000 夹到 1000。
- **测试账**：默认 **635 → 643**、SQLite **640 → 648**、`crc-soft` **635 → 643**；world **137 → 145**（新增 8 条 `rolling_grip.rs`），其余 crate 计数不变。`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：仍只有球体能转；盒 / 竖直胶囊 identity。冲量只处理平台支撑；M1.124 补了静态支撑，但仍不处理球-球、球-静态墙侧面、自由飞行落地；没有重力、法向力、μN、滚动阻力、OBB、持久角动量张量或连续碰撞冲量队列。`trit-check` / `trit-game` 仍未读 `orientation_q30`；`trit-pack 2` 与 LSSMJ `view-api/2` 未改。

#### 5.102 M1.124：静态支撑上的球体也能滚动

- **问题**：M1.123 的接触冲量只挂在平台乘员路径上。球体在静态盒地板或静态胶囊顶上时没有 support，既不会把滑动转成滚动，也不会让已有自旋推动自己；这正是 M1.123 明确留下的边界。
- **参数**：`World` 新增每静态体的 `static_rolling_grip`，默认 `1_000`，`set_static_rolling_grip(zone, id, p)` 越界夹到 `1_000`，`0` 是冰面。值存在 world 的 `HashMap` 里，不进入 `trit-sim` 的 `StaticBody`；删除静态体时一起清掉，避免陈旧 id 继续生效。
- **接触几何**：球体每个 tick 用 **solver 前的球心** `prev_center_mm` 查询 `RIDE_SKIN_MM` 内的静态网格。盒取球心到 AABB 的最近点，竖直胶囊取球心到轴段的最近点；只接受 `n_y > 0` 的朝上支撑，多个候选时取法线 y 最大的一个。用 solver 前球心是因为球可能在一步里从胶囊顶帽滚开，接触发生在本步开始，不能拿移动后的位置判丢。
- **冲量**：与 M1.123 共用 `tangent_contact_impulse`：`r = -R n`，`v_slip = v + ω × r - 0`，`J = -(2m/7)·(grip/1000)·v_slip`，同一个 `J` 更新线速度和角速度。静态支撑没有表面速度，也没有位置搬运；法向去穿透仍由 `trit-sim` 的 solver 负责，这里只处理切向滑移。
- **为什么跳过平台**：平台静态体也在静态网格里，但平台有自己的 support / 搬运 / grip 路径；如果这里再算一次，球体在平台上会收到双份冲量。用 `platforms.contains_key(id)` 跳过，平台上的行为完全沿用 M1.123。
- **场景 v10**：`SCENE_VERSION = 10`，头 `trit-world 10`；static 行从 13 字段扩到 14，末尾追加 `grip:<permille>`。解析器接受 11–14 字段：11–12 字段旧行按盒、默认 grip；13 字段读 shape，缺省 grip `1000`；14 字段必须是 `grip:` 且不超过 `1000`。v1–v9 仍读，写文件总是 v10；platform 行仍是 8 字段，`trit-pack 2`、LSSMJ `view-api/2`、`SceneFrame` / `InstanceView` 未改。
- **实测**：
  - 静态盒地板、球 `r=100`、速度 `[1000,0,0]`、100 ms、grip 1000：速度变为 `[715,0,0]`，角速度 `[0,0,-7125]`，朝向 z 为负；滑动被转成滚动。
  - 同一地板、球静止、初始自旋 `[0,0,-5000]`、100 ms 两 tick：球中心 x 落在 10..20，速度 x > 100，自旋仍为负；静止支撑上的自旋也能推动球。
  - 同一地板 grip 0：速度保持 `[1000,0,0]`、自旋 0、朝向 identity；冰面不产生切向冲量。
  - 静态胶囊 `Capsule(200,100)` 中心 y=500、球 `r=100` 在 `[0,900,0]`、速度 `[1000,0,0]`：速度同样变为 `[715,0,0]`、角速度 `[0,0,-7125]`；胶囊顶帽也走同一路径。
  - v10 往返保留 `grip:600`；旧 v9 static 行缺省 `1000`；`grip:1001` 解析报“exceeds 1000”；setter 把 4000 夹到 1000。
- **测试账**：默认 **643 → 650**、SQLite **648 → 655**、`crc-soft` **643 → 650**；world **145 → 152**（新增 7 条 `static_roll.rs`），其余 crate 计数不变。`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：只处理朝上的静态支撑（盒顶 / 胶囊顶帽），不做静态侧壁摩擦；仍只有球体；没有重力、法向冲量、Coulomb μN、滚动阻力、球-球接触、OBB、持久角动量张量或连续冲量队列。查询用 solver 前球心，因此刚离开支撑的那一 tick 仍可能收到最后一次冲量；这是单次接触的近似，不是连续碰撞求解。

#### 5.103 M1.125：静态侧壁与球-球切向接触

- **静态接触不再挑朝上法线**：`static_contact_normal_millionths` 对盒取最近点、竖直胶囊取轴段最近点，只要求球心不在静态包络内部，返回任意方向的单位法线。`apply_static_contacts` 仍用 `prev_center_mm` 和 `RIDE_SKIN_MM` 查询，但把本 tick 的所有候选按静态表顺序逐个施加同一个 `tangent_contact_impulse`；一个球在楼层-墙角会连续收到地面与墙面的两个切向约束，而不是只保留 `n_y` 最大的一个。平台静态体仍被 `platforms.contains_key` 跳过。
- **球-球冲量**：`sphere_pair_impulse` 的 `normal` 从 `b` 指向 `a`，接触点分别是 `-Ra n` 与 `+Rb n`，两边接触速度 `v + ω×r` 都参与相对滑移。切向有效质量 `2·ma·mb/(7·(ma+mb))`，`J` 等大反向加到两球线速度；角冲量 `r×J` / `r×(-J)` 用各自 `I = 2/5 mR²` 更新自旋，仍夹在 `MAX_BODY_SPIN_MRAD_S`。抓地固定 `1000`，这是每对每 tick 一次的理想切向冲量。
- **宽相位与顺序**：`apply_sphere_contacts` 用 `prev_center_mm` 重建一个只含球体的小网格做宽相位，再用同一个开始中心计算接触几何（solver 已把本步的球移开），按 body 表顺序每对只处理一次；局部 body 表让前一对的冲量对后一对可见。球-球路径在静态接触之后运行，法向去穿透仍归 `trit-sim`。
- **实测**：
  - 静态侧壁 `x=500..600`、球 `r=100` 在 `[400,0,0]`、速度 `[0,0,1000]`、100 ms、grip 1000：速度 `[0,0,715]`，角速度 `[0,+7125,0]`。
  - 同一侧壁 grip 0：速度仍 `[0,0,1000]`、自旋 0、朝向 identity。
  - 两球 `r=100` 在 `[0,0,0]` / `[200,0,0]`，左球速度 `[0,0,1000]`、右球静止、100 ms：左 858、右 142 mm/s，两球 `angular_velocity=[0,3550,0]`；整数冲量把相对接触滑移压到约 6 mm/s。
  - 同一对球，左球 `[0,0,5000]`、右球 `[0,0,3000]`：本步结束已分开，仍按开始时的接触得到 4715 / 3285 mm/s、两球 `[0,7125,0]`；宽相位用的是 `prev_center_mm` 重建的开始网格，不是 solver 后的位置。
- **测试账**：默认 **650 → 654**、SQLite **655 → 659**、`crc-soft` **650 → 654**；world **152 → 156**（新增 4 条 `contact_m1125.rs`），其余 crate 计数不变。`cargo fmt --all -- --check` 与 `cargo clippy --workspace --all-targets -- -D warnings` 通过。
- **边界**：球-球抓地是固定常量，没有逐对材质、静摩擦阈值或 μN 上限；没有重力、法向冲量、恢复系数、滚动阻力、OBB、持久角动量张量或连续冲量队列。静态路径仍是“每 tick 一次”的接触近似，多接触按表顺序 Gauss-Seidel 一遍，不迭代；球-球也只处理球体，盒 / 分段胶囊仍不参与。场景 `trit-world 10`、`trit-pack 2`、LSSMJ `view-api/2`、`SceneFrame` / `InstanceView` 未改。
