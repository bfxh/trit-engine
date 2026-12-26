//! `SegmentJournal`, sync handles and journal store impls.
//!
//! Split out of `journal.rs` in round 107; same code, own module.

use super::*;

#[derive(Debug)]
pub struct SegmentJournal {
    pub(super) root: PathBuf,
    pub(super) zone: ZoneId,
    pub(super) options: JournalOptions,
    pub(super) current: File,
    pub(super) current_path: PathBuf,
    pub(super) current_first_lsn: Lsn,
    pub(super) current_len: u64,
    pub(super) next_lsn: Lsn,
    pub(super) sync_target: Arc<Mutex<SyncTarget>>,
    pub(super) _lock: ZoneLock,
}

#[derive(Debug)]
pub(super) struct SyncTarget {
    pub(super) file: File,
    pub(super) path: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct JournalSyncHandle {
    pub(super) target: Arc<Mutex<SyncTarget>>,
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

    pub(super) fn roll(&mut self, first_lsn: Lsn) -> Result<(), StoreError> {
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
