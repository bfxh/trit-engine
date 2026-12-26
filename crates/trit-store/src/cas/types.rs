//! CAS constants, chunk refs, manifest, GC records and path helpers.
//!
//! Split out of `cas.rs` in round 107; same code, own module.

use super::*;

pub(super) const MANIFEST_MAGIC: [u8; 4] = *b"TRCM";

pub(super) const MANIFEST_VERSION_V1: u8 = 1;

pub(super) const MANIFEST_VERSION_V2: u8 = 2;

pub(super) const MANIFEST_HEADER_LEN: usize = 64;

pub(super) const CHUNK_ENTRY_LEN: usize = 36;

pub(super) const SEGMENT_ENTRY_V1_LEN: usize = 24;

pub(super) const SEGMENT_ENTRY_V2_LEN: usize = 28;

pub(super) const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;

pub(super) const DEFAULT_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug)]
pub(super) struct ChunkRef {
    pub(super) hash: ContentHash,
    pub(super) len: u32,
}

pub(super) struct Manifest {
    pub(super) meta: SnapshotMeta,
    pub(super) chunks: Vec<ChunkRef>,
    pub(super) total_len: u64,
}

/// Result of a chunk/manifest garbage-collection pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    pub manifests_removed: usize,
    pub chunks_removed: usize,
    pub bytes_removed: u64,
}

/// A dry-run GC decision. Applying it performs only the deletions listed here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcPlan {
    pub manifests: Vec<SnapshotId>,
    pub chunks: Vec<ContentHash>,
    pub bytes_removed: u64,
    /// Durable LSN of the newest manifest that survives this plan. Zero means
    /// the plan was produced by a chunk-only scan with no snapshot context.
    pub retained_durable_lsn: Lsn,
}

impl Default for GcPlan {
    fn default() -> Self {
        Self {
            manifests: Vec::new(),
            chunks: Vec::new(),
            bytes_removed: 0,
            retained_durable_lsn: Lsn::ZERO,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn manifest_header(
    zone: ZoneId,
    id: SnapshotId,
    total_len: u64,
    chunk_count: usize,
    segment_count: usize,
    chunk_bytes: usize,
    durable_lsn: Lsn,
    body: &[u8],
) -> [u8; MANIFEST_HEADER_LEN] {
    let mut header = [0_u8; MANIFEST_HEADER_LEN];
    header[0..4].copy_from_slice(&MANIFEST_MAGIC);
    header[4] = MANIFEST_VERSION_V2;
    header[8..16].copy_from_slice(&zone.get().to_le_bytes());
    header[16..24].copy_from_slice(&id.get().to_le_bytes());
    header[24..32].copy_from_slice(&total_len.to_le_bytes());
    header[32..36].copy_from_slice(&(chunk_count as u32).to_le_bytes());
    header[36..40].copy_from_slice(&(segment_count as u32).to_le_bytes());
    header[40..44].copy_from_slice(&(chunk_bytes as u32).to_le_bytes());
    header[48..56].copy_from_slice(&durable_lsn.get().to_le_bytes());
    let checksum = crc32_parts(&[&header[..56], body]);
    header[56..60].copy_from_slice(&checksum.to_le_bytes());
    header
}

pub(super) fn zone_from_path(path: &Path) -> Option<ZoneId> {
    let zone_dir = path.parent()?.file_name()?.to_str()?;
    let value = zone_dir.strip_prefix("zone-")?.parse::<u64>().ok()?;
    Some(ZoneId::new(value))
}

pub(super) fn id_from_path(path: &Path) -> Option<SnapshotId> {
    path.file_stem()?
        .to_str()?
        .parse::<u64>()
        .ok()
        .map(SnapshotId::new)
}
