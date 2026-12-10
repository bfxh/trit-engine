//! Immutable snapshot files with a CRC-protected header.
//!
//! Layout:
//!
//! ```text
//! <root>/snapshots/zone-<zone_id>/<snapshot_id:020>.snap
//! ```
//!
//! A snapshot is written to a temporary file, `sync_data`-ed, then renamed
//! into place. A torn or corrupt snapshot is never silently accepted.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;

use crate::crc::crc32_parts;
use crate::snapshot::{SegmentSpan, Snapshot, SnapshotMeta};
use crate::{Lsn, SnapshotId, SnapshotStore, StoreError};

const SNAPSHOT_MAGIC: [u8; 4] = *b"TRSP";
const FORMAT_VERSION_V1: u8 = 1;
const FORMAT_VERSION_V2: u8 = 2;
const FORMAT_VERSION_V3: u8 = 3;
const HEADER_V1_LEN: usize = 32;
const HEADER_V2_LEN: usize = 64;
const MANIFEST_ENTRY_V2_LEN: usize = 24;
const MANIFEST_ENTRY_V3_LEN: usize = 28;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;

pub struct FileSnapshotStore {
    root: PathBuf,
    max_bytes: u64,
}

impl FileSnapshotStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::with_limit(root, 1024 * 1024 * 1024)
    }

    pub fn with_limit(root: impl AsRef<Path>, max_bytes: u64) -> Result<Self, StoreError> {
        if max_bytes == 0 {
            return Err(StoreError::InvalidOptions("snapshot max_bytes must be > 0"));
        }
        let root = root.as_ref().join("snapshots");
        fs::create_dir_all(&root).map_err(|source| StoreError::Io {
            path: root.clone(),
            source,
        })?;
        Ok(Self { root, max_bytes })
    }

    pub fn snapshot_root(&self) -> &Path {
        &self.root
    }

    fn zone_root(&self, zone: ZoneId) -> PathBuf {
        self.root.join(format!("zone-{}", zone.get()))
    }

    fn candidate_path(&self, zone: ZoneId, id: SnapshotId) -> PathBuf {
        self.zone_root(zone).join(format!("{:020}.snap", id.get()))
    }

    fn next_id(&self) -> Result<SnapshotId, StoreError> {
        let mut max = 0_u64;
        let entries = fs::read_dir(&self.root).map_err(|source| StoreError::Io {
            path: self.root.clone(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| StoreError::Io {
                path: self.root.clone(),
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
                if path.extension().is_none_or(|ext| ext != "snap") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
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
        let entries = fs::read_dir(&self.root).map_err(|source| StoreError::Io {
            path: self.root.clone(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| StoreError::Io {
                path: self.root.clone(),
                source,
            })?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.starts_with("zone-") {
                continue;
            }
            let path = entry.path().join(format!("{:020}.snap", id.get()));
            if path.exists() {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }

    fn limit(&self) -> u64 {
        self.max_bytes.min(u32::MAX as u64)
    }

    pub fn put_with_meta(
        &mut self,
        zone: ZoneId,
        bytes: Vec<u8>,
        meta: SnapshotMeta,
    ) -> Result<SnapshotId, StoreError> {
        meta.validate()?;
        let len = bytes.len();
        let len_u32 = u32::try_from(len).map_err(|_| StoreError::SnapshotTooLarge {
            len: len as u64,
            max: self.limit(),
        })?;
        if len as u64 > self.max_bytes {
            return Err(StoreError::SnapshotTooLarge {
                len: len as u64,
                max: self.limit(),
            });
        }
        let manifest = manifest_bytes(&meta.segments)?;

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
            let temp_path = zone_root.join(format!(
                ".{:020}.{}.{}.tmp",
                id.get(),
                std::process::id(),
                stamp
            ));
            let mut file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
            {
                Ok(file) => file,
                Err(source) => {
                    return Err(StoreError::Io {
                        path: temp_path,
                        source,
                    });
                }
            };

            let header = header_v3(zone, id, len_u32, &meta, &manifest, &bytes);
            let result = file
                .write_all(&header)
                .and_then(|()| file.write_all(&manifest))
                .and_then(|()| file.write_all(&bytes))
                .and_then(|()| file.sync_data());
            if let Err(source) = result {
                let _ = fs::remove_file(&temp_path);
                return Err(StoreError::Io {
                    path: temp_path,
                    source,
                });
            }
            drop(file);

            if final_path.exists() {
                let _ = fs::remove_file(&temp_path);
                id = self.next_id()?;
                continue;
            }
            match fs::rename(&temp_path, &final_path) {
                Ok(()) => return Ok(id),
                Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {
                    let _ = fs::remove_file(&temp_path);
                    id = self.next_id()?;
                }
                Err(source) => {
                    let _ = fs::remove_file(&temp_path);
                    return Err(StoreError::Io {
                        path: final_path,
                        source,
                    });
                }
            }
        }
    }

    pub fn get_with_meta(&self, id: SnapshotId) -> Result<Snapshot, StoreError> {
        let path = self
            .find_path(id)?
            .ok_or(StoreError::SnapshotNotFound(id))?;
        let zone = zone_from_path(&path).ok_or_else(|| StoreError::InvalidSnapshot {
            path: path.clone(),
            reason: "snapshot path is not inside a zone directory",
        })?;

        let mut file = File::open(&path).map_err(|source| StoreError::Io {
            path: path.clone(),
            source,
        })?;
        let mut prefix = [0_u8; HEADER_V1_LEN];
        file.read_exact(&mut prefix)
            .map_err(|source| input_error(&path, source))?;
        if prefix[0..4] != SNAPSHOT_MAGIC {
            return Err(StoreError::InvalidSnapshot {
                path,
                reason: "bad snapshot magic",
            });
        }

        let version = prefix[4];
        if version == FORMAT_VERSION_V1 {
            return self.read_v1(&path, &prefix, zone, id);
        }
        if version != FORMAT_VERSION_V2 && version != FORMAT_VERSION_V3 {
            return Err(StoreError::InvalidSnapshot {
                path,
                reason: "unsupported snapshot version",
            });
        }
        let manifest_entry_len = if version == FORMAT_VERSION_V2 {
            MANIFEST_ENTRY_V2_LEN
        } else {
            MANIFEST_ENTRY_V3_LEN
        };

        let mut header = [0_u8; HEADER_V2_LEN];
        header[..HEADER_V1_LEN].copy_from_slice(&prefix);
        file.read_exact(&mut header[HEADER_V1_LEN..])
            .map_err(|source| input_error(&path, source))?;
        let stored_zone = u64::from_le_bytes(header[8..16].try_into().expect("8 bytes"));
        let stored_id = u64::from_le_bytes(header[16..24].try_into().expect("8 bytes"));
        let durable = u64::from_le_bytes(header[24..32].try_into().expect("8 bytes"));
        let stored_len = u32::from_le_bytes(header[32..36].try_into().expect("4 bytes"));
        let segment_count = u32::from_le_bytes(header[36..40].try_into().expect("4 bytes"));
        let manifest_len = u64::from_le_bytes(header[40..48].try_into().expect("8 bytes"));
        if stored_zone != zone.get() || stored_id != id.get() {
            return Err(StoreError::InvalidSnapshot {
                path,
                reason: "snapshot header identity does not match its path",
            });
        }
        if u64::from(stored_len) > self.max_bytes {
            return Err(StoreError::InvalidSnapshot {
                path,
                reason: "snapshot length exceeds configured limit",
            });
        }
        if manifest_len > MAX_MANIFEST_BYTES
            || manifest_len != u64::from(segment_count) * manifest_entry_len as u64
        {
            return Err(StoreError::InvalidSnapshot {
                path,
                reason: "snapshot manifest length is invalid",
            });
        }

        let mut manifest = vec![0_u8; manifest_len as usize];
        file.read_exact(&mut manifest)
            .map_err(|source| input_error(&path, source))?;
        let mut segments = Vec::with_capacity(segment_count as usize);
        for index in 0..segment_count as usize {
            let start = index * manifest_entry_len;
            let chunk = &manifest[start..start + manifest_entry_len];
            let first_lsn = u64::from_le_bytes(chunk[0..8].try_into().expect("8 bytes"));
            let last_lsn = u64::from_le_bytes(chunk[8..16].try_into().expect("8 bytes"));
            let file_len = u64::from_le_bytes(chunk[16..24].try_into().expect("8 bytes"));
            let prefix_crc32 = if manifest_entry_len == MANIFEST_ENTRY_V3_LEN {
                u32::from_le_bytes(chunk[24..28].try_into().expect("4 bytes"))
            } else {
                0
            };
            segments.push(SegmentSpan {
                first_lsn: Lsn::new(first_lsn),
                last_lsn: Lsn::new(last_lsn),
                file_len,
                prefix_crc32,
                prefix_crc_valid: manifest_entry_len == MANIFEST_ENTRY_V3_LEN,
            });
        }
        let meta = SnapshotMeta::new(Lsn::new(durable), segments);
        meta.validate().map_err(|_| StoreError::InvalidSnapshot {
            path: path.clone(),
            reason: "snapshot manifest is invalid",
        })?;

        // One `read_exact` on the whole payload, not a `read_to_end` loop: the
        // big read is ~15% faster than the chunked path even though it pays for
        // a zeroed buffer first (measured, see docs/MULTI-ZONE-BENCH.md §4.7).
        let mut payload = vec![0_u8; stored_len as usize];
        file.read_exact(&mut payload)
            .map_err(|source| input_error(&path, source))?;
        let expected = crc32_parts(&[&header[..56], &manifest, &payload]);
        let actual = u32::from_le_bytes(header[56..60].try_into().expect("4 bytes"));
        if expected != actual {
            return Err(StoreError::InvalidSnapshot {
                path,
                reason: "snapshot CRC mismatch",
            });
        }
        let expected_file_len = (HEADER_V2_LEN as u64)
            .saturating_add(manifest_len)
            .saturating_add(u64::from(stored_len));
        if file
            .metadata()
            .map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?
            .len()
            != expected_file_len
        {
            return Err(StoreError::InvalidSnapshot {
                path,
                reason: "snapshot has trailing bytes",
            });
        }

        Ok(Snapshot {
            meta,
            payload: Arc::new(payload),
        })
    }

    fn read_v1(
        &self,
        path: &Path,
        header: &[u8; HEADER_V1_LEN],
        zone: ZoneId,
        id: SnapshotId,
    ) -> Result<Snapshot, StoreError> {
        let stored_zone = u64::from_le_bytes(header[8..16].try_into().expect("8 bytes"));
        let stored_id = u64::from_le_bytes(header[16..24].try_into().expect("8 bytes"));
        let stored_len = u32::from_le_bytes(header[24..28].try_into().expect("4 bytes"));
        if stored_zone != zone.get() || stored_id != id.get() {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot header identity does not match its path",
            });
        }
        if u64::from(stored_len) > self.max_bytes {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot length exceeds configured limit",
            });
        }

        let mut file = File::open(path).map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let mut prefix = [0_u8; HEADER_V1_LEN];
        file.read_exact(&mut prefix)
            .map_err(|source| input_error(path, source))?;
        let mut payload = vec![0_u8; stored_len as usize];
        file.read_exact(&mut payload)
            .map_err(|source| input_error(path, source))?;
        let expected = crc32_parts(&[&header[..28], &payload]);
        let actual = u32::from_le_bytes(header[28..32].try_into().expect("4 bytes"));
        if expected != actual {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot CRC mismatch",
            });
        }
        let expected_file_len = (HEADER_V1_LEN as u64).saturating_add(u64::from(stored_len));
        let file_len = file
            .metadata()
            .map_err(|source| StoreError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .len();
        if file_len != expected_file_len {
            return Err(StoreError::InvalidSnapshot {
                path: path.to_path_buf(),
                reason: "snapshot has trailing bytes",
            });
        }

        Ok(Snapshot {
            meta: SnapshotMeta::default(),
            payload: Arc::new(payload),
        })
    }
}

impl SnapshotStore for FileSnapshotStore {
    fn put(&mut self, zone: ZoneId, bytes: Vec<u8>) -> Result<SnapshotId, StoreError> {
        self.put_with_meta(zone, bytes, SnapshotMeta::default())
    }

    fn get(&self, id: SnapshotId) -> Result<Arc<Vec<u8>>, StoreError> {
        self.get_with_meta(id).map(|snapshot| snapshot.payload)
    }

    fn list(&self, zone: ZoneId) -> Result<Vec<SnapshotId>, StoreError> {
        let zone_root = self.zone_root(zone);
        if !zone_root.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&zone_root).map_err(|source| StoreError::Io {
            path: zone_root.clone(),
            source,
        })?;
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| StoreError::Io {
                path: zone_root.clone(),
                source,
            })?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "snap") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Ok(id) = stem.parse::<u64>() {
                ids.push(SnapshotId::new(id));
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }
}

fn header_v3(
    zone: ZoneId,
    id: SnapshotId,
    len: u32,
    meta: &SnapshotMeta,
    manifest: &[u8],
    payload: &[u8],
) -> [u8; HEADER_V2_LEN] {
    let mut header = [0_u8; HEADER_V2_LEN];
    header[0..4].copy_from_slice(&SNAPSHOT_MAGIC);
    header[4] = FORMAT_VERSION_V3;
    header[8..16].copy_from_slice(&zone.get().to_le_bytes());
    header[16..24].copy_from_slice(&id.get().to_le_bytes());
    header[24..32].copy_from_slice(&meta.durable_lsn.get().to_le_bytes());
    header[32..36].copy_from_slice(&len.to_le_bytes());
    header[36..40].copy_from_slice(&(meta.segments.len() as u32).to_le_bytes());
    header[40..48].copy_from_slice(&(manifest.len() as u64).to_le_bytes());
    let checksum = crc32_parts(&[&header[..56], manifest, payload]);
    header[56..60].copy_from_slice(&checksum.to_le_bytes());
    header
}

fn manifest_bytes(segments: &[SegmentSpan]) -> Result<Vec<u8>, StoreError> {
    let count = u32::try_from(segments.len())
        .map_err(|_| StoreError::InvalidManifest("too many snapshot segments"))?;
    let len = (count as u64) * MANIFEST_ENTRY_V3_LEN as u64;
    if len > MAX_MANIFEST_BYTES {
        return Err(StoreError::InvalidManifest(
            "snapshot manifest is too large",
        ));
    }
    let mut bytes = Vec::with_capacity(len as usize);
    for span in segments {
        bytes.extend_from_slice(&span.first_lsn.get().to_le_bytes());
        bytes.extend_from_slice(&span.last_lsn.get().to_le_bytes());
        bytes.extend_from_slice(&span.file_len.to_le_bytes());
        bytes.extend_from_slice(&span.prefix_crc32.to_le_bytes());
    }
    Ok(bytes)
}

fn zone_from_path(path: &Path) -> Option<ZoneId> {
    let zone_dir = path.parent()?.file_name()?.to_str()?;
    let value = zone_dir.strip_prefix("zone-")?.parse::<u64>().ok()?;
    Some(ZoneId::new(value))
}

fn input_error(path: &Path, source: std::io::Error) -> StoreError {
    if source.kind() == std::io::ErrorKind::UnexpectedEof {
        StoreError::InvalidSnapshot {
            path: path.to_path_buf(),
            reason: "truncated snapshot",
        }
    } else {
        StoreError::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}
