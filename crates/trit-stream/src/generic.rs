//! Generic scene streaming over a caller-owned [`Scene`].
//!
//! [`GenericSceneStreamer`] mirrors the scheduling contract of
//! [`SceneStreamer`](crate::SceneStreamer) one-to-one — the same
//! [`StreamConfig`], [`StreamRegion`] validation, ranking, hysteresis, capacity
//! eviction, per-pump budgets, failure isolation and report shapes — but it
//! streams plain [`trit_scene::Scene`] data into a host [`Scene`] instead of
//! runtime scene handles. The legacy [`SceneStreamer`](crate::SceneStreamer)
//! and its `Runtime`/`World` path are untouched.
//!
//! # Loading and unloading
//!
//! A load candidate is loaded by this streamer itself, on the calling thread:
//!
//! 1. [`std::fs::metadata`] checks the path and its size; a non-file or a file
//!    larger than [`MAX_GENERIC_SCENE_BYTES`] (16 MiB, equal to
//!    [`trit_scene::MAX_TEXT_BYTES`]) is rejected without reading it.
//! 2. The file is read as UTF-8 text (at most `limit + 1` bytes, so a file that
//!    grows after the metadata check is still rejected as too large).
//! 3. [`Scene::from_text`] parses it strictly with the crate defaults; a failed
//!    parse never yields a partial scene.
//! 4. [`Scene::compose`]`(&scene, None)` attaches every root of the parsed scene
//!    to the host. The returned [`SceneMapping`] is retained, including all of
//!    its `roots`; a scene file may contain any number of roots.
//!
//! Unloading a region despawns each mapped root with [`Scene::despawn`], which
//! recursively removes the entities composed for that region. Host entities
//! that existed before composition, and entities attached by any other caller,
//! are never counted against `max_loaded`, never modified and never despawned.
//! Composition is validated before it mutates the host, so a failed compose
//! leaves the host unchanged.
//!
//! # External removal
//!
//! At the start of every pump each mapped root is checked with
//! [`Scene::contains`]. If any root is gone (removed externally with
//! `host.despawn`), the entire mapping is discarded: every remaining root that
//! is still present is despawned as well so no streamed entities leak, the key
//! is listed in [`GenericStreamReport::external_removals`] (sorted by key), and
//! that region is not reloaded in the same pump. It returns to the normal
//! `idle` state and is scheduled by distance again on later pumps. Removing
//! only a non-root descendant is not detected as an external removal; the root
//! still exists and a later unload removes whatever subtree remains.
//!
//! # Errors
//!
//! Every failure is isolated as a [`GenericStreamError`] on one
//! [`GenericStreamFailure`]: I/O and size errors from reading the file, a
//! [`SceneError`](trit_scene::SceneError) from parsing or from
//! [`Scene::compose`], or [`GenericStreamError::UnloadMissing`] when a mapped
//! root was already gone at unload time. A failed load consumes neither budget
//! nor capacity and does not stop later candidates. The region enters the
//! `failed` state and is not retried while it stays within its load radius, so
//! a broken file cannot spin every frame; it becomes idle again once
//! `d2 > load2`, or when [`GenericSceneStreamer::retry`] clears it.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use trit_scene::{EntityId, Scene, SceneError, SceneMapping};

use super::{
    distance_sq, radius_sq, ranked_cmp, validate_config, validate_region, ConfigError,
    StreamAction, StreamConfig, StreamRegion,
};

/// Largest scene file accepted by [`GenericSceneStreamer`], in bytes (16 MiB).
///
/// Equal to [`trit_scene::MAX_TEXT_BYTES`]; larger files are rejected with
/// [`GenericStreamError::TooLarge`] before they are read.
pub const MAX_GENERIC_SCENE_BYTES: u64 = trit_scene::MAX_TEXT_BYTES as u64;

/// Typed reason a single generic streaming action failed.
#[derive(Debug)]
pub enum GenericStreamError {
    /// The scene file could not be inspected, opened or read as UTF-8 text,
    /// or the path is a directory.
    Io(io::Error),
    /// The scene text was rejected by [`Scene::from_text`], or the host scene
    /// rejected [`Scene::compose`] (for example an entity or hierarchy limit).
    Scene(SceneError),
    /// The scene file was larger than [`MAX_GENERIC_SCENE_BYTES`] (or the
    /// configured equivalent) and was not parsed.
    TooLarge {
        /// Actual file size in bytes (from metadata, or `limit + 1` when the
        /// file grew after the metadata check).
        bytes: u64,
        /// Largest accepted size in bytes.
        limit: u64,
    },
    /// A mapped root was already missing from the host when an unload ran.
    UnloadMissing,
}

impl fmt::Display for GenericStreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "scene I/O error: {error}"),
            Self::Scene(error) => write!(f, "{error}"),
            Self::TooLarge { bytes, limit } => {
                write!(
                    f,
                    "scene file of {bytes} bytes exceeds the limit of {limit} bytes"
                )
            }
            Self::UnloadMissing => f.write_str("mapped scene roots were already missing from host"),
        }
    }
}

impl Error for GenericStreamError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Scene(error) => Some(error),
            Self::TooLarge { .. } | Self::UnloadMissing => None,
        }
    }
}

/// One failed action for one region; other regions are unaffected.
#[derive(Debug)]
pub struct GenericStreamFailure {
    /// Region key.
    pub key: String,
    /// Action that failed.
    pub action: StreamAction,
    /// Typed reason.
    pub error: GenericStreamError,
}

impl fmt::Display for GenericStreamFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} `{}`: {}", self.action, self.key, self.error)
    }
}

impl Error for GenericStreamFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

/// What one [`GenericSceneStreamer::pump`] (or
/// [`GenericSceneStreamer::unload_all`]) did.
#[derive(Debug, Default)]
pub struct GenericStreamReport {
    /// Keys attached this pump, in attach (compose) order (best-ranked first).
    pub loaded: Vec<String>,
    /// Keys removed this pump, in removal order (worst-ranked first;
    /// registration order in [`GenericSceneStreamer::unload_all`]).
    pub unloaded: Vec<String>,
    /// Mapped keys with at least one mapped root already removed from the host;
    /// sorted by key. Their mapping is discarded, remaining mapped roots are
    /// despawned, and they are not reloaded in the same pump.
    pub external_removals: Vec<String>,
    /// Failed load/unload actions in the order they were attempted.
    pub failures: Vec<GenericStreamFailure>,
    /// Idle regions still within their load radius after this pump, best-ranked
    /// first.
    pub pending_loads: Vec<String>,
    /// Still-resident regions the pump wanted to unload but could not because of
    /// the unload budget, worst-ranked first.
    pub pending_unloads: Vec<String>,
}

/// Per-region scheduling state; the host mapping lives in `Loaded`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RegionState {
    Idle,
    Loaded(SceneMapping),
    Failed,
}

/// Deterministic, hysteretic generic scene streamer over a host [`Scene`].
///
/// See the [module documentation](self) and the
/// [crate-level scheduling contract](crate#scheduling-contract) for ranking,
/// capacity, budget, failure and reconciliation rules. The scheduling rules are
/// identical to [`SceneStreamer`](crate::SceneStreamer); only the load/unload
/// mechanism differs (file read plus `Scene::compose` / root despawn instead of
/// runtime scene handles).
#[derive(Debug)]
pub struct GenericSceneStreamer {
    config: StreamConfig,
    regions: Vec<StreamRegion>,
    states: Vec<RegionState>,
    index: BTreeMap<String, usize>,
}

impl GenericSceneStreamer {
    /// Registers `regions` under `config`.
    ///
    /// Fails on `max_loaded == 0`, duplicate keys, radius overflow or inverted
    /// hysteresis, checked in region registration order exactly like
    /// [`SceneStreamer::new`](crate::SceneStreamer::new). Nothing is read or
    /// composed until the first [`pump`](Self::pump).
    pub fn new(config: StreamConfig, regions: Vec<StreamRegion>) -> Result<Self, ConfigError> {
        validate_config(&config)?;
        let mut index = BTreeMap::new();
        for (i, region) in regions.iter().enumerate() {
            validate_region(region)?;
            if index.insert(region.key.clone(), i).is_some() {
                return Err(ConfigError::DuplicateKey(region.key.clone()));
            }
        }
        let states = vec![RegionState::Idle; regions.len()];
        Ok(Self {
            config,
            regions,
            states,
            index,
        })
    }

    /// The active budget.
    pub fn config(&self) -> StreamConfig {
        self.config
    }

    /// Registered regions, in registration order.
    pub fn regions(&self) -> &[StreamRegion] {
        &self.regions
    }

    /// One registered region by key.
    pub fn region(&self, key: &str) -> Option<&StreamRegion> {
        let &i = self.index.get(key)?;
        Some(&self.regions[i])
    }

    /// Number of regions currently resident (composed into the host by this
    /// streamer).
    pub fn resident(&self) -> usize {
        self.states
            .iter()
            .filter(|state| matches!(state, RegionState::Loaded(_)))
            .count()
    }

    /// Whether `key` is currently resident.
    pub fn is_loaded(&self, key: &str) -> bool {
        self.index
            .get(key)
            .is_some_and(|&i| matches!(self.states[i], RegionState::Loaded(_)))
    }

    /// Host root entity ids currently mapped to `key`, in the order returned by
    /// [`Scene::compose`]'s [`SceneMapping::roots`], or `None` when `key` is
    /// unknown or not resident.
    ///
    /// An empty scene document is resident with an empty root slice.
    pub fn roots(&self, key: &str) -> Option<&[EntityId]> {
        let &i = self.index.get(key)?;
        match &self.states[i] {
            RegionState::Loaded(mapping) => Some(&mapping.roots),
            RegionState::Idle | RegionState::Failed => None,
        }
    }

    /// The full host mapping currently owned for `key`, or `None` when `key` is
    /// unknown or not resident.
    pub fn mapping(&self, key: &str) -> Option<&SceneMapping> {
        let &i = self.index.get(key)?;
        match &self.states[i] {
            RegionState::Loaded(mapping) => Some(mapping),
            RegionState::Idle | RegionState::Failed => None,
        }
    }

    /// Resident keys, sorted lexicographically (never in hash or load order).
    pub fn loaded_keys(&self) -> Vec<&str> {
        self.index
            .iter()
            .filter(|(_, &i)| matches!(self.states[i], RegionState::Loaded(_)))
            .map(|(key, _)| key.as_str())
            .collect()
    }

    /// Keys in the `failed` state, sorted lexicographically.
    pub fn failed_keys(&self) -> Vec<&str> {
        self.index
            .iter()
            .filter(|(_, &i)| matches!(self.states[i], RegionState::Failed))
            .map(|(key, _)| key.as_str())
            .collect()
    }

    /// Clears the `failed` state of one region so the next pump may retry it.
    ///
    /// Returns `true` only if `key` exists and was failed.
    pub fn retry(&mut self, key: &str) -> bool {
        let Some(&i) = self.index.get(key) else {
            return false;
        };
        if matches!(self.states[i], RegionState::Failed) {
            self.states[i] = RegionState::Idle;
            true
        } else {
            false
        }
    }

    /// Runs one scheduling step against `host` for `observer_mm`.
    ///
    /// `observer_mm` is in the same world frame and millimetre units as region
    /// centres. Unloads run before loads so slots freed in this pump can be
    /// reused in the same pump; see the crate docs and the
    /// [module documentation](self) for the full order, ranking, hysteresis,
    /// budget, failure and reconciliation rules. Failed regions stay failed
    /// while within their load radius unless the observer leaves that radius or
    /// [`retry`](Self::retry) is called.
    pub fn pump(&mut self, host: &mut Scene, observer_mm: [i64; 3]) -> GenericStreamReport {
        let mut report = GenericStreamReport::default();
        let n = self.regions.len();

        // 1. Reconcile mappings owned by this streamer.
        let mut reconciled = vec![false; n];
        for i in 0..n {
            let stale = match &self.states[i] {
                RegionState::Loaded(mapping) => {
                    mapping.roots.iter().any(|&root| !host.contains(root))
                }
                RegionState::Idle | RegionState::Failed => false,
            };
            if stale {
                if let RegionState::Loaded(mapping) =
                    std::mem::replace(&mut self.states[i], RegionState::Idle)
                {
                    // Clean up any remaining mapped roots so no streamed entities
                    // leak; the missing root's subtree is already gone.
                    despawn_mapping_roots(host, &mapping);
                }
                reconciled[i] = true;
                report.external_removals.push(self.regions[i].key.clone());
            }
        }
        report.external_removals.sort();

        // 2. Squared distances in saturating i128.
        let dist2: Vec<i128> = self
            .regions
            .iter()
            .map(|region| distance_sq(region.center_mm, observer_mm))
            .collect();
        let load2: Vec<i128> = self
            .regions
            .iter()
            .map(|region| radius_sq(region.load_radius_mm))
            .collect();
        let unload2: Vec<i128> = self
            .regions
            .iter()
            .map(|region| radius_sq(region.unload_radius_mm))
            .collect();

        // 3. A failed region leaves the failed state once it is outside its load radius.
        for i in 0..n {
            if matches!(self.states[i], RegionState::Failed) && dist2[i] > load2[i] {
                self.states[i] = RegionState::Idle;
            }
        }

        // 4. Classify regions and build the keep set.
        let mut wanted: Vec<usize> = Vec::new();
        let mut newcomers: Vec<usize> = Vec::new();
        let mut keep_pool: Vec<usize> = Vec::new();
        let mut unload_plan: Vec<usize> = Vec::new();

        for i in 0..n {
            match &self.states[i] {
                RegionState::Loaded(_) => {
                    if dist2[i] > unload2[i] {
                        unload_plan.push(i);
                    } else {
                        wanted.push(i);
                        keep_pool.push(i);
                    }
                }
                RegionState::Idle => {
                    if !reconciled[i] && dist2[i] <= load2[i] {
                        newcomers.push(i);
                        if self.config.max_loads_per_pump > 0 {
                            keep_pool.push(i);
                        }
                    }
                }
                RegionState::Failed => {}
            }
        }

        keep_pool.sort_by(|&a, &b| ranked_cmp(&self.regions, &dist2, a, b));
        let keep_len = self.config.max_loaded.min(keep_pool.len());
        let mut kept = vec![false; n];
        for &i in &keep_pool[..keep_len] {
            kept[i] = true;
        }
        for &i in &wanted {
            if !kept[i] {
                unload_plan.push(i);
            }
        }
        unload_plan.sort_by(|&a, &b| ranked_cmp(&self.regions, &dist2, b, a));
        newcomers.sort_by(|&a, &b| ranked_cmp(&self.regions, &dist2, a, b));

        // 5. Unloads first, worst-ranked first, within budget.
        let mut unloads_done = 0usize;
        let mut deferred_unloads: Vec<usize> = Vec::new();
        for &i in &unload_plan {
            if unloads_done >= self.config.max_unloads_per_pump {
                deferred_unloads.push(i);
                continue;
            }
            if !matches!(self.states[i], RegionState::Loaded(_)) {
                continue;
            }
            let RegionState::Loaded(mapping) =
                std::mem::replace(&mut self.states[i], RegionState::Idle)
            else {
                continue;
            };
            if despawn_mapping_roots(host, &mapping) {
                unloads_done += 1;
                report.unloaded.push(self.regions[i].key.clone());
            } else {
                report.failures.push(GenericStreamFailure {
                    key: self.regions[i].key.clone(),
                    action: StreamAction::Unload,
                    error: GenericStreamError::UnloadMissing,
                });
            }
        }
        for &i in &deferred_unloads {
            if matches!(self.states[i], RegionState::Loaded(_)) {
                report.pending_unloads.push(self.regions[i].key.clone());
            }
        }

        // 6. Loads in best-ranked order, within budget and capacity.
        let mut loads_done = 0usize;
        let mut residents = self.resident();
        for &i in &newcomers {
            if loads_done >= self.config.max_loads_per_pump || residents >= self.config.max_loaded {
                break;
            }
            if !matches!(self.states[i], RegionState::Idle) {
                continue;
            }
            let result = read_scene_file(&self.regions[i].scene, MAX_GENERIC_SCENE_BYTES);
            match result {
                Ok(scene) => match host.compose(&scene, None) {
                    Ok(mapping) => {
                        self.states[i] = RegionState::Loaded(mapping);
                        loads_done += 1;
                        residents += 1;
                        report.loaded.push(self.regions[i].key.clone());
                    }
                    Err(error) => {
                        self.states[i] = RegionState::Failed;
                        report.failures.push(GenericStreamFailure {
                            key: self.regions[i].key.clone(),
                            action: StreamAction::Load,
                            error: GenericStreamError::Scene(error),
                        });
                    }
                },
                Err(error) => {
                    self.states[i] = RegionState::Failed;
                    report.failures.push(GenericStreamFailure {
                        key: self.regions[i].key.clone(),
                        action: StreamAction::Load,
                        error,
                    });
                }
            }
        }

        // 7. Whatever is still waiting for a load.
        let mut pending: Vec<usize> = (0..n)
            .filter(|&i| matches!(self.states[i], RegionState::Idle) && dist2[i] <= load2[i])
            .collect();
        pending.sort_by(|&a, &b| ranked_cmp(&self.regions, &dist2, a, b));
        report.pending_loads = pending
            .into_iter()
            .map(|i| self.regions[i].key.clone())
            .collect();

        report
    }

    /// Explicit teardown: despawns every root this streamer currently owns in
    /// the host, ignoring the per-pump budgets.
    ///
    /// Mirrors [`SceneStreamer::unload_all`](crate::SceneStreamer::unload_all):
    /// mappings with a root already missing from the host are reported in
    /// [`GenericStreamReport::external_removals`] (sorted) and their remaining
    /// roots are despawned; other owned mappings are removed in region
    /// registration order and listed in [`GenericStreamReport::unloaded`].
    /// Host entities owned by the caller or other code are left alone. The
    /// `failed` memory is kept; use [`retry`](Self::retry) to clear it.
    pub fn unload_all(&mut self, host: &mut Scene) -> GenericStreamReport {
        let mut report = GenericStreamReport::default();
        let mut stale: Vec<String> = Vec::new();
        let mut owned: Vec<(usize, SceneMapping)> = Vec::new();
        for i in 0..self.regions.len() {
            if !matches!(self.states[i], RegionState::Loaded(_)) {
                continue;
            }
            let RegionState::Loaded(mapping) =
                std::mem::replace(&mut self.states[i], RegionState::Idle)
            else {
                continue;
            };
            if mapping.roots.iter().all(|&root| host.contains(root)) {
                owned.push((i, mapping));
            } else {
                despawn_mapping_roots(host, &mapping);
                stale.push(self.regions[i].key.clone());
            }
        }
        stale.sort();
        report.external_removals = stale;
        for (i, mapping) in owned {
            if despawn_mapping_roots(host, &mapping) {
                report.unloaded.push(self.regions[i].key.clone());
            } else {
                report.failures.push(GenericStreamFailure {
                    key: self.regions[i].key.clone(),
                    action: StreamAction::Unload,
                    error: GenericStreamError::UnloadMissing,
                });
            }
        }
        report
    }
}

/// Despawns every mapped root still present in `host`.
///
/// Returns `true` only when every root was present and despawned; `false` if
/// any root was already missing (the remaining roots are still cleaned up).
fn despawn_mapping_roots(host: &mut Scene, mapping: &SceneMapping) -> bool {
    let mut all_removed = true;
    for &root in &mapping.roots {
        if !host.despawn(root) {
            all_removed = false;
        }
    }
    all_removed
}

/// Reads and strictly parses one generic scene file, bounded by `limit` bytes.
///
/// The metadata length is checked first so oversized files are rejected without
/// being read; [`Read::take`] caps the actual read at `limit + 1` bytes so a
/// file that grows between the check and the read is still rejected.
fn read_scene_file(path: &Path, limit: u64) -> Result<Scene, GenericStreamError> {
    let metadata = fs::metadata(path).map_err(GenericStreamError::Io)?;
    if metadata.is_dir() {
        return Err(GenericStreamError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("`{}` is a directory, not a scene file", path.display()),
        )));
    }
    let bytes = metadata.len();
    if bytes > limit {
        return Err(GenericStreamError::TooLarge { bytes, limit });
    }
    let file = File::open(path).map_err(GenericStreamError::Io)?;
    let mut text = String::new();
    let mut limited = file.take(limit.saturating_add(1));
    limited
        .read_to_string(&mut text)
        .map_err(GenericStreamError::Io)?;
    if text.len() as u64 > limit {
        return Err(GenericStreamError::TooLarge {
            bytes: text.len() as u64,
            limit,
        });
    }
    Scene::from_text(&text).map_err(GenericStreamError::Scene)
}
