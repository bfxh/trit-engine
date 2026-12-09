# TRIT Store M1.5 · Memory 后端、分段 Journal 与 CommitCoordinator

状态：M1.5/M1.6/M1.7a/b、M1.8 的在线只读、Snapshot envelope、CAS 分块与 GC，M1.9 的在线快照协调、GC dry-run、段 prefix CRC、协调器 metrics/故障注入与 CAS 基准，M1.9c 的可选 SQLite 冷层 catalog，M1.10 的跨层 zone GC 编排/精确 journal plan、writer 存活时的在线联合 GC 与冷层异步队列，以及 M1.11 的 GC 触发策略/后台调度、M1.14 的 DuckDB 冷层 catalog 已实现、已测试。Journal/Coordinator 与 CAS/GC 的 release 基准均已跑过；PostgreSQL 未接。
日期：2026-12-01。
范围：只做存储边界和热层 Journal；不接 SQL、不接 DB adapter、不做原生渲染。M1.6 补独立提交线程与 `durable_lsn` 水位；M1.7 补 writer 锁和本地文件快照；M1.8 补共享 reader、snapshot manifest、CAS 分块与 GC；M1.9 补在线 writer 生成 manifest、GC 计划/引用计数、段 prefix CRC 与协调器指标；M1.10 补快照+日志联合 GC、writer 存活时的在线联合 GC 与冷层队列；M1.11 补 GC 触发水位与后台调度，不是数据库。

## 0. 一句话结论

热实体/组件/Transform 不放进通用数据库。M1.5 先给 `trit-store` 一个可替换的 `JournalStore` / `SnapshotStore` 契约，并落地：

- `MemoryJournal`：测试、回放、无盘服务器；
- `MemorySnapshotStore`：快照契约的内存占位实现；
- `SegmentJournal`：按 Zone 分目录、append-only、LSN 单调、CRC32 校验、段轮转、重开回放、torn tail 截断。

它不是“游戏数据库”，它是**每个 Zone 的写入日志**。后面接 SQLite/PostgreSQL/DuckDB 时，数据库放在冷层，不逆转这个方向。

## 1. 代码位置

```text
trit-engine/
├─ crates/trit-store/
│  ├─ src/lib.rs          # 公共导出
│  ├─ src/journal.rs      # SegmentJournal + JournalReader + JournalStore
│  ├─ src/commit.rs       # CommitCoordinator + durable_lsn
│  ├─ src/zone_gc.rs      # Zone 级 snapshot + journal 联合 GC（离线 + online coordinator）
│  ├─ src/gc_scheduler.rs # GC 触发水位 + 前台 poll / 后台调度线程
│  ├─ src/cold_queue.rs   # 冷层有界异步队列
│  ├─ src/lock.rs         # Zone 独占 / 共享锁
│  ├─ src/file_snapshot.rs# 本地文件 Snapshot 后端（v1/v2 只读兼容 + v3 envelope）
│  ├─ src/cas.rs          # SHA-256 分块 CAS Snapshot + manifest GC
│  ├─ src/cold.rs         # 冷层 catalog 契约 + 可选 SQLite adapter
│  ├─ src/hash.rs         # 无依赖 SHA-256 / ContentHash
│  ├─ src/memory.rs       # MemoryJournal + MemorySnapshotStore
│  ├─ src/snapshot.rs     # SnapshotStore 契约 + SnapshotMeta / SegmentSpan
│  ├─ src/error.rs        # StoreError
│  ├─ src/id.rs           # Lsn / SnapshotId
│  ├─ src/crc.rs          # CRC32 IEEE
│  ├─ tests/journal.rs    # 15 个 Journal / lock / reader / GC 集成测试
│  ├─ tests/commit.rs     # 11 个 CommitCoordinator 集成测试
│  ├─ tests/snapshot.rs   # 5 个文件 Snapshot 集成测试
│  ├─ tests/cas.rs        # 5 个 CAS / GC 集成测试
│  ├─ tests/zone_gc.rs    # 2 个跨层 GC 测试
│  ├─ tests/online_gc.rs  # 1 个 writer 存活时的联合 GC 测试
│  ├─ tests/gc_scheduler.rs # 3 个触发策略 / 后台调度测试
│  ├─ tests/cold.rs       # 3 个 SQLite cold catalog / queue 测试（feature）
│  ├─ tests/cold_queue.rs # 4 个无 DB 依赖的冷层队列测试
│  ├─ examples/journal_bench.rs
│  ├─ examples/commit_bench.rs
│  └─ examples/cas_bench.rs
├─ docs/STORAGE-M1.5.md   # 本文
├─ docs/ZONE-LOCK.md      # writer.lock 设计
├─ docs/SNAPSHOTS.md      # 文件快照格式与边界
├─ docs/CAS-GC.md         # CAS 分块、manifest 与 GC
├─ docs/COLD-DB.md        # 冷层 SQLite catalog 与 DB adapter 边界
├─ docs/journal-bench-raw.txt
└─ docs/commit-bench-raw.txt
```

`trit-store` 默认只依赖 `trit-kernel` 的 `ZoneId`；SQLite 在可选 `sqlite` feature 下才引入 `rusqlite`，默认热层不碰 DB。

## 2. 公开契约

```rust
pub trait JournalStore {
    fn zone(&self) -> ZoneId;
    fn append_batch(&mut self, payloads: &[&[u8]], sync: SyncPolicy)
        -> Result<AppendResult, StoreError>;
    fn replay(&self, after: Lsn) -> Result<Vec<Record>, StoreError>;
    fn latest_lsn(&self) -> Lsn;
}

pub trait SnapshotStore {
    fn put(&mut self, zone: ZoneId, bytes: Vec<u8>)
        -> Result<SnapshotId, StoreError>;
    fn get(&self, id: SnapshotId) -> Result<Arc<[u8]>, StoreError>;
    fn list(&self, zone: ZoneId) -> Result<Vec<SnapshotId>, StoreError>;
}
```

`SyncPolicy` 是显式的，不把持久化偷偷塞进每次 append：

- `Buffered`：`write_all` 后返回，交给 OS 页缓存。进程崩溃通常还在，断电不一定。
- `Data`：本批写完后 `sync_data`。这是**组提交边界**，一批一次 fsync，不是一条一次。

`AppendResult` 返回本批 `first` / `last` / `count`。空批直接 `EmptyBatch`，不生成 LSN。

## 3. 磁盘格式

### 3.1 目录与段文件

```text
<root>/zone-<zone_id>/00000000000000000001.seg
<root>/zone-<zone_id>/00000000000000000002.seg
...
```

一个 Zone 一个目录；当前实现是**单写者**（一个目录同时只允许一个 `SegmentJournal` 写）。文件名是该段第一条记录的 LSN，固定 20 位十进制，按数值排序。

### 3.2 Segment header（32 B）

| 偏移 | 长度 | 内容 |
|---:|---:|---|
| 0 | 4 | `TRJS` |
| 4 | 1 | version = 1 |
| 5 | 3 | reserved = 0 |
| 8 | 8 | `zone_id` (u64 LE) |
| 16 | 8 | `first_lsn` (u64 LE) |
| 24 | 4 | reserved = 0 |
| 28 | 4 | CRC32 over bytes 0..28 |

### 3.3 Record header（32 B）

| 偏移 | 长度 | 内容 |
|---:|---:|---|
| 0 | 4 | `TRJR` |
| 4 | 1 | version = 1 |
| 5 | 1 | flags = 0 |
| 6 | 2 | reserved = 0 |
| 8 | 8 | `lsn` (u64 LE) |
| 16 | 4 | `payload_len` (u32 LE) |
| 20 | 4 | reserved = 0 |
| 24 | 4 | CRC32 over `lsn || len || payload` |
| 28 | 4 | reserved = 0 |

payload 紧跟在 32 B header 后。记录 CRC 覆盖 LSN、长度和 payload，不覆盖 header 的保留字段，避免“改 header 不改 payload”绕过校验。

### 3.4 段轮转

- `JournalOptions.segment_bytes` 默认 64 MiB。
- 当前段已有记录，且 `current_len + batch_len > segment_bytes` 时，在**批次写入前**切新段。
- 单批大于 `segment_bytes` 时允许落在单段里，不拆批；这是为了避免破坏调用方的批语义。
- 新段第一条 LSN 就是本批第一条 LSN。

### 3.5 崩溃语义

| 场景 | 行为 |
|---|---|
| 进程在 `Buffered` append 后崩溃 | 数据通常已在页缓存；重开回放可见 |
| 断电在 `Buffered` append 后 | 可能丢最后若干批；不保证 |
| `Data` append 返回成功后断电 | 本批已 `sync_data`，应可见 |
| 写到一半崩溃，段尾不足一个 header/payload | 重开时 `set_len` 截断到最后一个完整记录；torn tail 不报错 |
| 完整记录 CRC 不匹配 | 硬错误 `CrcMismatch`，不静默跳过 |
| header magic/version/flags 非法 | 硬错误 `InvalidRecord` / `InvalidHeader` |
| LSN 倒退或重复 | 硬错误 `NonMonotonicLsn` |
| 段文件 header 与文件名 LSN 不一致 | 硬错误 `InvalidHeader` |

当前只在 `open` 时恢复**最后一个段**的 torn tail；更早段被视为已封存，若被破坏会在 replay 时报 CRC/记录错误。要防“更早段被外部改坏”，下一步需要段级 manifest 或全段校验。

## 4. 已验证的行为

`crates/trit-store/tests/journal.rs` 15 个集成测试：

1. `memory_journal_orders_lsn_and_replays`：批内 LSN 连续、`after` 过滤、truncate。
2. `memory_snapshot_store_roundtrip`：快照 put/get/list/not-found。
3. `segment_append_replay_and_reopen`：关闭重开、LSN 续接、回放内容一致。
4. `segment_rolls_and_replays_across_segments`：128 B 小段强制轮转，跨 5 个段回放。
5. `torn_tail_is_truncated_on_open`：追加 8 B 垃圾尾，重开截断且保留 2 条有效记录。
6. `crc_mismatch_is_a_hard_error`：翻转 payload 一个字节，`open` 必须失败。
7. `sealed_segment_torn_tail_is_error`：已封存段被追加半截记录，`replay` 必须报错，不静默跳过。
8. `rejects_empty_batch`：空批拒绝。
9. `zone_lock_rejects_second_writer_and_releases_on_drop`：第二 writer 返回 `ZoneLocked`，drop 后释放。
10. `read_only_journal_shares_lock_and_replays`：两个 reader 并存；writer 在其存活时进不来；drop readers 后 writer 恢复。
11. `read_only_journal_is_blocked_by_writer`：writer 存活时 `JournalReader::open` 返回 `ZoneLocked`。
12. `read_only_latest_lsn_never_truncates_torn_tail`：共享 reader 遇 torn tail 报 `InvalidRecord`，文件长度不变。
13. `journal_reader_builds_and_validates_snapshot_manifest`：生成 manifest、校验、拒绝越界 `durable_lsn`，并在 journal 继续追加后仍通过旧 manifest 校验。

另有 `crc::tests::known_crc32_vector` 校验标准向量 `123456789 -> 0xCBF43926`。

当前全 workspace：

- `trit-kernel` 32 个单测；
- M0 无头演示 1 个回归测试；
- `trit-store` 4 个单测（CRC + SHA-256/content hash + LSN 默认值）+ 15 个 Journal / lock / reader / GC 集成测试 + 11 个 `CommitCoordinator` 集成测试 + 5 个文件 Snapshot 集成测试 + 5 个 CAS/GC 集成测试 + 2 个 zone GC 测试 + 1 个在线联合 GC 测试 + 3 个 GC 调度测试 + 4 个 cold queue 测试；
- `trit-view-adapter` 5 个测试；
- 共 88 个默认测试；`cargo fmt`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全绿；
- `sqlite` feature 再加 3 个 `tests/cold.rs` 测试，共 91；默认构建不编译 SQLite。

## 5. Release 基准

机器：Intel Core Ultra 7 270K Plus，24 核/24 线程；Windows；Rust 1.99.0；release `lto=thin`、`codegen-units=1`。

工作负载：20,000 条单条 append，payload 128 B，段上限 64 MiB；`Buffered`。组提交测试分别用 group=1 / 64 / 1024，每批 `Data`（一次 `sync_data`）。连跑 3 次，下表给范围和 3 次中位数；原始输出在 [`journal-bench-raw.txt`](journal-bench-raw.txt)。

| 场景 | 吞吐（3 次） | 中位数 | p50 | p99 |
|---|---:|---:|---:|---:|
| Segment 单条 append / Buffered | 556k–618k rec/s | 601k rec/s | 1.40 µs | 2.3–3.9 µs |
| Segment replay（20k 条） | 2.46M–3.27M rec/s | 3.19M rec/s | — | — |
| Segment 组提交 / group=1 / fsync | 170–303 rec/s | 288 rec/s | 2.58–4.69 ms | 8.9–17.8 ms |
| Segment 组提交 / group=64 / fsync | 10.1k–16.9k rec/s | 11.9k rec/s | 2.83–4.80 ms | 12.2–48.1 ms |
| Segment 组提交 / group=1024 / fsync | 129k–277k rec/s | 232k rec/s | 3.41–8.20 ms | 7.8–14.4 ms |
| MemoryJournal 单条 append / Buffered | 8.00M–8.51M rec/s | 8.30M rec/s | 0.00 µs* | 0.2 µs |

\* 计时器分辨率下多数样本低于 0.1 µs；不能把 0.00 µs 当真实延迟。Memory 吞吐只说明内存路径没有 IO 成本。

复跑命令：

```powershell
cargo run -p trit-store --release --example journal_bench
```

可调：

```powershell
$env:TRIT_BENCH_RECORDS = "50000"
$env:TRIT_BENCH_PAYLOAD = "256"
```

## 6. 这些数字意味着什么

### 6.1 热写

- 单条 `Buffered` 的 p50 约 1.4 µs，20k 条约 32–36 ms；折算 1k 条约 1.6–1.8 ms，10k 条约 16–18 ms。
- 10k 条/tick 已经接近 60 Hz 的 16.7 ms 总预算，而且这还没算模拟、复制、渲染提交。**不能做一个全局 WAL 让所有实体串行写。**
- 正确方向：按 `ZoneId` 分目录、每 Zone 一个写者/actor；批次合并；热路径先 `Buffered`，不要每 tick 同步 fsync。

### 6.2 Replay

- `BufReader` 后 replay 从首次实现的约 10 万条/s 提升到 2.46M–3.27M 条/s；20k 条约 6.1–8.1 ms。
- 这个数字只覆盖 20k 条、单段、无并发。百万级恢复未测，不做外推承诺；下一步要测分段、校验和并行回放。

### 6.3 组提交 / fsync

- group=1 只有 170–303 条/s；这是“一条一 fsync”的真实代价。
- group=64 中位数 11.9k 条/s，p50 2.83–4.80 ms，但 p99 有一次到 48.1 ms；批太小，尾部延迟不可控。
- group=1024 中位数 232k 条/s，p50 仍有 3.41–8.20 ms，且三次抖动很大（Windows/NTFS + 机器负载）。
- 结论：**fsync 不能放在 tick 主循环里同步等待**。即使 1024 条一批，一次提交的尾部延迟也能吃掉半个 tick。
- 需要独立 `CommitCoordinator`：tick 线程只入队并拿 LSN；后台线程按时间/批次做 group commit；对外暴露 `durable_lsn` 水位，而不是让 `append_batch(Data)` 阻塞渲染/模拟。
- `Data` 保留给：checkpoint、优雅关服、关键经济/存档事件、测试。不是每 tick 默认策略。

### 6.4 Memory 后端

- 8.00M–8.51M 条/s 说明内存路径本身不是瓶颈；瓶颈在日志格式、IO 和提交策略。
- `MemoryJournal` 适合单机测试、回放验证、无盘 dedicated server 的第一版；不代表正式持久化。

## 7. CommitCoordinator（M1.6）

### 7.1 目标与边界

M1.5 的结论是：`fsync` 不能塞进 60 Hz tick。M1.6 的目标不是“更快的 fsync”，而是把**写日志**和**等落盘**拆开：

- 生产者（tick/Zone actor）只负责把一批 payload 交给 writer，并拿到 `AppendResult` 的 LSN；
- writer 线程只做 `Buffered` 写入和段轮转，不调用 `sync_data`；
- syncer 线程按“记录数阈值 + 时间阈值”做组提交，推进 `durable_lsn`；
- 生产者永远不需要等 `fsync`，除非显式调用 `flush()`。

它不是事务管理器，不提供回滚、隔离级别或 SQL；它只提供**每个 Zone 的追加日志 + 一个单调的耐久水位**。

### 7.2 结构

```text
producer (tick)
   │  Command::Append { payloads, reply }
   ▼
writer thread ── SegmentJournal::append_batch(Buffered) ──► 写段文件
   │  SyncCommand::Dirty（仅 pending >= max_batch_records 时）
   ▼
syncer thread ── JournalSyncHandle::sync_data() ──► fsync
   │
   └─ durable.store(target_lsn)
```

- `CommitCoordinator::append_batch(&[&[u8]])` 把一批 payload 发给 writer；writer 分配连续 LSN、写入当前段，然后回 `AppendResult` 给生产者。
- `append(&[u8])` 是 `append_batch` 的单条便捷封装；**它不是 tick 的推荐用法**，原因见基准。
- writer 只在该批把 `pending_since_sync` 推到 `max_batch_records` 以上时才 `try_send(SyncCommand::Dirty)`；syncer 平时按 `max_delay` 轮询。这样避免“每 append 一次线程 IPC”把生产者拖慢。
- syncer 的 `sync_once` **先读取 `written_lsn` 作为 target，再 fsync，最后把 `durable_lsn` 设为 target**。不能 fsync 完再读 `written_lsn`，否则会把 fsync 期间新写入、尚未落盘的数据误标成 durable。
- `durable_lsn` 只前进不后退；`written_lsn` 可能领先。`flush()` 会等 writer 处理完此前所有 append，再等 syncer 把 `durable_lsn` 推到当时的 `written_lsn`。
- `sync_alive` 是 syncer 的存活位。writer 在回包前检查；syncer 异常退出时，后续 append 失败，而不是假装成功。
- `Drop` 会发 `Shutdown` 并 join 两个线程，但错误被忽略；**优雅关服应显式 `flush()` 并检查错误**，不要把 `Drop` 当提交保证。

### 7.3 公共 API

```rust
let coordinator = CommitCoordinator::open(
    root,
    zone,
    JournalOptions::default(),
    CommitOptions::default(),
)?;

let batch: Vec<&[u8]> = ...;          // 同一 tick 的实体/组件 delta
let appended = coordinator.append_batch(&batch)?;
let durable = coordinator.durable_lsn(); // 可安全对外宣称已落盘的水位

coordinator.flush()?;                 // checkpoint / 关服 / 关键经济事件
```

`CommitOptions`：

| 字段 | 默认 | 含义 |
|---|---:|---|
| `max_batch_records` | 4096 | pending 记录达到该数，writer 主动通知 syncer 立即提交 |
| `max_delay` | 8 ms | syncer 最长轮询间隔；也是无阈值时的耐久延迟上界（不含 fsync 本身） |
| `queue_capacity` | 1024 | writer 命令队列容量（命令数，不是 payload 字节数） |

`queue_capacity` 满时 `append_batch` 会阻塞，形成背压；当前没有按字节计量的队列上限，这是后续要补的。

### 7.4 耐久语义

| 事件 | 保证 |
|---|---|
| `append_batch` 返回 | 记录已写入 writer 的当前段（`Buffered`），LSN 已分配；**不保证已 fsync** |
| 进程崩溃（未断电） | OS 页缓存通常还在，重开可回放；不承诺 |
| 断电 | `durable_lsn` 之前的记录应已 `sync_data`；之后的可能丢 |
| `durable_lsn = D` | 所有 `lsn <= D` 的记录已经完成 `sync_data`（在本进程内） |
| `flush()` 返回 | 调用前已入队的 append 都已 durable；返回的 LSN 是当时的 `written_lsn` |
| syncer 死亡 | 后续 append 返回 `CoordinatorClosed`；已写入的记录仍需重开回放确认 |

`durable_lsn` 是**水位**，不是“最后一条记录号”。它可能落后于 `written_lsn`，这是设计目的；渲染/模拟不应该读它做每帧决策，只有存档、经济结算、复制确认才需要。

### 7.5 Release 基准

机器与 Journal 基准相同：Intel Core Ultra 7 270K Plus，24 核/24 线程；Windows；Rust 1.99.0；release。工作负载 20,000 条、payload 128 B、单 Zone；连跑 3 次。原始输出在 [`commit-bench-raw.txt`](commit-bench-raw.txt)。

| 场景 | 吞吐（3 次） | 中位数 | p50 | p99 | p999 | flush |
|---|---:|---:|---:|---:|---:|---:|
| tight / 单条（1024 / 2 ms） | 87.6k–98.9k rec/s | 92.6k rec/s | 3.0–3.4 µs | 23.0–26.6 µs | 1.78–2.39 ms | 2.5–4.0 ms |
| default / 单条（4096 / 8 ms） | 112.8k–119.3k rec/s | 116.0k rec/s | 2.8–3.1 µs | 23.2–26.4 µs | 75–89 µs | 4.3–5.5 ms |
| default / batch=1000 | 815k–1.10M rec/s | 853k rec/s | 340–417 µs/批 | 5.4–6.9 ms/批* | 同 p99* | 6.4–13.1 ms |
| tick / batch=1000（8192 / 16 ms） | 745k–1.04M rec/s | 969k rec/s | 335–338 µs/批 | 6.6–9.6 ms/批* | 同 p99* | 2.0–4.0 ms |

\* batch=1000 只有 20 次调用，p99 实际是“20 个批次里最慢的那一两次”，不是稳定的统计分位数；它的意义是提醒 tail 仍在 5–10 ms 量级，不能当成 0.3 ms 的固定成本。单条场景有 20,000 个样本，p999 更有参考价值。

关键对比：

- 单条 append 的 p50 只有 3 µs，但每次都要跨线程拿 LSN；20k 条累计 170–230 ms，吞吐 88k–119k rec/s。**单条 append 是协调器的反模式**。
- batch=1000 把 20k 条压成 20 次调用，p50 约 340–417 µs/批，吞吐 0.75M–1.1M rec/s，约为单条的 7–9 倍。
- 1,000 条/tick 在 batch 模式下 p50 < 0.5 ms，远低于 16.7 ms tick 预算；tail 5–10 ms 会吃掉一部分 tick，但它在 syncer/OS 侧，不是生产者每帧都遇到。
- `default` 的 p999 75–89 µs 比 `tight` 的 1.8–2.4 ms 好一个数量级；2 ms 的 `max_delay` 让 fsync 更频繁地撞上生产者观测窗口。**默认用 4096 / 8 ms，不要用 1024 / 2 ms 做 tick 默认。**
- `tick / 16 ms` 的吞吐与 default 接近，flush 更短，但耐久延迟上界翻倍；适合“可丢最后 1 tick 的非关键世界状态”，不适合经济/存档。

复跑：

```powershell
cargo run -p trit-store --release --example commit_bench
```

可调：

```powershell
$env:TRIT_BENCH_RECORDS = "50000"
$env:TRIT_BENCH_PAYLOAD = "128"
```

### 7.6 已验证行为

`crates/trit-store/tests/commit.rs` 11 个集成测试：

1. `coordinator_flush_and_reopen`：append → flush → drop → 重开回放，数据一致、LSN 连续。
2. `coordinator_drop_flushes_queued_work`：未显式 flush 就 drop，队列内工作仍落盘。
3. `coordinator_timer_advances_durable_lsn`：无阈值通知时，时间轮询仍推进 `durable_lsn`。
4. `coordinator_handles_many_batches`：多批次连续提交、`written_lsn` / `durable_lsn` 关系正确。
5. `coordinator_rejects_empty_batch`：空批拒绝。
6. `coordinator_rolls_segments_and_flushes`：小段强制 4 次轮转，跨段 flush + 重开回放；验证跨段时 `durable_lsn` 不会只同步最后一段。
7. `coordinator_holds_zone_lock_until_drop`：协调器活着时第二个 `SegmentJournal::open` 返回 `ZoneLocked`，drop 后释放。
8. `coordinator_builds_snapshot_meta_while_writer_is_alive`：writer 持锁时生成 manifest，外部 reader 仍被挡住；writer 退出后 reader 可校验该 manifest。
9. `coordinator_reports_metrics_and_injected_sync_failure`：批次/记录/字节计数正确；注入 sync 失败后 `flush` 报错、`sync_alive=false`。
10. `coordinator_rejects_batch_over_byte_budget`：单批超过 `max_batch_bytes` 直接拒绝。
11. `coordinator_collects_sealed_segments_while_writer_is_alive`：writer 存活时 GC 已封存段，后续 append/reopen 正常。

### 7.7 已知限制

1. `fail_sync_at` 是**在 fsync 调用前**注入失败，不是断电中途崩溃；真正的断电/torn tail 仍只由 Journal 层覆盖。
2. metrics 是进程内计数，没有导出 Prometheus/OTLP；跨进程聚合要上层做。
3. `max_batch_bytes` 限制单批字节，不是整个队列的总字节水位；`queue_capacity` 仍按命令数限流。
4. `append_batch` 的跨线程 round-trip 仍是单条场景的主要成本；批量是必须的，不是优化选项。
5. Windows `sync_data` 抖动大；Linux NVMe 的 tail 要另测，不能把本机数字当跨平台承诺。
6. writer 和 reader 不能并存；在线快照走 `CommitCoordinator::snapshot_meta()`，不是开第二个 reader。

## 8. M1.7 / M1.8 已落地：Zone lock、在线 reader 与 Snapshot envelope

### 8.1 Zone lock + 共享 reader

`SegmentJournal::open` 在打开段之前自动拿 `<root>/zone-<id>/writer.lock` 的**独占锁**；`JournalReader::open` 拿**共享锁**：

- 用 `std::fs::File::try_lock()` / `try_lock_shared()`（Rust 1.89+，workspace MSRV 已从 1.85 升到 1.89）；
- 锁由文件句柄持有，进程退出/崩溃时 OS 释放，不依赖 PID 文件；
- 第二个 writer 得到 `StoreError::ZoneLocked { path }`；
- writer 活着时 `JournalReader::open` 也得到 `ZoneLocked`；reader 活着时 writer 进不来；
- 多个 reader 可以同时持共享锁；
- `CommitCoordinator` 把 `SegmentJournal` 移进 writer 线程，因此锁覆盖整个协调器生命周期；
- `JournalReader::latest_lsn` / `replay` / `snapshot_meta` 全部只读扫描；torn tail 返回 `InvalidRecord`，不会 `set_len` / `sync_all`。截断只发生在 writer `open` 的恢复路径。

集成测试：`zone_lock_rejects_second_writer_and_releases_on_drop`、`read_only_journal_shares_lock_and_replays`、`read_only_journal_is_blocked_by_writer`、`read_only_latest_lsn_never_truncates_torn_tail`。细节见 [`ZONE-LOCK.md`](ZONE-LOCK.md)。

### 8.2 FileSnapshotStore v2

`FileSnapshotStore` 把快照落到：

```text
<root>/snapshots/zone-<id>/<snapshot_id:020>.snap
```

- 当前写入 v2：64 B header + 24 B/segment 的 manifest + payload；
- header 记录 `durable_lsn`、`payload_len`、`segment_count`、`manifest_len`；
- CRC32 覆盖 `header[0..56] || manifest || payload`；
- `put_with_meta` 写入 manifest；`put` 等价于空 meta 的 v2；
- v1 32 B header 仍可读，但读出的 `SnapshotMeta` 是 `default()`；
- 写入 `.tmp` → `sync_data` → `rename`；失败清理 `.tmp`，不会留半个正式快照；
- `get_with_meta` 校验 magic/version/identity/长度/manifest/CRC/trailing bytes；
- `list` 按 id 升序；默认 1 GiB 上限，可通过 `with_limit` 调整；
- 5 个集成测试：roundtrip + reopen、manifest roundtrip、durable_lsn gap、payload corruption、oversize。

格式、流程与边界见 [`SNAPSHOTS.md`](SNAPSHOTS.md)。它仍是 id 寻址，不是 CAS；也没有 snapshot 级锁、目录 fsync、GC 或段文件级 CRC。

### 8.3 从 JournalReader 生成 manifest

```rust
let reader = JournalReader::open(root, zone, options)?;
let meta = reader.snapshot_meta(durable_lsn)?;
reader.validate_snapshot_meta(&meta)?;
let id = snapshots.put_with_meta(zone, world_bytes, meta)?;
```

`snapshot_meta` 扫当前所有段，生成 `SegmentSpan { first_lsn, last_lsn, file_len, prefix_crc32 }`。`file_len` 是快照时的**前缀长度**，不是“以后永远不变”：writer 之后向同一段追加会让文件变长，`validate_snapshot_meta` 允许文件长度不小于 manifest 值，只要前缀 CRC 不变且最后 LSN 仍覆盖 `last_lsn`。段被截短、前缀字节被改写或 LSN 范围丢失则拒绝。

writer 持锁时的在线路径：

```rust
let durable = coordinator.flush()?;
let meta = coordinator.snapshot_meta()?;
let id = snapshots.put_with_meta(zone, world_bytes, meta)?;
```

`CommitCoordinator::snapshot_meta()` 把命令发给 writer 线程，由 writer 在**不释放独占锁**的情况下生成 manifest；返回的 `durable_lsn` 是 writer 观察到的当前耐久水位。外部 `JournalReader` 仍然不能和 writer 并存，但快照不再需要停写/切段。

### 8.4 当前恢复链条

```text
Snapshot { meta: durable_lsn + segment manifest, payload }
  + Journal replay(after = meta.durable_lsn)
  → validate_snapshot_meta
  → replay records
  → world
```

快照现在能 pin `durable_lsn` 和日志段范围；CAS 与 GC 见 8.5。`CommitCoordinator::snapshot_meta()` 可以在 writer 存活时拿到一致 manifest；恢复协议仍需上层检查 `snapshot.meta.durable_lsn` 是否被 journal 覆盖。

### 8.5 CAS 分块与 GC

`CasSnapshotStore` 补了内容寻址层：

- chunk 路径 `<root>/cas/chunks/<hash前2>/<sha256>.chunk`；SHA-256 由 crate 内 `hash.rs` 实现，不引入外部依赖；
- manifest 路径 `<root>/cas/manifests/zone-<id>/<id:020>.snapman`；
- manifest 64 B header + 36 B/chunk + 28 B/segment（v2；v1 的 24 B segment entry 仍可读），记录 `durable_lsn`、段范围 + prefix CRC、有序 chunk 列表，CRC 覆盖 header + body；
- 同内容 chunk 只落一次；读取时逐块校验长度 + SHA-256；
- `gc_plan_zone(zone, retain)` / `plan_unreferenced_chunks()` 是 dry-run，返回 `GcPlan { manifests, chunks, bytes_removed }`；`apply_zone_plan` 只删计划里的对象；
- `chunk_reference_counts` 显式统计每个 chunk 被多少 manifest 引用；GC 在删除前仍会校验全部 manifest，坏 manifest 中止整轮；
- `SegmentJournal::gc_plan_until(durable_lsn)` 先出计划，`gc_sealed_until` 再执行；`CommitCoordinator::gc_sealed_until` 允许 writer 活着时回收，当前段永远保留。

测试：`tests/cas.rs` 5 个（roundtrip/去重、manifest pin、坏 chunk、GC、dry-run plan），`tests/journal.rs` 新增段 GC 与 prefix 改写拒绝。细节见 [`CAS-GC.md`](CAS-GC.md)。

### 8.6 M1.9 在线协调、prefix CRC 与 metrics

- `CommitCoordinator::snapshot_meta()`：writer 线程内生成 manifest，不需要第二个 reader，不需要停写；返回的 meta 按当前 `durable_lsn` pin 住。
- `CommitCoordinator::gc_sealed_until(durable_lsn)`：writer 线程内执行段 GC，避免 writer 退出再重开。
- `SegmentSpan::prefix_crc32`：`FileSnapshotStore` 写 v3，`CasSnapshotStore` 写 manifest v2；读取校验前缀 CRC。v2/v1 旧格式仍可读，旧格式的 `prefix_crc32` 视为 0、不校验。
- `CommitMetrics`：`batches / records / bytes / syncs / sync_nanoseconds / queued_commands / completed_commands / pending_commands / sync_alive`，通过 `coordinator.metrics()` 读取。
- `CommitOptions::max_batch_bytes` 默认 8 MiB；超过预算直接 `BatchTooLarge`，不把单条巨型消息塞进队列。
- `CommitOptions::fail_sync_at`：测试注入第 N 次 `sync_data` 失败，syncer 退出、`flush` 返回错误、`sync_alive=false`；这不是断电模拟，只是故障路径验证。
- release CAS/GC 基准：4 MiB × 8 snapshots、64 KiB chunk、retain=2；put 90–109 ms/snapshot，get 21–24 ms/snapshot，GC plan 11–16 ms，apply 2.5–3.7 ms。原始输出见 [`cas-bench-raw.txt`](cas-bench-raw.txt)。

### 8.7 冷层 SQLite catalog（M1.9c）

`src/cold.rs` 提供 `ColdCatalog` 契约与可选 `SqliteColdCatalog`：

- 默认构建不启用 `sqlite` feature，不依赖任何 DB crate；
- `cargo test -p trit-store --features sqlite --test cold` 启用；
- 表：`snapshots(zone_id, snapshot_id, durable_lsn, created_unix_ms, backend)`、`journal_gc(...)`；
- snapshot 记录 `INSERT OR REPLACE`，同一 id 重放幂等；journal GC 每次追加审计行；
- SQLite 用 WAL + `synchronous=NORMAL`，只适合冷层元数据，不是 tick 事务管理器；
- 3 个 feature 测试：写入/按 durable 倒序读取/重开、空 backend 拒绝、cold queue 异步写入后重开可读；另有 4 个无 DB 依赖的 cold queue 测试。

细节见 [`COLD-DB.md`](COLD-DB.md)。SQLite 与 DuckDB catalog 已接；PostgreSQL 还没接，后续实现同一 `ColdCatalog` 语义；不要把 SQL 调用塞回 60Hz tick。

### 8.8 M1.10 跨层 GC 与冷层队列

- `plan_zone_gc(cas, journal, zone, policy)`：先算 CAS manifest/chunk 计划，拿 `retained_durable_lsn`，再算 journal 段计划；全程只读。
- `plan_online_zone_gc(cas, coordinator, zone, policy)`：在线版，journal 计划由 writer 线程在独占锁内生成；`apply_online_zone_gc` 通过 `CommitCoordinator::gc_apply_plan` 在 writer 线程执行，append 不中断。
- `apply_zone_gc`：先应用快照计划，再执行精确 journal 计划；`apply_gc_plan` 会复核“段仍封存、最后 LSN 不高于快照水位”，当前段永远拒绝。
- `CommitCoordinator::gc_plan_sealed_until` / `gc_apply_plan`：在线 plan/apply 拆分，writer 不用退出。
- `ZoneGcPolicy { retain_snapshots, collect_journal }`：只定义一次 GC 的保留策略；调度策略在 M1.11 的 `GcSchedulePolicy` 里。
- `ColdCatalogQueue`：tick 侧 `try_record_snapshot` / `try_record_journal_gc` 非阻塞入队；满队列返回 `Full` 并计入 `dropped`；worker 线程逐条写 catalog，`flush()` 上浮错误。
- M1.10 收尾时默认测试 85；SQLite feature 88。M1.11 后见 §8.9。

### 8.9 M1.11 GC 触发策略与后台调度

- `JournalUsage { segments, bytes, sealed_bytes, current_bytes }`：`CommitCoordinator::journal_usage()` 在 writer 线程内扫描段元数据，不碰 payload。
- `GcSchedulePolicy { interval, zone, max_snapshots, max_journal_bytes, min_reclaim_bytes, apply }`：超过快照数或 journal 字节水位才触发；`apply=false` 只出计划不删。
- `GcScheduler::poll(cas, coordinator, zone, now)`：前台版本，按 `interval` 限速；返回 `GcRunReport`，含触发原因、前后快照数/日志占用、计划与实际回收。
- `GcSchedulerHandle::spawn(Arc<Mutex<CasSnapshotStore>>, Arc<CommitCoordinator>, zone, policy)`：后台线程版本；`stop()` 显式停线程，`metrics()` / `last_report()` / `last_error()` 可观测。
- 后台 GC 仍要求 CAS 写入方共用同一把 `Mutex`；它不新建第二个 journal writer，也不抢 Zone 锁。
- 默认测试增至 88；SQLite feature 91。

## 9. 边界与已知风险

1. **两套 snapshot 后端。** `FileSnapshotStore` 是 id 寻址的 v2 单文件；`CasSnapshotStore` 是 SHA-256 分块 + manifest。两者都还没有目录 fsync、snapshot 级锁；CAS 也没有 zone 文件锁，当前假定单写者。
2. **GC 有 dry-run 和跨层计划，M1.11 起有触发策略，但仍不是全自动运维。** `GcScheduler::poll` / 后台线程按快照数与 journal 字节水位触发；`apply_zone_gc` / `apply_online_zone_gc` 仍是破坏性；联合 GC 不是跨后端事务：先删 snapshot 再删 journal，中途失败可能留下部分结果。retention、水位和是否 `apply` 仍由调用方决定；删 manifest 后旧 id 可能被复用。
3. **prefix CRC 只覆盖段文件前缀，不是整段 merkle。** 它闭合“截断到记录边界再重写”的缺口；段整体替换、目录替换仍需要 generation/catalog 层。
4. **writer 和 reader 不能并存。** `JournalReader` 是共享锁，不是 MVCC；在线快照走 `CommitCoordinator::snapshot_meta()`，不是开第二个 reader。
5. **没有并发回放。** 当前 replay 串行读段；后期可按段并行校验、按 Zone 并行回放。
6. **数据库 adapter 已接 SQLite 与 DuckDB catalog。** PostgreSQL 未接；`trit-store` 默认构建不依赖 DB，SQLite 在 `sqlite` feature、DuckDB 在 `duckdb` feature 下才编译。
7. **没有压缩/加密。** payload/chunk 原样落盘；资产/敏感数据需要上层处理。
8. **没有跨平台 fsync / 文件锁差异测试。** 当前只在 Windows 本机跑；Linux NVMe、NFS/SMB 的 group commit 与锁语义要另测。
9. **没有段目录 manifest / zone generation。** 段被整体替换、旧客户端继续写、zone 重建这些情况没有 generation 号或 catalog 层来识别。

## 10. 对 v0.5 存储路线的影响

v0.5 说的“热层 Journal + Snapshot、冷层可插拔 DB”现在有了第一个可执行边界：

- `JournalStore` 已经证明可以在不依赖 `trit-db` 的情况下跑热写和回放。
- `SyncPolicy` 把“持久化等级”变成调用方显式选择，避免把 DB 的 commit 语义硬塞进 tick。
- `SnapshotStore` 先把接口钉死；后面不管是本地 CAS、S3 还是 `tritdb-cas`，都从这个接口接。
- 数据库仍然只做冷层：catalog、审计、遥测、经济分析、资产索引。不要因为“主库有 DB”就把每 tick delta 写进 `tritdb-txn`。

## 11. 下一步

M1.8/M1.9/M1.10 的在线只读、在线快照协调、Snapshot envelope、CAS 分块、dry-run GC、跨层 GC、prefix CRC、协调器 metrics/故障注入、CAS 基准和冷层队列已完成。剩余：

1. **DB adapter 扩展到 PostgreSQL**：SQLite catalog 已在 `sqlite` feature 下落 `snapshots/journal_gc`，DuckDB catalog 已在 `duckdb` feature 下落同名表；后续 PostgreSQL 实现同一 `ColdCatalog` 语义。先只做 catalog/analytics，不碰 tick 热路径。
2. **基准扩展**：多 Zone 并行、1M 条回放、Linux NVMe、不同 payload 大小、每 tick 一个 batch 的 60 Hz 长跑。
3. **snapshot 级锁 / 目录 fsync / generation 号**：CAS 仍假定单写者；旧 id 复用和整目录替换还没有强约束。
4. **冷层批量事务**：队列当前逐条执行；worker 内攒批需要扩展 `ColdCatalog` 契约。

这份文档记录 M1.5、M1.6、M1.7a/b、M1.8 已实现的东西；没有把计划写成已完成。
