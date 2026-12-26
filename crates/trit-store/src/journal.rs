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

mod disk;
mod files;
mod reader;
mod segment;
mod types;

use self::disk::*;
use self::files::*;
pub use self::files::{cold_open_threads, cold_open_zones, zone_directory, ColdZone};
pub(crate) use self::segment::JournalSyncHandle;
pub use self::segment::SegmentJournal;
use self::segment::*;
use self::types::*;
pub use self::types::{
    AppendResult, JournalGcPlan, JournalGcReport, JournalOptions, JournalReader, JournalStore,
    JournalUsage, Record, Replayed, SyncPolicy,
};
