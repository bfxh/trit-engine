use std::error::Error;
use std::fmt;
use std::io;
use std::path::PathBuf;

use trit_kernel::ZoneId;

use crate::{Lsn, SnapshotId};

#[derive(Debug)]
pub enum StoreError {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    InvalidOptions(&'static str),
    InvalidHeader {
        path: PathBuf,
        reason: &'static str,
    },
    InvalidRecord {
        path: PathBuf,
        reason: &'static str,
    },
    RecordTooLarge {
        path: PathBuf,
        len: u64,
        max: u64,
    },
    CrcMismatch {
        path: PathBuf,
        lsn: Lsn,
    },
    NonMonotonicLsn {
        path: PathBuf,
        expected_after: Lsn,
        actual: Lsn,
    },
    EmptyBatch,
    BatchTooLarge {
        len: u64,
        max: u64,
    },
    LsnOverflow,
    SnapshotIdOverflow,
    CoordinatorClosed,
    SyncInjected,
    ThreadSpawn(io::Error),
    ZoneLocked {
        path: PathBuf,
    },
    SnapshotTooLarge {
        len: u64,
        max: u64,
    },
    InvalidSnapshot {
        path: PathBuf,
        reason: &'static str,
    },
    InvalidManifest(&'static str),
    InvalidGcPlan(&'static str),
    SnapshotNotFound(SnapshotId),
    /// The newest snapshot claims a journal state that is not on disk.
    SnapshotAheadOfJournal {
        snapshot: Lsn,
        journal: Lsn,
    },
    ZoneMismatch {
        expected: ZoneId,
        actual: ZoneId,
    },
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "I/O error at {}: {source}", path.display()),
            Self::InvalidOptions(reason) => write!(f, "invalid journal options: {reason}"),
            Self::InvalidHeader { path, reason } => {
                write!(f, "invalid segment header at {}: {reason}", path.display())
            }
            Self::InvalidRecord { path, reason } => {
                write!(f, "invalid record at {}: {reason}", path.display())
            }
            Self::RecordTooLarge { path, len, max } => write!(
                f,
                "record at {} is {len} bytes, above max {max}",
                path.display()
            ),
            Self::CrcMismatch { path, lsn } => {
                write!(f, "CRC mismatch at {} for {lsn}", path.display())
            }
            Self::NonMonotonicLsn {
                path,
                expected_after,
                actual,
            } => write!(
                f,
                "non-monotonic LSN at {}: {actual} after {expected_after}",
                path.display()
            ),
            Self::EmptyBatch => write!(f, "journal batch is empty"),
            Self::BatchTooLarge { len, max } => {
                write!(f, "journal batch is {len} bytes, above max {max}")
            }
            Self::LsnOverflow => write!(f, "LSN space exhausted"),
            Self::SnapshotIdOverflow => write!(f, "snapshot id space exhausted"),
            Self::CoordinatorClosed => write!(f, "commit coordinator is closed"),
            Self::SyncInjected => write!(f, "commit sync failure injected by test hook"),
            Self::ThreadSpawn(source) => write!(f, "failed to spawn thread: {source}"),
            Self::ZoneLocked { path } => {
                write!(
                    f,
                    "zone is already owned by another writer: {}",
                    path.display()
                )
            }
            Self::SnapshotTooLarge { len, max } => {
                write!(f, "snapshot is {len} bytes, above max {max}")
            }
            Self::InvalidSnapshot { path, reason } => {
                write!(f, "invalid snapshot at {}: {reason}", path.display())
            }
            Self::InvalidManifest(reason) => write!(f, "invalid snapshot manifest: {reason}"),
            Self::InvalidGcPlan(reason) => write!(f, "invalid GC plan: {reason}"),
            Self::SnapshotNotFound(id) => write!(f, "snapshot not found: {id}"),
            Self::SnapshotAheadOfJournal { snapshot, journal } => write!(
                f,
                "snapshot durable LSN {snapshot} is ahead of journal {journal}"
            ),
            Self::ZoneMismatch { expected, actual } => {
                write!(f, "zone mismatch: expected {expected}, got {actual}")
            }
        }
    }
}

impl Error for StoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::ThreadSpawn(source) => Some(source),
            _ => None,
        }
    }
}
