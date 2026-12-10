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
- **回放聚合吞吐只有 Windows 的 1/7**（14.07M → 1.82–1.93M rec/s）。这一条早先写成"原因没查到"，已经被 §4.2 的 profile 推翻：**是 8 个回放线程跑在 2 个 vCPU 上，加上逐字节 CRC，不是 overlay 文件系统。**

再次强调边界：这是容器 overlay 盘，不是 NVMe；写入后立刻回放，页缓存热。数字只用于"同代码跨平台是否同量级"的判断。

## 4.2 回放 7 倍的 profile（结论：线程数 / 核数，不是文件系统）

同一台机器上按 Zone 数缩放（`TRIT_BENCH_ZONES` × 125k 条/Zone），回放阶段 wall：

| Zone 数 | 线程数 | 记录数 | 回放 wall | 聚合吞吐 | 每线程每 Zone |
|---|---|---|---|---|---|
| 1 | 1 | 125k | 115.577 ms | 1.08M rec/s | 115.6 ms |
| 2 | 2 | 250k | 124.6 ms | 2.0M rec/s | ~124 ms |
| 4 | 4 | 500k | 293.5 ms | 1.7M rec/s | ~293 ms |
| 8 | 8 | 1M | 517.8–551.1 ms | 1.8–1.9M rec/s | 461–498 ms |

- `cgroup` 配额是 `cpu.max = 200000 100000`，即 **2 个 CPU**；`nproc` 也是 2。
- 1 线程时是 **925 ns/条**（115.6 ms / 125k）；2 线程仍接近线性；4 线程开始掉，8 线程每个 Zone 的耗时膨胀到单线程的 4 倍——8 个常驻读线程分 2 个核，正好 4× 排队。**聚合吞吐反而几乎不变**，这是典型的超额订阅特征，而不是 IO 变成瓶颈。
- Windows 那台的对照量是每线程 **358 ns/条**（44.823 ms / 125k，8 核跑 8 线程不排队）。所以单核差 2.6×，聚合差 7× 里剩下的部分全部由"8 线程 ÷ 2 核"解释。

925 ns/条里钱花在哪：`replay_from_disk`（`crates/trit-store/src/journal.rs`）每条记录做 `read_exact` 32 B 头 + `vec![0; 128]` + 再读 payload + `record_crc`。同机 `/tmp/mb` 一次性微基准（不在仓内，`Cargo.toml` + `src/main.rs`，`CARGO_TARGET_DIR=/tmp/mb-target`）：

| 微基准 | 耗时 | 折算 |
|---|---|---|
| 125k × (128 B 分配 + 逐字节 CRC + Vec push) | 76.5 ms | 612 ns/条 |
| 只对 164 B 求 CRC | — | **435 ns/条** |

即 ~900 ns/条里约一半是 CRC：`crates/trit-store/src/crc.rs` 是 `static TABLE: [u32; 256]` 的**逐字节查表**，每条记录一条 164 字节的串行依赖链，约 0.38 GB/s，正好顶在 L1 命中延迟上。这不是"IO 慢"，换 slice-by-8 表或硬件 CRC 可以把这一半拿回来（CRC 值必须逐位不变，要有已知向量测试兜底）。

可执行推论：

1. 每 Zone 一个读线程的模型在 2 核机器上必然 4× 劣化；要给弱机一个 `min(zones, cores)` 的读线程上限，读并行不该超过物理核数。
2. 回放的主要成本曾是 CPU 的 CRC，不是读盘；CRC 已在 §4.3 换成 slicing-by-8，剩下的成本是每条记录一次 `vec![0; 128]`（272 ns/条），仍然不是 IO。
3. 单 Zone 115 ms / 125k 是逐字节 CRC 时代的上限；换成 slicing-by-8 后是 57 ms（§4.3），任何更快的数字都要先解释剩下的 272 ns 分配。

## 4.3 换 slicing-by-8（M1.24）：925 → ~460 ns/条，然后 CRC 就不再是瓶颈

`crates/trit-store/src/crc.rs` 原来是逐字节查表，一条 164 B 记录走一条串行依赖链。换成 8 张表、
每 8 字节才断一次链；多项式（0xEDB88320）、反射、初值、末异或全部不变，**校验和逐位相同**，
旧 journal 照读，不需要格式版本。等价性由测试钉住：`matches_the_bytewise_oracle_for_every_length`
把 0..=300 每个长度乘 4 个起点与旧循环对一遍，`known_crc32_vector` 钉 0xCBF43926。

同机（Ubuntu 22.04 / 2 vCPU / overlay，`TRIT_BENCH_ZONES` 缩放）三轮：

| 指标 | 逐字节（§4.2） | slicing-by-8 | crc32fast（pclmul，试过未采用） |
|---|---|---|---|
| 1 Zone 回放 p50 | 115.577 ms | 56.6–58.9 ms | 50.9–54.1 ms |
| 1 Zone 折算 | 925 ns/条 | 453–471 ns/条 | 407–433 ns/条 |
| 8 Zone / 1M 回放 wall | 517.8–551.1 ms | 355–410 ms | 357–383 ms |
| 写入 8 Zone / 1M wall | 440.8–454.0 ms | 302–323 ms | 270–317 ms |

Windows 本机同一条命令：1 Zone 回放 p50 44.823 ms → 27.7–31.0 ms（358 → 222–248 ns/条）。
8 Zone 那次没有拿来对照——同一轮里写入 phase 花了 1.4–2.0 s（旧记录 919 ms），机器当时被别的
任务压着，任何跨版本比较都会把负载算到 CRC 头上。
**注意：下一步不是 CRC 了。** `/tmp/mb2` 微基准把剩余成本拆开（crc32fast 版，pclmul 9 ns/164 B）：

| 每记录做的事 | 耗时 |
|---|---|
| `vec![0_u8; 128]` 一次分配 | **272 ns** |
| 164 B CRC（pclmul） | 9 ns |
| 两者合计 | 287 ns |

1 Zone p50 57 ms / 125k = 456 ns/条，其中 272 ns 是分配，CRC 只剩十几纳秒。所以：

1. 再换 CRC 实现**不值得**：pclmul 那版端到端只快 ~10%（57 → 51–54 ms/Zone），代价是默认 feature
   多一个依赖。已实测、已回退，不留代码只留数字。
2. 真正的下一刀是**去掉每记录一次分配**：要么给 `Record` 加 arena，要么加一条流式回放 API
   （复用缓冲区、回调式消费，纯增量、不动现有 `Record`）。这是 API 决定，不是调参。
3. 分配那 272 ns 是 glibc malloc 的量级，不是本仓逻辑的错；但它把「回放速度」锁在 ~2.2M rec/s/核，
   任何要更高吞吐的设计都得先回答「记录内存谁拥有」。
## 4.4 流式回放（M1.25）：去掉每记录一次分配，460 → ~128 ns/条

§4.3 把 CRC 压到十几纳秒后发现钱花在 `vec![0_u8; 128]`（272 ns/条）。`JournalReader::replay_visit`
把"读一条、校验一条、交给回调一条"做成一条循环，payload 借自**同一个复用缓冲区**，回调里
不复制就一次分配都没有；`replay()` 变成它的一个 visitor（`payload.to_vec()`），所以只有一份
读取/校验逻辑，不会两边漂移。同一趟改动顺带让 `latest_lsn` / `snapshot_meta` 的扫描也复用
缓冲区（它们原先为每条记录分配 payload 却只用来算偏移）。

同机三轮（`TRIT_BENCH_ZONES` 缩放，`replay_visit` 与 `replay` 跑同一批文件）：

| 指标 | `replay()` 拥有 Vec | `replay_visit()` 复用缓冲 |
|---|---|---|
| 1 Zone 125k p50 | 60.1–64.3 ms | **15.4–16.0 ms** |
| 1 Zone 折算 | ~460 ns/条 | **123–128 ns/条** |
| 8 Zone / 1M 每 Zone p50 | 325–346 ms | **60–64 ms** |
| 8 Zone / 1M 单核吞吐 | ~0.31M rec/s | **~2.0M rec/s**（按各 Zone 耗时之和折算） |

三条结论：

1. **分配就是那 3.5 倍**。128 ns/条里剩下的基本是 160 B 的两次 memcpy 和 BufReader 记账，
   CRC 已是零头。
2. `replay()` 的拥有路径比 §4.3 慢了约 10 ns/条（60 vs 57 ms）：现在多一次 128 B 拷贝
   （先读进复用缓冲，再 `to_vec`）。这是「只有一份读取逻辑」的价钱，且拥有路径正在退居兼容层。
3. 恢复/校验类调用应该改用 `replay_visit`；要长期持有记录的调用才需要 `replay()`。

没做：把 `Record` 改成 arena 借用（会改动公开类型）；`replay_visit` 目前是同步回调，
异步消费还要一层适配。

## 4.5 冷启动单遍证明（M1.26）：两遍读 + 三次走 → 一遍，~3×

一次冷启动要回答三件事：尾部 LSN 是多少、磁盘上的字节是否都能验证、快照 manifest 还对不对得上。
M1.25 之后这三件事仍然贵在两处：`snapshot_meta` 为每个 segment 读**两遍**（扫记录一遍，再整文件读一遍
算 prefix CRC，而且第二遍会把整个文件读进一个 `Vec`）；`latest_lsn` + `snapshot_meta` +
`validate_snapshot_meta` 又把同一批 segment 走了**三遍**。

现在 `scan_segment_read_only` 一遍同时给出尾部 LSN、精确字节数和**同一批字节的 CRC**（`Crc32`
增量喂入：段头用 `segment_header_bytes` 重新生成，记录头用 scan 返回的 checksum 经
`record_header_bytes` 重建），`JournalReader::cold_manifest()` 一遍扫完全部 segment，直接返回以尾部
LSN 为 durable 的 manifest——等价于那三个调用，但只读一遍。

Windows 同一二进制 A/B（`TRIT_COLD_PATH=legacy` 走旧三调用，默认走 `cold_manifest`，两轮）：

| 场景 | legacy 三调用 | `cold_manifest` | 倍数 |
|---|---|---|---|
| 1 Zone 125k p50 | 61.5 / 66.4 ms | **19.4 / 20.3 ms** | 3.2× |
| 8 Zone 125k 每 Zone p50 | 75.8 / 57.2 ms | **23.1 / 22.7 ms** | 2.5–3.3× |
| 8 Zone 合计 | 600.5 / 457.3 ms | **190.8 / 185.5 ms** | 2.4–3.1× |
| 8 Zone 载荷吞吐 | 213 / 280 MB/s | **671 / 690 MB/s** | 2.4× |

再往前一版（`snapshot_meta` 还整文件读第二遍）在 1 Zone 上是 91.3 / 95.3 ms，所以「两遍读 + 三遍走」
到「一遍」合起来是 **4.7×**。

Linux 同二进制同参数（2 vCPU 容器，overlay 盘，两轮）：

| 场景 | legacy 三调用 | `cold_manifest` | 倍数 |
|---|---|---|---|
| 1 Zone 125k p50 | 70.0 / 70.1 ms | **23.7 / 23.2 ms** | 3.0× |
| 8 Zone 125k 每 Zone p50 | 69.5 / 71.9 ms | **23.7 / 23.6 ms** | 2.9× |
| 8 Zone 合计 | 554.0 / 571.7 ms | **187.6 / 188.9 ms** | 2.9–3.0× |
| 载荷吞吐 | 223–231 MB/s | **674–690 MB/s** | 3.0× |

两台机器的绝对值和倍数都对得上，说明这一刀砍的是读放大（同一批字节读 3 次 → 1 次），不是某台机器的
缓存运气。注意三遍走里每一次本身已经是 M1.25 之后的单遍扫描，所以这里的 3× 是「调用层」的读放大；
再叠加 §4.3 的 CRC 与 §4.4 的去分配，冷启动从 M1.23 之前的 925 ns/条降到现在的 ~186 ns/条
（23.2 ms / 125k）。

三条备注：

1. `validate_snapshot_meta` 的报错收紧了：被改写的 payload 字节现在先被记录 CRC 抓住
   （`CrcMismatch`），不再一律报 `InvalidManifest`。两条路都拒绝，测试两种都接受；manifest 的
   prefix CRC 本身另有一条测试（篡改 `prefix_crc32` 字段 → `InvalidManifest`）。
2. 只有 segment 在 manifest 之后又长过时，才回落到「读前缀算 CRC」的老路——prefix CRC 必须只覆盖
   manifest 记的那段长度。
3. 段头与记录头是确定性重建的，CRC 与整文件读一遍逐位相同；
   `manifest_crc_is_the_byte_prefix_crc_after_the_segment_grows` 拿这条当断言。

跑法：`cargo run -p trit-store --release --example cold_open_bench`，环境变量 `TRIT_COLD_ZONES` /
`TRIT_COLD_RECORDS` / `TRIT_COLD_PAYLOAD` / `TRIT_COLD_SEGMENT_MIB`，加 `TRIT_COLD_PATH=legacy` 走旧路径。

## 4.6 回放线程封顶（M1.26b）：2 vCPU 上 8 线程 → 2 线程，wall 463 → 383 ms

§4.2 的归因说得很清楚：8 个回放线程跑在 2 vCPU 上，周转变好、吞吐不变，是超额订阅。推论 1 一直
停在文档里，现在落进代码：replay 阶段从「一 Zone 一线程」改成工作队列 + 固定线程池，默认
`min(zones, available_parallelism())`，`TRIT_BENCH_REPLAY_THREADS` 可覆盖。

Linux 2 vCPU（`cpu.max=200000 100000`），8 Zone / 1M 条，每个线程数只跑一轮：

| 回放线程 | replay wall | 聚合吞吐 | `replay()` 每 Zone p50 | `replay_visit` 每 Zone p50 |
|---|---|---|---|---|
| 8（旧行为） | 463.1 ms | 2.16M rec/s | 325.6 ms | 63.8 ms |
| 4 | 410.2 ms | 2.44M rec/s | 141.9 ms | 32.5 ms |
| **2（= 核数，默认）** | **383.2 ms** | **2.61M rec/s** | **65.6 ms** | **17.2 ms** |
| 1 | 615.4 ms | 1.63M rec/s | 53.2 ms | 16.4 ms |

两条结论：

1. 封顶到核数是**净赚**：wall 463 → 383 ms（1.21×），visitor 的单条成本 63.8 → 17.2 ms/Zone。
   8 线程那一列每个 Zone 都慢 4–5 倍，正是上下文来回换的代价。
2. 再往下压到 1 线程就亏（615 ms）：这时不是超额订阅，而是只有一个核在干活。

Windows（24 核）对照：默认就是 8 线程，wall 95.6 ms / 10.5M rec/s；手动压到 2 线程是 206.0 ms /
4.85M rec/s。核够的时候封顶不生效，也不会伤吞吐——所以这个默认值在两端都安全。

没做：引擎里还没有「多 Zone 一起冷启动/回放」的入口（现在只有 bench 和逐 Zone 的 `JournalReader`），
等那个入口出现时，同样的 `min(zones, cores)` 要写进去，而不是写在各调用点。

## 4.7 快照读写（M1.27）：CRC 在 MiB 尺度上翻身，加载里还有一次整块拷贝

`cold_open_bench` 只覆盖 journal。冷启动的另一半是快照：`FileSnapshotStore::put_with_meta`
（临时文件 + `sync_data` + rename）与 `get_with_meta`（header + manifest + payload + CRC）。
新增 `examples/snapshot_bench.rs`，8 Zone × 16 MiB，分三段计时：`put`、`get`、`raw`
（对同一个 `.snap` 只做 `fs::read`，不解析不校验）。

Windows（24 核，页缓存热）：

| 段 | wall | p50/Zone |
|---|---|---|
| put | 267–298 MiB/s | 40–48 ms |
| get | 907–924 MiB/s | 16.2–16.4 ms |
| raw | 2207–2220 MiB/s | 5.3 ms |

Linux（2 vCPU，overlay）：

| 段 | wall | p50/Zone |
|---|---|---|
| put | 288–360 MiB/s | 32–44 ms |
| get（slicing-by-8） | 196–205 MiB/s | **76.9–80.4 ms** |
| get（`crc-hw`） | 238–247 MiB/s | **65.0–68.5 ms** |
| raw | 2280–2470 MiB/s | 3.2–3.7 ms |

两件事由此定下来：

1. **CRC 的账在 MiB 尺度上翻了。** M1.24 否掉 `crc32fast` 是因为 164 B 的记录上它只快 10%；
   16 MiB 的快照上 `get - raw` 是 11–12 ms（Windows）/ 73–77 ms（Linux），CRC 占加载的七到九成。
   所以加了 `crc-hw` feature（默认关，`[dep:crc32fast]`，pclmulqdq），值逐位不变、磁盘格式不动：
   Windows 17.4–19.0 → 10.8–11.3 ms，Linux 76.9–80.4 → 65.0–68.5 ms。
   `cold_manifest` 也跟着受益（125k×128 B ≈ 20 MiB/Zone）：19.4–20.3 → 15.7–15.9 ms。
2. **Linux 上 `get` 剩下的 65 ms 里，最大的一项不是 CRC，是那次 `Arc::from(Vec<u8>)`。**
   `Arc<[u8]>` 不能接管已有的 `Vec` 缓冲，只能新分配再整块拷贝。`/tmp/probe` 直接量（16 MiB）：
   `vec![7u8; n]` 25.5–28.8 ms、`Arc::new(Vec)` **0.00 ms**、拷进 `Arc<[u8]>` 57–65 ms。
   也就是说加载路径里有两次 16 MiB 的分配+写，其中第二次纯属为了换个容器类型。

顺带一条被证伪的猜测，留作记录：把 `get` 的 `vec![0u8; len]` + `read_exact` 换成
`Vec::with_capacity` + `Take::read_to_end`（想省掉一次 memset），结果 `get` 反而 16.2 → 18.8 ms ——
`read_to_end` 的分块读比一次大 `read` 慢，代码已回退，只在源码里留下这条注释。

这条留在 §4.8 做掉了：`Snapshot::payload` 换成 `Arc<Vec<u8>>`，加载路径只剩一次分配。

## 4.8 快照加载去掉那次拷贝（M1.28）：Linux 上差 5 倍，CRC 又变回大头

`Snapshot::payload` 从 `Arc<[u8]>` 换成 `Arc<Vec<u8>>`（`SnapshotStore::get` 同型，memory / CAS /
file 三个后端一起改）。`Arc<[u8]>` 需要单独的 DST 头，不能接管已有 `Vec` 的缓冲，只能新分配再整块拷；
`Arc::new(Vec)` 是 O(1)。解引用用法、磁盘格式、CRC 值都不变，另加
`memory_store_hands_out_the_same_allocation_on_every_get`（`Arc::ptr_eq`）钉住「get 不再复制」。

Linux（2 vCPU，8 Zone × 16 MiB，同一台机、两个 target 分别构建）：

| get p50/Zone | M1.27（`Arc<[u8]>`） | M1.28（`Arc<Vec<u8>>`） |
|---|---|---|
| software CRC | 76.9–80.4 ms | **14.9–15.1 ms** |
| `crc-hw` | 65.0–68.5 ms | **4.37 ms** |
| `raw`（`fs::read`） | 3.2–3.7 ms | 3.0–3.6 ms |

Windows（24 核）：

| get p50/Zone | M1.27 | M1.28 |
|---|---|---|
| software CRC | 17.4–19.0 ms | **12.5 ms**（1176 MiB/s） |
| `crc-hw` | 10.8–11.3 ms | **8.6 ms**（1490 MiB/s） |
| `raw` | 5.1–5.3 ms | 5.0–5.7 ms |

要更正 §4.7 里的一句话。那里写「`get - raw` 的差里 CRC 占七到九成」，这个归因是错的：
差值里同时装着 CRC **和** `Arc::from` 的整块拷贝，而两者都没法靠 `get - raw` 分开。
拷贝去掉之后才看清分布 —— Linux 上 software CRC 是 15.0 − 3.0 ≈ 12 ms，`crc-hw` 只剩 4.37 − 3.0 ≈ 1.4 ms，
也就是说 M1.27 那 65 ms 的「CRC 收益」里，真正属于 CRC 的只有十来毫秒，剩下都是那次拷贝本来就该省的钱。
顺序反过来做（先换 payload 再加 `crc-hw`）会得到同一组数字，但会少一次误判。

现在的账很干净：Linux `crc-hw` 加载 16 MiB = raw 3.0 + CRC 1.4 + header/manifest ≈ 4.4 ms，
已经贴着文件系统读的下限；software 还差 10 ms —— M1.29 起这个差额默认不付了（见 §4.9）。
Windows 侧 `put` 变慢（40 → 300 ms/Zone，45 MiB/s）是这台机当时的磁盘负载，不是本次改动 —— 同一份代码在
负载低时是 267–298 MiB/s，`fsync` 段（临时文件 + `sync_data` + rename）对宿主 I/O 极敏感，
跨时段比较 put 数字没有意义，只能同一次会话内比。

## 4.9 默认值翻过来：`crc-hw` 默认开，`crc-soft` 作为退路（M1.29）

§4.8 的数字定了结论，这里只改默认值：

- `crates/trit-store/Cargo.toml`：`default = ["crc-hw"]`；新增 `crc-soft = []`。
- `crc.rs` 的两个分支改成 `all(feature = "crc-hw", not(feature = "crc-soft"))`（pclmulqdq）
  与 `any(not(feature = "crc-hw"), feature = "crc-soft")`（slicing-by-8），所以三种写法都能落到想要的那条：
  默认 → 硬件；`--features trit-store/crc-soft` → 软件（覆盖默认）；`--no-default-features` → 软件。
- `[lints.cargo] unused_dependencies = "allow"`：`crc-soft` 下 `crc32fast` 被编译但不被引用，
  这是合法配置而不是漏依赖，否则每次软件构建都会多一行告警。
- CI 加一趟 `cargo test --workspace --features trit-store/crc-soft`，保证软件路径长期被编译和执行。

同一台 Windows、同一个 `snapshot_bench`，只切 feature（这是这条开关真的生效的直接证据）：

| get p50/Zone | 编译配置 | 结果 |
|---|---|---|
| 默认（`crc-hw`） | `cargo build --release` | **7.3 ms**（1889 MiB/s） |
| 软件 | `--features trit-store/crc-soft` | 14.0 ms（1066 MiB/s） |
| raw | 两者相同 | 4.7–5.0 ms |

四个配置全绿：默认 **163**、`crc-soft` **163**、sqlite **168**、`sqlite + crc-soft` **168**；
`clippy --all-targets -D warnings` 在默认与 `crc-soft` 两种下都是 0。测试计数不变，因为这个改动只换实现、
不换行为 —— `matches_the_bytewise_oracle_on_a_megabyte` 在两个配置下都跑，值逐位相同。

## 4.10 多 Zone 冷启动进库：`cold_open_zones`（M1.30）

§4.5 的单遍 `cold_manifest` 和 §4.6 的线程封顶都只解决了“一个 Zone 多快”和“bench 别把核打满”。
库侧一直只有逐 Zone 的 `JournalReader`，调用方想并行就得自己写一套线程管理 —— 于是同一段代码在
bench、示例、未来的启动器里各写一遍，还没人保证顺序和错误可复现。M1.30 把它收进库：

```rust
pub struct ColdZone { pub zone: ZoneId, pub meta: SnapshotMeta }
pub fn cold_open_threads(zones: usize, requested: usize) -> usize;   // 0 => min(zones, cores)
pub fn cold_open_zones(root, zones: &[ZoneId], options, threads) -> Result<Vec<ColdZone>, StoreError>;
```

实现是 `AtomicUsize` 取号 + `thread::scope` 固定池，没有任何 `unsafe`。三条契约是故意钉死的：
重复 Zone 去重、结果按 Zone 排序、失败时按 Zone 序返回第一个错误 —— 前两条让调用方不必再排序，
第三条让“哪个 Zone 坏了”与线程交错无关，冷启动的报错在 CI 里可复现。
`cold_open_threads` 单独公开，是因为调用方常要在开线程之前就知道会开几个（日志、限流、线程命名）。

`cold_open_bench` 的默认路径改用它，`TRIT_COLD_PATH=legacy` 仍是串行三趟，作为“旧代价”对照。

Linux（2 vCPU，8 Zone × 125k × 128 B，两个 target 分别构建）：

| 路径 | wall | mean/Zone | 吞吐 |
|---|---|---|---|
| legacy 三趟（串行） | 430.1 ms | 53.8 ms | 298 MB/s |
| `cold_open_zones` 1 线程 | 155.8 ms | 19.47 ms | 822 MB/s |
| `cold_open_zones` 2 线程（默认 = min(8,2)） | **77.6 ms** | 9.70 ms | 1649 MB/s |

Windows（24 核，同参数）：

| 路径 | wall | mean/Zone |
|---|---|---|
| legacy 三趟（串行） | 390.5 ms | 48.8 ms |
| `cold_open_zones` 2 线程（手动） | 63.6 ms | 7.95 ms |
| `cold_open_zones` 8 线程（默认） | **23.8 ms** | 2.98 ms |

两件事值得记：1 → 2 线程在 2 vCPU 上是干净的 2.0×（155.8 → 77.6），说明这一层没有锁竞争；
24 核上 2 → 8 是 2.7×（63.6 → 23.8），不是 4×，因为 8 个 Zone 已经喂不满 24 核 —— 封顶本来就该是
`min(zones, cores)`，再往上加线程只会把同一批页缓存读切得更碎。

测试 `cold_open_zones_matches_per_zone_manifests` 用 4 Zone × 40 条做逐 Zone 全等比较（不是只比长度），
并钉住三条边界：`cold_open_threads(1, 8) == 1`（不超过 Zone 数）、`(8, 0) == min(8, cores)`、
空 Zone 列表返回空而不是开 0 个 worker 崩掉。

没做：回放阶段的池子仍只在 `zone_replay_bench` 里（`replay_visit` 的多 Zone 入口还没有库侧版本），
下一步把它按同样形状收进库，冷启动和回放就共用一套「取号 + 固定池 + 按 Zone 排序」的实现。

## 4.11 引擎级冷启动（M1.31）：三段拆开看，发现 journal 被证了两遍

`cold_open_bench` 只量 journal，`snapshot_bench` 只量快照。真正决定「开机到能应用第一条记录」
的是三段的串联，顺序还带语义：先证 journal 拿 durable，再载快照，再要求快照不超前、且 journal 仍保有
它对应的那段前缀，最后只放快照点之后的记录。这段接线现在在库里，叫 `cold_start_zone` /
`cold_start_zones`（复用 §4.10 的封顶池），`ColdStart` 带三个分段耗时。

windows 与 Linux 各跑一次（8 Zone，head 25k + tail 25k 条 × 128 B，快照 16 MiB/Zone）：

| | Windows 24 核 | Linux 2 vCPU |
|---|---|---|
| 默认线程 wall | **77.0 ms**（8 线程） | **304.2 ms**（2 线程） |
| 1 线程 wall | 295.2 ms | 520.0 ms |
| manifest / Zone | 7.8 ms | 7.7 ms |
| snapshot / Zone | 20.7 ms | 51.2 ms |
| tail / Zone | 7.0 ms | 5.4 ms |

两个发现，都不是猜测，都有对照：

**一、`snapshot` 段里有一半不是快照的钱。** 把 `TRIT_START_SNAPSHOT_MIB` 从 16 调到 1，
`snapshot` 段几乎不动：Windows 20.7 → 19.7 ms，Linux 51.2 → 15.0 ms。快照小 16 倍而耗时不变，
说明这段里有个和快照大小无关的固定成本 —— 是 `validate_snapshot_meta` 又把 journal 整段走了一遍
（`scan_segment_read_only` 全段扫描 + 段长大时再补一次 `crc32_file_prefix`）。也就是说**冷启动现在证了
journal 两遍**：一遍 `cold_manifest`，一遍 `validate_snapshot_meta`，两遍算的是同一批前缀 CRC。
Linux 上这笔固定账约 13–15 ms/Zone，比 manifest 那一遍还贵（因为它多读了一次前缀）。
修法很清楚：拿已经证过的 manifest 去校验快照（封存段只比 `file_len`/`prefix_crc32`/`last_lsn`，
O(1) 不读盘；只有仍在增长的最后一段需要按快照长度补算前缀 CRC）。已在 §4.12 落地并复测：固定那截从约 15 ms/Zone 掉到约 4 ms，快照段重新跟 payload 走。

**二、真正冷启动要保留 payload，页错误就回来了。** 16 MiB 快照在 `snapshot_bench` 里是 4.6 ms
（Linux）/ 8.4 ms（Windows），因为那里每次循环都丢掉 payload，分配器反复用同一块热内存。
冷启动必须把 8 个 Zone 的快照都留着，于是每个 16 MiB 都是第一次触碰：Linux 上 16 MiB 快照段 51.2 ms
减去固定 15 ms 和读的 ~4.6 ms，剩下约 31 ms 基本就是首次触碰新页的成本 —— 与 §4.8 探针里
`vec![7u8; 16 MiB]` 的 25–29 ms 对得上。Windows 便宜些（约 12 ms），但仍不可忽略。
这条暂时不改代码：它说明「快照加载 4.4 ms」这个漂亮数字只在你把数据丢掉时成立，谁要保留谁就要付这笔账。

顺手修掉一个真 flake：`commit.rs` 的 `coordinator_reports_metrics_and_injected_sync_failure` 直接在
`flush()` 返回后断言 `!metrics.sync_alive`，可 sync 线程是异步收尾的，全量跑时偶尔还没退出就断言，
Linux CI 上已经炸过一次（本轮 `cargo test --workspace` 就复现了，单跑 6 次全过）。改成最多等 2 s 轮询，
断言本身（注入失败后线程必须退出）不变。

## 4.12 M1.32：冷启动只证一遍 journal

§4.11 的两个发现里，第一个是明确的技术债：`cold_start_zone` 先用 `cold_manifest` 把 journal 证一遍，
又把快照交给 `validate_snapshot_meta`，而后者为了比前缀 CRC 又把同一批 segment 从头扫了一遍。
这一节就是把这笔固定成本删掉之后的数字。

### 改动

- 新增 `JournalReader::validate_snapshot_against(snapshot, proven)`：拿一个**已经从盘上证过的**
  journal manifest 去校验快照 manifest。封存段只比三个数（`file_len`、`last_lsn`、`prefix_crc32`），
  O(1) 不读盘；只有仍在增长的最后一段需要按快照偏移补算一次前缀 CRC。保证与 `validate_snapshot_meta`
  相同，错误文本也刻意一致（`InvalidManifest` + 同样的 reason 字符串），方便回归时直接对比。
- `crc32_file_prefix` 改成 1 MiB 分块 + 增量 `Crc32`。原来 `read_to_end` 把整个前缀读进 `Vec`：
  64 MiB 段就是一次 64 MiB 分配加一次全量拷贝，而这段代码正好在冷启动的关键路径上。
- `cold_start_zone` 删掉手写的「快照超前 journal」判断和 `validate_snapshot_meta` 调用，统一走新方法
  （超前仍报 `SnapshotAheadOfJournal`，不降级）。
- `validate_snapshot_meta` 原样保留，作为「从零开始」的路径，也是新方法的对照物。
- 新增测试 `manifest_based_validation_matches_the_disk_walk`：同一条 journal 上健康快照两条路都接受
  （含快照之后长出来的那段），伪造前缀 CRC、伪造更长的段、快照锚点超前三种情况两条路都拒绝，
  且超前必须是那个专用错误。

### 数字（8 Zone，head/tail 25k × 128 B，16 MiB 快照）

| 项目 | Windows（24 核） | Linux（2 vCPU） |
| --- | --- | --- |
| M1.31 默认线程 wall | 77.0 ms（8 线程） | 304.2 ms（2 线程） |
| **M1.32 默认线程 wall** | **47.8–48.4 ms（8 线程）** | **257.5–267.3 ms（2 线程）** |
| M1.31 1 线程 wall | 295.2 ms | 520.0 ms |
| **M1.32 1 线程 wall** | **176.3–215.4 ms** | **437.4 ms** |
| manifest / Zone（1 线程） | 6.2–7.3 ms | 7.0 ms |
| snapshot / Zone（1 线程） | 9.3–11.7 ms | 41.8 ms |
| tail / Zone（1 线程） | 5.8–6.8 ms | 5.7 ms |

**判据不是 wall，是「把快照调小之后 `snapshot` 段还动不动」。** 同样的 bench 把
`TRIT_START_SNAPSHOT_MIB` 从 16 调到 1：

| `snapshot` 段 / Zone | 16 MiB | 1 MiB | 比值 |
| --- | --- | --- | --- |
| Linux M1.31（2 线程） | 51.2 ms | 15.0 ms | 3.4× |
| **Linux M1.32（2 线程）** | **44.6 ms** | **5.0 ms** | **8.9×** |
| Windows M1.31（8 线程） | 20.7 ms | 19.7 ms | 1.05× |
| **Windows M1.32（8 线程）** | **26.9–28.9 ms** | **8.1 ms** | **3.3×** |

M1.31 的 Windows 那一行几乎不随 payload 变（20.7 vs 19.7），说明那段里全是固定成本，也就是第二遍
journal 走查；现在同样的对照变成 27 vs 8，固定那截从约 19 ms 掉到约 4 ms，剩下的部分才开始跟数据量
走。Linux 从 15.0 掉到 5.0 是同一件事的另一个尺度：那 10 ms 正好是 §4.11 量到的 13–15 ms/Zone 里
落在 `snapshot` 段上的部分。1 MiB 对照的 wall 也跟着掉（Linux 2 线程 73.2 ms，1 线程 133.3 ms）。

wall 的整体收益：Linux 304.2 → 257.5–267.3（−14%），1 线程 520.0 → 437.4（−16%）；
Windows 8 线程 77.0 → 47.8（−38%），1 线程 295.2 → 176.3（−40%）。

两个不当结论用的数字：

- Windows 8 线程下逐 Zone 的 `snapshot` 段现在是 26.9–28.9 ms，比 M1.31 的 20.7 还高。这是 8 个线程抢
  同一块盘的排队，不是回退：同一时刻的 wall 从 77.0 掉到 48，1 线程的同一段也从 20.7 掉到 9.3–11.7。
  逐 Zone 分段在并发下不能跨版本横比，只有 1 线程和 wall 可以。
- Linux 16 MiB 的 `snapshot` 段还剩下 44.6 ms，约合 344–359 MiB/s，已经在盘带宽上，不是校验的钱。
  「加载 16 MiB 只要 4–5 ms」仍然只在丢掉 payload 时成立（§4.11 发现二没变）。

### 验证

- `fmt --check` 干净；`clippy --workspace --all-targets -D warnings` 干净（Windows 与 Linux 都跑）。
- 测试计数：默认 **169**（M1.31 为 168，新增的那条对照测试）、`sqlite` **174**、`crc-soft` **169**，
  Windows 与 Linux 完全一致，全部通过。

## 5. 解释与限制

- 1M 条记录约 128 MiB payload，落盘约 160 MiB（含 32 B 记录头）；8 个 64 MiB segment 都没有触发轮转（每 Zone 约 19 MiB）。
- 回放聚合吞吐高于写入，是因为读取路径只做 CRC/解码和 `Vec` 装配，且数据很可能已在页缓存；不能据此推断冷启动恢复时间。
- 所有 Zone 共用同一块物理盘；这是“多 Zone 逻辑并行”验证，不是“多磁盘/多 NVMe 队列”验证。
- 基准在成功后删除临时目录；失败会保留目录以便排查。
- 没有做 Linux NVMe 重复；Linux 上只在容器 overlay 盘跑过（见 §4.1），NVMe 直通仍未测。
- §4.1 里"回放慢 7 倍原因没查到"那句已经作废，正确解释见 §4.2：线程数超过核数 + 逐字节 CRC。
- CRC 换实现（§4.2 推论 2）已完成，见 §4.3；每记录分配已在 §4.4 用 `replay_visit` 去掉；冷启动的
  「两遍读 + 三次走」已在 §4.5 收成一遍；读线程数封顶（推论 1）已在 §4.6 落进 bench，引擎侧等
  「多 Zone 一起开」的入口出现时再落同一规则。
