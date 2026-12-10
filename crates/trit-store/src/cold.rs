//! Cold-layer catalog seam.
//!
//! The tick path never calls this module. It records snapshot/journal-GC
//! metadata for audit, catalog, and analytics. [`ColdCatalog::record_batch`]
//! lets a backend apply multiple records in one transaction; SQLite overrides
//! the default sequential fallback with a single SQLite transaction. SQLite is
//! an optional feature (`--features sqlite`) so the default hot-path build stays
//! dependency-free.

use std::error::Error;
use std::fmt;

use trit_kernel::ZoneId;

use crate::{Lsn, SnapshotId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColdSnapshot {
    pub zone: ZoneId,
    pub id: SnapshotId,
    pub durable_lsn: Lsn,
    pub created_unix_ms: u64,
    pub backend: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColdJournalGc {
    pub zone: ZoneId,
    pub through_lsn: Lsn,
    pub segments_removed: u64,
    pub bytes_removed: u64,
    pub created_unix_ms: u64,
}

/// A set of cold-catalog records that a backend may apply as one transaction.
///
/// The default [`ColdCatalog::record_batch`] implementation is sequential and
/// therefore not atomic. Backends that can do better (SQLite) override it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ColdBatch {
    pub snapshots: Vec<ColdSnapshot>,
    pub journal_gc: Vec<ColdJournalGc>,
}

impl ColdBatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.snapshots.len() + self.journal_gc.len()
    }

    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty() && self.journal_gc.is_empty()
    }

    pub fn push_snapshot(&mut self, snapshot: ColdSnapshot) {
        self.snapshots.push(snapshot);
    }

    pub fn push_journal_gc(&mut self, gc: ColdJournalGc) {
        self.journal_gc.push(gc);
    }

    pub fn clear(&mut self) {
        self.snapshots.clear();
        self.journal_gc.clear();
    }
}

#[derive(Debug)]
pub enum ColdError {
    Db(String),
    Invalid(String),
}

impl fmt::Display for ColdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Db(reason) => write!(f, "cold catalog database error: {reason}"),
            Self::Invalid(reason) => write!(f, "cold catalog record is invalid: {reason}"),
        }
    }
}

impl Error for ColdError {}

pub trait ColdCatalog {
    fn record_snapshot(&mut self, snapshot: &ColdSnapshot) -> Result<(), ColdError>;
    fn list_snapshots(&self, zone: ZoneId, limit: usize) -> Result<Vec<ColdSnapshot>, ColdError>;
    fn record_journal_gc(&mut self, gc: &ColdJournalGc) -> Result<(), ColdError>;

    /// Apply a batch of records.
    ///
    /// The default is sequential and not atomic; a backend that can provide
    /// transactional semantics should override it. The SQLite catalog does.
    fn record_batch(&mut self, batch: &ColdBatch) -> Result<(), ColdError> {
        for snapshot in &batch.snapshots {
            self.record_snapshot(snapshot)?;
        }
        for gc in &batch.journal_gc {
            self.record_journal_gc(gc)?;
        }
        Ok(())
    }
}

#[cfg(feature = "sqlite")]
mod sqlite {
    use std::path::Path;

    use rusqlite::{params, Connection};
    use trit_kernel::ZoneId;

    use super::{ColdBatch, ColdCatalog, ColdError, ColdJournalGc, ColdSnapshot};
    use crate::{Lsn, SnapshotId};

    pub struct SqliteColdCatalog {
        connection: Connection,
    }

    impl SqliteColdCatalog {
        pub fn open(path: impl AsRef<Path>) -> Result<Self, ColdError> {
            let connection = Connection::open(path).map_err(db_error)?;
            connection
                .execute_batch(
                    "
                    PRAGMA journal_mode = WAL;
                    PRAGMA synchronous = NORMAL;
                    CREATE TABLE IF NOT EXISTS snapshots (
                        zone_id INTEGER NOT NULL,
                        snapshot_id INTEGER NOT NULL,
                        durable_lsn INTEGER NOT NULL,
                        created_unix_ms INTEGER NOT NULL,
                        backend TEXT NOT NULL,
                        PRIMARY KEY (zone_id, snapshot_id)
                    );
                    CREATE INDEX IF NOT EXISTS snapshots_durable
                        ON snapshots (zone_id, durable_lsn DESC);
                    CREATE TABLE IF NOT EXISTS journal_gc (
                        zone_id INTEGER NOT NULL,
                        through_lsn INTEGER NOT NULL,
                        segments_removed INTEGER NOT NULL,
                        bytes_removed INTEGER NOT NULL,
                        created_unix_ms INTEGER NOT NULL
                    );
                    PRAGMA user_version = 1;
                    ",
                )
                .map_err(db_error)?;
            Ok(Self { connection })
        }

        pub fn snapshot_count(&self) -> Result<u64, ColdError> {
            self.connection
                .query_row("SELECT COUNT(*) FROM snapshots", [], |row| row.get(0))
                .map_err(db_error)
        }

        pub fn journal_gc_count(&self) -> Result<u64, ColdError> {
            self.connection
                .query_row("SELECT COUNT(*) FROM journal_gc", [], |row| row.get(0))
                .map_err(db_error)
        }
    }

    impl ColdCatalog for SqliteColdCatalog {
        fn record_snapshot(&mut self, snapshot: &ColdSnapshot) -> Result<(), ColdError> {
            if snapshot.backend.is_empty() {
                return Err(ColdError::Invalid("backend must not be empty".into()));
            }
            self.connection
                .execute(
                    "INSERT OR REPLACE INTO snapshots
                     (zone_id, snapshot_id, durable_lsn, created_unix_ms, backend)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        snapshot.zone.get(),
                        snapshot.id.get(),
                        snapshot.durable_lsn.get(),
                        snapshot.created_unix_ms,
                        snapshot.backend
                    ],
                )
                .map_err(db_error)?;
            Ok(())
        }

        fn record_batch(&mut self, batch: &ColdBatch) -> Result<(), ColdError> {
            if batch
                .snapshots
                .iter()
                .any(|snapshot| snapshot.backend.is_empty())
            {
                return Err(ColdError::Invalid("backend must not be empty".into()));
            }

            let transaction = self.connection.transaction().map_err(db_error)?;
            for snapshot in &batch.snapshots {
                transaction
                    .execute(
                        "INSERT OR REPLACE INTO snapshots
                         (zone_id, snapshot_id, durable_lsn, created_unix_ms, backend)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            snapshot.zone.get(),
                            snapshot.id.get(),
                            snapshot.durable_lsn.get(),
                            snapshot.created_unix_ms,
                            snapshot.backend
                        ],
                    )
                    .map_err(db_error)?;
            }
            for gc in &batch.journal_gc {
                transaction
                    .execute(
                        "INSERT INTO journal_gc
                         (zone_id, through_lsn, segments_removed, bytes_removed, created_unix_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            gc.zone.get(),
                            gc.through_lsn.get(),
                            gc.segments_removed,
                            gc.bytes_removed,
                            gc.created_unix_ms
                        ],
                    )
                    .map_err(db_error)?;
            }
            transaction.commit().map_err(db_error)?;
            Ok(())
        }

        fn list_snapshots(
            &self,
            zone: ZoneId,
            limit: usize,
        ) -> Result<Vec<ColdSnapshot>, ColdError> {
            let limit = i64::try_from(limit)
                .map_err(|_| ColdError::Invalid("limit does not fit in i64".into()))?;
            let mut statement = self
                .connection
                .prepare(
                    "SELECT zone_id, snapshot_id, durable_lsn, created_unix_ms, backend
                     FROM snapshots WHERE zone_id = ?1
                     ORDER BY durable_lsn DESC, snapshot_id DESC LIMIT ?2",
                )
                .map_err(db_error)?;
            let rows = statement
                .query_map(params![zone.get(), limit], |row| {
                    Ok(ColdSnapshot {
                        zone: ZoneId::new(row.get::<_, u64>(0)?),
                        id: SnapshotId::new(row.get::<_, u64>(1)?),
                        durable_lsn: Lsn::new(row.get::<_, u64>(2)?),
                        created_unix_ms: row.get(3)?,
                        backend: row.get(4)?,
                    })
                })
                .map_err(db_error)?;
            let mut snapshots = Vec::new();
            for row in rows {
                snapshots.push(row.map_err(db_error)?);
            }
            Ok(snapshots)
        }

        fn record_journal_gc(&mut self, gc: &ColdJournalGc) -> Result<(), ColdError> {
            self.connection
                .execute(
                    "INSERT INTO journal_gc
                     (zone_id, through_lsn, segments_removed, bytes_removed, created_unix_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        gc.zone.get(),
                        gc.through_lsn.get(),
                        gc.segments_removed,
                        gc.bytes_removed,
                        gc.created_unix_ms
                    ],
                )
                .map_err(db_error)?;
            Ok(())
        }
    }

    fn db_error(error: rusqlite::Error) -> ColdError {
        ColdError::Db(error.to_string())
    }
}

#[cfg(feature = "duckdb")]
pub use duckdb_catalog::DuckdbColdCatalog;

#[cfg(feature = "sqlite")]
pub use sqlite::SqliteColdCatalog;

#[cfg(feature = "postgres")]
pub use postgres_catalog::PostgresColdCatalog;

#[cfg(feature = "duckdb")]
mod duckdb_catalog {
    use std::path::Path;

    use duckdb::{params, Connection};
    use trit_kernel::ZoneId;

    use super::{ColdBatch, ColdCatalog, ColdError, ColdJournalGc, ColdSnapshot};
    use crate::{Lsn, SnapshotId};

    pub struct DuckdbColdCatalog {
        connection: Connection,
    }

    impl DuckdbColdCatalog {
        pub fn open(path: impl AsRef<Path>) -> Result<Self, ColdError> {
            let connection = Connection::open(path).map_err(db_error)?;
            connection
                .execute_batch(
                    "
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
                    ",
                )
                .map_err(db_error)?;
            Ok(Self { connection })
        }

        pub fn snapshot_count(&self) -> Result<u64, ColdError> {
            self.connection
                .query_row("SELECT COUNT(*) FROM snapshots", [], |row| row.get(0))
                .map_err(db_error)
        }

        pub fn journal_gc_count(&self) -> Result<u64, ColdError> {
            self.connection
                .query_row("SELECT COUNT(*) FROM journal_gc", [], |row| row.get(0))
                .map_err(db_error)
        }

        fn insert_snapshot(
            connection: &Connection,
            snapshot: &ColdSnapshot,
        ) -> Result<(), ColdError> {
            connection
                .execute(
                    "INSERT OR REPLACE INTO snapshots
                     (zone_id, snapshot_id, durable_lsn, created_unix_ms, backend)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        snapshot.zone.get(),
                        snapshot.id.get(),
                        snapshot.durable_lsn.get(),
                        snapshot.created_unix_ms,
                        snapshot.backend.as_str()
                    ],
                )
                .map_err(db_error)?;
            Ok(())
        }

        fn insert_journal_gc(connection: &Connection, gc: &ColdJournalGc) -> Result<(), ColdError> {
            connection
                .execute(
                    "INSERT INTO journal_gc
                     (zone_id, through_lsn, segments_removed, bytes_removed, created_unix_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        gc.zone.get(),
                        gc.through_lsn.get(),
                        gc.segments_removed,
                        gc.bytes_removed,
                        gc.created_unix_ms
                    ],
                )
                .map_err(db_error)?;
            Ok(())
        }
    }

    impl ColdCatalog for DuckdbColdCatalog {
        fn record_snapshot(&mut self, snapshot: &ColdSnapshot) -> Result<(), ColdError> {
            if snapshot.backend.is_empty() {
                return Err(ColdError::Invalid("backend must not be empty".into()));
            }
            Self::insert_snapshot(&self.connection, snapshot)
        }

        fn record_batch(&mut self, batch: &ColdBatch) -> Result<(), ColdError> {
            if batch
                .snapshots
                .iter()
                .any(|snapshot| snapshot.backend.is_empty())
            {
                return Err(ColdError::Invalid("backend must not be empty".into()));
            }

            let transaction = self.connection.transaction().map_err(db_error)?;
            for snapshot in &batch.snapshots {
                Self::insert_snapshot(&transaction, snapshot)?;
            }
            for gc in &batch.journal_gc {
                Self::insert_journal_gc(&transaction, gc)?;
            }
            transaction.commit().map_err(db_error)?;
            Ok(())
        }

        fn list_snapshots(
            &self,
            zone: ZoneId,
            limit: usize,
        ) -> Result<Vec<ColdSnapshot>, ColdError> {
            let limit = i64::try_from(limit)
                .map_err(|_| ColdError::Invalid("limit does not fit in i64".into()))?;
            let mut statement = self
                .connection
                .prepare(
                    "SELECT zone_id, snapshot_id, durable_lsn, created_unix_ms, backend
                     FROM snapshots WHERE zone_id = ?1
                     ORDER BY durable_lsn DESC, snapshot_id DESC LIMIT ?2",
                )
                .map_err(db_error)?;
            let rows = statement
                .query_map(params![zone.get(), limit], |row| {
                    Ok(ColdSnapshot {
                        zone: ZoneId::new(row.get::<_, u64>(0)?),
                        id: SnapshotId::new(row.get::<_, u64>(1)?),
                        durable_lsn: Lsn::new(row.get::<_, u64>(2)?),
                        created_unix_ms: row.get(3)?,
                        backend: row.get(4)?,
                    })
                })
                .map_err(db_error)?;
            let mut snapshots = Vec::new();
            for row in rows {
                snapshots.push(row.map_err(db_error)?);
            }
            Ok(snapshots)
        }

        fn record_journal_gc(&mut self, gc: &ColdJournalGc) -> Result<(), ColdError> {
            Self::insert_journal_gc(&self.connection, gc)
        }
    }

    fn db_error(error: duckdb::Error) -> ColdError {
        ColdError::Db(error.to_string())
    }
}

/// PostgreSQL cold-layer catalog.
///
/// Same schema and same read ordering as the SQLite and DuckDB catalogs, but the
/// database lives behind a socket instead of a local file: this is the shape a
/// shared/analytics catalog takes once one machine is no longer enough.
///
/// Two consequences worth knowing before you point this at a production server:
///
/// - Every id is stored in `BIGINT`, so ids above `i64::MAX` are rejected at the
///   call site ([`ColdError::Invalid`]) instead of silently wrapping. The file
///   backends store the full `u64` range inside SQLite/DuckDB integers; that
///   difference is real and deliberate.
/// - Each call is its own round trip. [`ColdCatalog::record_batch`] therefore
///   matters more here than for a local file: it is the only way to keep a
///   snapshot plus its journal-GC rows in one transaction over the wire.
#[cfg(feature = "postgres")]
mod postgres_catalog {
    use std::cell::RefCell;

    use postgres::{Client, GenericClient, NoTls};
    use trit_kernel::ZoneId;

    use super::{ColdBatch, ColdCatalog, ColdError, ColdJournalGc, ColdSnapshot};
    use crate::{Lsn, SnapshotId};

    const SCHEMA: &str = "
        CREATE TABLE IF NOT EXISTS snapshots (
            zone_id BIGINT NOT NULL,
            snapshot_id BIGINT NOT NULL,
            durable_lsn BIGINT NOT NULL,
            created_unix_ms BIGINT NOT NULL,
            backend TEXT NOT NULL,
            PRIMARY KEY (zone_id, snapshot_id)
        );
        CREATE INDEX IF NOT EXISTS snapshots_durable
            ON snapshots (zone_id, durable_lsn DESC);
        CREATE TABLE IF NOT EXISTS journal_gc (
            zone_id BIGINT NOT NULL,
            through_lsn BIGINT NOT NULL,
            segments_removed BIGINT NOT NULL,
            bytes_removed BIGINT NOT NULL,
            created_unix_ms BIGINT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS journal_gc_through
            ON journal_gc (zone_id, through_lsn DESC);
    ";

    const UPSERT_SNAPSHOT: &str = "
        INSERT INTO snapshots
            (zone_id, snapshot_id, durable_lsn, created_unix_ms, backend)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (zone_id, snapshot_id) DO UPDATE
            SET durable_lsn = EXCLUDED.durable_lsn,
                created_unix_ms = EXCLUDED.created_unix_ms,
                backend = EXCLUDED.backend
    ";

    const INSERT_JOURNAL_GC: &str = "
        INSERT INTO journal_gc
            (zone_id, through_lsn, segments_removed, bytes_removed, created_unix_ms)
        VALUES ($1, $2, $3, $4, $5)
    ";

    pub struct PostgresColdCatalog {
        // `Client::query` needs `&mut self`; the trait's reads take `&self`.
        // A `RefCell` keeps the trait shape and matches the file backends, which
        // are equally single-threaded. Send is preserved, Sync is not claimed.
        client: RefCell<Client>,
    }

    // Arbitrary constant: one lock key for "trit cold catalog DDL".
    const DDL_LOCK_KEY: i64 = 0x7472_6974_636f_6c64;

    impl PostgresColdCatalog {
        pub fn connect(url: &str) -> Result<Self, ColdError> {
            let mut client = Client::connect(url, NoTls).map_err(db_error)?;
            Self::create_schema(&mut client)?;
            Ok(Self {
                client: RefCell::new(client),
            })
        }

        /// Create tables under an advisory lock.
        ///
        /// `CREATE TABLE IF NOT EXISTS` is not concurrency-safe in PostgreSQL:
        /// two sessions racing on the same name can hit a unique violation on
        /// `pg_type_typname_nsp_index`. Several processes opening the catalog at
        /// once is the normal case (every test binary does it), so the DDL runs
        /// inside a transaction that first takes a session-independent lock.
        fn create_schema(client: &mut Client) -> Result<(), ColdError> {
            let mut transaction = client.transaction().map_err(db_error)?;
            transaction
                .execute("SELECT pg_advisory_xact_lock($1)", &[&DDL_LOCK_KEY])
                .map_err(db_error)?;
            transaction.batch_execute(SCHEMA).map_err(db_error)?;
            transaction.commit().map_err(db_error)
        }

        pub fn snapshot_count(&self) -> Result<u64, ColdError> {
            self.count("SELECT COUNT(*) FROM snapshots")
        }

        pub fn journal_gc_count(&self) -> Result<u64, ColdError> {
            self.count("SELECT COUNT(*) FROM journal_gc")
        }

        pub fn journal_gc_count_for(&self, zone: ZoneId) -> Result<u64, ColdError> {
            let zone = as_i64(zone.get(), "zone")?;
            let row = self
                .client
                .borrow_mut()
                .query_one(
                    "SELECT COUNT(*) FROM journal_gc WHERE zone_id = $1",
                    &[&zone],
                )
                .map_err(db_error)?;
            Ok(as_u64(row.get::<_, i64>(0)))
        }

        fn count(&self, sql: &str) -> Result<u64, ColdError> {
            let row = self
                .client
                .borrow_mut()
                .query_one(sql, &[])
                .map_err(db_error)?;
            Ok(as_u64(row.get::<_, i64>(0)))
        }

        fn insert_snapshot<C: GenericClient>(
            client: &mut C,
            snapshot: &ColdSnapshot,
        ) -> Result<(), ColdError> {
            if snapshot.backend.is_empty() {
                return Err(ColdError::Invalid("backend must not be empty".into()));
            }
            let zone = as_i64(snapshot.zone.get(), "zone")?;
            let id = as_i64(snapshot.id.get(), "snapshot id")?;
            let durable_lsn = as_i64(snapshot.durable_lsn.get(), "durable lsn")?;
            let created = as_i64(snapshot.created_unix_ms, "created_unix_ms")?;
            client
                .execute(
                    UPSERT_SNAPSHOT,
                    &[&zone, &id, &durable_lsn, &created, &snapshot.backend],
                )
                .map_err(db_error)?;
            Ok(())
        }

        fn insert_journal_gc<C: GenericClient>(
            client: &mut C,
            gc: &ColdJournalGc,
        ) -> Result<(), ColdError> {
            let zone = as_i64(gc.zone.get(), "zone")?;
            let through_lsn = as_i64(gc.through_lsn.get(), "through lsn")?;
            let segments = as_i64(gc.segments_removed, "segments_removed")?;
            let bytes = as_i64(gc.bytes_removed, "bytes_removed")?;
            let created = as_i64(gc.created_unix_ms, "created_unix_ms")?;
            client
                .execute(
                    INSERT_JOURNAL_GC,
                    &[&zone, &through_lsn, &segments, &bytes, &created],
                )
                .map_err(db_error)?;
            Ok(())
        }
    }

    impl ColdCatalog for PostgresColdCatalog {
        fn record_snapshot(&mut self, snapshot: &ColdSnapshot) -> Result<(), ColdError> {
            Self::insert_snapshot(&mut *self.client.borrow_mut(), snapshot)
        }

        fn record_batch(&mut self, batch: &ColdBatch) -> Result<(), ColdError> {
            if batch
                .snapshots
                .iter()
                .any(|snapshot| snapshot.backend.is_empty())
            {
                return Err(ColdError::Invalid("backend must not be empty".into()));
            }

            let mut client = self.client.borrow_mut();
            let mut transaction = client.transaction().map_err(db_error)?;
            for snapshot in &batch.snapshots {
                Self::insert_snapshot(&mut transaction, snapshot)?;
            }
            for gc in &batch.journal_gc {
                Self::insert_journal_gc(&mut transaction, gc)?;
            }
            // Dropping on the early-return paths above rolls the transaction back.
            transaction.commit().map_err(db_error)?;
            Ok(())
        }

        fn list_snapshots(
            &self,
            zone: ZoneId,
            limit: usize,
        ) -> Result<Vec<ColdSnapshot>, ColdError> {
            let zone = as_i64(zone.get(), "zone")?;
            let limit = i64::try_from(limit)
                .map_err(|_| ColdError::Invalid("limit does not fit in i64".into()))?;
            let rows = self
                .client
                .borrow_mut()
                .query(
                    "SELECT zone_id, snapshot_id, durable_lsn, created_unix_ms, backend
                     FROM snapshots WHERE zone_id = $1
                     ORDER BY durable_lsn DESC, snapshot_id DESC LIMIT $2",
                    &[&zone, &limit],
                )
                .map_err(db_error)?;
            Ok(rows
                .iter()
                .map(|row| ColdSnapshot {
                    zone: ZoneId::new(as_u64(row.get::<_, i64>(0))),
                    id: SnapshotId::new(as_u64(row.get::<_, i64>(1))),
                    durable_lsn: Lsn::new(as_u64(row.get::<_, i64>(2))),
                    created_unix_ms: as_u64(row.get::<_, i64>(3)),
                    backend: row.get::<_, String>(4),
                })
                .collect())
        }

        fn record_journal_gc(&mut self, gc: &ColdJournalGc) -> Result<(), ColdError> {
            Self::insert_journal_gc(&mut *self.client.borrow_mut(), gc)
        }
    }

    fn as_i64(value: u64, what: &str) -> Result<i64, ColdError> {
        i64::try_from(value)
            .map_err(|_| ColdError::Invalid(format!("{what} {value} does not fit in BIGINT")))
    }

    fn as_u64(value: i64) -> u64 {
        u64::try_from(value).unwrap_or(0)
    }

    fn db_error(error: postgres::Error) -> ColdError {
        // `postgres::Error`'s Display prints only "db error" for server-side
        // failures; the actual constraint/message lives in the source chain.
        // Flattening the chain is what makes a violated constraint visible.
        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        ColdError::Db(message)
    }
}
