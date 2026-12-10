# 冷层 DB Adapter（M1.9c / M1.10 / M1.12 / M1.14 / M1.20）

状态：SQLite catalog、DuckDB catalog、PostgreSQL catalog 均已实现；SQLite / DuckDB 已在本机测试绿，PostgreSQL 已在 Ubuntu 22.04 + PostgreSQL 14 上真跑绿（5 个 `#[ignore]` 测试）。异步有界队列、冷层批量事务与队列攒批已实现、已测试。日期：2026-12-11。

## 1. 边界

冷层只存**元数据**，不存 tick delta：

- snapshot catalog：zone、snapshot id、durable_lsn、创建时间、后端名；
- journal GC 审计：zone、回收到哪个 LSN、删了多少段/字节、时间；
- 后续 analytics / 资产索引 / 经济审计可以继续加表。

`trit-store` 的默认构建仍不依赖数据库。SQLite 在可选 feature `sqlite` 下启用；DuckDB 在可选 feature `duckdb` 下启用，使用 `duckdb/bundled` 静态库；PostgreSQL 在可选 feature `postgres` 下启用，走 `postgres` crate 的同步客户端（`NoTls`，需要外部 TLS 时自己换 connector）：

```powershell
cargo test -p trit-store --features sqlite --test cold
cargo test -j 2 -p trit-store --features duckdb --test cold_duckdb
# PostgreSQL 要真服务器，否则这 5 个测试只会报 ignored：
$env:TRIT_PG_URL='host=127.0.0.1 user=trit password=trit dbname=trit_test'
cargo test -p trit-store --features postgres --test cold_postgres -- --ignored
```

> PostgreSQL 测试**故意**用 `#[ignore]`：没有服务器时它们显示 `ignored` 而不是假绿。URL 配错会直接 panic，不会静默跳过。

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
pub struct PostgresColdCatalog { /* RefCell<postgres::Client> */ }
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

### 3.1 PostgreSQL schema

```sql
CREATE TABLE IF NOT EXISTS snapshots (
    zone_id BIGINT NOT NULL,
    snapshot_id BIGINT NOT NULL,
    durable_lsn BIGINT NOT NULL,
    created_unix_ms BIGINT NOT NULL,
    backend TEXT NOT NULL,
    PRIMARY KEY (zone_id, snapshot_id)
);
CREATE INDEX IF NOT EXISTS snapshots_durable ON snapshots (zone_id, durable_lsn DESC);
CREATE TABLE IF NOT EXISTS journal_gc (
    zone_id BIGINT NOT NULL,
    through_lsn BIGINT NOT NULL,
    segments_removed BIGINT NOT NULL,
    bytes_removed BIGINT NOT NULL,
    created_unix_ms BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS journal_gc_through ON journal_gc (zone_id, through_lsn DESC);
```

语义与另外两个后端一致，只有四处 PostgreSQL 特有的东西：

1. **upsert 用 `ON CONFLICT (zone_id, snapshot_id) DO UPDATE`**，等价于 SQLite 的 `INSERT OR REPLACE`，重放幂等。
2. **建表必须加锁。** `CREATE TABLE IF NOT EXISTS` 在 PostgreSQL 里不是并发安全的：两个会话同时建同名表会撞 `pg_type_typname_nsp_index`。实测 5 个测试线程同时 `connect()` 就有一次直接失败——所以 DDL 走 `pg_advisory_xact_lock` 包一个事务，多个进程同时打开 catalog 才不会互相踩。
3. **id 必须能塞进 `BIGINT`。** `u64` 上限那一档会在调用处返回 `ColdError::Invalid`，不静默截断。文件后端没这个限制。
4. **错误信息要拆 source 链。** `postgres::Error` 的 `Display` 对服务器端错误只打 `db error`，真正的约束名在 `source()` 里；`db_error` 把链摊平成 `db error: duplicate key value violates ...`，否则线上排障只能看到 `db error`（这一条是踩出来的）。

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

`crates/trit-store/tests/cold_postgres.rs` 5 个 PostgreSQL 测试，全部 `#[ignore]`，需要 `TRIT_PG_URL` 指向真服务器：

1. `postgres_cold_catalog_orders_and_overwrites`：两条 snapshot + 一条 GC，按 durable 倒序读回；同主键写新 lsn 时 upsert 覆盖而不是新增；limit 生效。
2. `postgres_cold_catalog_batch_is_transactional`：批内出现空 backend 时整批拒绝，且**一行都没落下**；随后一批正常写入 2 snapshot + 1 GC。
3. `postgres_cold_catalog_rejects_empty_backend`：单条空 backend 返回 `ColdError::Invalid`。
4. `postgres_cold_catalog_rejects_ids_above_bigint`：`u64::MAX` 作为 snapshot id 被拒，不静默截断。
5. `postgres_cold_catalog_survives_reconnect`：写完后断开重连，数据仍在。

实测环境：Ubuntu 22.04（2 vCPU / 3 GiB / overlay 盘）+ PostgreSQL 14.25 默认配置，`--test-threads=8` 并发跑，5/5 通过（0.23 s）。first-run 那次 4/5，挂掉的正是 `connect()`——建表并发撞 `pg_type_typname_nsp_index`，于是有了 §3.1 第 2 条。

### 4.1 PostgreSQL 与 SQLite 同机对照（`examples/cold_pg_bench.rs`）

同一台机器、同一轮跑，2 万行 snapshot（loopback TCP；PG 14 默认 `fsync=on`、`synchronous_commit=on`；SQLite WAL + `synchronous=NORMAL`）：

| 项目 | PostgreSQL | SQLite | 倍数 |
| --- | --- | --- | --- |
| 单条写入 | 3 654 rows/s（0.274 ms/row） | 26 420 rows/s（0.038 ms/row） | 7.2× |
| 500 条一批 | 7 501 rows/s | 249 884 rows/s | 33× |
| 读 top-100 | 1.28 ms | 0.25 ms | 5× |

怎么读这张表：

- **单条 3.6k rows/s 对冷层够用。** 冷层写的是 snapshot / GC 事件，不是 tick delta；一个 Zone 每秒几十次都算多的。真正的上限在 `ColdCatalogQueue` 的入队侧，不在 catalog。
- **批处理差 33 倍不代表 PostgreSQL 差 33 倍。** `record_batch` 是「一个事务里逐条 `execute`」，PG 每条都要解析+规划；SQLite 在进程内几乎零开销。真要灌历史，PG 的正确工具是 `COPY`，不是把 batch 调大——这一步没做，也没测。
- **loopback 是最好情况。** 跨机部署时每条 round trip 变成 0.1–1 ms 量级，单条写入会掉到几百 rows/s，那时「批量」才从优化项变成必需品。
- 这台机器是 overlay 文件系统上的 2 vCPU 容器，不是 NVMe；数字只用于同机对比，不当绝对性能承诺。
- 两轮复跑的抖动：PG 单条 3 654 / 3 934 rows/s，SQLite 26 420 / 30 129 rows/s；批处理两轮几乎不变（PG 7.50k / 7.52k，SQLite 249.9k / 252.4k）。表里用第一轮数字，量级稳定。

## 5. 边界

1. **三个后端同一语义，SQL 不进热层。** `trit-store` 默认构建仍然零 DB 依赖；catalog 是热层之外的写审计，不是 tick 路径的一部分。
2. **不是事务管理器。** catalog 写入不参与 journal commit；进程崩溃时最多丢一条审计记录，不改变 `durable_lsn`。
3. **没有迁移框架。** SQLite 当前 `user_version=1`，DuckDB / PostgreSQL 依赖 `CREATE TABLE IF NOT EXISTS`；后续加表要手写迁移。
4. **默认批次不是原子的。** `ColdCatalog::record_batch` 的默认实现按顺序调用单条方法；只有覆盖了该方法的 SQLite / DuckDB / PostgreSQL 后端提供批事务。自定义后端需要自己实现原子语义。
5. **没有权限/加密。** SQLite / DuckDB 文件原样落盘；PostgreSQL 用 `NoTls`，凭据走 URL。敏感部署要上层加密或自带 TLS connector。
6. **没有连接池，也没有重连。** `PostgresColdCatalog` 是一条同步连接 + `RefCell`（因为 `Client::query` 要 `&mut self`，而 trait 的读方法签名是 `&self`）；断线后调用直接报错，重连要上层重建。要池化得先决定是否引入异步运行时。
7. **DDL 靠 advisory lock，不做版本比对。** 建表幂等，但加列/改列不会自动发生；要演进 schema 得另写迁移，并确认所有节点都升到同一版。
8. **DuckDB 构建很重。** `duckdb/bundled` 会编译 C++ 源；CI 或 16 GiB 本机必须限制 `-j` 与临时目录，不能按逻辑核数无界并行。
