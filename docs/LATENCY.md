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
| `Input` | 本帧用的最新输入样本时间 | 输入线程写入 `latest_sample` 的时刻，不是 `drain_input` 的时刻 |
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

M1.15 验收：

- 六段都有人打点，`FrameTrace` 校验通过（marker 单调）。
- 连续跑 600 帧以上，报告能出 p50/p90/p99，CSV 可落盘。
- 端到端 p50 与外部测量（高速相机或 Reflex 式硬件计数器）误差在 5ms 内。

后续里程碑：

- **M1.16 队列 + 晚锁存**（引擎侧已落地，见 §5.1）：`desired_maximum_frame_latency = 1`；flip model + waitable object；相机 UBO persistent mapping，提交前最后一刻写。
- **M1.17 相机时钟**（已落地，见 §5.2）：`latest_sample` 通道，相机连续求值，不参与 `alpha` 插值。
- **M1.18 旋转 warp**（已落地数学与测试，见 §5.3）：present 前按最新相机重投影；HUD/准星钉屏幕空间。
- **M1.19 预测渲染 + guard band**：按预测位置渲染再 warp 回真实视角，压 p99；平移 warp 和 depth 补洞也在这里。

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

契约（LSSMJ `lssmj-view` v0.2.0，rev `a78f500`）：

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

还剩一处没接：`Marker::Input` 应该直接取 `sample.sample_ns`，前提是输入时间戳
和 `FrameClock` 的 origin 同源。下一步要么让 host 把 origin 传给输入层，要么
让 `FrameClock` 接受一个外部时间戳作为 `Input`。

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
这是 Frame Warp 那类实现里最容易翻车的地方。

## 6. 依据

- Kim et al., *Post-Render Warp with Late Input Sampling Improves Aiming Under High Latency Conditions*, HPG 2020：只做旋转 warp 就能消掉 80ms 额外延迟带来的约 80% 瞄准性能损失。
- NVIDIA Reflex 2 / Frame Warp：低延迟模式 + 提交前重投影，实测 56ms → 27ms → 14ms。
- UE *Low-Latency Frame Syncing*：队列与线程同步不当，30Hz 下最坏可到 130ms。
- VR late latching：72Hz 下省 2–5ms，做法就是提交前最后一次写 view UBO。
