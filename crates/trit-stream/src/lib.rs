//! **L3 · orchestration** — budgeted, hysteretic scene streaming on top of [`Runtime`] scene handles.
//!
//! [`SceneStreamer`] owns a registry of [`StreamRegion`]s. Each [`SceneStreamer::pump`]
//! compares the observer with every region centre, loads scene files whose region
//! entered its load radius and unloads residents that left their unload radius,
//! all within the capacity and per-pump budgets of [`StreamConfig`]. The streamer
//! never parses scene files itself: loading is [`Runtime::attach_scene_file`],
//! unloading is [`Runtime::remove_scene`] on handles the runtime issued to the
//! streamer. The scene parser, the active-scene switch and the tick order stay
//! in `trit-runtime` / `trit-world`.
//!
//! The same scheduling model is also available for plain generic scenes:
//! [`GenericSceneStreamer`] mirrors [`SceneStreamer`] over a host
//! [`trit_scene::Scene`] (reading and composing `trit-scene` documents itself),
//! and [`GenericAsyncSceneLoader`] mirrors [`AsyncSceneLoader`] with workers
//! that parse generic scenes and a `poll` that composes them into a host
//! scene. The legacy `Runtime`/`World` paths above are unchanged.
//!
//! # Scheduling contract
//!
//! Coordinates are integer millimetres in the same world frame as `observer_mm`;
//! no frame conversion or cross-frame precision is attempted. Distances are
//! compared as squared values in `i128` with saturating multiply/add, so extreme
//! coordinates never overflow (`radius_mm <= i64::MAX` keeps `radius^2 < i128::MAX`).
//!
//! For a region with centre `c`, load radius `rl`, unload radius `ru >= rl`, let
//! `d2 = |observer - c|^2`, `load2 = rl^2`, `unload2 = ru^2`:
//!
//! - **load candidate**: idle and `d2 <= load2` (exactly on the load radius is inside).
//! - **forced unload candidate**: resident and `d2 > unload2` (exactly on the
//!   unload radius still counts as resident).
//! - **hysteresis band**: `load2 < d2 <= unload2`. A resident there is a *wanted
//!   resident* and is never unloaded for distance; an idle region there is not a
//!   load candidate.
//!
//! **Ranking.** Every region has one deterministic rank: higher `priority`
//! first, then smaller `d2`, then lexicographically smaller `key`. Loads and
//! retention use this order best-first; unloads are processed from the same
//! order's worst end (lowest priority, farthest, largest key first).
//!
//! **Capacity and eviction.** `max_loaded` bounds only scenes the streamer
//! attached; scenes attached by the caller are never counted or removed. Wanted
//! residents and load candidates compete in one ranking: the best `max_loaded`
//! form the keep set. Wanted residents outside it are capacity evictions, so a
//! newcomer takes a slot only when it strictly outranks the worst wanted
//! resident; an already-loaded resident gets no bonus beyond not competing as a
//! newcomer. A resident in the hysteresis band can therefore be evicted by a
//! better-ranked newcomer, and an idle region in the band is never loaded. When
//! `max_loads_per_pump == 0`, no newcomer competes and no capacity eviction is
//! planned.
//!
//! **Pump order** ([`SceneStreamer::pump`]):
//!
//! 1. Reconcile mappings: a mapped handle that no longer resolves in the runtime
//!    (removed externally) is dropped, its key is listed in
//!    [`StreamReport::external_removals`] (sorted by key), and that region is not
//!    reloaded in this pump. Caller-attached scenes are never touched.
//! 2. Failed regions beyond their load radius (`d2 > load2`) become idle again.
//! 3. Plan unloads (forced unloads plus capacity evictions, worst-first).
//! 4. Run unloads first, at most `max_unloads_per_pump` successful
//!    `remove_scene` calls; `0` disables unloading. Only handles the streamer
//!    holds are removed.
//! 5. Run loads over all load candidates in best-first order, stopping at
//!    `max_loads_per_pump` successful attaches or `max_loaded` residents; `0`
//!    disables loading. A failed attach consumes neither budget nor capacity and
//!    does not stop later candidates.
//! 6. Report what is left: [`StreamReport::pending_loads`] (idle, `d2 <= load2`,
//!    best-first) and [`StreamReport::pending_unloads`] (still resident, planned
//!    for unload but over budget, worst-first).
//!
//! **Failures.** An attach error is passed through unchanged as [`SceneError`] in
//! [`StreamReport::failures`], and the region enters the `failed` state: it is not
//! retried while it stays within its load radius, so a broken file cannot spin
//! every frame. It becomes idle again once `d2 > load2`, or when
//! [`SceneStreamer::retry`] clears it. If a mapped handle is already missing when
//! an unload runs, the mapping is dropped and the failure is
//! [`StreamError::UnloadMissing`].
//!
//! **Paths.** [`StreamRegion::scene`] is passed verbatim to
//! [`Runtime::attach_scene_file`], so relative paths resolve against the process
//! working directory, not this crate or a package root; prefer absolute paths.
//! Scene files are ordinary [`World`] files written by [`World::save_scene`].
//! A streamer is bound to the runtime it pumps: its handles are only meaningful
//! to the runtime that issued them.
//!
//! # Example
//!
//! Call `pump` once per frame with the observer in the same world frame as the
//! region centres; the runtime keeps choosing the active scene itself.
//!
//! ```no_run
//! use trit_kernel::prelude::*;
//! use trit_runtime::Runtime;
//! use trit_stream::{SceneStreamer, StreamConfig, StreamRegion};
//!
//! # fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! let mut frames = FrameGraph::new();
//! let root = frames.add_root("Universe", FrameKind::Universe)?;
//! let frame = frames.add_child(
//!     root,
//!     "World",
//!     FrameKind::Planet,
//!     FrameTransform::from_translation(Vec3Mm::ZERO),
//! )?;
//! let mut runtime = Runtime::new(frames, WorldPos::new(frame, Vec3Mm::ZERO), 0.022, 89.0);
//!
//! let regions = vec![
//!     StreamRegion::new("start", "scenes/start.trit", [0, 0, 0], 40_000, 60_000, 10)?,
//!     StreamRegion::new("cave", "scenes/cave.trit", [80_000, 0, 0], 30_000, 45_000, 0)?,
//! ];
//! let mut streamer = SceneStreamer::new(StreamConfig::new(2, 1, 1)?, regions)?;
//!
//! # let observer_mm = [0i64, 0, 0];
//! // Frame loop: stream first, then tick and draw with the runtime as before.
//! let report = streamer.pump(&mut runtime, observer_mm);
//! for failure in &report.failures {
//!     eprintln!("stream: {failure}");
//! }
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};

mod async_loader;
mod generic;
mod generic_async;

pub use async_loader::{
    AsyncLoadConfigError, AsyncLoadError, AsyncLoadFailure, AsyncLoadReport, AsyncSceneConfig,
    AsyncSceneLoader, SceneLoadId, SceneLoadResult, MAX_ASYNC_IN_FLIGHT, MAX_ASYNC_SCENE_BYTES,
    MAX_ASYNC_WORKERS,
};
pub use generic::{
    GenericSceneStreamer, GenericStreamError, GenericStreamFailure, GenericStreamReport,
    MAX_GENERIC_SCENE_BYTES,
};
pub use generic_async::{
    GenericAsyncLoadFailure, GenericAsyncReport, GenericAsyncSceneLoader, GenericSceneLoadResult,
};

use trit_runtime::{Runtime, SceneError, SceneId};

/// Largest accepted radius in millimetres, so `radius^2` fits in `i128`.
const MAX_RADIUS_MM: u64 = i64::MAX as u64;

/// One streamed region: a scene file plus the sphere around [`center_mm`] that
/// keeps it loaded.
///
/// [`center_mm`]: StreamRegion::center_mm
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamRegion {
    /// Unique identifier; breaks ranking ties and appears in reports.
    pub key: String,
    /// Scene file passed verbatim to [`Runtime::attach_scene_file`].
    ///
    /// Relative paths resolve against the process working directory (not this
    /// crate or a package root); the streamer never opens the file itself.
    pub scene: PathBuf,
    /// Region centre in millimetres, in the same world frame as the observer.
    pub center_mm: [i64; 3],
    /// Load radius in millimetres (`<= i64::MAX`); `d2 <= load^2` is inside.
    pub load_radius_mm: u64,
    /// Unload radius in millimetres (`>= load_radius_mm`, `<= i64::MAX`); `d2 > unload^2` unloads.
    pub unload_radius_mm: u64,
    /// Higher values rank better: kept and loaded earlier, unloaded later.
    pub priority: i32,
}

impl StreamRegion {
    /// Builds a region after checking radius range and hysteresis.
    ///
    /// [`SceneStreamer::new`] repeats these checks, so a region built as a
    /// struct literal is validated just the same.
    pub fn new(
        key: impl Into<String>,
        scene: impl AsRef<Path>,
        center_mm: [i64; 3],
        load_radius_mm: u64,
        unload_radius_mm: u64,
        priority: i32,
    ) -> Result<Self, ConfigError> {
        let region = Self {
            key: key.into(),
            scene: scene.as_ref().to_path_buf(),
            center_mm,
            load_radius_mm,
            unload_radius_mm,
            priority,
        };
        validate_region(&region)?;
        Ok(region)
    }
}

/// Capacity and per-pump budgets for [`SceneStreamer::pump`].
///
/// Streaming is synchronous and memory-only: there is no background loader and
/// no asynchronous I/O.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamConfig {
    /// Maximum number of scenes the streamer keeps attached; must be `> 0`.
    /// Caller-attached scenes do not count towards it.
    pub max_loaded: usize,
    /// Maximum successful attaches per pump; `0` disables loading.
    pub max_loads_per_pump: usize,
    /// Maximum successful removals per pump; `0` disables unloading.
    pub max_unloads_per_pump: usize,
}

impl StreamConfig {
    /// Builds a budget after checking that `max_loaded > 0`.
    ///
    /// Zero load or unload budgets are legal and disable that action.
    pub fn new(
        max_loaded: usize,
        max_loads_per_pump: usize,
        max_unloads_per_pump: usize,
    ) -> Result<Self, ConfigError> {
        let config = Self {
            max_loaded,
            max_loads_per_pump,
            max_unloads_per_pump,
        };
        validate_config(&config)?;
        Ok(config)
    }
}

/// Why a [`StreamRegion`] or [`StreamConfig`] was rejected at construction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// `max_loaded` was zero; the streamer always needs room for one scene.
    ZeroMaxLoaded,
    /// Two regions share a key.
    DuplicateKey(String),
    /// A radius exceeds `i64::MAX` millimetres, so its square would not fit `i128`.
    RadiusOverflow {
        /// Key of the offending region.
        key: String,
    },
    /// `unload_radius_mm` is smaller than `load_radius_mm`.
    HysteresisInverted {
        /// Key of the offending region.
        key: String,
        /// Load radius as registered.
        load_radius_mm: u64,
        /// Unload radius as registered.
        unload_radius_mm: u64,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroMaxLoaded => write!(f, "max_loaded must be greater than zero"),
            Self::DuplicateKey(key) => write!(f, "duplicate stream region key `{key}`"),
            Self::RadiusOverflow { key } => {
                write!(f, "region `{key}`: radius exceeds i64::MAX millimetres")
            }
            Self::HysteresisInverted {
                key,
                load_radius_mm,
                unload_radius_mm,
            } => write!(
                f,
                "region `{key}`: unload radius {unload_radius_mm} is smaller than load radius {load_radius_mm}"
            ),
        }
    }
}

impl Error for ConfigError {}

/// Which scheduling action produced a [`StreamFailure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamAction {
    /// Attaching a scene file.
    Load,
    /// Removing a previously attached scene.
    Unload,
}

impl fmt::Display for StreamAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Load => "load",
            Self::Unload => "unload",
        })
    }
}

/// Typed reason a single region action failed.
#[derive(Debug)]
pub enum StreamError {
    /// `Runtime::attach_scene_file` rejected the file; the error is passed through unchanged.
    Load(SceneError),
    /// The mapped handle was already gone when the unload ran.
    UnloadMissing,
}

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => write!(f, "{error}"),
            Self::UnloadMissing => write!(f, "mapped scene handle was already missing"),
        }
    }
}

impl Error for StreamError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            Self::UnloadMissing => None,
        }
    }
}

/// One failed action for one region; other regions are unaffected.
#[derive(Debug)]
pub struct StreamFailure {
    /// Region key.
    pub key: String,
    /// Action that failed.
    pub action: StreamAction,
    /// Typed reason.
    pub error: StreamError,
}

impl fmt::Display for StreamFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} `{}`: {}", self.action, self.key, self.error)
    }
}

impl Error for StreamFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.error)
    }
}

/// What one [`SceneStreamer::pump`] (or [`SceneStreamer::unload_all`]) did.
#[derive(Debug, Default)]
pub struct StreamReport {
    /// Keys attached this pump, in attach order (best-ranked first).
    pub loaded: Vec<String>,
    /// Keys removed this pump, in removal order (worst-ranked first; registration
    /// order in [`SceneStreamer::unload_all`]).
    pub unloaded: Vec<String>,
    /// Mapped keys whose scene had been removed from the runtime externally;
    /// sorted by key. Their mapping is dropped and they are not reloaded in the
    /// same pump.
    pub external_removals: Vec<String>,
    /// Failed load/unload actions in the order they were attempted.
    pub failures: Vec<StreamFailure>,
    /// Idle regions still within their load radius after this pump, best-ranked first.
    pub pending_loads: Vec<String>,
    /// Still-resident regions the pump wanted to unload but could not because of
    /// the unload budget, worst-ranked first.
    pub pending_unloads: Vec<String>,
}

/// Per-region scheduling state; the runtime handle lives in `Loaded`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionState {
    Idle,
    Loaded(SceneId),
    Failed,
}

/// Deterministic, hysteretic scene streamer over a [`Runtime`]'s scene handles.
///
/// See the [crate-level contract](crate#scheduling-contract) for ranking,
/// capacity, budget, failure and reconciliation rules.
#[derive(Debug)]
pub struct SceneStreamer {
    config: StreamConfig,
    regions: Vec<StreamRegion>,
    states: Vec<RegionState>,
    index: BTreeMap<String, usize>,
}

impl SceneStreamer {
    /// Registers `regions` under `config`.
    ///
    /// Fails on `max_loaded == 0`, duplicate keys, radius overflow or inverted
    /// hysteresis, checked in region registration order. Nothing is loaded until
    /// the first [`pump`](Self::pump).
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

    /// Number of regions currently resident (attached by this streamer).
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

    /// The runtime handle currently mapped to `key`, if resident.
    pub fn scene_id(&self, key: &str) -> Option<SceneId> {
        let &i = self.index.get(key)?;
        match self.states[i] {
            RegionState::Loaded(id) => Some(id),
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

    /// Runs one scheduling step against `runtime` for `observer_mm`.
    ///
    /// `observer_mm` is in the same world frame and millimetre units as region
    /// centres. Unloads run before loads so slots freed in this pump can be
    /// reused in the same pump; see the crate docs for the full order, ranking,
    /// hysteresis, budget and failure rules. Failed regions stay failed while
    /// within their load radius unless the observer leaves that radius or
    /// [`retry`](Self::retry) is called.
    pub fn pump(&mut self, runtime: &mut Runtime, observer_mm: [i64; 3]) -> StreamReport {
        let mut report = StreamReport::default();
        let n = self.regions.len();

        // 1. Reconcile mappings owned by this streamer.
        let mut reconciled = vec![false; n];
        for i in 0..n {
            if let RegionState::Loaded(id) = self.states[i] {
                if !scene_exists(runtime, id) {
                    self.states[i] = RegionState::Idle;
                    reconciled[i] = true;
                    report.external_removals.push(self.regions[i].key.clone());
                }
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
            match self.states[i] {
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
            let RegionState::Loaded(id) = self.states[i] else {
                continue;
            };
            match runtime.remove_scene(id) {
                Some(_) => {
                    self.states[i] = RegionState::Idle;
                    unloads_done += 1;
                    report.unloaded.push(self.regions[i].key.clone());
                }
                None => {
                    self.states[i] = RegionState::Idle;
                    report.failures.push(StreamFailure {
                        key: self.regions[i].key.clone(),
                        action: StreamAction::Unload,
                        error: StreamError::UnloadMissing,
                    });
                }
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
            let result = runtime.attach_scene_file(&self.regions[i].scene);
            match result {
                Ok(id) => {
                    self.states[i] = RegionState::Loaded(id);
                    loads_done += 1;
                    residents += 1;
                    report.loaded.push(self.regions[i].key.clone());
                }
                Err(error) => {
                    self.states[i] = RegionState::Failed;
                    report.failures.push(StreamFailure {
                        key: self.regions[i].key.clone(),
                        action: StreamAction::Load,
                        error: StreamError::Load(error),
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

    /// Explicit teardown: removes every scene this streamer currently owns,
    /// ignoring the per-pump budgets.
    ///
    /// Scenes attached by the caller are left alone. Removals happen in region
    /// registration order; stale mappings are reported in
    /// [`StreamReport::external_removals`]. The `failed` memory is kept; use
    /// [`retry`](Self::retry) to clear it.
    pub fn unload_all(&mut self, runtime: &mut Runtime) -> StreamReport {
        let mut report = StreamReport::default();
        let mut stale: Vec<String> = Vec::new();
        let mut owned: Vec<(usize, SceneId)> = Vec::new();
        for i in 0..self.regions.len() {
            if let RegionState::Loaded(id) = self.states[i] {
                if scene_exists(runtime, id) {
                    owned.push((i, id));
                } else {
                    self.states[i] = RegionState::Idle;
                    stale.push(self.regions[i].key.clone());
                }
            }
        }
        stale.sort();
        report.external_removals = stale;
        for (i, id) in owned {
            match runtime.remove_scene(id) {
                Some(_) => {
                    self.states[i] = RegionState::Idle;
                    report.unloaded.push(self.regions[i].key.clone());
                }
                None => {
                    self.states[i] = RegionState::Idle;
                    report.failures.push(StreamFailure {
                        key: self.regions[i].key.clone(),
                        action: StreamAction::Unload,
                        error: StreamError::UnloadMissing,
                    });
                }
            }
        }
        report
    }
}

fn validate_config(config: &StreamConfig) -> Result<(), ConfigError> {
    if config.max_loaded == 0 {
        return Err(ConfigError::ZeroMaxLoaded);
    }
    Ok(())
}

fn validate_region(region: &StreamRegion) -> Result<(), ConfigError> {
    if region.load_radius_mm > MAX_RADIUS_MM || region.unload_radius_mm > MAX_RADIUS_MM {
        return Err(ConfigError::RadiusOverflow {
            key: region.key.clone(),
        });
    }
    if region.unload_radius_mm < region.load_radius_mm {
        return Err(ConfigError::HysteresisInverted {
            key: region.key.clone(),
            load_radius_mm: region.load_radius_mm,
            unload_radius_mm: region.unload_radius_mm,
        });
    }
    Ok(())
}

/// Whether `id` still resolves in `runtime`.
fn scene_exists(runtime: &Runtime, id: SceneId) -> bool {
    runtime.scene_ids().contains(&id) && runtime.scene(id).is_some()
}

/// Squared distance between two millimetre points, saturating at `i128::MAX`.
///
/// `i64` coordinates widen to `i128` before subtracting, squaring and adding, so
/// no intermediate can overflow. Saturation only happens when the true squared
/// distance exceeds `i128::MAX`, which is larger than any valid `radius^2`
/// (`radius <= i64::MAX`), so comparisons against radii stay correct.
fn distance_sq(a: [i64; 3], b: [i64; 3]) -> i128 {
    let mut sum = 0i128;
    for axis in 0..3 {
        let delta = a[axis] as i128 - b[axis] as i128;
        sum = sum.saturating_add(delta.saturating_mul(delta));
    }
    sum
}

/// Squared radius; `radius` was validated to be `<= i64::MAX`, so this fits `i128`.
fn radius_sq(radius_mm: u64) -> i128 {
    let radius = radius_mm as i128;
    radius.saturating_mul(radius)
}

/// Best-first ranking: higher priority, then smaller `d2`, then smaller key.
///
/// Returns `Ordering::Less` when `a` ranks better than `b`.
fn rank_cmp(a: &StreamRegion, a_d2: i128, b: &StreamRegion, b_d2: i128) -> Ordering {
    b.priority
        .cmp(&a.priority)
        .then_with(|| a_d2.cmp(&b_d2))
        .then_with(|| a.key.cmp(&b.key))
}

fn ranked_cmp(regions: &[StreamRegion], dist2: &[i128], a: usize, b: usize) -> Ordering {
    rank_cmp(&regions[a], dist2[a], &regions[b], dist2[b])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squared_distance_saturates_instead_of_overflowing() {
        let max = distance_sq([i64::MIN, i64::MIN, i64::MIN], [i64::MAX; 3]);
        assert_eq!(max, i128::MAX);
        assert!(max > radius_sq(MAX_RADIUS_MM));
        // One axis at full i64 span still fits without saturating.
        let one_axis = distance_sq([i64::MIN, 0, 0], [i64::MAX, 0, 0]);
        assert_eq!(
            one_axis,
            i128::MAX,
            "single axis delta 2^64-1 exceeds sqrt(i128::MAX)"
        );
        // Ordinary distances are exact in three axes.
        assert_eq!(distance_sq([1, 2, 3], [4, 6, 3]), 25);
        assert_eq!(
            radius_sq(MAX_RADIUS_MM),
            (i64::MAX as i128) * (i64::MAX as i128)
        );
    }

    #[test]
    fn rank_is_priority_then_distance_then_key() {
        let make = |key: &str, priority: i32| StreamRegion {
            key: key.to_string(),
            scene: PathBuf::from("unused.trit"),
            center_mm: [0, 0, 0],
            load_radius_mm: 1,
            unload_radius_mm: 1,
            priority,
        };
        let near = make("z", 0);
        let far = make("a", 0);
        let high = make("m", 1);
        let mut order = [(&near, 100i128), (&far, 400), (&high, 900)];
        order.sort_by(|(ra, da), (rb, db)| rank_cmp(ra, *da, rb, *db));
        let keys: Vec<&str> = order.iter().map(|(r, _)| r.key.as_str()).collect();
        assert_eq!(keys, ["m", "z", "a"]);
        // Equal priority and distance fall back to key.
        assert_eq!(rank_cmp(&near, 100, &far, 100), Ordering::Greater);
    }
}
