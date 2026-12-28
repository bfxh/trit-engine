//! Session checkpoints reuse scene text; the destination keeps its graph and asset table.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::str::{FromStr, Lines, SplitWhitespace};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_cloth::ClothSystem;
use trit_kernel::{FrameId, Vec3Mm, WorldPos};
use trit_latency::{FrameClock, PresentPolicy};
use trit_scene::Scene;
use trit_view_adapter::{CameraDrive, CameraDriveState};
use trit_world::{SceneError, WorldSet};

use crate::runtime_cloth::RuntimeCloth;
use crate::timers::{TimerSnapshot, Timers};
use crate::{CameraFollow, GameState, Runtime, SceneId, SceneView, TimerError};

const HEADER: &str = "TRIT_RUNTIME_CHECKPOINT 2";
const HEADER_V1: &str = "TRIT_RUNTIME_CHECKPOINT 1";
const CLOTH_MARKER: &str = "\n#trit-runtime-cloth\n";
static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// One cloth layer captured in a runtime checkpoint.
#[derive(Clone, Debug)]
struct ClothCheckpoint {
    scene_id: u32,
    scene_text: String,
    state_text: String,
}

struct ValidatedCloth {
    scene_id: u32,
    scene: Scene,
    state_text: String,
}

/// Persistent session state; graph and asset bytes must already match at the destination.
#[derive(Clone, Debug)]
pub struct RuntimeCheckpoint {
    worlds: String,
    camera: WorldPos,
    prev_camera: WorldPos,
    drive: CameraDriveState,
    next_frame: u64,
    next_tick: u64,
    step_ns: Option<u64>,
    max_steps: u32,
    accumulator_ns: u64,
    state: GameState,
    render_enabled: bool,
    interpolation_alpha: f32,
    position_interpolation: bool,
    camera_extrapolation: bool,
    policy: PresentPolicy,
    rendered_frames: u64,
    skipped_frames: u64,
    scene_ids: Vec<SceneId>,
    next_scene_id: u32,
    views: Vec<SceneView>,
    active_scene: usize,
    camera_follow: Option<CameraFollow>,
    timers: TimerSnapshot,
    cloth: Vec<ClothCheckpoint>,
}

/// A checkpoint could not be parsed, validated, committed, or restored.
#[derive(Debug)]
pub enum CheckpointError {
    /// File access or atomic replacement failed.
    Io(io::Error),
    /// Version, syntax, or session invariants are invalid.
    Invalid(String),
    /// The existing scene parser rejected the worlds.
    Scene(SceneError),
    /// Timer handles or deadlines are invalid.
    Timer(TimerError),
    /// A cloth scene or solver snapshot is invalid.
    Cloth(String),
    /// A camera references a frame absent from the destination graph.
    MissingFrame(FrameId),
    /// Restoring into a terminal runtime is forbidden.
    Shutdown,
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "checkpoint file: {error}"),
            Self::Invalid(message) => write!(f, "invalid checkpoint: {message}"),
            Self::Scene(error) => write!(f, "checkpoint worlds: {error}"),
            Self::Timer(error) => write!(f, "checkpoint timers: {error}"),
            Self::Cloth(error) => write!(f, "checkpoint cloth: {error}"),
            Self::MissingFrame(id) => write!(f, "checkpoint camera frame is missing: {id}"),
            Self::Shutdown => f.write_str("cannot restore a shut-down runtime"),
        }
    }
}

impl std::error::Error for CheckpointError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Scene(error) => Some(error),
            Self::Timer(error) => Some(error),
            Self::Invalid(_) | Self::Cloth(_) | Self::MissingFrame(_) | Self::Shutdown => None,
        }
    }
}

impl From<io::Error> for CheckpointError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<SceneError> for CheckpointError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

impl From<TimerError> for CheckpointError {
    fn from(error: TimerError) -> Self {
        Self::Timer(error)
    }
}

impl RuntimeCheckpoint {
    /// Next simulation tick to run after this checkpoint.
    pub fn next_tick(&self) -> u64 {
        self.next_tick
    }

    /// Next frame id to issue after this checkpoint.
    pub fn next_frame(&self) -> u64 {
        self.next_frame
    }

    /// Number of attached scenes captured by this checkpoint.
    pub fn scene_count(&self) -> usize {
        self.scene_ids.len()
    }

    /// Game state captured by this checkpoint.
    pub fn state(&self) -> GameState {
        self.state
    }

    /// Encode a versioned session header followed by the existing worlds format.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{HEADER}");
        let _ = writeln!(out, "next_frame {}", self.next_frame);
        let _ = writeln!(out, "next_tick {}", self.next_tick);
        let _ = writeln!(out, "state {}", self.state.name());
        let _ = writeln!(out, "step_ns {}", optional(self.step_ns));
        let _ = writeln!(out, "max_steps {}", self.max_steps);
        let _ = writeln!(out, "accumulator_ns {}", self.accumulator_ns);
        let _ = writeln!(out, "render_enabled {}", self.render_enabled);
        let _ = writeln!(out, "interpolation_alpha {}", self.interpolation_alpha);
        let _ = writeln!(
            out,
            "position_interpolation {}",
            self.position_interpolation
        );
        let _ = writeln!(out, "camera_extrapolation {}", self.camera_extrapolation);
        let _ = writeln!(
            out,
            "policy {} {} {}",
            self.policy.queue_depth, self.policy.vsync, self.policy.late_latch
        );
        let _ = writeln!(
            out,
            "frame_counts {} {}",
            self.rendered_frames, self.skipped_frames
        );
        let _ = writeln!(out, "camera {}", position(self.camera));
        let _ = writeln!(out, "prev_camera {}", position(self.prev_camera));
        let _ = writeln!(
            out,
            "drive_yaw {} {}",
            self.drive.yaw_deg, self.drive.yaw_target_deg
        );
        let _ = writeln!(
            out,
            "drive_pitch {} {}",
            self.drive.pitch_deg, self.drive.pitch_target_deg
        );
        let _ = writeln!(
            out,
            "drive_sensitivity {}",
            self.drive.sensitivity_deg_per_px
        );
        let _ = writeln!(out, "drive_max_pitch {}", self.drive.max_pitch_deg);
        let _ = writeln!(
            out,
            "drive_tau_ns {}",
            optional(self.drive.smoothing_tau_ns)
        );
        let _ = writeln!(out, "next_scene_id {}", self.next_scene_id);
        let _ = writeln!(out, "active_scene {}", self.active_scene);
        let _ = writeln!(out, "scene_count {}", self.scene_ids.len());
        for (id, view) in self.scene_ids.iter().zip(&self.views) {
            let _ = writeln!(
                out,
                "scene {} {} {}",
                id.get(),
                position(view.camera),
                position(view.prev_camera)
            );
        }
        match self.camera_follow {
            Some(follow) => {
                let _ = writeln!(
                    out,
                    "camera_follow {} {} {} {}",
                    follow.scene.get(),
                    follow.zone,
                    follow.body,
                    follow.eye_mm
                );
            }
            None => {
                let _ = writeln!(out, "camera_follow none");
            }
        }
        let _ = writeln!(
            out,
            "timer_clock {} {}",
            self.timers.elapsed, self.timers.next_id
        );
        let _ = writeln!(out, "timer_count {}", self.timers.entries.len());
        for (id, due, interval) in &self.timers.entries {
            let _ = writeln!(out, "timer {id} {due} {}", optional(*interval));
        }
        let _ = writeln!(out, "worlds");
        out.push_str(&self.worlds);
        if !self.cloth.is_empty() {
            out.push_str(CLOTH_MARKER);
            for cloth in &self.cloth {
                let _ = writeln!(
                    out,
                    "cloth {} {} {}",
                    cloth.scene_id,
                    cloth.scene_text.len(),
                    cloth.state_text.len()
                );
                out.push_str(&cloth.scene_text);
                out.push_str(&cloth.state_text);
            }
        }
        out
    }

    /// Parse strictly; destination frame references are checked when restoring.
    pub fn from_text(text: &str) -> Result<Self, CheckpointError> {
        let (header, rest) = text
            .split_once("\nworlds\n")
            .or_else(|| text.split_once("\r\nworlds\r\n"))
            .ok_or_else(|| invalid("missing worlds separator"))?;
        let (worlds, cloth_block) = match rest.split_once(CLOTH_MARKER) {
            Some((worlds, block)) => (worlds, Some(block)),
            None => (rest, None),
        };
        let mut reader = Reader {
            lines: header.lines(),
        };
        let version = match reader.lines.next() {
            Some(HEADER) => 2,
            Some(HEADER_V1) => 1,
            _ => return Err(invalid("unsupported version header")),
        };
        if version == 1 && cloth_block.is_some() {
            return Err(invalid("version 1 checkpoint cannot contain cloth layers"));
        }
        let next_frame = reader.scalar("next_frame")?;
        let next_tick = reader.scalar("next_tick")?;
        let state = match reader.scalar::<String>("state")?.as_str() {
            "boot" => GameState::Boot,
            "running" => GameState::Running,
            "paused" => GameState::Paused,
            "headless" => GameState::Headless,
            "shutdown" => GameState::Shutdown,
            _ => return Err(invalid("unknown state")),
        };
        let mut field = reader.field("step_ns")?;
        let step_ns = field.optional()?;
        field.end()?;
        let max_steps = reader.scalar("max_steps")?;
        let accumulator_ns = reader.scalar("accumulator_ns")?;
        let render_enabled = reader.scalar("render_enabled")?;
        let interpolation_alpha = reader.scalar("interpolation_alpha")?;
        let position_interpolation = reader.scalar("position_interpolation")?;
        let camera_extrapolation = reader.scalar("camera_extrapolation")?;
        let mut field = reader.field("policy")?;
        let policy = PresentPolicy {
            queue_depth: field.number()?,
            vsync: field.number()?,
            late_latch: field.number()?,
        };
        field.end()?;
        let mut field = reader.field("frame_counts")?;
        let rendered_frames = field.number()?;
        let skipped_frames = field.number()?;
        field.end()?;
        let camera = reader.position("camera")?;
        let prev_camera = reader.position("prev_camera")?;
        let mut field = reader.field("drive_yaw")?;
        let yaw_deg = field.number()?;
        let yaw_target_deg = field.number()?;
        field.end()?;
        let mut field = reader.field("drive_pitch")?;
        let pitch_deg = field.number()?;
        let pitch_target_deg = field.number()?;
        field.end()?;
        let sensitivity_deg_per_px = reader.scalar("drive_sensitivity")?;
        let max_pitch_deg = reader.scalar("drive_max_pitch")?;
        let mut field = reader.field("drive_tau_ns")?;
        let smoothing_tau_ns = field.optional()?;
        field.end()?;
        let drive = CameraDriveState {
            yaw_deg,
            yaw_target_deg,
            pitch_deg,
            pitch_target_deg,
            sensitivity_deg_per_px,
            max_pitch_deg,
            smoothing_tau_ns,
        };
        let next_scene_id = reader.scalar("next_scene_id")?;
        let active_scene = reader.scalar("active_scene")?;
        let scene_count: usize = reader.scalar("scene_count")?;
        let mut scene_ids = Vec::new();
        let mut views = Vec::new();
        for _ in 0..scene_count {
            let mut field = reader.field("scene")?;
            scene_ids.push(SceneId(field.number()?));
            views.push(SceneView {
                camera: field.position()?,
                prev_camera: field.position()?,
            });
            field.end()?;
        }
        let mut field = reader.field("camera_follow")?;
        let first = field.token()?;
        let camera_follow = if first == "none" {
            None
        } else {
            Some(CameraFollow {
                scene: SceneId(parse(first, "camera_follow")?),
                zone: field.number()?,
                body: field.number()?,
                eye_mm: field.number()?,
            })
        };
        field.end()?;
        let mut field = reader.field("timer_clock")?;
        let elapsed = field.number()?;
        let next_id = field.number()?;
        field.end()?;
        let timer_count: usize = reader.scalar("timer_count")?;
        let mut entries = Vec::new();
        for _ in 0..timer_count {
            let mut field = reader.field("timer")?;
            entries.push((field.number()?, field.number()?, field.optional()?));
            field.end()?;
        }
        if reader.lines.next().is_some() {
            return Err(invalid("unexpected field before worlds"));
        }
        let cloth = match cloth_block {
            Some(block) => parse_cloth_block(block)?,
            None => Vec::new(),
        };
        let checkpoint = Self {
            worlds: worlds.to_owned(),
            camera,
            prev_camera,
            drive,
            next_frame,
            next_tick,
            step_ns,
            max_steps,
            accumulator_ns,
            state,
            render_enabled,
            interpolation_alpha,
            position_interpolation,
            camera_extrapolation,
            policy,
            rendered_frames,
            skipped_frames,
            scene_ids,
            next_scene_id,
            views,
            active_scene,
            camera_follow,
            timers: TimerSnapshot {
                elapsed,
                next_id,
                entries,
            },
            cloth,
        };
        checkpoint.validate()?;
        Ok(checkpoint)
    }

    /// Stage and rename in the same directory; a failed replacement leaves the old file intact.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), CheckpointError> {
        self.validate()?;
        let path = path.as_ref();
        let name = path
            .file_name()
            .ok_or_else(|| invalid("destination needs a file name"))?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let text = self.to_text();
        for _ in 0..64 {
            let mut stage_name = std::ffi::OsString::from(".");
            stage_name.push(name);
            stage_name.push(format!(
                ".checkpoint-{}-{}.stage",
                std::process::id(),
                NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
            ));
            let stage_path = parent.join(stage_name);
            let mut file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&stage_path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            };
            let stage = StageFile(stage_path);
            let written = file
                .write_all(text.as_bytes())
                .and_then(|()| file.sync_all());
            drop(file);
            written?;
            fs::rename(&stage.0, path).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!(
                        "atomic checkpoint replacement failed (old destination retained): {error}"
                    ),
                )
            })?;
            return Ok(());
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "checkpoint stage names are occupied",
        )
        .into())
    }

    /// Load and validate a session file, without modifying a runtime.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, CheckpointError> {
        Self::from_text(&fs::read_to_string(path)?)
    }

    fn validate(
        &self,
    ) -> Result<(WorldSet, CameraDrive, Timers, Vec<ValidatedCloth>), CheckpointError> {
        let drive =
            CameraDrive::from_state(self.drive).ok_or_else(|| invalid("invalid camera drive"))?;
        if !self.interpolation_alpha.is_finite() || !(0.0..=1.0).contains(&self.interpolation_alpha)
        {
            return Err(invalid("interpolation_alpha must be finite and in 0..=1"));
        }
        if self.policy.validate().is_err() || self.max_steps == 0 {
            return Err(invalid("policy queue depth and max_steps must be nonzero"));
        }
        match self.step_ns {
            Some(step) if step > 0 && self.accumulator_ns < step => {}
            None if self.accumulator_ns == 0 => {}
            _ => {
                return Err(invalid(
                    "accumulator must be below a positive step, or zero without a step",
                ))
            }
        }
        if self.timers.elapsed != self.next_tick {
            return Err(invalid("timer elapsed must equal next_tick"));
        }
        let timers = Timers::restore(self.timers.clone())?;
        let mut ids = BTreeSet::new();
        if self.next_scene_id == 0
            || self
                .scene_ids
                .iter()
                .any(|id| id.get() == 0 || id.get() >= self.next_scene_id || !ids.insert(*id))
        {
            return Err(invalid(
                "scene ids must be unique, nonzero, and below next_scene_id",
            ));
        }
        let worlds = WorldSet::from_scenes_text(&self.worlds)?;
        if worlds.len() != self.scene_ids.len() || self.views.len() != self.scene_ids.len() {
            return Err(invalid("world, view, and scene id counts differ"));
        }
        if (worlds.is_empty() && self.active_scene != 0)
            || (!worlds.is_empty() && self.active_scene >= worlds.len())
        {
            return Err(invalid("active_scene is out of range"));
        }
        if let Some(view) = self.views.get(self.active_scene) {
            if view.camera != self.camera || view.prev_camera != self.prev_camera {
                return Err(invalid("active view must match the current camera"));
            }
        }
        // A followed body may have despawned; its scene handle must still be valid.
        if self
            .camera_follow
            .is_some_and(|follow| !ids.contains(&follow.scene))
        {
            return Err(invalid("camera follow scene is missing"));
        }
        let mut cloth_ids = BTreeSet::new();
        let mut cloth = Vec::with_capacity(self.cloth.len());
        for item in &self.cloth {
            let scene_id = SceneId(item.scene_id);
            if !ids.contains(&scene_id) {
                return Err(invalid("cloth layer references a missing scene"));
            }
            if !cloth_ids.insert(scene_id) {
                return Err(invalid("duplicate cloth layer for one scene"));
            }
            let scene = Scene::from_text(&item.scene_text)
                .map_err(|error| CheckpointError::Cloth(error.to_string()))?;
            ClothSystem::validate_state_text(&item.state_text).map_err(CheckpointError::Cloth)?;
            cloth.push(ValidatedCloth {
                scene_id: item.scene_id,
                scene,
                state_text: item.state_text.clone(),
            });
        }
        Ok((worlds, drive, timers, cloth))
    }
}

impl Runtime {
    /// Capture session state, excluding graph/assets and transient input or latency history.
    pub fn checkpoint(&self) -> RuntimeCheckpoint {
        let mut views = self.views.clone();
        if let Some(view) = views.get_mut(self.active_scene) {
            *view = SceneView {
                camera: self.camera,
                prev_camera: self.prev_camera,
            };
        }
        RuntimeCheckpoint {
            worlds: self.scenes.to_scenes_text(),
            camera: self.camera,
            prev_camera: self.prev_camera,
            drive: self.drive.snapshot(),
            next_frame: self.next_frame,
            next_tick: self.next_tick,
            step_ns: self.step_ns,
            max_steps: self.max_steps,
            accumulator_ns: self.accumulator_ns,
            state: self.state.state(),
            render_enabled: self.render_enabled,
            interpolation_alpha: self.interpolation_alpha,
            position_interpolation: self.position_interpolation,
            camera_extrapolation: self.camera_extrapolation,
            policy: self.policy,
            rendered_frames: self.rendered_frames,
            skipped_frames: self.skipped_frames,
            scene_ids: self.scene_ids.clone(),
            next_scene_id: self.next_scene_id,
            views,
            active_scene: self.active_scene,
            camera_follow: self.camera_follow,
            timers: self.timers.snapshot(),
            cloth: self
                .cloth
                .iter()
                .map(|(id, layer)| ClothCheckpoint {
                    scene_id: id.get(),
                    scene_text: layer.scene.to_text(),
                    state_text: layer.system.state_text(),
                })
                .collect(),
        }
    }

    /// Restore atomically into the same graph/asset table, retaining pack metadata; Shutdown refuses.
    pub fn restore_checkpoint(
        &mut self,
        checkpoint: RuntimeCheckpoint,
    ) -> Result<(), CheckpointError> {
        if self.state.state().is_terminal() {
            return Err(CheckpointError::Shutdown);
        }
        let (worlds, drive, timers, cloth) = checkpoint.validate()?;
        for camera in [checkpoint.camera, checkpoint.prev_camera]
            .into_iter()
            .chain(
                checkpoint
                    .views
                    .iter()
                    .flat_map(|view| [view.camera, view.prev_camera]),
            )
        {
            if self.adapter.graph().get(camera.frame).is_none() {
                return Err(CheckpointError::MissingFrame(camera.frame));
            }
        }
        let mut state = self.state;
        state
            .replay_to(checkpoint.state)
            .map_err(|_| CheckpointError::Shutdown)?;
        // Existing systems keep their loaded network while restoring state.
        let mut existing_cloth = std::mem::take(&mut self.cloth);
        let mut restored_cloth = BTreeMap::new();
        let mut cloth_error = None;
        for item in cloth {
            let scene_id = SceneId(item.scene_id);
            let mut system = existing_cloth
                .remove(&scene_id)
                .map(|layer| layer.system)
                .unwrap_or_default();
            if let Err(error) = system.load_state_text(&item.state_text) {
                cloth_error = Some(CheckpointError::Cloth(error));
                break;
            }
            restored_cloth.insert(scene_id, RuntimeCloth::new(item.scene, system));
        }
        if let Some(error) = cloth_error {
            // Put back every layer that was not consumed (already restored ones
            // are valid states for the same scene).
            for (id, layer) in restored_cloth {
                existing_cloth.insert(id, layer);
            }
            self.cloth = existing_cloth;
            return Err(error);
        }
        // All fallible work is complete before changing any destination field.
        self.cloth = restored_cloth;
        self.scenes = worlds;
        self.camera = checkpoint.camera;
        self.prev_camera = checkpoint.prev_camera;
        self.drive = drive;
        self.last_pose = drive.pose();
        self.next_frame = checkpoint.next_frame;
        self.next_tick = checkpoint.next_tick;
        self.step_ns = checkpoint.step_ns;
        self.max_steps = checkpoint.max_steps;
        self.accumulator_ns = checkpoint.accumulator_ns;
        self.state = state;
        self.render_enabled = checkpoint.render_enabled;
        self.interpolation_alpha = checkpoint.interpolation_alpha;
        self.position_interpolation = checkpoint.position_interpolation;
        self.camera_extrapolation = checkpoint.camera_extrapolation;
        self.policy = checkpoint.policy;
        self.rendered_frames = checkpoint.rendered_frames;
        self.skipped_frames = checkpoint.skipped_frames;
        self.scene_ids = checkpoint.scene_ids;
        self.next_scene_id = checkpoint.next_scene_id;
        self.views = checkpoint.views;
        self.active_scene = checkpoint.active_scene;
        self.camera_follow = checkpoint.camera_follow;
        self.timers = timers;
        self.reset_input();
        self.last_frame_ns = None;
        self.clock = FrameClock::new();
        self.ring.clear();
        self.notifications.clear();
        self.dropped_steps = 0;
        self.dropped_events = 0;
        self.dropped_notifications = 0;
        Ok(())
    }
}

fn invalid(message: impl Into<String>) -> CheckpointError {
    CheckpointError::Invalid(message.into())
}

fn parse_cloth_block(block: &str) -> Result<Vec<ClothCheckpoint>, CheckpointError> {
    let bytes = block.as_bytes();
    let mut cursor = 0usize;
    let mut out = Vec::new();
    while cursor < bytes.len() {
        let line_end = block[cursor..]
            .find('\n')
            .map_or(bytes.len(), |offset| cursor + offset);
        let line = &block[cursor..line_end];
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() != 4 || tokens[0] != "cloth" {
            return Err(invalid("bad cloth layer header"));
        }
        let scene_id: u32 = parse(tokens[1], "cloth scene_id")?;
        let scene_len: usize = parse(tokens[2], "cloth scene_len")?;
        let state_len: usize = parse(tokens[3], "cloth state_len")?;
        let mut offset = if line_end < bytes.len() {
            line_end + 1
        } else {
            line_end
        };
        let scene_end = offset
            .checked_add(scene_len)
            .ok_or_else(|| invalid("cloth scene length overflow"))?;
        let state_end = scene_end
            .checked_add(state_len)
            .ok_or_else(|| invalid("cloth state length overflow"))?;
        if state_end > bytes.len() {
            return Err(invalid("cloth layer payload is truncated"));
        }
        let scene_text = std::str::from_utf8(&bytes[offset..scene_end])
            .map_err(|_| invalid("cloth scene text is not UTF-8"))?
            .to_owned();
        let state_text = std::str::from_utf8(&bytes[scene_end..state_end])
            .map_err(|_| invalid("cloth state text is not UTF-8"))?
            .to_owned();
        out.push(ClothCheckpoint {
            scene_id,
            scene_text,
            state_text,
        });
        offset = state_end;
        cursor = offset;
    }
    Ok(out)
}

fn optional<T: fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "none".into(), |value| value.to_string())
}

fn position(value: WorldPos) -> String {
    format!(
        "{} {} {} {}",
        value.frame.get(),
        value.local_mm.x,
        value.local_mm.y,
        value.local_mm.z
    )
}

fn parse<T: FromStr>(token: &str, field: &str) -> Result<T, CheckpointError> {
    token
        .parse()
        .map_err(|_| invalid(format!("invalid value in {field}")))
}

struct Reader<'a> {
    lines: Lines<'a>,
}

impl<'a> Reader<'a> {
    fn field(&mut self, name: &'static str) -> Result<Field<'a>, CheckpointError> {
        let line = self
            .lines
            .next()
            .ok_or_else(|| invalid(format!("missing {name}")))?;
        let mut tokens = line.split_whitespace();
        if tokens.next() != Some(name) {
            return Err(invalid(format!("expected {name}")));
        }
        Ok(Field { name, tokens })
    }

    fn scalar<T: FromStr>(&mut self, name: &'static str) -> Result<T, CheckpointError> {
        let mut field = self.field(name)?;
        let value = field.number()?;
        field.end()?;
        Ok(value)
    }

    fn position(&mut self, name: &'static str) -> Result<WorldPos, CheckpointError> {
        let mut field = self.field(name)?;
        let value = field.position()?;
        field.end()?;
        Ok(value)
    }
}

struct Field<'a> {
    name: &'static str,
    tokens: SplitWhitespace<'a>,
}

impl<'a> Field<'a> {
    fn token(&mut self) -> Result<&'a str, CheckpointError> {
        self.tokens
            .next()
            .ok_or_else(|| invalid(format!("missing value in {}", self.name)))
    }

    fn number<T: FromStr>(&mut self) -> Result<T, CheckpointError> {
        parse(self.token()?, self.name)
    }

    fn optional<T: FromStr>(&mut self) -> Result<Option<T>, CheckpointError> {
        match self.token()? {
            "none" => Ok(None),
            token => parse(token, self.name).map(Some),
        }
    }

    fn position(&mut self) -> Result<WorldPos, CheckpointError> {
        Ok(WorldPos::new(
            FrameId(self.number()?),
            Vec3Mm::new(self.number()?, self.number()?, self.number()?),
        ))
    }

    fn end(mut self) -> Result<(), CheckpointError> {
        if self.tokens.next().is_some() {
            return Err(invalid(format!("extra value in {}", self.name)));
        }
        Ok(())
    }
}

struct StageFile(PathBuf);

impl Drop for StageFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
