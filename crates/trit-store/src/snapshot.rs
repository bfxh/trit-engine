use std::sync::Arc;

use trit_kernel::ZoneId;

use crate::{Lsn, SnapshotId, StoreError};

/// One journal segment pinned by a snapshot manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentSpan {
    pub first_lsn: Lsn,
    pub last_lsn: Lsn,
    pub file_len: u64,
    /// CRC32 of the first `file_len` bytes of the segment.
    pub prefix_crc32: u32,
    /// False for legacy v1/v2 manifests that did not persist a prefix CRC.
    pub prefix_crc_valid: bool,
}

/// Snapshot recovery metadata: the durable point plus the journal files that
/// existed when the snapshot was taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotMeta {
    pub durable_lsn: Lsn,
    pub segments: Vec<SegmentSpan>,
}

impl Default for SnapshotMeta {
    fn default() -> Self {
        Self {
            durable_lsn: Lsn::ZERO,
            segments: Vec::new(),
        }
    }
}

impl SnapshotMeta {
    pub fn new(durable_lsn: Lsn, segments: Vec<SegmentSpan>) -> Self {
        Self {
            durable_lsn,
            segments,
        }
    }

    pub fn validate(&self) -> Result<(), StoreError> {
        let mut previous: Option<SegmentSpan> = None;
        for span in &self.segments {
            if span.last_lsn < span.first_lsn {
                return Err(StoreError::InvalidManifest(
                    "segment span last_lsn is below first_lsn",
                ));
            }
            if let Some(prev) = previous {
                if span.first_lsn <= prev.last_lsn {
                    return Err(StoreError::InvalidManifest(
                        "snapshot segments overlap or are out of order",
                    ));
                }
            }
            previous = Some(*span);
        }
        if self.durable_lsn != Lsn::ZERO {
            let covered = self.segments.iter().any(|span| {
                self.durable_lsn >= span.first_lsn && self.durable_lsn <= span.last_lsn
            });
            if !covered {
                return Err(StoreError::InvalidManifest(
                    "durable_lsn is not covered by the segment manifest",
                ));
            }
        }
        Ok(())
    }
}

/// Snapshot payload plus its recovery metadata.
///
/// `payload` is `Arc<Vec<u8>>` rather than `Arc<[u8]>` on purpose: `Arc::new`
/// takes over an existing allocation, while `Arc<[u8]>` cannot (it needs a
/// separate DST header) and therefore copies the whole payload into a fresh
/// allocation. On a 16 MiB snapshot that copy measured 57–65 ms on Linux
/// (see `docs/MULTI-ZONE-BENCH.md` §4.7). Deref keeps the read side identical.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub meta: SnapshotMeta,
    pub payload: Arc<Vec<u8>>,
}

/// Immutable world snapshot boundary.
///
/// A snapshot is content-addressed in the real implementation; this contract
/// only promises immutable bytes and a stable id. `FileSnapshotStore` also
/// exposes `put_with_meta` / `get_with_meta` for the journal-pinned envelope.
pub trait SnapshotStore {
    fn put(&mut self, zone: ZoneId, bytes: Vec<u8>) -> Result<SnapshotId, StoreError>;
    fn get(&self, id: SnapshotId) -> Result<Arc<Vec<u8>>, StoreError>;
    fn list(&self, zone: ZoneId) -> Result<Vec<SnapshotId>, StoreError>;
}
