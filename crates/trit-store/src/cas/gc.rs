//! `CasSnapshotStore`: mark-and-sweep of unreferenced chunks and manifests.
//!
//! Split out of `cas.rs` in round 107; same code, own module.

use super::*;

impl CasSnapshotStore {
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

    pub(super) fn plan_unreferenced_excluding(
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

    pub(super) fn apply_chunk_plan(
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

    pub(super) fn read_all_manifests(&self) -> Result<Vec<(PathBuf, Manifest)>, StoreError> {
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

    pub(super) fn list_chunk_files(&self) -> Result<Vec<(ContentHash, PathBuf, u64)>, StoreError> {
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
