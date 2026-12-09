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
