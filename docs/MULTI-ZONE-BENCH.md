# 多 Zone / 1M 回放基准（M1.13）

状态：Windows 本地磁盘已跑通；Linux 已复跑（容器 overlay 盘，2 vCPU），NVMe 仍未测。日期：2026-12-11。

## 1. 目的与边界

这个基准验证两件事：

1. 每个 Zone 有独立的 `CommitCoordinator`、独立 writer 线程和独立 journal 目录；8 个 Zone 可以并行提交，LSN 互不干扰。
2. 停止写入后，8 个 `JournalReader` 可以并行共享锁读取各自 Zone，回放 1,000,000 条记录并逐条校验 Zone / LSN。

它**不是**：

- 跨机 / 多节点集群基准；
- Linux NVMe 设备对比；
- 60 Hz tick 端到端预算；
- 冷缓存 NVMe 随机读承诺。回放发生在同一台机器刚写完之后，操作系统页缓存很可能参与，数字应视为热缓存回放上限，而不是冷盘恢复时间。

## 2. 配置

| 项 | 值 |
|---|---|
| Zone 数 | 8 |
| 每 Zone 记录数 | 125,000 |
| 总记录数 | 1,000,000 |
| 单条 payload | 128 B |
| 单次 append 批量 | 1,000 条 |
| 每 Zone segment 上限 | 64 MiB |
| 写线程 | 8 个 Zone 各一个 `CommitCoordinator` |
| 读线程 | 8 个 Zone 各一个 `JournalReader` |
| CommitOptions | 默认：4,096 条 / 8 ms / 队列 1,024 / 单批 8 MiB |

写入使用 `CommitCoordinator::append_batch`，每个 Zone 在 `flush()` 后 drop，确保 writer 释放独占锁；随后再开共享 reader 并行 `replay(Lsn::ZERO)`。

## 3. 运行

```powershell
cargo run -p trit-store --release --example zone_replay_bench
```

可覆盖：

```powershell
$env:TRIT_BENCH_ZONES='8'
$env:TRIT_BENCH_TOTAL_RECORDS='1000000'
$env:TRIT_BENCH_BATCH='1000'
$env:TRIT_BENCH_PAYLOAD='128'
$env:TRIT_BENCH_SEGMENT_MIB='64'
```

## 4. 结果

本机最终采样（原始输出见 [`zone-replay-bench-raw.txt`](zone-replay-bench-raw.txt)）：

| 指标 | 结果 |
|---|---|
| 写入阶段 wall | 919.225 ms |
| 写入聚合吞吐 | 1,087,872.7 rec/s / 132.8 MiB/s |
| append 批量延迟 p50 / p99 / p999 | 439.50 / 41,882.30 / 46,610.80 µs |
| 单 Zone append wall | 801.297–871.142 ms |
| 单 Zone flush | 15.177–48.132 ms |
| 单 Zone sync 次数 | 26–27 |
| 回放阶段 wall | 71.070 ms |
| 回放聚合吞吐 | 14,070,654.4 rec/s / 1,717.6 MiB/s |
| 单 Zone 回放 p50 / max | 44.823 / 49.069 ms |
| 正确性 | 1,000,000 条；每 Zone LSN 1..=125000；无跨 Zone 记录 |

写入阶段 wall 包含线程启动、各 Zone `flush()` 和 coordinator drop；单 Zone append wall 只覆盖 `append_batch` 调用，flush 单独计时。

`append` 批量延迟的 p99 约 42 ms，明显高于 p50；8 个 Zone 同时写同一块本地盘，且调度/组提交线程竞争，尾延迟会被放大。这个数字不能直接当作单 Zone 60 Hz tick 的 p99 预算。

## 4.1 Linux 复跑（容器 overlay，非 NVMe）

同一命令在 Ubuntu 22.04 / 2 vCPU / 3 GiB / overlay 文件系统（非 NVMe，落盘在容器层）上跑三轮，数字稳定：

| 指标 | Windows 本机 | Linux 容器 |
|---|---|---|
| 写入 wall | 919.225 ms | 440.8–454.0 ms |
| 写入聚合吞吐 | 1.09M rec/s / 132.8 MiB/s | 2.21–2.27M rec/s / 269–277 MiB/s |
| 单 Zone sync 次数 | 26–27 | 47–60 |
| 回放 wall | 71.070 ms | 517.8–551.1 ms |
| 回放聚合吞吐 | 14.07M rec/s | 1.82–1.93M rec/s |
| 单 Zone 回放 p50 | 44.8 ms | 461–498 ms |

两个方向的差都真实存在，且都不是结论级的：

- **写比 Windows 快一倍**，同时 sync 次数也翻倍——这台机器的 fsync 代价更低，group commit 更频繁就能跟上。
- **回放比 Windows 慢约 7 倍**（1.25 亿条/秒 → 190 万条/秒），代码同一条路径，唯一的环境差异是 overlay 文件系统、3 GiB 内存和 2 vCPU。**原因没查到，不能假装没有**：要么 overlay 的读路径把页缓存优势吃掉了，要么小缓冲顺序读在这台机器的 IO 栈上代价高。下一次该做的是 profile 回放路径（`perf` / `strace -c`），不是调参。

再次强调边界：这是容器 overlay 盘，不是 NVMe；写入后立刻回放，页缓存热。数字只用于"同代码跨平台是否同量级"的判断。

## 5. 解释与限制

- 1M 条记录约 128 MiB payload，落盘约 160 MiB（含 32 B 记录头）；8 个 64 MiB segment 都没有触发轮转（每 Zone 约 19 MiB）。
- 回放聚合吞吐高于写入，是因为读取路径只做 CRC/解码和 `Vec` 装配，且数据很可能已在页缓存；不能据此推断冷启动恢复时间。
- 所有 Zone 共用同一块物理盘；这是“多 Zone 逻辑并行”验证，不是“多磁盘/多 NVMe 队列”验证。
- 基准在成功后删除临时目录；失败会保留目录以便排查。
- 没有做 Linux NVMe 重复；Linux 上只在容器 overlay 盘跑过（见 §4.1），NVMe 直通仍未测。回放比 Windows 慢 7 倍这件事没查到原因，是下一件该 profile 的事。
