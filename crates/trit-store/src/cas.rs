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

const MANIFEST_MAGIC: [u8; 4] = *b"TRCM";
const MANIFEST_VERSION_V1: u8 = 1;
const MANIFEST_VERSION_V2: u8 = 2;
const MANIFEST_HEADER_LEN: usize = 64;
const CHUNK_ENTRY_LEN: usize = 36;
const SEGMENT_ENTRY_V1_LEN: usize = 24;
const SEGMENT_ENTRY_V2_LEN: usize = 28;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
const DEFAULT_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug)]
struct ChunkRef {
    hash: ContentHash,
    len: u32,
}

struct Manifest {
    meta: SnapshotMeta,
    chunks: Vec<ChunkRef>,
    total_len: u64,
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

pub struct CasSnapshotStore {
    root: PathBuf,
    max_bytes: u64,
    chunk_bytes: usize,
}

impl CasSnapshotStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::with_options(root, 1024 * 1024 * 1024, DEFAULT_CHUNK_BYTES)
    }

    pub fn with_options(
        root: impl AsRef<Path>,
        max_bytes: u64,
        chunk_bytes: usize,
    ) -> Result<Self, StoreError> {
        if max_bytes == 0 {
            return Err(StoreError::InvalidOptions("snapshot max_bytes must be > 0"));
        }
        if chunk_bytes == 0 {
            return Err(StoreError::InvalidOptions("chunk_bytes must be > 0"));
        }
        if chunk_bytes > u32::MAX as usize {
            return Err(StoreError::InvalidOptions("chunk_bytes must fit in u32"));
        }
        let root = root.as_ref().join("cas");
        for directory in [root.join("chunks"), root.join("manifests")] {
            fs::create_dir_all(&directory).map_err(|source| StoreError::Io {
                path: directory,
                source,
            })?;
        }
        Ok(Self {
            root,
            max_bytes,
            chunk_bytes,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn chunk_path(&self, hash: ContentHash) -> PathBuf {
        let hex = hash.to_hex();
        self.root
            .join("chunks")
            .join(&hex[..2])
            .join(format!("{hex}.chunk"))
    }

    fn zone_root(&self, zone: ZoneId) -> PathBuf {
        self.root
            .join("manifests")
            .join(format!("zone-{}", zone.get()))
    }

    fn candidate_path(&self, zone: ZoneId, id: SnapshotId) -> PathBuf {
        self.zone_root(zone)
            .join(format!("{:020}.snapman", id.get()))
    }

    fn next_id(&self) -> Result<SnapshotId, StoreError> {
        let manifests = self.root.join("manifests");
        let mut max = 0_u64;
        let entries = fs::read_dir(&manifests).map_err(|source| StoreError::Io {
            path: manifests.clone(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| StoreError::Io {
                path: manifests.clone(),
                source,
            })?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.starts_with("zone-") {
                continue;
            }
            let zone_dir = entry.path();
            let entries = fs::read_dir(&zone_dir).map_err(|source| StoreError::Io {
                path: zone_dir.clone(),
                source,
            })?;
            for file in entries {
                let file = file.map_err(|source| StoreError::Io {
                    path: zone_dir.clone(),
                    source,
                })?;
                let path = file.path();
                if path.extension().is_none_or(|ext| ext != "snapman") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                if let Ok(id) = stem.parse::<u64>() {
                    max = max.max(id);
                }
            }
        }
        max.checked_add(1)
            .map(SnapshotId::new)
            .ok_or(StoreError::SnapshotIdOverflow)
    }

    fn find_path(&self, id: SnapshotId) -> Result<Option<PathBuf>, StoreError> {
        let manifests = self.root.join("manifests");
        let entries = fs::read_dir(&manifests).map_err(|source| StoreError::Io {
            path: manifests.clone(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| StoreError::Io {
                path: manifests.clone(),
                source,
            })?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.starts_with("zone-") {
                continue;
            }
            let path = entry.path().join(format!("{:020}.snapman", id.get()));
            if path.exists() {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    fn ensure_chunk(&self, bytes: &[u8], hash: ContentHash) -> Result<(), StoreError> {
        let path = self.chunk_path(hash);
        if path.exists() {
            return self.verify_chunk(&path, hash, bytes.len());
        }
        let parent = path.parent().expect("chunk path has parent");
        fs::create_dir_all(parent).map_err(|source| StoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let temp = parent.join(format!(
            ".{}.{}.{}.tmp",
            hash.to_hex(),
            std::process::id(),
            stamp
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|source| StoreError::Io {
                path: temp.clone(),
                source,
            })?;
        if let Err(source) = file.write_all(bytes).and_then(|()| file.sync_data()) {
            let _ = fs::remove_file(&temp);
            return Err(StoreError::Io { path: temp, source });
        }
        drop(file);

        match fs::rename(&temp, &path) {
            Ok(()) => Ok(()),
            Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&temp);
                self.verify_chunk(&path, hash, bytes.len())
            }
            Err(source) => {
                let _ = fs::remove_file(&temp);
                Err(StoreError::Io { path, source })
            }
        }
    }

    fn verify_chunk(
        &self,
        path: &Path,
        hash: ContentHash,
        expected_len: usize,
    ) -> Result<(), StoreError> {
        let metadata = fs::metadata(path).map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if metadata.len() != expected_len as u64 {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "chunk length mismatch",
            });
        }
        let bytes = fs::read(path).map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if ContentHash::of(&bytes) != hash {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "chunk content hash mismatch",
            });
        }
        Ok(())
    }

    pub fn put_with_meta(
        &mut self,
        zone: ZoneId,
        bytes: Vec<u8>,
        meta: SnapshotMeta,
    ) -> Result<SnapshotId, StoreError> {
        meta.validate()?;
        if bytes.len() as u64 > self.max_bytes {
            return Err(StoreError::SnapshotTooLarge {
                len: bytes.len() as u64,
                max: self.max_bytes,
            });
        }

        let mut chunks = Vec::new();
        for chunk in bytes.chunks(self.chunk_bytes) {
            let hash = ContentHash::of(chunk);
            self.ensure_chunk(chunk, hash)?;
            chunks.push(ChunkRef {
                hash,
                len: chunk.len() as u32,
            });
        }
        let total_len = bytes.len() as u64;
        let chunk_count = u32::try_from(chunks.len())
            .map_err(|_| StoreError::InvalidManifest("too many snapshot chunks"))?;
        let segment_count = u32::try_from(meta.segments.len())
            .map_err(|_| StoreError::InvalidManifest("too many journal segments"))?;
        let body = self.manifest_body(&chunks, &meta.segments);
        if body.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(StoreError::InvalidManifest(
                "snapshot manifest is too large",
            ));
        }
        let mut id = self.next_id()?;

        loop {
            let zone_root = self.zone_root(zone);
            fs::create_dir_all(&zone_root).map_err(|source| StoreError::Io {
                path: zone_root.clone(),
                source,
            })?;
            let final_path = self.candidate_path(zone, id);
            if final_path.exists() {
                id = self.next_id()?;
                continue;
            }
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let temp = zone_root.join(format!(
                ".{:020}.{}.{}.tmp",
                id.get(),
                std::process::id(),
                stamp
            ));
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(|source| StoreError::Io {
                    path: temp.clone(),
                    source,
                })?;
            let header = manifest_header(
                zone,
                id,
                total_len,
                chunk_count as usize,
                segment_count as usize,
                self.chunk_bytes,
                meta.durable_lsn,
                &body,
            );
            let result = file
                .write_all(&header)
                .and_then(|()| file.write_all(&body))
                .and_then(|()| file.sync_data());
            if let Err(source) = result {
                let _ = fs::remove_file(&temp);
                return Err(StoreError::Io { path: temp, source });
            }
            drop(file);

            if final_path.exists() {
                let _ = fs::remove_file(&temp);
                id = self.next_id()?;
                continue;
            }
            match fs::rename(&temp, &final_path) {
                Ok(()) => return Ok(id),
                Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {
                    let _ = fs::remove_file(&temp);
                    id = self.next_id()?;
                }
                Err(source) => {
                    let _ = fs::remove_file(&temp);
                    return Err(StoreError::Io {
                        path: final_path,
                        source,
                    });
                }
            }
        }
    }

    fn manifest_body(&self, chunks: &[ChunkRef], segments: &[SegmentSpan]) -> Vec<u8> {
        let mut body = Vec::with_capacity(
            chunks
                .len()
                .saturating_mul(CHUNK_ENTRY_LEN)
                .saturating_add(segments.len().saturating_mul(SEGMENT_ENTRY_V2_LEN)),
        );
        for chunk in chunks {
            body.extend_from_slice(chunk.hash.as_bytes());
            body.extend_from_slice(&chunk.len.to_le_bytes());
        }
        for span in segments {
            body.extend_from_slice(&span.first_lsn.get().to_le_bytes());
            body.extend_from_slice(&span.last_lsn.get().to_le_bytes());
            body.extend_from_slice(&span.file_len.to_le_bytes());
            body.extend_from_slice(&span.prefix_crc32.to_le_bytes());
        }
        body
    }

    fn read_manifest_path(&self, path: &Path) -> Result<Manifest, StoreError> {
        let data = fs::read(path).map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if data.len() < MANIFEST_HEADER_LEN {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "truncated snapshot manifest",
            });
        }
        let header = &data[..MANIFEST_HEADER_LEN];
        let body = &data[MANIFEST_HEADER_LEN..];
        if header[0..4] != MANIFEST_MAGIC {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "bad snapshot manifest magic",
            });
        }
        if header[4] != MANIFEST_VERSION_V1 && header[4] != MANIFEST_VERSION_V2 {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "unsupported snapshot manifest version",
            });
        }
        let segment_entry_len = if header[4] == MANIFEST_VERSION_V1 {
            SEGMENT_ENTRY_V1_LEN
        } else {
            SEGMENT_ENTRY_V2_LEN
        };
        if header[5..8] != [0, 0, 0]
            || header[44..48] != [0, 0, 0, 0]
            || header[60..64] != [0, 0, 0, 0]
        {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "non-zero reserved bytes in snapshot manifest",
            });
        }

        let zone = zone_from_path(path).ok_or_else(|| StoreError::InvalidSnapshot {
            path: path.to_path_buf(),
            reason: "snapshot manifest path is not inside a zone directory",
        })?;
        let stored_zone = u64::from_le_bytes(header[8..16].try_into().expect("8 bytes"));
        let stored_id = u64::from_le_bytes(header[16..24].try_into().expect("8 bytes"));
        let path_id = id_from_path(path).ok_or_else(|| StoreError::InvalidSnapshot {
            path: path.to_path_buf(),
            reason: "snapshot manifest filename is not a snapshot id",
        })?;
        let total_len = u64::from_le_bytes(header[24..32].try_into().expect("8 bytes"));
        let chunk_count = u32::from_le_bytes(header[32..36].try_into().expect("4 bytes")) as usize;
        let segment_count =
            u32::from_le_bytes(header[36..40].try_into().expect("4 bytes")) as usize;
        let chunk_bytes = u32::from_le_bytes(header[40..44].try_into().expect("4 bytes"));
        let durable = u64::from_le_bytes(header[48..56].try_into().expect("8 bytes"));
        if stored_zone != zone.get() {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest zone does not match its path",
            });
        }
        if stored_id != path_id.get() {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest id does not match its path",
            });
        }
        if total_len > self.max_bytes {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest length exceeds configured limit",
            });
        }
        if chunk_bytes == 0 {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest chunk size is zero",
            });
        }

        let expected_body = chunk_count
            .checked_mul(CHUNK_ENTRY_LEN)
            .and_then(|len| len.checked_add(segment_count.checked_mul(segment_entry_len)?))
            .ok_or(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest body overflows",
            })?;
        if body.len() != expected_body || body.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest body length is invalid",
            });
        }
        let expected_crc = crc32_parts(&[&header[..56], body]);
        let actual_crc = u32::from_le_bytes(header[56..60].try_into().expect("4 bytes"));
        if expected_crc != actual_crc {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot manifest CRC mismatch",
            });
        }

        let (chunk_slices, _) =
            body[..chunk_count * CHUNK_ENTRY_LEN].as_chunks::<CHUNK_ENTRY_LEN>();
        let mut chunks = Vec::with_capacity(chunk_count);
        let mut measured = 0_u64;
        for entry in chunk_slices {
            let hash = ContentHash::from_bytes(entry[0..32].try_into().expect("32 bytes"));
            let len = u32::from_le_bytes(entry[32..36].try_into().expect("4 bytes"));
            measured = measured
                .checked_add(u64::from(len))
                .ok_or(StoreError::InvalidSnapshot {
                    path: path.to_path_buf(),
                    reason: "snapshot chunk lengths overflow",
                })?;
            if len as usize > chunk_bytes as usize {
                return Err(StoreError::InvalidSnapshot {
                    path: path.to_path_buf(),
                    reason: "snapshot chunk exceeds declared chunk size",
                });
            }
            chunks.push(ChunkRef { hash, len });
        }
        if measured != total_len {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot chunk lengths do not sum to total length",
            });
        }

        let segment_start = chunk_count * CHUNK_ENTRY_LEN;
        let mut segments = Vec::with_capacity(segment_count);
        for index in 0..segment_count {
            let start = segment_start + index * segment_entry_len;
            let entry = &body[start..start + segment_entry_len];
            let first_lsn = u64::from_le_bytes(entry[0..8].try_into().expect("8 bytes"));
            let last_lsn = u64::from_le_bytes(entry[8..16].try_into().expect("8 bytes"));
            let file_len = u64::from_le_bytes(entry[16..24].try_into().expect("8 bytes"));
            let prefix_crc32 = if segment_entry_len == SEGMENT_ENTRY_V2_LEN {
                u32::from_le_bytes(entry[24..28].try_into().expect("4 bytes"))
            } else {
                0
            };
            segments.push(SegmentSpan {
                first_lsn: Lsn::new(first_lsn),
                last_lsn: Lsn::new(last_lsn),
                file_len,
                prefix_crc32,
                prefix_crc_valid: segment_entry_len == SEGMENT_ENTRY_V2_LEN,
            });
        }
        let meta = SnapshotMeta::new(Lsn::new(durable), segments);
        meta.validate().map_err(|_| StoreError::InvalidSnapshot {
            path: path.to_path_buf(),
            reason: "snapshot manifest metadata is invalid",
        })?;

        Ok(Manifest {
            meta,
            chunks,
            total_len,
        })
    }

    pub fn get_with_meta(&self, id: SnapshotId) -> Result<Snapshot, StoreError> {
        let path = self
            .find_path(id)?
            .ok_or(StoreError::SnapshotNotFound(id))?;
        let manifest = self.read_manifest_path(&path)?;
        self.decode_manifest(&path, &manifest)
    }

    fn decode_manifest(&self, path: &Path, manifest: &Manifest) -> Result<Snapshot, StoreError> {
        let capacity =
            usize::try_from(manifest.total_len).map_err(|_| StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot is too large for this platform",
            })?;
        let mut payload = Vec::with_capacity(capacity);
        for chunk in &manifest.chunks {
            let chunk_path = self.chunk_path(chunk.hash);
            let bytes = fs::read(&chunk_path).map_err(|source| StoreError::Io {
                path: chunk_path.clone(),
                source,
            })?;
            if bytes.len() != chunk.len as usize {
                return Err(StoreError::InvalidSnapshot {
                    path: chunk_path,
                    reason: "chunk length mismatch",
                });
            }
            if ContentHash::of(&bytes) != chunk.hash {
                return Err(StoreError::InvalidSnapshot {
                    path: chunk_path,
                    reason: "chunk content hash mismatch",
                });
            }
            payload.extend_from_slice(&bytes);
        }
        if payload.len() as u64 != manifest.total_len {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "reconstructed snapshot length mismatch",
            });
        }
        Ok(Snapshot {
            meta: manifest.meta.clone(),
            payload: Arc::new(payload),
        })
    }

    /// Read the manifest metadata of one snapshot without loading its payload.
    pub fn snapshot_meta(
        &self,
        zone: ZoneId,
        id: SnapshotId,
    ) -> Result<Option<SnapshotMeta>, StoreError> {
        let path = self.candidate_path(zone, id);
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(self.read_manifest_path(&path)?.meta))
    }

    pub fn list(&self, zone: ZoneId) -> Result<Vec<SnapshotId>, StoreError> {
        let root = self.zone_root(zone);
        if !root.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&root).map_err(|source| StoreError::Io {
            path: root.clone(),
            source,
        })?;
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| StoreError::Io {
                path: root.clone(),
                source,
            })?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "snapman") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if let Ok(id) = stem.parse::<u64>() {
                ids.push(SnapshotId::new(id));
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Dry-run: decide which old manifests in one zone and which now-unreferenced
    /// chunks would be deleted. Nothing is removed.
    pub fn gc_plan_zone(&self, zone: ZoneId, retain: usize) -> Result<GcPlan, StoreError> {
        if retain == 0 {
            return Err(StoreError::InvalidOptions(
                "snapshot GC must retain at least one manifest",
            ));
        }
        let ids = self.list(zone)?;
        let remove_count = ids.len().saturating_sub(retain);
        let manifests = ids[..remove_count].to_vec();
        let removed_paths: HashSet<PathBuf> = manifests
            .iter()
            .map(|id| self.candidate_path(zone, *id))
            .collect();
        let (chunks, bytes_removed) = self.plan_unreferenced_excluding(&removed_paths)?;
        let retained_durable_lsn = match ids.last() {
            Some(id) => self
                .snapshot_meta(zone, *id)?
                .map_or(Lsn::ZERO, |meta| meta.durable_lsn),
            None => Lsn::ZERO,
        };
        Ok(GcPlan {
            manifests,
            chunks,
            bytes_removed,
            retained_durable_lsn,
        })
    }

    /// Apply a dry-run plan produced by [`Self::gc_plan_zone`].
    pub fn apply_zone_plan(&mut self, zone: ZoneId, plan: &GcPlan) -> Result<GcReport, StoreError> {
        let mut report = GcReport::default();
        for id in &plan.manifests {
            let path = self.candidate_path(zone, *id);
            if path.exists() {
                fs::remove_file(&path).map_err(|source| StoreError::Io {
                    path: path.clone(),
                    source,
                })?;
                report.manifests_removed += 1;
            }
        }
        let chunk_report = self.apply_chunk_plan(&plan.chunks, plan.bytes_removed)?;
        report.chunks_removed = chunk_report.chunks_removed;
        report.bytes_removed = chunk_report.bytes_removed;
        Ok(report)
    }

    /// Delete old snapshots in one zone, then remove chunks no manifest refers to.
    pub fn gc_zone(&mut self, zone: ZoneId, retain: usize) -> Result<GcReport, StoreError> {
        let plan = self.gc_plan_zone(zone, retain)?;
        self.apply_zone_plan(zone, &plan)
    }

    /// Number of manifests that reference each live chunk. Every manifest is
    /// validated first; a corrupt manifest fails the whole count.
    pub fn chunk_reference_counts(&self) -> Result<HashMap<ContentHash, usize>, StoreError> {
        let mut counts = HashMap::new();
        for (_, manifest) in self.read_all_manifests()? {
            for chunk in manifest.chunks {
                *counts.entry(chunk.hash).or_insert(0) += 1;
            }
        }
        Ok(counts)
    }

    /// Dry-run: list every chunk not referenced by any valid manifest.
    pub fn plan_unreferenced_chunks(&self) -> Result<GcPlan, StoreError> {
        let (chunks, bytes_removed) = self.plan_unreferenced_excluding(&HashSet::new())?;
        Ok(GcPlan {
            manifests: Vec::new(),
            chunks,
            bytes_removed,
            retained_durable_lsn: Lsn::ZERO,
        })
    }

    /// Remove every chunk that is not referenced by a valid manifest.
    /// A corrupt manifest aborts the pass before any deletion.
    pub fn gc_unreferenced_chunks(&self) -> Result<GcReport, StoreError> {
        let plan = self.plan_unreferenced_chunks()?;
        self.apply_chunk_plan(&plan.chunks, plan.bytes_removed)
    }

    fn plan_unreferenced_excluding(
        &self,
        excluded_manifests: &HashSet<PathBuf>,
    ) -> Result<(Vec<ContentHash>, u64), StoreError> {
        let manifests = self.read_all_manifests()?;
        let mut counts: HashMap<ContentHash, usize> = HashMap::new();
        for (path, manifest) in manifests {
            if excluded_manifests.contains(&path) {
                continue;
            }
            for chunk in manifest.chunks {
                *counts.entry(chunk.hash).or_insert(0) += 1;
            }
        }

        let mut chunks = Vec::new();
        let mut bytes_removed = 0_u64;
        for (hash, _path, bytes) in self.list_chunk_files()? {
            if counts.get(&hash).is_some_and(|count| *count > 0) {
                continue;
            }
            chunks.push(hash);
            bytes_removed = bytes_removed.saturating_add(bytes);
        }
        Ok((chunks, bytes_removed))
    }

    fn apply_chunk_plan(
        &self,
        chunks: &[ContentHash],
        bytes_removed: u64,
    ) -> Result<GcReport, StoreError> {
        let mut report = GcReport::default();
        for hash in chunks {
            let path = self.chunk_path(*hash);
            if path.exists() {
                fs::remove_file(&path).map_err(|source| StoreError::Io {
                    path: path.clone(),
                    source,
                })?;
                report.chunks_removed += 1;
            }
        }
        report.bytes_removed = bytes_removed;
        Ok(report)
    }

    fn read_all_manifests(&self) -> Result<Vec<(PathBuf, Manifest)>, StoreError> {
        let manifests_root = self.root.join("manifests");
        if !manifests_root.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&manifests_root).map_err(|source| StoreError::Io {
            path: manifests_root.clone(),
            source,
        })?;
        let mut manifests = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| StoreError::Io {
                path: manifests_root.clone(),
                source,
            })?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.starts_with("zone-") {
                continue;
            }
            let entries = fs::read_dir(entry.path()).map_err(|source| StoreError::Io {
                path: entry.path(),
                source,
            })?;
            for file in entries {
                let file = file.map_err(|source| StoreError::Io {
                    path: entry.path(),
                    source,
                })?;
                let path = file.path();
                if path.extension().is_none_or(|ext| ext != "snapman") {
                    continue;
                }
                let manifest = self.read_manifest_path(&path)?;
                manifests.push((path, manifest));
            }
        }
        Ok(manifests)
    }

    fn list_chunk_files(&self) -> Result<Vec<(ContentHash, PathBuf, u64)>, StoreError> {
        let chunks_root = self.root.join("chunks");
        if !chunks_root.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&chunks_root).map_err(|source| StoreError::Io {
            path: chunks_root.clone(),
            source,
        })?;
        let mut chunks = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| StoreError::Io {
                path: chunks_root.clone(),
                source,
            })?;
            let directory = entry.path();
            if directory.extension().is_some() {
                continue;
            }
            let entries = fs::read_dir(&directory).map_err(|source| StoreError::Io {
                path: directory.clone(),
                source,
            })?;
            for file in entries {
                let file = file.map_err(|source| StoreError::Io {
                    path: directory.clone(),
                    source,
                })?;
                let path = file.path();
                if path.extension().is_none_or(|ext| ext != "chunk") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                let Ok(hash) = ContentHash::from_hex(stem) else {
                    continue;
                };
                let bytes = fs::metadata(&path)
                    .map(|metadata| metadata.len())
                    .unwrap_or(0);
                chunks.push((hash, path, bytes));
            }
        }
        Ok(chunks)
    }
}

impl SnapshotStore for CasSnapshotStore {
    fn put(&mut self, zone: ZoneId, bytes: Vec<u8>) -> Result<SnapshotId, StoreError> {
        self.put_with_meta(zone, bytes, SnapshotMeta::default())
    }

    fn get(&self, id: SnapshotId) -> Result<Arc<Vec<u8>>, StoreError> {
        self.get_with_meta(id).map(|snapshot| snapshot.payload)
    }

    fn list(&self, zone: ZoneId) -> Result<Vec<SnapshotId>, StoreError> {
        CasSnapshotStore::list(self, zone)
    }
}

#[allow(clippy::too_many_arguments)]
fn manifest_header(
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

fn zone_from_path(path: &Path) -> Option<ZoneId> {
    let zone_dir = path.parent()?.file_name()?.to_str()?;
    let value = zone_dir.strip_prefix("zone-")?.parse::<u64>().ok()?;
    Some(ZoneId::new(value))
}

fn id_from_path(path: &Path) -> Option<SnapshotId> {
    path.file_stem()?
        .to_str()?
        .parse::<u64>()
        .ok()
        .map(SnapshotId::new)
}
