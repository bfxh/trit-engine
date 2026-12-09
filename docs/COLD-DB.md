# 冷层 DB Adapter（M1.9c / M1.10 / M1.12 / M1.14）

状态：SQLite catalog 与 DuckDB catalog 已实现、已测试；异步有界队列、冷层批量事务与队列攒批已实现、已测试；PostgreSQL 未接。日期：2026-12-03。

## 1. 边界

冷层只存**元数据**，不存 tick delta：

- snapshot catalog：zone、snapshot id、durable_lsn、创建时间、后端名；
- journal GC 审计：zone、回收到哪个 LSN、删了多少段/字节、时间；
- 后续 analytics / 资产索引 / 经济审计可以继续加表。

`trit-store` 的默认构建仍不依赖数据库。SQLite 在可选 feature `sqlite` 下启用；DuckDB 在可选 feature `duckdb` 下启用，使用 `duckdb/bundled` 静态库：

```powershell
cargo test -p trit-store --features sqlite --test cold
cargo test -j 2 -p trit-store --features duckdb --test cold_duckdb
```

> bundled DuckDB 会编译大量 C++ 源，`cc` 的 parallel 构建按 `NUM_JOBS` 起 `cc1plus`。16 GiB 内存机器务必用 `-j 2`，并把 `TMP`/`TEMP` 指到有空间的 SSD。

## 2. API

```rust
pub trait ColdCatalog {
    fn record_snapshot(&mut self, snapshot: &ColdSnapshot) -> Result<(), ColdError>;
    fn list_snapshots(&self, zone: ZoneId, limit: usize)
        -> Result<Vec<ColdSnapshot>, ColdError>;
    fn record_journal_gc(&mut self, gc: &ColdJournalGc) -> Result<(), ColdError>;
    fn record_batch(&mut self, batch: &ColdBatch) -> Result<(), ColdError>;
}

pub struct ColdBatch {
    pub snapshots: Vec<ColdSnapshot>,
    pub journal_gc: Vec<ColdJournalGc>,
}

pub struct SqliteColdCatalog { /* Connection */ }
pub struct DuckdbColdCatalog { /* Connection */ }
```

`ColdSnapshot { zone, id, durable_lsn, created_unix_ms, backend }`；`backend` 例如 `file-v3` / `cas-v2`。`record_snapshot` 用 `INSERT OR REPLACE`，同一 `(zone, snapshot_id)` 重放幂等。

`ColdJournalGc { zone, through_lsn, segments_removed, bytes_removed, created_unix_ms }`，每次 journal GC 追加一行，不覆盖历史。

`ColdCatalog::record_batch` 一次提交多条 catalog 记录。默认实现按顺序调用单条方法，**不保证原子性**；`SqliteColdCatalog` 与 `DuckdbColdCatalog` 都覆盖为单个数据库事务：先校验整批 snapshot 的 `backend`，再执行所有 INSERT/REPLACE 与 GC 追加，最后 commit。任意一条非法记录会在开启事务前被拒绝，批内不会留下半写状态。

### 2.1 异步有界队列

`ColdCatalogQueue` 把 catalog 写入移到单独线程，tick 侧只做非阻塞入队：

```rust
let queue = ColdCatalogQueue::spawn(SqliteColdCatalog::open(path)?, 256)?;
queue.try_record_snapshot(snapshot)?;   // 满了返回 Full，不阻塞帧
queue.try_record_journal_gc(gc)?;
queue.flush()?;                         // 显式屏障；返回 worker 的 catalog 错误
```

需要攒批时使用 `spawn_with_options`：

```rust
let queue = ColdCatalogQueue::spawn_with_options(
    SqliteColdCatalog::open(path)?,
    ColdQueueOptions {
        capacity: 256,
        max_batch_records: 64,
        max_delay: Duration::from_millis(8),
    },
)?;
```

- `max_batch_records` 或 `max_delay` 任一触发即落批；`flush`/`Drop` 会强制写完当前批次。
- `spawn` 仍是 batch=1、立即写，保持旧调用方语义。
- `ColdQueueMetrics { enqueued, written, failed, dropped, pending, catalog_alive }`；
- 队列满时 `dropped` 增加并返回 `ColdQueueError::Full`，不会静默丢记录；
- 批写失败时该批记录计入 `failed`，错误在 `flush()` 上浮；SQLite / DuckDB 事务保证该批不产生半写。
- worker 的 catalog 错误累积到下一次 `flush()`，不会污染热层；
- `Drop` 会发 `Shutdown` 并等待 worker 退出；长时间 DB 停顿仍会拉长关闭时间。

## 3. SQLite / DuckDB schema

```sql
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;

CREATE TABLE snapshots (
    zone_id INTEGER NOT NULL,
    snapshot_id INTEGER NOT NULL,
    durable_lsn INTEGER NOT NULL,
    created_unix_ms INTEGER NOT NULL,
    backend TEXT NOT NULL,
    PRIMARY KEY (zone_id, snapshot_id)
);
CREATE INDEX snapshots_durable ON snapshots (zone_id, durable_lsn DESC);

CREATE TABLE journal_gc (
    zone_id INTEGER NOT NULL,
    through_lsn INTEGER NOT NULL,
    segments_removed INTEGER NOT NULL,
    bytes_removed INTEGER NOT NULL,
    created_unix_ms INTEGER NOT NULL
);
PRAGMA user_version = 1;
```

DuckDB schema：

```sql
CREATE TABLE IF NOT EXISTS snapshots (
    zone_id BIGINT NOT NULL,
    snapshot_id BIGINT NOT NULL,
    durable_lsn BIGINT NOT NULL,
    created_unix_ms BIGINT NOT NULL,
    backend VARCHAR NOT NULL,
    PRIMARY KEY (zone_id, snapshot_id)
);
CREATE TABLE IF NOT EXISTS journal_gc (
    zone_id BIGINT NOT NULL,
    through_lsn BIGINT NOT NULL,
    segments_removed BIGINT NOT NULL,
    bytes_removed BIGINT NOT NULL,
    created_unix_ms BIGINT NOT NULL
);
```

DuckDB 不需要 SQLite 的 WAL `PRAGMA`；单条 snapshot 仍用 `INSERT OR REPLACE`，同一 `(zone, snapshot_id)` 重放幂等；`list_snapshots` 的排序与 SQLite 一致。

`list_snapshots` 按 `durable_lsn DESC, snapshot_id DESC` 返回；limit 必须能放进 i64。

## 4. 已验证

`crates/trit-store/tests/cold.rs` 5 个 feature 测试：

1. `sqlite_cold_catalog_records_snapshots_and_gc_and_reopens`：写入两个 snapshot、一条 journal GC，按 durable 倒序读回；关闭重开后数据仍在。
2. `sqlite_cold_catalog_rejects_empty_backend`：空 backend 返回 `ColdError::Invalid`。
3. `cold_queue_writes_sqlite_records_off_thread`：通过 `ColdCatalogQueue` 入队，flush 后重开 SQLite 仍能读到记录。
4. `sqlite_cold_catalog_records_batch_and_reopens`：一次批量写入两个 snapshot 与一条 GC，重开后计数一致。
5. `sqlite_cold_catalog_rejects_batch_before_any_write`：批内出现空 backend 时整批拒绝，snapshot 计数保持 0。

`crates/trit-store/tests/cold_queue.rs` 另有 6 个无 DB 依赖测试：记录顺序、flush、错误上浮、容量为 0 拒绝、满队列立即返回 `Full` 而不是阻塞调用方、队列按 `max_batch_records`/`max_delay` 攒批。

`crates/trit-store/tests/cold_duckdb.rs` 5 个 DuckDB feature 测试：

1. `duckdb_cold_catalog_records_snapshots_and_gc_and_reopens`：两个 snapshot + 一条 journal GC，按 durable 倒序读回；关闭重开后数据仍在。
2. `duckdb_cold_catalog_records_batch_and_reopens`：单事务写入两个 snapshot 与一条 GC，重开后计数一致。
3. `duckdb_cold_catalog_rejects_batch_before_any_write`：批内出现空 backend 时整批拒绝，snapshot / GC 计数保持 0。
4. `duckdb_cold_catalog_rejects_empty_backend`：单条空 backend 返回 `ColdError::Invalid`。
5. `duckdb_cold_catalog_queue_records_off_thread`：通过 `ColdCatalogQueue` 入队，flush 后重开 DuckDB 读到记录。

## 5. 边界

1. **SQLite 与 DuckDB 已接，PostgreSQL 未接。** PostgreSQL 应实现同一 `ColdCatalog` 语义，而不是把 SQL 塞回热层。
2. **不是事务管理器。** catalog 写入不参与 journal commit；进程崩溃时最多丢一条审计记录，不改变 `durable_lsn`。
3. **没有迁移框架。** SQLite 当前 `user_version=1`，DuckDB 依赖 `CREATE TABLE IF NOT EXISTS`；后续加表要手写迁移。
4. **默认批次不是原子的。** `ColdCatalog::record_batch` 的默认实现按顺序调用单条方法；只有覆盖了该方法的 SQLite / DuckDB 后端提供批事务。自定义后端需要自己实现原子语义。
5. **没有权限/加密。** SQLite / DuckDB 文件原样落盘，敏感部署要上层加密。
6. **没有 PostgreSQL 连接池。** DuckDB 是嵌入式单连接；PostgreSQL 后续接 `sqlx` 时再定 feature 边界。
7. **DuckDB 构建很重。** `duckdb/bundled` 会编译 C++ 源；CI 或 16 GiB 本机必须限制 `-j` 与临时目录，不能按逻辑核数无界并行。
