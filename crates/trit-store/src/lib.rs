#![forbid(unsafe_code)]
//! **L3 · persistence** — journal, snapshots, CAS/GC. Off the frame path: a frame may end with a snapshot, but nothing here runs inside one.
//!
//! M1.5–M1.14 storage boundary.
//!
//! Scope:
//! - `JournalStore` contract for append-only world deltas;
//! - `MemoryJournal` for tests/replay;
//! - `SegmentJournal` with LSN, CRC32, segment rolling, replay, torn-tail recovery;
//! - `CommitCoordinator` with group commit and `durable_lsn`;
//! - `ZoneLock` writer ownership and `JournalReader` shared readers;
//! - `FileSnapshotStore` immutable local snapshots with v3 envelope;
//! - `CasSnapshotStore` SHA-256 chunked CAS snapshots + manifest GC;
//! - zone-level snapshot/journal GC orchestration and a cold-catalog queue;
//! - cold-catalog atomic batches and queue-side batching;
//! - GC trigger policy and an optional background scheduler;
//! - a multi-zone 1M-record replay benchmark (`examples/zone_replay_bench.rs`);
//! - optional SQLite and DuckDB cold catalogs behind `sqlite` / `duckdb`.
//!
//! Not here: SQL execution in the tick path, PostgreSQL/networked database
//! adapters, networking, GPU, compaction, MVCC.

mod cas;
mod cold;
mod cold_queue;
mod cold_start;
mod commit;
mod crc;
mod error;
mod file_snapshot;
mod gc_scheduler;
mod hash;
mod id;
mod journal;
mod lock;
mod memory;
mod snapshot;
mod zone_gc;

pub use cas::{CasSnapshotStore, GcPlan, GcReport};
#[cfg(feature = "duckdb")]
pub use cold::DuckdbColdCatalog;
#[cfg(feature = "postgres")]
pub use cold::PostgresColdCatalog;
#[cfg(feature = "sqlite")]
pub use cold::SqliteColdCatalog;
pub use cold::{ColdBatch, ColdCatalog, ColdError, ColdJournalGc, ColdSnapshot};
pub use cold_queue::{ColdCatalogQueue, ColdQueueError, ColdQueueMetrics, ColdQueueOptions};
pub use cold_start::{cold_start_zone, cold_start_zones, ColdStart};
pub use commit::{CommitCoordinator, CommitMetrics, CommitOptions};
pub use error::StoreError;
pub use file_snapshot::FileSnapshotStore;
pub use gc_scheduler::{
    GcRunReport, GcSchedulePolicy, GcScheduler, GcSchedulerHandle, GcSchedulerMetrics, GcTrigger,
};
pub use hash::ContentHash;
pub use id::{Lsn, SnapshotId};
pub use journal::{
    cold_open_threads, cold_open_zones, zone_directory, AppendResult, ColdZone, JournalGcPlan,
    JournalGcReport, JournalOptions, JournalReader, JournalStore, JournalUsage, Record, Replayed,
    SegmentJournal, SyncPolicy,
};
pub use lock::ZoneLock;
pub use memory::{MemoryJournal, MemorySnapshotStore};
pub use snapshot::{SegmentSpan, Snapshot, SnapshotMeta, SnapshotStore};
pub use zone_gc::{
    apply_online_zone_gc, apply_zone_gc, plan_online_zone_gc, plan_zone_gc, ZoneGcPlan,
    ZoneGcPolicy, ZoneGcReport,
};
