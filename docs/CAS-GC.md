# CAS 分块 Snapshot 与 GC（M1.8c / M1.9 / M1.10 / M1.11）

状态：已实现、已测试；GC dry-run、引用计数、段 prefix CRC、跨层 zone GC 编排、writer 存活时的在线联合 GC、触发水位/后台调度与 release 基准已补。日期：2026-12-01。

## 1. 范围

`CasSnapshotStore` 是 `FileSnapshotStore` 之外的内容寻址层，解决三个问题：

- 大快照按固定块切分，重复内容只落一次；
- 每个块用 SHA-256 命名，读取时重新校验 hash；
- 快照 manifest 仍 pin `durable_lsn` + journal segment spans，GC 能按 manifest 回收无引用块。

它不替代 `FileSnapshotStore`：小快照、单文件、简单恢复仍可用 v2 文件后端；CAS 后端适合大 payload、多快照共享前缀、需要去重的场景。

## 2. 目录

```text
<root>/cas/chunks/<hash前2位>/<sha256>.chunk
<root>/cas/manifests/zone-<zone_id>/<snapshot_id:020>.snapman
<root>/cas/chunks/<hash前2位>/.<hash>.<pid>.<nanos>.tmp
<root>/cas/manifests/zone-<zone_id>/.<id>.<pid>.<nanos>.tmp
```

- chunk 以 SHA-256 命名；同内容重复 `put` 命中已有块，只做长度 + hash 校验，不重写。
- manifest 是快照描述文件，不是 chunk；它记录 `durable_lsn`、段范围、有序 chunk 列表。
- 默认 chunk 64 KiB，可通过 `with_options(root, max_bytes, chunk_bytes)` 调整；chunk 大小写入 manifest，读取时按记录的长度校验。
- 默认快照上限 1 GiB；空 payload 合法（0 个 chunk）。

## 3. Manifest 格式

64 B header：

| 偏移 | 长度 | 内容 |
|---:|---:|---|
| 0 | 4 | `TRCM` |
| 4 | 1 | version = 2 |
| 5 | 3 | reserved = 0 |
| 8 | 8 | `zone_id`（u64 LE） |
| 16 | 8 | `snapshot_id`（u64 LE） |
| 24 | 8 | `total_len`（u64 LE） |
| 32 | 4 | `chunk_count`（u32 LE） |
| 36 | 4 | `segment_count`（u32 LE） |
| 40 | 4 | `chunk_bytes`（u32 LE，写入时的块大小） |
| 44 | 4 | reserved = 0 |
| 48 | 8 | `durable_lsn`（u64 LE） |
| 56 | 4 | CRC32 |
| 60 | 4 | reserved = 0 |

body 紧跟 header：

- `chunk_count` 个 36 B chunk entry：`sha256`（32 B）+ `len`（u32 LE）；
- `segment_count` 个 28 B segment entry（v2）：`first_lsn` / `last_lsn` / `file_len` / `prefix_crc32`（各 8/8/8/4 B，LE）。

v1 manifest 的 segment entry 是 24 B、没有 `prefix_crc32`；读取时 `prefix_crc32 = 0`、`prefix_crc_valid = false`。CRC32（IEEE）覆盖 `header[0..56] || body`。manifest 文件长度必须恰好 `64 + chunk_count*36 + segment_count*segment_entry_len`（v2=28，v1=24），拒绝 trailing bytes。

读取校验：

- magic/version/reserved；
- zone / id 与路径一致；
- `total_len <= max_bytes`；
- `chunk_bytes > 0`，每个 chunk `len <= chunk_bytes`；
- chunk 长度之和等于 `total_len`；
- segment span 有序、不重叠，`durable_lsn` 被某个 span 覆盖；
- CRC 和文件长度；
- 每个 chunk 文件存在、长度匹配、SHA-256 匹配。

## 4. 写入流程

1. `put_with_meta(zone, bytes, meta)` 先 `meta.validate()`。
2. 按 `chunk_bytes` 切分；每块算 SHA-256。
3. 逐块 `ensure_chunk`：
   - 不存在：写 `.tmp` → `sync_data` → `rename`；
   - 已存在：校验长度 + 重新计算 hash，不覆盖；
   - rename 撞 `AlreadyExists` 时清理 `.tmp`，按已有块校验。
4. 写 manifest：分配全局 `SnapshotId`（扫描所有 zone 的 `.snapman`），写 `.tmp` → `sync_data` → `rename`。
5. 中途失败会清理临时文件；已落盘的孤儿 chunk 留给 GC。

`put` 等价于 `put_with_meta(zone, bytes, SnapshotMeta::default())`。

## 5. GC

### 5.1 Chunk / manifest GC

```rust
let plan = store.gc_plan_zone(zone, 1)?;       // dry-run，不删
assert_eq!(store.list(zone)?.len(), 2);         // 计划阶段不变
let report = store.apply_zone_plan(zone, &plan)?;
```

- `gc_plan_zone` 只计算：该 zone 要删哪些旧 manifest、删完后哪些 chunk 变成无引用、预计字节数；返回 `GcPlan { manifests, chunks, bytes_removed, retained_durable_lsn }`。
- `retained_durable_lsn` 是计划执行后最新幸存 manifest 的 `durable_lsn`，供 journal GC 使用；纯 chunk 扫描返回 0。
- `apply_zone_plan` 只删计划里的对象，不重新解释策略。
- `gc_zone(zone, retain)` = `gc_plan_zone` + `apply_zone_plan`，保留 `retain` 个（必须 >= 1）。
- `plan_unreferenced_chunks` / `gc_unreferenced_chunks` 处理跨 zone 的无引用块。
- `chunk_reference_counts()` 显式返回每个 chunk 被多少 manifest 引用；GC 计算计划时使用同一份计数。
- 删除前仍会校验**所有** manifest；坏 manifest 中止整轮，不误删。
- 删除范围只包括 `chunks/` 下能被解析为 64 位 hex 的 `.chunk`；临时文件和其他文件不碰。
- 返回 `GcReport { manifests_removed, chunks_removed, bytes_removed }`。
- 删除 manifest 后，旧 `SnapshotId` 会变成 `SnapshotNotFound`；如果删的是当前最大 id，下一次 `put` 可能复用该 id（当前没有持久化 id 计数器）。

### 5.2 Journal segment GC

`SegmentJournal::gc_sealed_until(durable_lsn)` 删除**已封存且 last_lsn <= durable_lsn** 的段：

- `gc_plan_until(durable_lsn)` 先给出 `JournalGcPlan { segments, bytes }`，不删；
- 当前段永远保留；
- 遇到第一个 last_lsn > durable_lsn 的段就停止，保证不删超出快照点的日志；
- writer 活着时可通过 `CommitCoordinator::gc_sealed_until` 执行，不需要退出再重开；
- 空段视为可删；
- 返回 `JournalGcReport { segments_removed, bytes_removed }`。

### 5.3 跨层 Zone GC 编排

调用方不需要再手动拼“先快照、再日志”的顺序：

```rust
let policy = ZoneGcPolicy { retain_snapshots: 2, collect_journal: true };
let plan = plan_zone_gc(&cas, &journal, zone, policy)?; // 只读
let report = apply_zone_gc(&mut cas, &mut journal, zone, &plan)?;

// writer 存活时走在线版，journal plan/apply 都在 writer 线程内：
let plan = plan_online_zone_gc(&cas, &coordinator, zone, policy)?;
let report = apply_online_zone_gc(&mut cas, &coordinator, zone, &plan)?;
```

- `plan_zone_gc` 先做 CAS 计划，拿到 `retained_durable_lsn`，再生成 `JournalGcPlan`；
- `plan_online_zone_gc` 是对 `CommitCoordinator` 的版本：journal plan 由 writer 线程在独占锁内生成；
- 没有快照时不会生成 journal 计划，避免删掉唯一恢复路径；
- `apply_zone_gc` 先应用快照计划，再让 journal 按 `retained_durable_lsn` 复核并删除；`apply_online_zone_gc` 通过 `CommitCoordinator::gc_apply_plan` 在 writer 线程内执行；
- `SegmentJournal::apply_gc_plan(plan, covered_through)` 会再次确认每个段仍已封存、最后 LSN 不高于覆盖水位，当前段永远拒绝；
- `CommitCoordinator::gc_plan_sealed_until` / `gc_apply_plan` 是同一套 plan/apply 语义的在线入口；
- `ZoneGcPlan` 有 `bytes_removed()` / `is_empty()`，report 分开记录 snapshot 与 journal 的结果。

### 5.4 Journal 调用前提

- `replay(after = durable_lsn)` 仍然能读到保留的后缀；
- `replay(Lsn::ZERO)` 只能看到保留的段，不再包含被删历史；
- 旧 snapshot manifest 的 `validate_snapshot_meta` 会因为段文件已删除而失败——这是预期行为：manifest 是“拍快照时”的证明，不是 GC 后仍要求旧段存在。

### 5.5 触发策略与后台调度（M1.11）

`GcSchedulePolicy` 只有三个触发/门槛参数：快照数超过 `max_snapshots`、journal 占用超过 `max_journal_bytes`，或计划可回收字节达到 `min_reclaim_bytes`；`zone` 仍是 M1.10 的保留策略。

```rust
let policy = GcSchedulePolicy {
    interval: Duration::from_secs(30),
    zone: ZoneGcPolicy { retain_snapshots: 4, collect_journal: true },
    max_snapshots: 8,
    max_journal_bytes: 256 * 1024 * 1024,
    min_reclaim_bytes: 0,
    apply: true,
};
let mut scheduler = GcScheduler::new(policy)?;
scheduler.poll(&mut cas, &coordinator, zone, Instant::now())?;

// 或者交给后台线程；CAS 必须与 snapshot 写入共用同一把 Mutex：
let handle = GcSchedulerHandle::spawn(Arc::new(Mutex::new(cas)), Arc::new(coordinator), zone, policy)?;
```

- `GcScheduler::poll` 按 `interval` 限速，返回 `GcRunReport`；`apply=false` 时只返回计划，不删任何文件。
- `GcSchedulerHandle` 的线程只用 `CommitCoordinator` 的在线命令，不另开 journal writer，也不绕开 Zone 锁。
- 观测：`metrics()` 给出 polls/pressure/planned/applied/skipped/errors/bytes_removed；`last_report()` 与 `last_error()` 保留最近一次结果。
- `journal_usage()` 在 writer 线程内扫描段元数据，给水位触发用；开销是目录扫描，不放在 append 热路径。

## 6. 已验证

`crates/trit-store/tests/cas.rs` 5 个测试：

1. `cas_chunks_roundtrip_and_deduplicate`：两块 payload 共享前缀；chunk 数小于总块数；get 内容一致。
2. `cas_manifest_pins_snapshot_metadata`：`put_with_meta` 写入 `durable_lsn` + 两个 span，`get_with_meta` 原样读回；`durable_lsn` 落在 span 空隙时拒绝。
3. `cas_detects_corrupt_chunk_content`：翻转一个 chunk 字节，`get` 返回 `InvalidSnapshot`。
4. `cas_gc_removes_old_manifest_and_unreferenced_chunks`：保留最新 manifest，旧 manifest 删除、无引用 chunk 删除，幸存快照仍可读。
5. `cas_gc_plan_is_dry_run_and_applies_exactly`：计划阶段 manifest/chunk 数不变，apply 后只删计划对象。

`crates/trit-store/tests/zone_gc.rs` 2 个测试：

1. `zone_gc_plan_is_dry_run_and_keeps_the_latest_snapshot`：两个快照、六个单记录段；计划阶段不删，journal 计划覆盖 5 个封存段，当前段被拒绝，apply 后只留最新快照和当前段。
2. `zone_gc_never_collects_journal_without_a_snapshot`：没有快照时 `retained_durable_lsn=0`，不生成 journal 计划，apply 是 no-op。

`crates/trit-store/tests/online_gc.rs` 1 个测试：

1. `online_zone_gc_keeps_writer_alive_and_rejects_current_segment`：writer 存活时用 `plan_online_zone_gc` 生成联合计划，当前段被 `gc_apply_plan` 拒绝；apply 后 writer 继续 append，reader 只看到保留的 2 条记录。

`crates/trit-store/tests/gc_scheduler.rs` 3 个测试：

1. `scheduler_poll_is_rate_limited_and_applies_at_snapshot_pressure`：3 个快照触发 2 个 manifest + 8 个 journal 段回收；同一时刻重复 poll 被限速，之后无压力时跳过；GC 后 append 正常。
2. `scheduler_plan_only_does_not_delete`：`apply=false` 时返回完整计划，但 manifest/段/文件数不变。
3. `background_scheduler_reclaims_without_stopping_the_writer`：后台线程自动触发并回收，`stop()` 后 writer 仍可 append。

`crates/trit-store/tests/journal.rs::gc_removes_sealed_segments_covered_by_durable_lsn`：8 个单记录段，`gc_sealed_until(5)` 删 5 个，保留 3 个；`replay(after=5)` 读到 LSN 6–8。

`crates/trit-store/tests/journal.rs::journal_manifest_rejects_rewritten_segment_prefix`：段长度不变、只改一个字节，prefix CRC 校验失败。

## 6.1 Release 基准

`cargo run --release -p trit-store --example cas_bench`，4 MiB payload × 8 snapshots，64 KiB chunk，retain=2，连跑 3 次：

- put：720.7–872.9 ms 总，90.1–109.1 ms/snapshot；
- get：171.1–188.9 ms 总，21.4–23.6 ms/snapshot；
- GC plan：11.3–16.4 ms，计划删 6 个 manifest / 6 个 chunk / 393,216 B；
- GC apply：2.5–3.7 ms，实际删同样数量。

原始输出见 [`cas-bench-raw.txt`](cas-bench-raw.txt)。数字含义：put 的主要成本是 4 MiB SHA-256 + 64 个 chunk 的 `sync_data`；get 的主要成本是逐块 SHA-256 复核；GC plan 是全 manifest 扫描 + 引用计数，apply 只是删除。

`crates/trit-store/src/hash.rs` 另有 SHA-256 空串/`abc` NIST 向量与 hex roundtrip 测试。

## 7. 边界

1. **CAS store 没有 zone 文件锁。** 当前假定单写者；两个 `CasSnapshotStore` 并发写同一 root 可能抢 manifest id 或重复写 chunk（重复写有 hash 校验，但 id 竞争没有强保证）。
2. **没有目录 fsync。** chunk/manifest rename 后没有对父目录 `sync_all`；极端断电可能丢 rename。
3. **引用计数是“全扫后计数”，不是持久化增量计数。** `chunk_reference_counts` 和 GC 都每次重扫 manifest；manifest 多时是 O(manifests + chunks)。
4. **没有持久化 id 计数器。** 删除最大 id 后可能复用；生产环境应加 `next-id` 文件或单调时钟。
5. **chunk 大小固定。** 同一 manifest 内固定 `chunk_bytes`；没有 content-defined chunking（CDC），插入一个字节会导致后续块全部变化。
6. **没有压缩/加密。** chunk 原样落盘。
7. **在线协调在协调器层。** `CommitCoordinator::snapshot_meta()` 生成 manifest；`gc_plan_sealed_until` / `gc_apply_plan` 在 writer 线程内生成并执行 journal 计划；`journal_usage()` 也在 writer 线程内扫描；`plan_online_zone_gc` / `apply_online_zone_gc` 组合 snapshot 与 journal。
8. **GC 是破坏性操作，但已有两层 dry-run。** `gc_plan_zone` / `plan_unreferenced_chunks` 可以先审查；`plan_zone_gc` / `plan_online_zone_gc` 连 journal 段一起审查；`GcSchedulePolicy.apply=false` 也能让调度器只出计划。apply 后不可恢复，调用方必须先确认新快照可读、旧快照不再需要。
9. **M1.11 有后台调度，但不是运维自治。** `GcScheduler` 按快照数/journal 字节水位和 `interval` 触发；`apply_zone_gc` / `apply_online_zone_gc` 仍是同步 I/O，只能放在维护线程/后台线程，不能塞进 60Hz 热路径。调度器不解决 CAS 单写者问题。
10. **联合 GC 不是跨后端事务。** apply 先删 snapshot manifest/chunk，再删 journal 段；journal 计划会重新校验并拒绝当前段，但如果 CAS 应用中途出错，可能留下部分删除结果。需要原子语义时上层要先做可回滚的元数据切换。
11. **后台调度要求 CAS 共用同一把锁。** `GcSchedulerHandle::spawn` 接收 `Arc<Mutex<CasSnapshotStore>>`；snapshot `put` / `apply` 也必须走这个 `Mutex`，否则后台 GC 和写入仍可能竞争 manifest id。
