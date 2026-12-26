//! Content-addressed snapshot chunks with a journal-pinned manifest.
//!
//! Layout:
//!
//! ```text
//! <root>/cas/chunks/<hash-prefix>/<hash>.chunk
//! <root>/cas/manifests/zone-<zone_id>/<snapshot_id:020>.snapman
//! ```
//!
//! Chunks are SHA-256 addressed and written atomically. A manifest is an
//! immutable snapshot descriptor: it pins `durable_lsn`, journal segment spans,
//! and the ordered list of chunk hashes/lengths that reconstruct the payload.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;

use crate::crc::crc32_parts;
use crate::hash::ContentHash;
use crate::snapshot::{SegmentSpan, Snapshot, SnapshotMeta};
use crate::{Lsn, SnapshotId, SnapshotStore, StoreError};

mod chunk;
mod gc;
mod read;
mod store;
mod types;

pub use self::store::CasSnapshotStore;
use self::types::*;
pub use self::types::{GcPlan, GcReport};
