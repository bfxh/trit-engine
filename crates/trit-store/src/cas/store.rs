//! `CasSnapshotStore` and its constructor / layout / lookup methods.
//!
//! Split out of `cas.rs` in round 107; same code, own module.

use super::*;

pub struct CasSnapshotStore {
    pub(super) root: PathBuf,
    pub(super) max_bytes: u64,
    pub(super) chunk_bytes: usize,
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

    pub(super) fn chunk_path(&self, hash: ContentHash) -> PathBuf {
        let hex = hash.to_hex();
        self.root
            .join("chunks")
            .join(&hex[..2])
            .join(format!("{hex}.chunk"))
    }

    pub(super) fn zone_root(&self, zone: ZoneId) -> PathBuf {
        self.root
            .join("manifests")
            .join(format!("zone-{}", zone.get()))
    }

    pub(super) fn candidate_path(&self, zone: ZoneId, id: SnapshotId) -> PathBuf {
        self.zone_root(zone)
            .join(format!("{:020}.snapman", id.get()))
    }

    pub(super) fn next_id(&self) -> Result<SnapshotId, StoreError> {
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

    pub(super) fn find_path(&self, id: SnapshotId) -> Result<Option<PathBuf>, StoreError> {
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
}
