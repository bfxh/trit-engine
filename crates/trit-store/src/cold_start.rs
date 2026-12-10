//! Cold start: everything a zone must prove before it applies one record.
//!
//! The pieces already exist separately — `cold_manifest` proves the journal,
//! `FileSnapshotStore::get_with_meta` loads and checksums a snapshot,
//! `replay_visit` streams the tail. Wiring them in the right order is the part
//! that is easy to get wrong, so it lives here once:
//!
//! 1. prove the journal (one pass per segment) and take its `durable_lsn`;
//! 2. load the newest snapshot of that zone (v3 header + prefix CRC);
//! 3. require `snapshot.durable_lsn <= journal.durable_lsn`, then
//!    `validate_snapshot_meta` to prove the journal still holds exactly the
//!    prefix the snapshot was taken at;
//! 4. replay only the records after the snapshot point.
//!
//! A snapshot that is *ahead* of the journal is an error, not something to skip:
//! it means the journal lost bytes that a snapshot already committed to.

use std::path::Path;
use std::time::{Duration, Instant};

use trit_kernel::ZoneId;

use crate::file_snapshot::FileSnapshotStore;
use crate::journal::{cold_open_threads, JournalOptions, JournalReader};
use crate::snapshot::{Snapshot, SnapshotMeta, SnapshotStore};
use crate::{Lsn, StoreError};

/// What one zone needed, and how long each phase took.
#[derive(Debug)]
pub struct ColdStart {
    pub zone: ZoneId,
    /// Journal manifest proven from disk; `durable_lsn` is the journal tail.
    pub manifest: SnapshotMeta,
    /// Newest snapshot for this zone, already checksummed. `None` when the zone
    /// has no snapshot yet (pure journal replay).
    pub snapshot: Option<Snapshot>,
    pub tail_records: u64,
    pub tail_bytes: u64,
    pub manifest_elapsed: Duration,
    pub snapshot_elapsed: Duration,
    pub tail_elapsed: Duration,
    pub elapsed: Duration,
}

impl ColdStart {
    /// Journal tail: where the next append goes.
    pub fn durable_lsn(&self) -> Lsn {
        self.manifest.durable_lsn
    }

    /// LSN the loaded snapshot is anchored at, if there is one.
    pub fn snapshot_lsn(&self) -> Option<Lsn> {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.meta.durable_lsn)
    }

    /// LSN the caller should resume replaying from (snapshot point, else zero).
    pub fn resume_after(&self) -> Lsn {
        self.snapshot_lsn().unwrap_or(Lsn::ZERO)
    }
}

/// Open one zone cold. See the module docs for the order and the checks.
pub fn cold_start_zone(
    root: impl AsRef<Path>,
    zone: ZoneId,
    options: JournalOptions,
) -> Result<ColdStart, StoreError> {
    let started = Instant::now();
    let root = root.as_ref();

    let reader = JournalReader::open(root, zone, options)?;
    let manifest_started = Instant::now();
    let manifest = reader.cold_manifest()?;
    let manifest_elapsed = manifest_started.elapsed();

    let snapshot_started = Instant::now();
    let store = FileSnapshotStore::open(root)?;
    let mut ids = store.list(zone)?;
    ids.sort_unstable();
    let snapshot = match ids.last().copied() {
        Some(id) => Some(store.get_with_meta(id)?),
        None => None,
    };
    if let Some(snapshot) = &snapshot {
        if snapshot.meta.durable_lsn > manifest.durable_lsn {
            return Err(StoreError::SnapshotAheadOfJournal {
                snapshot: snapshot.meta.durable_lsn,
                journal: manifest.durable_lsn,
            });
        }
        reader.validate_snapshot_meta(&snapshot.meta)?;
    }
    let snapshot_elapsed = snapshot_started.elapsed();

    let tail_started = Instant::now();
    let after = snapshot
        .as_ref()
        .map_or(Lsn::ZERO, |snapshot| snapshot.meta.durable_lsn);
    let mut tail_records = 0_u64;
    let mut tail_bytes = 0_u64;
    reader.replay_visit(after, |replayed| {
        tail_records += 1;
        tail_bytes += replayed.payload.len() as u64;
        Ok(())
    })?;
    let tail_elapsed = tail_started.elapsed();

    Ok(ColdStart {
        zone,
        manifest,
        snapshot,
        tail_records,
        tail_bytes,
        manifest_elapsed,
        snapshot_elapsed,
        tail_elapsed,
        elapsed: started.elapsed(),
    })
}

/// Cold-start several zones with the same capped worker pool as [`crate::cold_open_zones`].
///
/// Results are sorted by zone id and the first error in that order wins, so a
/// broken zone reports the same failure on every run regardless of timing.
pub fn cold_start_zones(
    root: impl AsRef<Path>,
    zones: &[ZoneId],
    options: JournalOptions,
    threads: usize,
) -> Result<Vec<ColdStart>, StoreError> {
    if zones.is_empty() {
        return Ok(Vec::new());
    }
    let root = root.as_ref();
    let mut order: Vec<ZoneId> = zones.to_vec();
    order.sort_unstable();
    order.dedup();

    let workers = cold_open_threads(order.len(), threads);
    let cursor = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<Result<ColdStart, StoreError>>>> = (0..order.len())
        .map(|_| std::sync::Mutex::new(None))
        .collect();

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if index >= order.len() {
                    break;
                }
                let zone = order[index];
                let outcome = cold_start_zone(root, zone, options);
                *slots[index]
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
            });
        }
    });

    let mut opened = Vec::with_capacity(order.len());
    for slot in slots {
        match slot
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            Some(Ok(zone)) => opened.push(zone),
            Some(Err(error)) => return Err(error),
            None => unreachable!("every zone slot is filled before the scope exits"),
        }
    }
    Ok(opened)
}
