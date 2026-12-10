//! Segmented append-only journal.
//!
//! One directory per zone, one file per segment:
//!
//! ```text
//! <root>/zone-<id>/00000000000000000001.seg
//! ```
//!
//! Segment header and record header are both 32 bytes. Every record carries
//! its own LSN and CRC32. A partial/torn tail is truncated on open; a complete
//! record with a bad CRC is a hard error, never silently skipped.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use trit_kernel::ZoneId;

use crate::crc::{crc32, record_crc, Crc32};
use crate::lock::ZoneLock;
use crate::snapshot::{SegmentSpan, SnapshotMeta};
use crate::{Lsn, StoreError};

const SEGMENT_MAGIC: [u8; 4] = *b"TRJS";
const RECORD_MAGIC: [u8; 4] = *b"TRJR";
const FORMAT_VERSION: u8 = 1;
const SEGMENT_HEADER_LEN: u64 = 32;
const RECORD_HEADER_LEN: u64 = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPolicy {
    /// Leave durability to the OS. Fast; a process crash is still fine
    /// (data is in page cache), a power loss is not.
    Buffered,
    /// `sync_data` after the batch. This is the group-commit boundary.
    Data,
}

#[derive(Clone, Copy, Debug)]
pub struct JournalOptions {
    pub segment_bytes: u64,
    pub max_record_bytes: u64,
}

impl Default for JournalOptions {
    fn default() -> Self {
        Self {
            segment_bytes: 64 * 1024 * 1024,
            max_record_bytes: 16 * 1024 * 1024,
        }
    }
}

impl JournalOptions {
    fn validate(self) -> Result<Self, StoreError> {
        if self.segment_bytes < SEGMENT_HEADER_LEN + RECORD_HEADER_LEN {
            return Err(StoreError::InvalidOptions(
                "segment_bytes must fit a segment header and one record header",
            ));
        }
        if self.max_record_bytes == 0 {
            return Err(StoreError::InvalidOptions("max_record_bytes must be > 0"));
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub zone: ZoneId,
    pub lsn: Lsn,
    pub payload: Vec<u8>,
}

/// One record handed to [`JournalReader::replay_visit`].
///
/// Borrowed from the reader's scratch buffer: the payload is only valid for the
/// duration of the callback, and copying it out is the caller's decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Replayed<'a> {
    pub zone: ZoneId,
    pub lsn: Lsn,
    pub payload: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppendResult {
    pub first: Lsn,
    pub last: Lsn,
    pub count: usize,
}

pub trait JournalStore {
    fn zone(&self) -> ZoneId;
    fn append_batch(
        &mut self,
        payloads: &[&[u8]],
        sync: SyncPolicy,
    ) -> Result<AppendResult, StoreError>;
    fn replay(&self, after: Lsn) -> Result<Vec<Record>, StoreError>;
    fn latest_lsn(&self) -> Lsn;
}

#[derive(Debug)]
pub struct JournalReader {
    root: PathBuf,
    zone: ZoneId,
    options: JournalOptions,
    _lock: ZoneLock,
}

impl JournalReader {
    /// Open a shared-lock reader. Multiple readers may coexist; a writer cannot
    /// hold the zone lock at the same time.
    pub fn open(
        root: impl AsRef<Path>,
        zone: ZoneId,
        options: JournalOptions,
    ) -> Result<Self, StoreError> {
        let options = options.validate()?;
        let root = root.as_ref().to_path_buf();
        let lock = ZoneLock::acquire_shared(&root, zone)?;
        Ok(Self {
            root,
            zone,
            options,
            _lock: lock,
        })
    }

    pub fn zone(&self) -> ZoneId {
        self.zone
    }

    pub fn replay(&self, after: Lsn) -> Result<Vec<Record>, StoreError> {
        replay_from_disk(&self.root, self.zone, self.options, after)
    }

    /// Replay by callback instead of one owned `Vec<u8>` per record.
    ///
    /// The payload is borrowed from a single scratch buffer that is reused for
    /// every record, so a recovery pass that consumes records as it walks them
    /// allocates nothing per record. Returns how many records were visited.
    /// `after` filters exactly like [`Self::replay`].
    pub fn replay_visit<F>(&self, after: Lsn, visit: F) -> Result<usize, StoreError>
    where
        F: FnMut(Replayed<'_>) -> Result<(), StoreError>,
    {
        replay_from_disk_visited(&self.root, self.zone, self.options, after, visit)
    }

    pub fn latest_lsn(&self) -> Result<Lsn, StoreError> {
        latest_lsn_read_only(&self.root, self.zone, self.options)
    }

    /// Latest LSN plus a manifest that proves every byte up to it, in one pass
    /// per segment. This is what a cold start actually needs: the three-call
    /// sequence `latest_lsn` + `snapshot_meta(latest)` + `validate_snapshot_meta`
    /// reads each segment three times, and `meta.durable_lsn` is the latest LSN.
    pub fn cold_manifest(&self) -> Result<SnapshotMeta, StoreError> {
        snapshot_manifest_from_disk(&self.root, self.zone, self.options)
    }

    /// Build a manifest of the segments currently visible under the shared
    /// lock. The caller's `durable_lsn` must be covered by this journal.
    pub fn snapshot_meta(&self, durable_lsn: Lsn) -> Result<SnapshotMeta, StoreError> {
        snapshot_meta_from_disk(&self.root, self.zone, self.options, durable_lsn)
    }

    /// Validate a persisted snapshot manifest against a journal manifest that was
    /// already proven from disk (see [`JournalReader::cold_manifest`]).
    ///
    /// Same guarantees as [`JournalReader::validate_snapshot_meta`], but sealed
    /// segments never touch disk: their `file_len`, tail LSN and prefix CRC are
    /// compared against the proven manifest instead of being re-scanned. Only the
    /// last segment — the one that may have grown since the snapshot — is read,
    /// and only up to the snapshot's offset. Cold start used to prove the same
    /// journal bytes twice; this is the single-pass version.
    pub fn validate_snapshot_against(
        &self,
        snapshot: &SnapshotMeta,
        proven: &SnapshotMeta,
    ) -> Result<(), StoreError> {
        snapshot.validate()?;
        proven.validate()?;
        if snapshot.durable_lsn > proven.durable_lsn {
            return Err(StoreError::SnapshotAheadOfJournal {
                snapshot: snapshot.durable_lsn,
                journal: proven.durable_lsn,
            });
        }
        let zone_root = zone_directory(&self.root, self.zone);
        let mut cursor = 0_usize;
        for span in &snapshot.segments {
            while cursor < proven.segments.len()
                && proven.segments[cursor].first_lsn < span.first_lsn
            {
                cursor += 1;
            }
            let known = proven
                .segments
                .get(cursor)
                .filter(|known| known.first_lsn == span.first_lsn)
                .ok_or(StoreError::InvalidManifest(
                    "segment is missing from the journal manifest",
                ))?;
            if known.file_len < span.file_len {
                return Err(StoreError::InvalidManifest(
                    "segment is shorter than the snapshot manifest",
                ));
            }
            if known.last_lsn < span.last_lsn {
                return Err(StoreError::InvalidManifest(
                    "segment no longer contains the snapshot LSN range",
                ));
            }
            if span.prefix_crc_valid {
                let crc = if known.file_len == span.file_len {
                    known.prefix_crc32
                } else {
                    // The segment grew since the snapshot, which covers a prefix.
                    let path = segment_path(&zone_root, span.first_lsn);
                    crc32_file_prefix(&path, span.file_len)?
                };
                if crc != span.prefix_crc32 {
                    return Err(StoreError::InvalidManifest(
                        "segment prefix CRC does not match the snapshot manifest",
                    ));
                }
            }
        }
        Ok(())
    }
    /// Check a persisted manifest against the files currently on disk.
    /// This rejects missing segments, changed prefix bytes, changed file
    /// lengths, or a lost snapshot LSN range.
    pub fn validate_snapshot_meta(&self, meta: &SnapshotMeta) -> Result<(), StoreError> {
        meta.validate()?;
        let zone_root = zone_directory(&self.root, self.zone);
        for span in &meta.segments {
            let path = segment_path(&zone_root, span.first_lsn);
            // One pass: the scan already proves the records and hashes the bytes.
            let scan = scan_segment_read_only(&path, self.zone, self.options, span.first_lsn)?;
            if scan.file_len < span.file_len {
                return Err(StoreError::InvalidManifest(
                    "segment is shorter than the snapshot manifest",
                ));
            }
            if span.prefix_crc_valid {
                let crc = if scan.file_len == span.file_len {
                    scan.prefix_crc32
                } else {
                    // The segment grew since the manifest, which covers a prefix.
                    crc32_file_prefix(&path, span.file_len)?
                };
                if crc != span.prefix_crc32 {
                    return Err(StoreError::InvalidManifest(
                        "segment prefix CRC does not match the snapshot manifest",
                    ));
                }
            }
            match scan.last {
                Some(last) if last >= span.last_lsn => {}
                _ => {
                    return Err(StoreError::InvalidManifest(
                        "segment no longer contains the snapshot LSN range",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JournalGcReport {
    pub segments_removed: usize,
    pub bytes_removed: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JournalGcPlan {
    pub segments: Vec<Lsn>,
    pub bytes: u64,
}

/// On-disk journal footprint. `bytes` includes the current segment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JournalUsage {
    pub segments: usize,
    pub bytes: u64,
    pub sealed_bytes: u64,
    pub current_bytes: u64,
}

#[derive(Debug)]
pub struct SegmentJournal {
    root: PathBuf,
    zone: ZoneId,
    options: JournalOptions,
    current: File,
    current_path: PathBuf,
    current_first_lsn: Lsn,
    current_len: u64,
    next_lsn: Lsn,
    sync_target: Arc<Mutex<SyncTarget>>,
    _lock: ZoneLock,
}

#[derive(Debug)]
struct SyncTarget {
    file: File,
    path: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct JournalSyncHandle {
    target: Arc<Mutex<SyncTarget>>,
}

impl JournalSyncHandle {
    pub(crate) fn sync_data(&self) -> Result<(), StoreError> {
        let target = self.target.lock().unwrap_or_else(PoisonError::into_inner);
        target.file.sync_data().map_err(|source| StoreError::Io {
            path: target.path.clone(),
            source,
        })
    }
}

impl SegmentJournal {
    pub fn open(
        root: impl AsRef<Path>,
        zone: ZoneId,
        options: JournalOptions,
    ) -> Result<Self, StoreError> {
        let options = options.validate()?;
        let root = root.as_ref().to_path_buf();
        let zone_root = zone_directory(&root, zone);
        fs::create_dir_all(&zone_root).map_err(|e| io_error(&zone_root, e))?;
        let lock = ZoneLock::acquire(&root, zone)?;

        let segments = list_segments(&zone_root)?;

        if segments.is_empty() {
            let first = Lsn::new(1);
            let path = segment_path(&zone_root, first);
            let current = create_segment(&path, zone, first)?;
            let sync_target = new_sync_target(&current, &path)?;
            return Ok(Self {
                root,
                zone,
                options,
                current,
                current_path: path,
                current_first_lsn: first,
                current_len: SEGMENT_HEADER_LEN,
                next_lsn: first,
                sync_target,
                _lock: lock,
            });
        }

        for &first in &segments[..segments.len() - 1] {
            let path = segment_path(&zone_root, first);
            let header = read_segment_header(&path, zone)?;
            if header.first_lsn != first {
                return Err(StoreError::InvalidHeader {
                    path,
                    reason: "segment header first_lsn does not match filename",
                });
            }
        }

        let last_first = *segments.last().expect("segments is non-empty");
        let last_path = segment_path(&zone_root, last_first);
        let (last_lsn, valid_len) = recover_last_segment(&last_path, zone, options, last_first)?;
        let next_lsn = match last_lsn {
            Some(lsn) => lsn.next()?,
            None => last_first,
        };

        let current = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&last_path)
            .map_err(|e| io_error(&last_path, e))?;
        let sync_target = new_sync_target(&current, &last_path)?;

        Ok(Self {
            root,
            zone,
            options,
            current,
            current_path: last_path,
            current_first_lsn: last_first,
            current_len: valid_len,
            next_lsn,
            sync_target,
            _lock: lock,
        })
    }

    pub fn current_segment_path(&self) -> &Path {
        &self.current_path
    }

    pub fn current_first_lsn(&self) -> Lsn {
        self.current_first_lsn
    }

    pub(crate) fn sync_handle(&self) -> JournalSyncHandle {
        JournalSyncHandle {
            target: Arc::clone(&self.sync_target),
        }
    }

    /// Force the current segment to stable storage. This is the primitive the
    /// `CommitCoordinator` uses; normal appends never call it implicitly.
    pub fn sync_data(&mut self) -> Result<(), StoreError> {
        self.sync_handle().sync_data()
    }

    pub fn append(&mut self, payload: &[u8], sync: SyncPolicy) -> Result<AppendResult, StoreError> {
        self.append_batch(&[payload], sync)
    }

    fn roll(&mut self, first_lsn: Lsn) -> Result<(), StoreError> {
        let zone_root = zone_directory(&self.root, self.zone);
        let path = segment_path(&zone_root, first_lsn);
        // A new segment must not become the sync target while the old one
        // still has unflushed writes; sync once at the roll boundary.
        self.current
            .sync_data()
            .map_err(|e| io_error(&self.current_path, e))?;
        let file = create_segment(&path, self.zone, first_lsn)?;
        let target = make_sync_target(&file, &path)?;
        {
            let mut slot = self
                .sync_target
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *slot = target;
        }
        self.current = file;
        self.current_path = path;
        self.current_first_lsn = first_lsn;
        self.current_len = SEGMENT_HEADER_LEN;
        Ok(())
    }
}

impl JournalStore for SegmentJournal {
    fn zone(&self) -> ZoneId {
        self.zone
    }

    fn append_batch(
        &mut self,
        payloads: &[&[u8]],
        sync: SyncPolicy,
    ) -> Result<AppendResult, StoreError> {
        if payloads.is_empty() {
            return Err(StoreError::EmptyBatch);
        }

        let first = self.next_lsn;
        let mut cursor = first;
        let mut last = first;
        let mut batch = Vec::new();

        for payload in payloads {
            let len_u64 = payload.len() as u64;
            if len_u64 > self.options.max_record_bytes {
                return Err(StoreError::RecordTooLarge {
                    path: self.current_path.clone(),
                    len: len_u64,
                    max: self.options.max_record_bytes,
                });
            }
            let len = u32::try_from(payload.len()).map_err(|_| StoreError::RecordTooLarge {
                path: self.current_path.clone(),
                len: len_u64,
                max: u32::MAX as u64,
            })?;
            let checksum = record_crc(cursor.get(), len, payload);
            batch.extend_from_slice(&record_header_bytes(cursor, len, checksum));
            batch.extend_from_slice(payload);
            last = cursor;
            cursor = cursor.next()?;
        }

        let batch_len = batch.len() as u64;
        if self.current_len > SEGMENT_HEADER_LEN
            && self.current_len.saturating_add(batch_len) > self.options.segment_bytes
        {
            self.roll(first)?;
        }

        self.current
            .write_all(&batch)
            .map_err(|e| io_error(&self.current_path, e))?;
        self.current_len = self.current_len.saturating_add(batch_len);
        self.next_lsn = cursor;

        if sync == SyncPolicy::Data {
            self.current
                .sync_data()
                .map_err(|e| io_error(&self.current_path, e))?;
        }

        Ok(AppendResult {
            first,
            last,
            count: payloads.len(),
        })
    }

    fn replay(&self, after: Lsn) -> Result<Vec<Record>, StoreError> {
        replay_from_disk(&self.root, self.zone, self.options, after)
    }

    fn latest_lsn(&self) -> Lsn {
        self.next_lsn.saturating_prev()
    }
}

impl SegmentJournal {
    /// Build a manifest while the writer holds its exclusive lock. This is the
    /// online path used by `CommitCoordinator`; it does not need a second reader.
    pub fn snapshot_meta(&self, durable_lsn: Lsn) -> Result<SnapshotMeta, StoreError> {
        snapshot_meta_from_disk(&self.root, self.zone, self.options, durable_lsn)
    }

    /// Plan, without deleting, sealed segments fully covered by `durable_lsn`.
    pub fn gc_plan_until(&self, durable_lsn: Lsn) -> Result<JournalGcPlan, StoreError> {
        let zone_root = zone_directory(&self.root, self.zone);
        let segments = list_segments(&zone_root)?;
        let Some((_, sealed)) = segments.split_last() else {
            return Ok(JournalGcPlan::default());
        };

        let mut plan = JournalGcPlan::default();
        for first in sealed {
            let path = segment_path(&zone_root, *first);
            let scan = scan_segment_read_only(&path, self.zone, self.options, *first)?;
            match scan.last {
                Some(last) if last <= durable_lsn => {
                    plan.segments.push(*first);
                    plan.bytes = plan.bytes.saturating_add(scan.file_len);
                }
                Some(_) => break,
                None => {
                    plan.segments.push(*first);
                    plan.bytes = plan.bytes.saturating_add(scan.file_len);
                }
            }
        }
        Ok(plan)
    }

    /// Measure the journal footprint. This scans segment metadata and is meant
    /// for maintenance/GC decisions, not the append hot path.
    pub fn usage(&self) -> Result<JournalUsage, StoreError> {
        let zone_root = zone_directory(&self.root, self.zone);
        let segments = list_segments(&zone_root)?;
        let mut bytes = 0_u64;
        let mut current_bytes = 0_u64;
        for first in &segments {
            let path = segment_path(&zone_root, *first);
            let len = fs::metadata(&path)
                .map_err(|source| io_error(&path, source))?
                .len();
            bytes = bytes.saturating_add(len);
            if path == self.current_path {
                current_bytes = len;
            }
        }
        Ok(JournalUsage {
            segments: segments.len(),
            bytes,
            sealed_bytes: bytes.saturating_sub(current_bytes),
            current_bytes,
        })
    }

    /// Apply an exact journal-GC plan produced by [`Self::gc_plan_until`].
    ///
    /// This re-checks that every planned segment is currently sealed and that
    /// its last record is covered by `covered_through`. The current segment can
    /// never be deleted, even if a caller hand-crafts a plan containing it.
    pub fn apply_gc_plan(
        &mut self,
        plan: &JournalGcPlan,
        covered_through: Lsn,
    ) -> Result<JournalGcReport, StoreError> {
        let zone_root = zone_directory(&self.root, self.zone);
        let segments = list_segments(&zone_root)?;
        let Some((_, sealed)) = segments.split_last() else {
            if plan.segments.is_empty() {
                return Ok(JournalGcReport::default());
            }
            return Err(StoreError::InvalidGcPlan(
                "journal GC plan refers to a missing sealed segment",
            ));
        };
        if !plan.segments.is_empty() && covered_through == Lsn::ZERO {
            return Err(StoreError::InvalidGcPlan(
                "journal GC plan has no snapshot-covered durable LSN",
            ));
        }

        let mut available: HashSet<Lsn> = sealed.iter().copied().collect();
        for first in &plan.segments {
            if !available.remove(first) {
                return Err(StoreError::InvalidGcPlan(
                    "journal GC plan contains a duplicate or non-sealed segment",
                ));
            }
            let path = segment_path(&zone_root, *first);
            let scan = scan_segment_read_only(&path, self.zone, self.options, *first)?;
            if let Some(last) = scan.last {
                if last > covered_through {
                    return Err(StoreError::InvalidGcPlan(
                        "journal GC plan deletes a segment above the covered durable LSN",
                    ));
                }
            }
        }

        let mut report = JournalGcReport::default();
        for first in &plan.segments {
            let path = segment_path(&zone_root, *first);
            fs::remove_file(&path).map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;
            report.segments_removed += 1;
        }
        report.bytes_removed = plan.bytes;
        Ok(report)
    }

    /// Delete sealed segments fully covered by `durable_lsn`.
    ///
    /// The caller must already have a durable snapshot at or after this LSN;
    /// this method cannot verify the snapshot by itself. The current segment is
    /// always kept. Replay after the retained LSN still works; replay from zero
    /// only sees the retained suffix.
    pub fn gc_sealed_until(&mut self, durable_lsn: Lsn) -> Result<JournalGcReport, StoreError> {
        let plan = self.gc_plan_until(durable_lsn)?;
        self.apply_gc_plan(&plan, durable_lsn)
    }
}

fn replay_from_disk(
    root: &Path,
    zone: ZoneId,
    options: JournalOptions,
    after: Lsn,
) -> Result<Vec<Record>, StoreError> {
    let mut records = Vec::new();
    replay_from_disk_visited(root, zone, options, after, |replayed| {
        records.push(Record {
            zone: replayed.zone,
            lsn: replayed.lsn,
            payload: replayed.payload.to_vec(),
        });
        Ok(())
    })?;
    Ok(records)
}

/// The one replay loop. `visit` sees each record borrowed from a single buffer
/// that is reused across records and segments, so the loop itself allocates
/// nothing per record (the `Vec<Record>` path pays `.to_vec()` in its visitor).
fn replay_from_disk_visited<F>(
    root: &Path,
    zone: ZoneId,
    options: JournalOptions,
    after: Lsn,
    mut visit: F,
) -> Result<usize, StoreError>
where
    F: FnMut(Replayed<'_>) -> Result<(), StoreError>,
{
    let zone_root = zone_directory(root, zone);
    let segments = list_segments(&zone_root)?;
    let mut visited = 0_usize;
    let mut scratch: Vec<u8> = Vec::new();

    for first in segments {
        let path = segment_path(&zone_root, first);
        let file = File::open(&path).map_err(|e| io_error(&path, e))?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let header = read_segment_header_from_file(&mut reader, &path, zone)?;
        if header.first_lsn != first {
            return Err(StoreError::InvalidHeader {
                path,
                reason: "segment header first_lsn does not match filename",
            });
        }

        let mut previous = None;
        let mut offset = SEGMENT_HEADER_LEN;
        while let Some((lsn, len, _)) = read_next_record_into(
            &mut reader,
            &path,
            options.max_record_bytes,
            previous,
            &mut scratch,
        )? {
            offset = offset.saturating_add(RECORD_HEADER_LEN + u64::from(len));
            previous = Some(lsn);
            if lsn > after {
                visit(Replayed {
                    zone,
                    lsn,
                    payload: &scratch[..len as usize],
                })?;
                visited += 1;
            }
        }
        let file_len = reader
            .get_ref()
            .metadata()
            .map_err(|e| io_error(&path, e))?
            .len();
        if file_len > offset {
            return Err(StoreError::InvalidRecord {
                path,
                reason: "torn tail in sealed segment",
            });
        }
    }

    Ok(visited)
}

fn latest_lsn_read_only(
    root: &Path,
    zone: ZoneId,
    options: JournalOptions,
) -> Result<Lsn, StoreError> {
    let zone_root = zone_directory(root, zone);
    let segments = list_segments(&zone_root)?;
    for first in segments.iter().rev() {
        let path = segment_path(&zone_root, *first);
        let scan = scan_segment_read_only(&path, zone, options, *first)?;
        if let Some(last_lsn) = scan.last {
            return Ok(last_lsn);
        }
    }
    Ok(Lsn::ZERO)
}

fn snapshot_meta_from_disk(
    root: &Path,
    zone: ZoneId,
    options: JournalOptions,
    durable_lsn: Lsn,
) -> Result<SnapshotMeta, StoreError> {
    let manifest = snapshot_manifest_from_disk(root, zone, options)?;
    if durable_lsn > manifest.durable_lsn {
        return Err(StoreError::InvalidManifest(
            "durable_lsn is beyond the visible journal",
        ));
    }
    // Spans stay as scanned; only the durable point moves back.
    let meta = SnapshotMeta::new(durable_lsn, manifest.segments);
    meta.validate()?;
    Ok(meta)
}

/// Latest LSN plus the manifest that proves it, from one pass per segment.
fn snapshot_manifest_from_disk(
    root: &Path,
    zone: ZoneId,
    options: JournalOptions,
) -> Result<SnapshotMeta, StoreError> {
    let zone_root = zone_directory(root, zone);
    let segments = list_segments(&zone_root)?;
    let mut spans = Vec::new();
    let mut max_lsn = Lsn::ZERO;

    for first in segments {
        let path = segment_path(&zone_root, first);
        let scan = scan_segment_read_only(&path, zone, options, first)?;
        if let Some(last_lsn) = scan.last {
            spans.push(SegmentSpan {
                first_lsn: first,
                last_lsn,
                file_len: scan.file_len,
                // Hashed while the records were verified, not by a second read.
                prefix_crc32: scan.prefix_crc32,
                prefix_crc_valid: true,
            });
            max_lsn = last_lsn;
        }
    }

    let meta = SnapshotMeta::new(max_lsn, spans);
    meta.validate()?;
    Ok(meta)
}

/// CRC32 of the first `len` bytes of a segment, streamed.
///
/// The prefix can be a whole 64 MiB segment, so this hashes in fixed 1 MiB
/// chunks instead of materialising the prefix in memory.
fn crc32_file_prefix(path: &Path, len: u64) -> Result<u32, StoreError> {
    let file = File::open(path).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut take = file.take(len);
    let mut buffer = vec![0_u8; 1024 * 1024];
    let mut hasher = Crc32::new();
    let mut read_total = 0_u64;
    loop {
        let read = take.read(&mut buffer).map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        read_total += read as u64;
    }
    if read_total != len {
        return Err(StoreError::InvalidManifest(
            "segment prefix is shorter than the snapshot manifest",
        ));
    }
    Ok(hasher.finish())
}

/// What one pass over a segment produces: the tail LSN, the exact byte length,
/// and the CRC of those bytes. Callers that need a manifest used to read the
/// file twice for this (once to scan, once to hash); now it is one read.
#[derive(Clone, Copy, Debug)]
struct SegmentScan {
    last: Option<Lsn>,
    file_len: u64,
    prefix_crc32: u32,
}

fn scan_segment_read_only(
    path: &Path,
    zone: ZoneId,
    options: JournalOptions,
    expected_first: Lsn,
) -> Result<SegmentScan, StoreError> {
    let file = File::open(path).map_err(|e| io_error(path, e))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let header = read_segment_header_from_file(&mut reader, path, zone)?;
    if header.first_lsn != expected_first {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "segment header first_lsn does not match filename",
        });
    }

    // The header bytes are deterministic, so they can be re-derived instead of
    // kept: the file is written by `segment_header_bytes`.
    let mut crc = Crc32::new();
    crc.update(&segment_header_bytes(zone, expected_first));

    let mut offset = SEGMENT_HEADER_LEN;
    let mut previous = None;
    let mut last = None;
    let mut scratch: Vec<u8> = Vec::new();
    while let Some((lsn, len, checksum)) = read_next_record_into(
        &mut reader,
        path,
        options.max_record_bytes,
        previous,
        &mut scratch,
    )? {
        offset = offset.saturating_add(RECORD_HEADER_LEN + u64::from(len));
        previous = Some(lsn);
        last = Some(lsn);
        crc.update(&record_header_bytes(lsn, len, checksum));
        crc.update(&scratch[..len as usize]);
    }
    let file_len = reader
        .get_ref()
        .metadata()
        .map_err(|e| io_error(path, e))?
        .len();
    if file_len != offset {
        return Err(StoreError::InvalidRecord {
            path: path.to_path_buf(),
            reason: "torn tail in sealed segment",
        });
    }
    Ok(SegmentScan {
        last,
        file_len,
        prefix_crc32: crc.finish(),
    })
}

#[derive(Clone, Copy, Debug)]
struct SegmentHeader {
    first_lsn: Lsn,
}

pub fn zone_directory(root: impl AsRef<Path>, zone: ZoneId) -> PathBuf {
    root.as_ref().join(format!("zone-{}", zone.get()))
}

fn segment_path(zone_root: &Path, first: Lsn) -> PathBuf {
    zone_root.join(format!("{:020}.seg", first.get()))
}

fn list_segments(zone_root: &Path) -> Result<Vec<Lsn>, StoreError> {
    let entries = fs::read_dir(zone_root).map_err(|e| io_error(zone_root, e))?;
    let mut segments = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| io_error(zone_root, e))?;
        let path = entry.path();
        if path.extension() != Some(OsStr::new("seg")) {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(OsStr::to_str) else {
            continue;
        };
        if let Ok(value) = stem.parse::<u64>() {
            segments.push(Lsn::new(value));
        }
    }
    segments.sort_unstable();
    Ok(segments)
}

fn create_segment(path: &Path, zone: ZoneId, first: Lsn) -> Result<File, StoreError> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    file.write_all(&segment_header_bytes(zone, first))
        .map_err(|e| io_error(path, e))?;
    file.sync_data().map_err(|e| io_error(path, e))?;
    Ok(file)
}

fn read_segment_header(path: &Path, expected_zone: ZoneId) -> Result<SegmentHeader, StoreError> {
    let mut file = File::open(path).map_err(|e| io_error(path, e))?;
    read_segment_header_from_file(&mut file, path, expected_zone)
}

fn read_segment_header_from_file<R: Read>(
    file: &mut R,
    path: &Path,
    expected_zone: ZoneId,
) -> Result<SegmentHeader, StoreError> {
    let mut header = [0_u8; SEGMENT_HEADER_LEN as usize];
    file.read_exact(&mut header).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            StoreError::InvalidHeader {
                path: path.to_path_buf(),
                reason: "truncated segment header",
            }
        } else {
            io_error(path, e)
        }
    })?;
    decode_segment_header(&header, path, expected_zone)
}

fn decode_segment_header(
    header: &[u8; SEGMENT_HEADER_LEN as usize],
    path: &Path,
    expected_zone: ZoneId,
) -> Result<SegmentHeader, StoreError> {
    if header[0..4] != SEGMENT_MAGIC {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "bad segment magic",
        });
    }
    if header[4] != FORMAT_VERSION {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "unsupported segment version",
        });
    }
    if header[5..8] != [0, 0, 0] {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "non-zero reserved bytes",
        });
    }
    if header[24..28] != [0, 0, 0, 0] {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "non-zero reserved bytes in segment header tail",
        });
    }
    let zone = ZoneId::new(u64::from_le_bytes(
        header[8..16].try_into().expect("8 bytes"),
    ));
    if zone != expected_zone {
        return Err(StoreError::ZoneMismatch {
            expected: expected_zone,
            actual: zone,
        });
    }
    let first_lsn = Lsn::new(u64::from_le_bytes(
        header[16..24].try_into().expect("8 bytes"),
    ));
    let checksum = u32::from_le_bytes(header[28..32].try_into().expect("4 bytes"));
    if crc32(&header[..28]) != checksum {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "segment header CRC mismatch",
        });
    }
    Ok(SegmentHeader { first_lsn })
}

fn recover_last_segment(
    path: &Path,
    zone: ZoneId,
    options: JournalOptions,
    expected_first: Lsn,
) -> Result<(Option<Lsn>, u64), StoreError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| io_error(path, e))?;
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let header = read_segment_header_from_file(&mut reader, path, zone)?;
    if header.first_lsn != expected_first {
        return Err(StoreError::InvalidHeader {
            path: path.to_path_buf(),
            reason: "segment header first_lsn does not match filename",
        });
    }
    let mut offset = SEGMENT_HEADER_LEN;
    let mut previous = None;
    let mut last = None;

    let mut scratch: Vec<u8> = Vec::new();
    loop {
        match read_next_record_into(
            &mut reader,
            path,
            options.max_record_bytes,
            previous,
            &mut scratch,
        )? {
            Some((lsn, len, _)) => {
                offset = offset.saturating_add(RECORD_HEADER_LEN + u64::from(len));
                previous = Some(lsn);
                last = Some(lsn);
            }
            None => {
                let current_len = reader
                    .get_ref()
                    .metadata()
                    .map_err(|e| io_error(path, e))?
                    .len();
                if current_len > offset {
                    reader
                        .get_mut()
                        .set_len(offset)
                        .map_err(|e| io_error(path, e))?;
                    reader.get_mut().sync_all().map_err(|e| io_error(path, e))?;
                }
                return Ok((last, offset));
            }
        }
    }
}

/// Reads the next record into `payload`, verifying its header and CRC.
///
/// Returns `(lsn, len, checksum)` and leaves the bytes in `payload[..len]`;
/// `None` means a clean end of file (or a torn tail, which the caller checks
/// with file length). The checksum comes back so a one-pass caller can re-derive
/// the record header bytes for hashing without recomputing the CRC.
fn read_next_record_into<R: Read>(
    file: &mut R,
    path: &Path,
    max_record_bytes: u64,
    previous: Option<Lsn>,
    payload: &mut Vec<u8>,
) -> Result<Option<(Lsn, u32, u32)>, StoreError> {
    let mut header = [0_u8; RECORD_HEADER_LEN as usize];
    if !read_exact_optional(file, &mut header, path)? {
        return Ok(None);
    }

    if header[0..4] != RECORD_MAGIC {
        return Err(StoreError::InvalidRecord {
            path: path.to_path_buf(),
            reason: "bad record magic",
        });
    }
    if header[4] != FORMAT_VERSION {
        return Err(StoreError::InvalidRecord {
            path: path.to_path_buf(),
            reason: "unsupported record version",
        });
    }
    if header[5] != 0 || header[6..8] != [0, 0] {
        return Err(StoreError::InvalidRecord {
            path: path.to_path_buf(),
            reason: "non-zero record flags/reserved bytes",
        });
    }
    if header[20..24] != [0, 0, 0, 0] || header[28..32] != [0, 0, 0, 0] {
        return Err(StoreError::InvalidRecord {
            path: path.to_path_buf(),
            reason: "non-zero record header reserved bytes",
        });
    }

    let lsn = Lsn::new(u64::from_le_bytes(
        header[8..16].try_into().expect("8 bytes"),
    ));
    if let Some(previous) = previous {
        if lsn <= previous {
            return Err(StoreError::NonMonotonicLsn {
                path: path.to_path_buf(),
                expected_after: previous,
                actual: lsn,
            });
        }
    }

    let len = u32::from_le_bytes(header[16..20].try_into().expect("4 bytes"));
    let len_u64 = u64::from(len);
    if len_u64 > max_record_bytes {
        return Err(StoreError::RecordTooLarge {
            path: path.to_path_buf(),
            len: len_u64,
            max: max_record_bytes,
        });
    }
    let expected_crc = u32::from_le_bytes(header[24..28].try_into().expect("4 bytes"));

    let payload_len = usize::try_from(len_u64).map_err(|_| StoreError::RecordTooLarge {
        path: path.to_path_buf(),
        len: len_u64,
        max: max_record_bytes,
    })?;
    payload.clear();
    payload.resize(payload_len, 0);
    if !read_exact_optional(file, payload, path)? {
        return Ok(None);
    }

    let actual_crc = record_crc(lsn.get(), len, payload);
    if actual_crc != expected_crc {
        return Err(StoreError::CrcMismatch {
            path: path.to_path_buf(),
            lsn,
        });
    }

    Ok(Some((lsn, len, expected_crc)))
}

fn read_exact_optional<R: Read>(
    file: &mut R,
    buffer: &mut [u8],
    path: &Path,
) -> Result<bool, StoreError> {
    match file.read_exact(buffer) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(io_error(path, e)),
    }
}

fn segment_header_bytes(zone: ZoneId, first: Lsn) -> [u8; SEGMENT_HEADER_LEN as usize] {
    let mut header = [0_u8; SEGMENT_HEADER_LEN as usize];
    header[0..4].copy_from_slice(&SEGMENT_MAGIC);
    header[4] = FORMAT_VERSION;
    header[8..16].copy_from_slice(&zone.get().to_le_bytes());
    header[16..24].copy_from_slice(&first.get().to_le_bytes());
    let checksum = crc32(&header[..28]);
    header[28..32].copy_from_slice(&checksum.to_le_bytes());
    header
}

fn record_header_bytes(lsn: Lsn, len: u32, checksum: u32) -> [u8; RECORD_HEADER_LEN as usize] {
    let mut header = [0_u8; RECORD_HEADER_LEN as usize];
    header[0..4].copy_from_slice(&RECORD_MAGIC);
    header[4] = FORMAT_VERSION;
    header[8..16].copy_from_slice(&lsn.get().to_le_bytes());
    header[16..20].copy_from_slice(&len.to_le_bytes());
    header[24..28].copy_from_slice(&checksum.to_le_bytes());
    header
}

fn make_sync_target(file: &File, path: &Path) -> Result<SyncTarget, StoreError> {
    Ok(SyncTarget {
        file: file.try_clone().map_err(|e| io_error(path, e))?,
        path: path.to_path_buf(),
    })
}

fn new_sync_target(file: &File, path: &Path) -> Result<Arc<Mutex<SyncTarget>>, StoreError> {
    Ok(Arc::new(Mutex::new(make_sync_target(file, path)?)))
}

fn io_error(path: &Path, source: io::Error) -> StoreError {
    StoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}
/// One zone's cold-start result: its id plus the manifest proven from disk.
#[derive(Debug)]
pub struct ColdZone {
    pub zone: ZoneId,
    pub meta: SnapshotMeta,
}

/// How many workers [`cold_open_zones`] will actually use.
///
/// `requested == 0` means `min(zones, cores)`; anything else is still capped by
/// the zone count, because more workers than zones cannot shorten the wall time.
pub fn cold_open_threads(zones: usize, requested: usize) -> usize {
    let cap = if requested == 0 {
        thread::available_parallelism().map_or(1, |n| n.get())
    } else {
        requested
    };
    cap.min(zones.max(1)).max(1)
}

/// Prove every zone from disk in parallel: `open` + [`JournalReader::cold_manifest`].
///
/// This is the engine-side counterpart of what `zone_replay_bench` does for
/// replay: a shared work queue plus a fixed pool of
/// `cold_open_threads(zones, threads)` workers, instead of one thread per zone
/// (which thrashes once zones outnumber cores). Duplicate zone ids collapse,
/// results come back sorted by zone id, and on failure the lowest zone id wins,
/// so a broken zone reports the same error on every run regardless of timing.
pub fn cold_open_zones(
    root: impl AsRef<Path>,
    zones: &[ZoneId],
    options: JournalOptions,
    threads: usize,
) -> Result<Vec<ColdZone>, StoreError> {
    if zones.is_empty() {
        return Ok(Vec::new());
    }
    let root = root.as_ref();
    let mut order: Vec<ZoneId> = zones.to_vec();
    order.sort_unstable();
    order.dedup();

    let workers = cold_open_threads(order.len(), threads);
    let cursor = AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<Result<ColdZone, StoreError>>>> =
        (0..order.len()).map(|_| Mutex::new(None)).collect();

    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = cursor.fetch_add(1, Ordering::Relaxed);
                if index >= order.len() {
                    break;
                }
                let zone = order[index];
                let outcome = JournalReader::open(root, zone, options)
                    .and_then(|reader| reader.cold_manifest())
                    .map(|meta| ColdZone { zone, meta });
                *slots[index].lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
            });
        }
    });

    let mut cold = Vec::with_capacity(order.len());
    for slot in slots {
        match slot.into_inner().unwrap_or_else(PoisonError::into_inner) {
            Some(Ok(zone)) => cold.push(zone),
            Some(Err(error)) => return Err(error),
            None => unreachable!("every zone slot is filled before the scope exits"),
        }
    }
    Ok(cold)
}
