# Zone writer ownership 与在线 reader（M1.7a / M1.9）

状态：独占锁 + 共享 reader + writer 内在线 manifest/GC 已实现、已测试。日期：2026-12-01。

## 1. 问题

M1.5 的 `SegmentJournal` 是单写者，但只靠调用方自觉。两个进程同时打开同一个 `zone-<id>` 目录会各自追加自己的 LSN，段文件互相覆盖，CRC 也救不了。

M1.7a 把“一个 Zone 同时只有一个 writer”变成**文件系统层的排他锁**，而不是文档约定。M1.8 增加共享锁，让 reader 能在 writer 不活着时在线 replay，同时不允许 writer 和 reader 并存。

## 2. 做法

```text
<root>/zone-<zone_id>/writer.lock
```

- `SegmentJournal::open` 在读取/创建段之前调用 `ZoneLock::acquire(root, zone)`，拿**独占**锁。
- `JournalReader::open` 调用 `ZoneLock::acquire_shared(root, zone)`，拿**共享**锁。
- `ZoneLock` 打开 `writer.lock`，独占用 `File::try_lock()`，共享用 `File::try_lock_shared()`（std，Rust 1.89+）。
- 锁由打开的文件句柄持有，不是 PID 文件；进程退出或崩溃时 OS 自动释放，不需要清理 stale PID。
- 第二个 writer 的 `open` 返回 `StoreError::ZoneLocked { path }`。
- writer 活着时 `JournalReader::open` 也返回 `ZoneLocked`；reader 活着时 `SegmentJournal::open` 返回 `ZoneLocked`。
- 多个 reader 可以同时持有共享锁。
- 独占模式会把 `pid=... acquired_unix_ms=...` 写进锁文件用于诊断；共享模式不写，避免多个 reader 互相覆盖诊断信息。
- 锁的生命周期跟着 `SegmentJournal` / `JournalReader`；`CommitCoordinator` 把 `SegmentJournal` 移进 writer 线程，所以 writer 锁覆盖协调器整个生命周期。

## 3. 公共行为

```rust
let first = SegmentJournal::open(root, zone, options)?;   // 独占 writer.lock
let second = SegmentJournal::open(root, zone, options);
assert!(matches!(second, Err(StoreError::ZoneLocked { .. })));

drop(first);

let reader_a = JournalReader::open(root, zone, options)?; // 共享锁
let reader_b = JournalReader::open(root, zone, options)?; // 第二个 reader 可以并存
assert_eq!(reader_a.replay(Lsn::ZERO)?.len(), 5);

// writer 在 reader 存活时不能进入
let writer = SegmentJournal::open(root, zone, options);
assert!(matches!(writer, Err(StoreError::ZoneLocked { .. })));

drop(reader_a);
drop(reader_b);
let writer = SegmentJournal::open(root, zone, options)?;  // 锁已释放
```

`ZoneLock::acquire(root, zone)` / `acquire_shared(root, zone)` 也可单独使用；`ZoneLock::path()` 返回锁文件路径。

`JournalReader` 提供：

```rust
fn zone(&self) -> ZoneId;
fn replay(&self, after: Lsn) -> Result<Vec<Record>, StoreError>;
fn latest_lsn(&self) -> Result<Lsn, StoreError>;
fn snapshot_meta(&self, durable_lsn: Lsn) -> Result<SnapshotMeta, StoreError>;
fn validate_snapshot_meta(&self, meta: &SnapshotMeta) -> Result<(), StoreError>;
```

`latest_lsn` 和 `snapshot_meta` 都走只读扫描：遇到 torn tail 返回 `InvalidRecord`，**不会** `set_len` / `sync_all`。只有 writer 的 `SegmentJournal::open` 才会在恢复时截断 torn tail。

writer 持锁时不要为了拿 manifest 去开 `JournalReader`；用协调器：

```rust
fn snapshot_meta(&self) -> Result<SnapshotMeta, StoreError>;
fn gc_sealed_until(&self, durable_lsn: Lsn) -> Result<JournalGcReport, StoreError>;
fn gc_plan_sealed_until(&self, durable_lsn: Lsn) -> Result<JournalGcPlan, StoreError>;
fn gc_apply_plan(&self, plan: JournalGcPlan, covered_through: Lsn)
    -> Result<JournalGcReport, StoreError>;
fn journal_usage(&self) -> Result<JournalUsage, StoreError>;
```

这些命令都排进 writer 线程，在独占锁内执行。`snapshot_meta` 按 writer 当前观察到的 `durable_lsn` 生成 manifest；`gc_sealed_until` 删除已封存段；`gc_plan_sealed_until` / `gc_apply_plan` 把“先审查、再执行”拆开，当前段永远拒绝；`journal_usage` 给 GC 调度水位用，扫描段元数据，不读 payload。`plan_online_zone_gc` / `apply_online_zone_gc` 在此之上组合 CAS snapshot 计划与 journal 计划，writer 全程不用退出。

## 4. 已验证

`crates/trit-store/tests/journal.rs`：

1. `zone_lock_rejects_second_writer_and_releases_on_drop`：第一个 `open` 成功；第二个返回 `ZoneLocked`；drop 后第三个成功。
2. `read_only_journal_shares_lock_and_replays`：writer 关闭后两个 reader 并存，latest/replay 正确；writer 在 reader 存活时 `open` 返回 `ZoneLocked`；drop readers 后 writer 恢复。
3. `read_only_journal_is_blocked_by_writer`：writer 存活时 `JournalReader::open` 返回 `ZoneLocked`；drop writer 后 reader 打开且 `latest_lsn == 0`。
4. `read_only_latest_lsn_never_truncates_torn_tail`：共享 reader 遇到 torn tail 返回 `InvalidRecord`，文件长度保持不变。
5. `coordinator_builds_snapshot_meta_while_writer_is_alive`：writer 持锁时生成 manifest；外部 reader 仍被挡住；writer 退出后 reader 可校验。
6. `coordinator_collects_sealed_segments_while_writer_is_alive`：writer 存活时 GC 已封存段，后续 append/reopen 正常。
7. `online_zone_gc_keeps_writer_alive_and_rejects_current_segment`：协调器在线生成联合 plan，干跑不删；手写当前段计划被拒绝；apply 后 writer 继续 append，reader 只看到保留后缀。
8. `background_scheduler_reclaims_without_stopping_the_writer`：后台 `GcSchedulerHandle` 用协调器命令自动回收，`stop()` 后 writer 继续 append。

`crates/trit-store/tests/commit.rs::coordinator_holds_zone_lock_until_drop` 另外验证：`CommitCoordinator` 活着时第二个 journal 拿不到锁，drop 协调器后释放。

## 5. 边界

1. **这是本机文件锁，不是分布式租约。** NFS/SMB 上的 `flock`/`LockFileEx` 语义依实现而定，不能当跨机器互斥。
2. **writer 和 reader 不能并存。** 共享锁只解决“多个 reader 同时读”，不是 MVCC；在线快照走 `CommitCoordinator::snapshot_meta()`，不是开 reader。writer 退出后 `JournalReader` 仍是恢复/审计路径。
3. **reader 不做修复。** torn tail / CRC 错误一律报错；修复只发生在 writer `open` 的恢复路径。
4. **没有 takeover / generation。** 上一个 writer 崩溃后 OS 释放锁，新 writer 直接接管；没有 generation 号防止旧客户端继续写入（旧进程已死时不是问题，网络分区时是问题）。
5. **没有锁超时。** `try_lock` 非阻塞；调用方拿到 `ZoneLocked` 后应等待/退出，而不是重试风暴。
