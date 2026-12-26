//! `JournalReader` impl.
//!
//! Split out of `journal.rs` in round 107; same code, own module.

use super::*;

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
