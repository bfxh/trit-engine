//! Journal constants, options, records, traits, reader and GC/usage records.
//!
//! Split out of `journal.rs` in round 107; same code, own module.

use super::*;

pub(super) const SEGMENT_MAGIC: [u8; 4] = *b"TRJS";

pub(super) const RECORD_MAGIC: [u8; 4] = *b"TRJR";

pub(super) const FORMAT_VERSION: u8 = 1;

pub(super) const SEGMENT_HEADER_LEN: u64 = 32;

pub(super) const RECORD_HEADER_LEN: u64 = 32;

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
    pub(super) fn validate(self) -> Result<Self, StoreError> {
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
    pub(super) root: PathBuf,
    pub(super) zone: ZoneId,
    pub(super) options: JournalOptions,
    pub(super) _lock: ZoneLock,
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
