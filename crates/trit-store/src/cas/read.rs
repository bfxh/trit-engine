//! `CasSnapshotStore`: snapshot get / decode / list and the `SnapshotStore` impl.
//!
//! Split out of `cas.rs` in round 107; same code, own module.

use super::*;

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

impl CasSnapshotStore {
    pub fn get_with_meta(&self, id: SnapshotId) -> Result<Snapshot, StoreError> {
        let path = self
            .find_path(id)?
            .ok_or(StoreError::SnapshotNotFound(id))?;
        let manifest = self.read_manifest_path(&path)?;
        self.decode_manifest(&path, &manifest)
    }

    pub(super) fn decode_manifest(
        &self,
        path: &Path,
        manifest: &Manifest,
    ) -> Result<Snapshot, StoreError> {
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
}
