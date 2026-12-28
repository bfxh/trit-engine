//! NeDO cloth adapter for the generic TRIT scene stack.
//!
//! A cloth entity carries three validated [`trit_scene::ComponentValue`]s:
//!
//! - `cloth`: [`ClothSpec`] map (grid resolution, side/height in mm, iteration
//!   count, fixed step in ns, gravity in mm/s², whether the `j == 0` row is
//!   pinned).
//! - `cloth.positions`: `List` of `Vec3i` millimetre positions written after
//!   every step. This is the textual/digest snapshot other systems observe; the
//!   authoritative floating-point solver state lives in [`ClothSystem`] and its
//!   checkpoints.
//! - optional `cloth.pins`: `List` of `Vec3i` millimetre pin targets, one per
//!   pinned row vertex. Replay commands can edit it with
//!   [`trit_replay::SceneReplayCommand::SetComponent`].
//! - optional `cloth.impulse`: one-shot `{ vertex, velocity_mm_s }` map consumed
//!   by the next step (removed from the scene afterwards).
//!
//! [`ClothSystem`] implements [`trit_scene_runtime::System`] and can be
//! registered with [`add_cloth_system`], registered directly in a `Schedule`,
//! or driven manually through [`ClothSystem::step_scene`]. Its state is saved
//! and restored by scene-runtime checkpoints. For deterministic scene playback
//! use [`trit_replay::SceneReplayRecorder::step_with`] with
//! [`ClothSystem::step_scene`], or the helpers [`record_cloth_replay`] and
//! [`play_cloth_replay`].
//!
//! The solver is the pure-Rust NeDO rollout from `nedo-trit`; by default the
//! analytic negative-gradient optimizer is used so playback is reproducible
//! without external NTP weights. Pass a learned [`Network`] to
//! [`ClothSystem::new`] to use a packed checkpoint instead.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;

use nedo_trit::api::{grid_cloth_mesh, grid_pin_row, ClothOptions, ClothSim, Network};
use trit_replay::{
    SceneReplay, SceneReplayCommand, SceneReplayError, SceneReplayRecorder, SceneReplayReport,
};
use trit_scene::{ComponentValue, EntityId, Scene, SceneError};
use trit_scene_runtime::{SceneRuntime, ScheduleError, Stage, System, SystemContext, SystemError};

/// Component name holding [`ClothSpec`].
pub const CLOTH_COMPONENT: &str = "cloth";
/// Component name holding the last stepped `Vec3i` millimetre positions.
pub const CLOTH_POSITIONS_COMPONENT: &str = "cloth.positions";
/// Optional component with `Vec3i` millimetre pin targets.
pub const CLOTH_PINS_COMPONENT: &str = "cloth.pins";
/// Optional one-shot `{ vertex, velocity_mm_s }` velocity impulse map.
pub const CLOTH_IMPULSE_COMPONENT: &str = "cloth.impulse";
/// Default registered system name in a [`trit_scene_runtime::Schedule`].
pub const CLOTH_SYSTEM_NAME: &str = "cloth.step";

/// Largest supported grid resolution (`res × res` vertices must fit in one
/// scene collection of at most 1024 values: `16² = 256`).
pub const MAX_CLOTH_RES: u32 = 16;

/// Errors returned by cloth scene adapters.
#[derive(Debug)]
pub enum ClothError {
    /// A scene read/write failed.
    Scene(SceneError),
    /// A component value or cloth command is malformed.
    Invalid(String),
    /// The underlying NeDO solver rejected the mesh or options.
    Solver(String),
    /// Replay recording/playback failed.
    Replay(SceneReplayError),
    /// Schedule registration failed.
    Schedule(ScheduleError),
}

impl fmt::Display for ClothError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scene(error) => write!(f, "scene error: {error}"),
            Self::Invalid(message) => write!(f, "invalid cloth data: {message}"),
            Self::Solver(message) => write!(f, "cloth solver error: {message}"),
            Self::Replay(error) => write!(f, "cloth replay error: {error}"),
            Self::Schedule(error) => write!(f, "cloth schedule error: {error}"),
        }
    }
}

impl std::error::Error for ClothError {}

impl From<SceneError> for ClothError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

impl From<SceneReplayError> for ClothError {
    fn from(error: SceneReplayError) -> Self {
        Self::Replay(error)
    }
}

impl From<ScheduleError> for ClothError {
    fn from(error: ScheduleError) -> Self {
        Self::Schedule(error)
    }
}

/// Scene-level cloth parameters; all lengths are millimetres and the step is in
/// nanoseconds so scene text and replay stay integral and deterministic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClothSpec {
    /// Grid resolution (`2..=MAX_CLOTH_RES`), producing `res × res` vertices.
    pub res: u32,
    /// Side length in millimetres (`> 0`).
    pub side_mm: i64,
    /// Initial height (Y) in millimetres.
    pub height_mm: i64,
    /// Solver iterations per step (`1..=64`).
    pub iterations: u32,
    /// Fixed step in nanoseconds (`1..=1_000_000_000`).
    pub dt_ns: u64,
    /// Downward gravity magnitude in mm/s².
    pub gravity_mm_s2: i64,
    /// Whether the `j == 0` grid row is pinned.
    pub pin_row: bool,
}

impl Default for ClothSpec {
    fn default() -> Self {
        Self {
            res: 4,
            side_mm: 100,
            height_mm: 100,
            iterations: 6,
            dt_ns: 3_333_333,
            gravity_mm_s2: 9810,
            pin_row: true,
        }
    }
}

impl ClothSpec {
    /// Validates all fields.
    pub fn validate(&self) -> Result<(), ClothError> {
        if !(2..=MAX_CLOTH_RES).contains(&self.res) {
            return Err(ClothError::Invalid(format!(
                "cloth res must be in 2..={MAX_CLOTH_RES}"
            )));
        }
        if self.side_mm <= 0 || self.side_mm > 1_000_000 {
            return Err(ClothError::Invalid(
                "cloth side_mm must be in 1..=1000000".to_owned(),
            ));
        }
        if self.height_mm.abs() > 1_000_000 {
            return Err(ClothError::Invalid(
                "cloth height_mm must be within ±1000000".to_owned(),
            ));
        }
        if !(1..=64).contains(&self.iterations) {
            return Err(ClothError::Invalid(
                "cloth iterations must be in 1..=64".to_owned(),
            ));
        }
        if self.dt_ns == 0 || self.dt_ns > 1_000_000_000 {
            return Err(ClothError::Invalid(
                "cloth dt_ns must be in 1..=1000000000".to_owned(),
            ));
        }
        if !(0..=100_000).contains(&self.gravity_mm_s2) {
            return Err(ClothError::Invalid(
                "cloth gravity_mm_s2 must be in 0..=100000".to_owned(),
            ));
        }
        Ok(())
    }

    /// Encodes this spec as the `cloth` component map.
    pub fn to_component(&self) -> Result<ComponentValue, ClothError> {
        self.validate()?;
        let mut map = BTreeMap::new();
        map.insert("res".to_owned(), ComponentValue::Int(i64::from(self.res)));
        map.insert("side_mm".to_owned(), ComponentValue::Int(self.side_mm));
        map.insert("height_mm".to_owned(), ComponentValue::Int(self.height_mm));
        map.insert(
            "iterations".to_owned(),
            ComponentValue::Int(i64::from(self.iterations)),
        );
        map.insert("dt_ns".to_owned(), ComponentValue::Int(self.dt_ns as i64));
        map.insert(
            "gravity_mm_s2".to_owned(),
            ComponentValue::Int(self.gravity_mm_s2),
        );
        map.insert("pin_row".to_owned(), ComponentValue::Bool(self.pin_row));
        Ok(ComponentValue::Map(map))
    }

    /// Decodes and validates a `cloth` component map.
    pub fn from_component(value: &ComponentValue) -> Result<Self, ClothError> {
        let ComponentValue::Map(map) = value else {
            return Err(ClothError::Invalid(
                "cloth component must be a map".to_owned(),
            ));
        };
        let int = |key: &str| -> Result<i64, ClothError> {
            match map.get(key) {
                Some(ComponentValue::Int(value)) => Ok(*value),
                Some(_) => Err(ClothError::Invalid(format!(
                    "cloth.{key} must be an integer"
                ))),
                None => Err(ClothError::Invalid(format!("cloth.{key} is missing"))),
            }
        };
        let res = int("res")?;
        let side_mm = int("side_mm")?;
        let height_mm = int("height_mm")?;
        let iterations = int("iterations")?;
        let dt_ns = int("dt_ns")?;
        let gravity_mm_s2 = int("gravity_mm_s2")?;
        let pin_row = match map.get("pin_row") {
            Some(ComponentValue::Bool(value)) => *value,
            Some(_) => {
                return Err(ClothError::Invalid(
                    "cloth.pin_row must be a bool".to_owned(),
                ));
            }
            None => {
                return Err(ClothError::Invalid("cloth.pin_row is missing".to_owned()));
            }
        };
        let spec = Self {
            res: u32::try_from(res)
                .map_err(|_| ClothError::Invalid("cloth.res out of range".to_owned()))?,
            side_mm,
            height_mm,
            iterations: u32::try_from(iterations)
                .map_err(|_| ClothError::Invalid("cloth.iterations out of range".to_owned()))?,
            dt_ns: u64::try_from(dt_ns)
                .map_err(|_| ClothError::Invalid("cloth.dt_ns out of range".to_owned()))?,
            gravity_mm_s2,
            pin_row,
        };
        spec.validate()?;
        Ok(spec)
    }

    /// Vertex count (`res × res`).
    #[must_use]
    pub fn vertex_count(&self) -> usize {
        (self.res * self.res) as usize
    }

    /// Initial rest grid in integer millimetres, row-major `i * res + j`.
    pub fn rest_positions_mm(&self) -> Result<Vec<[i64; 3]>, ClothError> {
        self.validate()?;
        let (rest, _) = grid_cloth_mesh(
            self.res as usize,
            self.side_mm as f32 / 1000.0,
            self.height_mm as f32 / 1000.0,
        )
        .map_err(ClothError::Solver)?;
        Ok(rest
            .into_iter()
            .map(|p| {
                [
                    (p[0] * 1000.0).round() as i64,
                    (p[1] * 1000.0).round() as i64,
                    (p[2] * 1000.0).round() as i64,
                ]
            })
            .collect())
    }

    /// Initial `cloth.positions` component.
    pub fn rest_positions_component(&self) -> Result<ComponentValue, ClothError> {
        Ok(ComponentValue::List(
            self.rest_positions_mm()?
                .into_iter()
                .map(ComponentValue::Vec3i)
                .collect(),
        ))
    }

    /// Pinned row indices (`j == 0`) when [`ClothSpec::pin_row`] is set.
    #[must_use]
    pub fn pin_indices(&self) -> Vec<usize> {
        if self.pin_row {
            grid_pin_row(self.res as usize)
        } else {
            Vec::new()
        }
    }

    /// Builds a fresh [`ClothSim`] with the grid topology and pins.
    fn build_sim(&self, network: &Network) -> Result<ClothSim, ClothError> {
        self.validate()?;
        let (rest, faces) = grid_cloth_mesh(
            self.res as usize,
            self.side_mm as f32 / 1000.0,
            self.height_mm as f32 / 1000.0,
        )
        .map_err(ClothError::Solver)?;
        let options = ClothOptions {
            dt: self.dt_ns as f32 / 1_000_000_000.0,
            iterations: self.iterations as usize,
            gravity: self.gravity_mm_s2 as f32 / 1000.0,
            ..ClothOptions::default()
        };
        let mut sim =
            ClothSim::new(&rest, &faces, &options, network.clone()).map_err(ClothError::Solver)?;
        let pins = self.pin_indices();
        if pins.is_empty() {
            sim.set_pins(&[], &[]).map_err(ClothError::Solver)?;
        } else {
            let rest_mm = self.rest_positions_mm()?;
            let targets: Vec<[f32; 3]> = pins
                .iter()
                .map(|&index| {
                    let p = rest_mm[index];
                    [
                        p[0] as f32 / 1000.0,
                        p[1] as f32 / 1000.0,
                        p[2] as f32 / 1000.0,
                    ]
                })
                .collect();
            sim.set_pins(&pins, &targets).map_err(ClothError::Solver)?;
        }
        Ok(sim)
    }
}

/// Spawns a named `"cloth"` entity with the `cloth` and initial
/// `cloth.positions` components.
pub fn spawn_cloth(scene: &mut Scene, spec: &ClothSpec) -> Result<EntityId, ClothError> {
    let component = spec.to_component()?;
    let positions = spec.rest_positions_component()?;
    let entity = scene.spawn_named("cloth")?;
    if let Err(error) = scene.set_component(entity, CLOTH_COMPONENT, component) {
        return Err(error.into());
    }
    scene.set_component(entity, CLOTH_POSITIONS_COMPONENT, positions)?;
    Ok(entity)
}

struct SimEntry {
    spec: ClothSpec,
    sim: ClothSim,
}

/// Deterministic fixed-step cloth runtime for all `cloth` entities in a scene.
pub struct ClothSystem {
    network: Network,
    sims: BTreeMap<EntityId, SimEntry>,
}

impl Default for ClothSystem {
    fn default() -> Self {
        Self::new(Network::gradient_descent(4.0))
    }
}

impl ClothSystem {
    /// Creates a system using `network` when new cloth entities appear.
    #[must_use]
    pub fn new(network: Network) -> Self {
        Self {
            network,
            sims: BTreeMap::new(),
        }
    }

    /// Number of live cloth simulations.
    #[must_use]
    pub fn sim_count(&self) -> usize {
        self.sims.len()
    }

    /// Advances every cloth entity in `scene` by one step and rewrites
    /// `cloth.positions`.
    ///
    /// All specs, optional pin targets, and optional impulse directives are
    /// validated before any solver or scene state changes. Returns the number
    /// of stepped cloth entities.
    pub fn step_scene(&mut self, scene: &mut Scene) -> Result<usize, ClothError> {
        let ids = scene.entities_with_component(CLOTH_COMPONENT)?;
        if ids.is_empty() {
            self.sims.clear();
            return Ok(0);
        }
        let mut specs = BTreeMap::new();
        let mut pin_targets = BTreeMap::new();
        let mut impulses = BTreeMap::new();
        for &id in &ids {
            let value = scene
                .get_component(id, CLOTH_COMPONENT)?
                .ok_or_else(|| ClothError::Invalid(format!("entity {id} lost cloth component")))?;
            let spec = ClothSpec::from_component(value)?;
            let pins = if spec.pin_row {
                match scene.get_component(id, CLOTH_PINS_COMPONENT)? {
                    Some(value) => Some(parse_pin_targets(value, &spec)?),
                    None => None,
                }
            } else {
                None
            };
            if let Some(value) = scene.get_component(id, CLOTH_IMPULSE_COMPONENT)? {
                impulses.insert(id, parse_impulse(value, &spec)?);
            }
            specs.insert(id, spec);
            pin_targets.insert(id, pins);
        }
        // Prebuild every new/changed simulation before touching live state.
        let mut pending = Vec::new();
        for (&id, spec) in &specs {
            let needs_build = self.sims.get(&id).is_none_or(|entry| &entry.spec != spec);
            if needs_build {
                let sim = spec.build_sim(&self.network)?;
                pending.push((id, spec.clone(), sim));
            }
        }
        self.sims.retain(|id, _| specs.contains_key(id));
        for (id, spec, sim) in pending {
            self.sims.insert(id, SimEntry { spec, sim });
        }
        let mut consumed_impulses = Vec::new();
        for &id in &ids {
            let spec = specs
                .get(&id)
                .ok_or_else(|| ClothError::Invalid(format!("missing spec for {id}")))?;
            let entry = self
                .sims
                .get_mut(&id)
                .ok_or_else(|| ClothError::Invalid(format!("missing sim for {id}")))?;
            let pins = spec.pin_indices();
            if pins.is_empty() {
                entry.sim.set_pins(&[], &[]).map_err(ClothError::Solver)?;
            } else {
                let rest = spec.rest_positions_mm()?;
                let targets: Vec<[f32; 3]> = match pin_targets.get(&id) {
                    Some(Some(list)) => list.clone(),
                    _ => pins
                        .iter()
                        .map(|&index| {
                            let p = rest[index];
                            [
                                p[0] as f32 / 1000.0,
                                p[1] as f32 / 1000.0,
                                p[2] as f32 / 1000.0,
                            ]
                        })
                        .collect(),
                };
                entry
                    .sim
                    .set_pins(&pins, &targets)
                    .map_err(ClothError::Solver)?;
            }
            if let Some((vertex, delta)) = impulses.get(&id) {
                entry
                    .sim
                    .apply_velocity_impulse(*vertex, *delta)
                    .map_err(ClothError::Solver)?;
                consumed_impulses.push(id);
            }
            entry.sim.step().map_err(ClothError::Solver)?;
            let component = positions_component(&entry.sim.positions());
            scene.set_component(id, CLOTH_POSITIONS_COMPONENT, component)?;
        }
        for id in consumed_impulses {
            scene.remove_component(id, CLOTH_IMPULSE_COMPONENT)?;
        }
        Ok(ids.len())
    }

    fn encode_state(&self) -> String {
        let mut out = String::from("trit-cloth-system 1\n");
        for (id, entry) in &self.sims {
            out.push_str(&format!(
                "sim {} {} {} {} {} {} {} {}\n",
                id,
                entry.spec.res,
                entry.spec.side_mm,
                entry.spec.height_mm,
                entry.spec.iterations,
                entry.spec.dt_ns,
                entry.spec.gravity_mm_s2,
                u8::from(entry.spec.pin_row)
            ));
            out.push_str(&entry.sim.snapshot_text());
            out.push_str("end\n");
        }
        out
    }

    fn decode_state(&self, text: &str) -> Result<BTreeMap<EntityId, SimEntry>, String> {
        let mut lines = text.lines();
        if lines.next() != Some("trit-cloth-system 1") {
            return Err("bad cloth system state header".to_owned());
        }
        let all: Vec<&str> = lines.collect();
        let mut index = 0;
        let mut sims = BTreeMap::new();
        while index < all.len() {
            let line = all[index].trim_end();
            if line.is_empty() {
                index += 1;
                continue;
            }
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens.first() != Some(&"sim") || tokens.len() != 9 {
                return Err(format!("bad cloth system sim header: {line}"));
            }
            let id = EntityId::new(
                tokens[1]
                    .parse::<u64>()
                    .map_err(|_| "bad cloth entity id".to_owned())?,
            )
            .ok_or_else(|| "cloth entity id must be non-zero".to_owned())?;
            let parse_i64 = |slot: usize| -> Result<i64, String> {
                tokens[slot]
                    .parse::<i64>()
                    .map_err(|_| format!("bad cloth spec field {}", tokens[slot]))
            };
            let res =
                u32::try_from(parse_i64(2)?).map_err(|_| "cloth res out of range".to_owned())?;
            let iterations = u32::try_from(parse_i64(5)?)
                .map_err(|_| "cloth iterations out of range".to_owned())?;
            let dt_ns =
                u64::try_from(parse_i64(6)?).map_err(|_| "cloth dt_ns out of range".to_owned())?;
            let pin_row = match tokens[8] {
                "0" => false,
                "1" => true,
                _ => return Err("bad cloth pin_row flag".to_owned()),
            };
            let spec = ClothSpec {
                res,
                side_mm: parse_i64(3)?,
                height_mm: parse_i64(4)?,
                iterations,
                dt_ns,
                gravity_mm_s2: parse_i64(7)?,
                pin_row,
            };
            index += 1;
            let start = index;
            while index < all.len() && all[index] != "end" {
                index += 1;
            }
            if index >= all.len() {
                return Err("cloth system state missing end marker".to_owned());
            }
            let mut snapshot = String::new();
            for line in &all[start..index] {
                snapshot.push_str(line);
                snapshot.push('\n');
            }
            index += 1;
            let mut sim = spec
                .build_sim(&self.network)
                .map_err(|error| error.to_string())?;
            sim.restore_snapshot_text(&snapshot)?;
            if sims.insert(id, SimEntry { spec, sim }).is_some() {
                return Err("duplicate cloth entity in system state".to_owned());
            }
        }
        Ok(sims)
    }
}

impl System for ClothSystem {
    fn run(&mut self, ctx: &mut SystemContext<'_>) -> Result<(), SystemError> {
        self.step_scene(ctx.scene)
            .map(|_| ())
            .map_err(|error| SystemError::new(error.to_string()))
    }

    fn save_state(&self) -> Option<String> {
        Some(self.encode_state())
    }

    fn load_state(&mut self, state: &str) -> Result<(), String> {
        let decoded = self.decode_state(state)?;
        self.sims = decoded;
        Ok(())
    }
}

/// Registers `system` in a [`SceneRuntime`]'s `Update` stage.
pub fn add_cloth_system(runtime: &mut SceneRuntime, system: ClothSystem) -> Result<(), ClothError> {
    runtime
        .schedule_mut()
        .add_system(Stage::Update, CLOTH_SYSTEM_NAME, Box::new(system))?;
    Ok(())
}

/// Records `frames` deterministic steps of `system` into a [`SceneReplay`].
///
/// `commands_for(frame, &scene)` supplies per-frame [`SceneReplayCommand`]s
/// (for example editing `cloth.pins` or injecting `cloth.impulse`); commands
/// are applied through the recorder before the cloth closure runs.
pub fn record_cloth_replay<F>(
    scene: &mut Scene,
    system: &mut ClothSystem,
    dt_ns: u64,
    frames: usize,
    mut commands_for: F,
) -> Result<SceneReplay, ClothError>
where
    F: FnMut(usize, &Scene) -> Vec<SceneReplayCommand>,
{
    let mut recorder = SceneReplayRecorder::new(scene, dt_ns)?;
    let mut step_error = None;
    for frame in 0..frames {
        let commands = commands_for(frame, scene);
        recorder.step_with(scene, &commands, |scene, _dt| {
            if step_error.is_none() {
                if let Err(error) = system.step_scene(scene) {
                    step_error = Some(error);
                }
            }
        })?;
        if let Some(error) = step_error {
            return Err(error);
        }
    }
    Ok(recorder.finish())
}

/// Plays `replay` with `system` as the per-frame cloth closure.
///
/// Returns the replay report; call [`SceneReplayReport::is_clean`] to check
/// for divergence. Any cloth error encountered during playback is returned as
/// `Err` after playback finishes.
pub fn play_cloth_replay(
    replay: &SceneReplay,
    system: &mut ClothSystem,
) -> Result<SceneReplayReport, ClothError> {
    let mut step_error = None;
    let report = replay.play_with(|scene, _dt| {
        if step_error.is_none() {
            if let Err(error) = system.step_scene(scene) {
                step_error = Some(error);
            }
        }
    })?;
    if let Some(error) = step_error {
        return Err(error);
    }
    Ok(report)
}

fn parse_vec3i_list(
    value: &ComponentValue,
    expected: usize,
    what: &str,
) -> Result<Vec<[f32; 3]>, ClothError> {
    let ComponentValue::List(items) = value else {
        return Err(ClothError::Invalid(format!("{what} must be a list")));
    };
    if items.len() != expected {
        return Err(ClothError::Invalid(format!(
            "{what} must have {expected} entries, got {}",
            items.len()
        )));
    }
    let mut out = Vec::with_capacity(expected);
    for item in items {
        let ComponentValue::Vec3i(p) = item else {
            return Err(ClothError::Invalid(format!("{what} entries must be vec3i")));
        };
        out.push([
            p[0] as f32 / 1000.0,
            p[1] as f32 / 1000.0,
            p[2] as f32 / 1000.0,
        ]);
    }
    Ok(out)
}

fn parse_pin_targets(
    value: &ComponentValue,
    spec: &ClothSpec,
) -> Result<Vec<[f32; 3]>, ClothError> {
    let count = grid_pin_row(spec.res as usize).len();
    parse_vec3i_list(value, count, CLOTH_PINS_COMPONENT)
}

fn parse_impulse(
    value: &ComponentValue,
    spec: &ClothSpec,
) -> Result<(usize, [f32; 3]), ClothError> {
    let ComponentValue::Map(map) = value else {
        return Err(ClothError::Invalid(
            "cloth.impulse must be a map".to_owned(),
        ));
    };
    let vertex = match map.get("vertex") {
        Some(ComponentValue::Int(v)) => usize::try_from(*v)
            .map_err(|_| ClothError::Invalid("cloth.impulse.vertex out of range".to_owned()))?,
        _ => {
            return Err(ClothError::Invalid(
                "cloth.impulse.vertex must be an integer".to_owned(),
            ));
        }
    };
    let velocity = match map.get("velocity_mm_s") {
        Some(ComponentValue::Vec3i(v)) => [
            v[0] as f32 / 1000.0,
            v[1] as f32 / 1000.0,
            v[2] as f32 / 1000.0,
        ],
        _ => {
            return Err(ClothError::Invalid(
                "cloth.impulse.velocity_mm_s must be vec3i".to_owned(),
            ));
        }
    };
    if vertex >= spec.vertex_count() {
        return Err(ClothError::Invalid(format!(
            "cloth.impulse.vertex {vertex} out of range ({})",
            spec.vertex_count()
        )));
    }
    Ok((vertex, velocity))
}

fn positions_component(positions: &[[f32; 3]]) -> ComponentValue {
    ComponentValue::List(
        positions
            .iter()
            .map(|p| {
                ComponentValue::Vec3i([
                    (p[0] * 1000.0).round() as i64,
                    (p[1] * 1000.0).round() as i64,
                    (p[2] * 1000.0).round() as i64,
                ])
            })
            .collect(),
    )
}

/// Reads a `cloth.positions` component back as `[x_mm, y_mm, z_mm]` triples.
pub fn read_cloth_positions(scene: &Scene, entity: EntityId) -> Result<Vec<[i64; 3]>, ClothError> {
    let value = scene
        .get_component(entity, CLOTH_POSITIONS_COMPONENT)?
        .ok_or_else(|| ClothError::Invalid("entity has no cloth.positions".to_owned()))?;
    let ComponentValue::List(items) = value else {
        return Err(ClothError::Invalid(
            "cloth.positions must be a list".to_owned(),
        ));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let ComponentValue::Vec3i(p) = item else {
            return Err(ClothError::Invalid(
                "cloth.positions entries must be vec3i".to_owned(),
            ));
        };
        out.push(*p);
    }
    Ok(out)
}

/// Builds a `cloth.pins` component value from millimetre targets.
pub fn pins_component(targets_mm: &[[i64; 3]]) -> ComponentValue {
    ComponentValue::List(
        targets_mm
            .iter()
            .map(|p| ComponentValue::Vec3i(*p))
            .collect(),
    )
}

/// Builds a one-shot `cloth.impulse` component from vertex and mm/s delta.
pub fn impulse_component(vertex: usize, velocity_mm_s: [i64; 3]) -> ComponentValue {
    let mut map = BTreeMap::new();
    map.insert("vertex".to_owned(), ComponentValue::Int(vertex as i64));
    map.insert(
        "velocity_mm_s".to_owned(),
        ComponentValue::Vec3i(velocity_mm_s),
    );
    ComponentValue::Map(map)
}
