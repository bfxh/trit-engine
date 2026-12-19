use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use trit_world::{PackError, PackMeta};

/// Cached raw package assets; decoding and GPU resources belong to the frontend.
#[derive(Debug)]
pub struct ResourceCache {
    meta: PackMeta,
    root: PathBuf,
    max_asset_bytes: u64,
    bytes: BTreeMap<u64, Arc<[u8]>>,
}

impl ResourceCache {
    /// Bind a package's immutable asset table and a per-asset byte limit to a directory.
    pub fn new(
        meta: PackMeta,
        root: impl AsRef<Path>,
        max_asset_bytes: u64,
    ) -> Result<Self, PackError> {
        let root = std::fs::canonicalize(root)?;
        if !root.is_dir() {
            return Err(PackError::Io(format!(
                "{} is not a directory",
                root.display()
            )));
        }
        Ok(Self {
            meta,
            root,
            max_asset_bytes,
            bytes: BTreeMap::new(),
        })
    }

    /// Load an asset once; subsequent calls share the same immutable bytes.
    pub fn load(&mut self, id: u64) -> Result<Arc<[u8]>, PackError> {
        if let Some(bytes) = self.bytes.get(&id) {
            return Ok(Arc::clone(bytes));
        }
        self.reload(id)
    }

    /// Replace cached bytes only after a complete successful read.
    pub fn reload(&mut self, id: u64) -> Result<Arc<[u8]>, PackError> {
        let bytes: Arc<[u8]> = self
            .meta
            .read_asset_by_id_limited(&self.root, id, self.max_asset_bytes)?
            .into();
        self.bytes.insert(id, Arc::clone(&bytes));
        Ok(bytes)
    }

    /// Cached bytes without filesystem access.
    pub fn get(&self, id: u64) -> Option<&[u8]> {
        self.bytes.get(&id).map(AsRef::as_ref)
    }

    /// Release the cache's reference; existing consumers keep their bytes alive.
    pub fn unload(&mut self, id: u64) -> bool {
        self.bytes.remove(&id).is_some()
    }

    /// Release every cached reference without invalidating consumers.
    pub fn clear(&mut self) {
        self.bytes.clear();
    }

    /// Number of cached assets.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether no assets are cached.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Bytes retained by cache entries, excluding unloaded handles held by consumers.
    pub fn byte_count(&self) -> u64 {
        self.bytes.values().map(|bytes| bytes.len() as u64).sum()
    }
}
