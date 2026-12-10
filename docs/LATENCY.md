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

后续里程碑（不在 M1.15 内）：

- **M1.16 队列 + 晚锁存**：`desired_maximum_frame_latency = 1`；flip model + waitable object；相机 UBO persistent mapping，提交前最后一刻写。
- **M1.17 相机时钟**：`InputEvent` 带时间戳，`latest_sample` 通道，相机连续求值，不参与 `alpha` 插值。
- **M1.18 旋转 warp**：present 前按最新相机重投影；HUD/准星钉屏幕空间；洞用上一帧 color+depth 补。
- **M1.19 预测渲染 + guard band**：按预测位置渲染再 warp 回真实视角，压 p99。

## 6. 依据

- Kim et al., *Post-Render Warp with Late Input Sampling Improves Aiming Under High Latency Conditions*, HPG 2020：只做旋转 warp 就能消掉 80ms 额外延迟带来的约 80% 瞄准性能损失。
- NVIDIA Reflex 2 / Frame Warp：低延迟模式 + 提交前重投影，实测 56ms → 27ms → 14ms。
- UE *Low-Latency Frame Syncing*：队列与线程同步不当，30Hz 下最坏可到 130ms。
- VR late latching：72Hz 下省 2–5ms，做法就是提交前最后一次写 view UBO。
