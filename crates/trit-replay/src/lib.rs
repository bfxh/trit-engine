//! **L3 · replay** — deterministic command replay, world digests and reproducible gameplay RNG.
//!
//! This crate closes the "same command log, same world" gap for headless engine code.
//! It is std-only and does not touch physics, rendering, audio or any GUI: commands are
//! applied through the public [`trit_world::World`] API, and a replay is plain data
//! (initial scene text, a fixed tick length, command frames and digests).
//!
//! # Commands and zones
//!
//! [`ReplayCommand`] is the replayable command set: `SpawnBox`, `SpawnCapsule`,
//! `Despawn`, `Teleport`, `SetVelocity`, `SetBodyAsset`, `SetBodyFilter`,
//! `ResizeBodyBox`, `ResizeBodyCapsule`, `ApplyBodyImpulse`,
//! `ApplyBodyAngularImpulse`, `WakeAllBodies`, `SetBodyFriction`, `SetWorldSleeping`,
//! `SetBodySleeping`, `SetStaticFriction`, `SetBodyOrientation`, `SetBodySpin`,
//! `AddStatic`, `AddStaticCapsule`, `RemoveStatic`, `MoveStatic`, `SetStaticFilter`,
//! `SetStaticAsset`, `SetStaticRollingGrip`, `AddPlatform`, `AddCapsulePlatform`,
//! `SetPlatformVelocity`, `SetPlatformFriction`, `SetPlatformRollingGrip`,
//! `AddTrigger`, `RemoveTrigger`, `SetBounds`, `AddField`, `SetField`,
//! `RemoveField`, `ClearFields`, `AddJoint`, `SetJoint`, `SetJointSettings`,
//! `SetJointAngle`, `RemoveJoint`, `ClearJoints` and `Signal`.
//! `From<trit_mod::Command>` converts mod commands (`SpawnBox` gets `asset = 0`,
//! `EmitSignal` becomes `Signal`), so mod host output can be recorded directly.
//! [`apply_command`] validates everything before mutating and leaves the world
//! unchanged on error:
//!
//! - **Zones are never created implicitly.** `World::spawn` creates a zone on first
//!   use, while `despawn`, `teleport_body`, `set_velocity` and `set_body_asset` fail
//!   for a missing zone. Replay resolves that asymmetry strictly: every zone-bearing
//!   command requires the zone to already exist, and zone `0` is always rejected.
//!   Create zones with `World::zone_mut` before recording; empty zones are written to
//!   scene text, so a replay rebuilt from the initial text has the same zones.
//! - `SpawnBox` needs every half extent `> 0`, checked `center ± half`, a non-zero
//!   existing zone and at most [`MAX_BOX_CELLS`] touched broad-phase cells (computed
//!   from the zone grid's `cell_mm` with `div_euclid`, so an enormous box is refused
//!   instead of exhausting memory during grid insertion).
//! - `AddStatic` needs `min <= max`, checked `max - min` and the same cell budget.
//! - `Teleport` needs an existing body and checked `center ± half`; `SetVelocity`,
//!   `SetBodyAsset`, `SetBodyFriction`, `SetBodyOrientation`, `SetBodySpin`, `Despawn`,
//!   `RemoveStatic` need the target to exist. Orientation is normalised by the world
//!   setter, spin is clamped to `MAX_BODY_SPIN_MRAD_S`, and body friction must be
//!   `0..=1000` per mille (above 1000 is rejected as `InvalidBodyFriction`).
//!   `SetWorldSleeping` toggles automatic sleeping islands, `SetBodySleeping`
//!   requires a dynamic body (immovable bodies are rejected) and
//!   `SetStaticFriction` requires an existing static and a coefficient at most
//!   1000 (`InvalidStaticFriction`). The v10 physics commands validate their
//!   targets, domains (`0..=1000`‰ grip/friction), capsule shapes, body cell
//!   budgets and moved static envelopes before mutating; impulse commands reject
//!   massless bodies as `ImmobileBody`, and capsule statics may be translated but
//!   not resized (`InvalidStaticResize`).
//! - `Signal` only emits text (at most [`MAX_SIGNAL_BYTES`] UTF-8 bytes) and never
//!   changes the world.
//!
//! # Digests
//!
//! [`digest_world`] hashes [`World::to_scene_text`] with 128-bit FNV-1a and returns a
//! [`WorldDigest`] (32 hex digits, `Display`/`FromStr`/`to_hex`/`as_bytes`). It is a
//! **non-cryptographic** change detector for comparing world states and locating replay
//! divergence; it is not a signature, MAC or collision-resistant hash. The binary
//! replay format uses 64-bit FNV-1a for its whole-file checksum, with the same caveat.
//!
//! # Recording and playback
//!
//! [`ReplayRecorder::new`] captures the world's canonical scene text and digest and a
//! fixed `dt_ns` (`1..=MAX_DT_NS`; zero is rejected). [`ReplayRecorder::step`] snapshots
//! the current world text, applies the frame's commands in order, calls
//! `world.tick(dt_ns)`, digests the world and appends a [`ReplayFrame`] (commands plus
//! post-tick digest). If any command fails, the world is restored from the snapshot with
//! `World::from_scene_text`, the recorder neither grows nor advances its frame counter,
//! and the command's error is returned.
//!
//! [`Replay::play`] rebuilds the world from the initial text, checks the initial digest,
//! runs every frame through the same [`apply_command`] plus `world.tick(dt_ns)`, and
//! compares the post-tick digest with the recorded one. Playback never fails silently:
//! on the first mismatch (or a command that fails to apply) it stops and returns a
//! [`ReplayReport`] with `divergence = Some(`[`ReplayDivergence`]`)`, `frames_played` and
//! `final_digest`. Use [`ReplayReport::is_clean`] or [`ReplayReport::into_result`] to be
//! explicit about success. [`Replay::play_with`] runs a hook after each tick and before
//! the digest, for observation (capturing scene text) or to inject changes in tests and
//! prove that divergence is detected.
//!
//! Determinism scope: playback reproduces what the canonical scene text captures.
//! Transient solver history that `World::to_scene_text` intentionally does not
//! serialize (contact warm-start caches, sleep idle counters or platform-rider carry
//! state) is reset when a world is rebuilt. Sleeping enablement and the sleeping-body
//! set (scene v19), per-static friction, and the solver options `push_passes`,
//! `swept`, `sweep_passes`, `impulses`, `max_slides` and `contacts` (scene v20) are
//! serialized, so a replay rebuilt from its initial text uses the same solver
//! configuration. Record from a freshly built or text-restored world for strict
//! reproducibility;
//! if omitted transient state would influence a tick, playback reports a divergence
//! rather than passing silently.
//!
//! # Binary format and files
//!
//! [`Replay::to_bytes`] and [`Replay::from_bytes`] use a versioned little-endian format:
//! magic `TRITREPLAY`, current version `10` (older versions still decode), a 64-bit FNV-1a checksum and the payload (dt, initial
//! world text, initial digest, frames). Decoding validates every length against its
//! limit before allocating, rejects truncated/trailing data, unknown command tags,
//! invalid UTF-8, zero or oversized `dt_ns`, duplicate or skipped frame indices, bad
//! checksums, and checks that the decoded initial text parses and digests to the stored
//! initial digest. [`Replay::save`] writes a sibling `create_new` temp file, fsyncs it
//! and renames it over the destination; a failed write or rename removes the temp file
//! and keeps the old destination (for example a locked file on Windows). [`Replay::load`]
//! bounds the file size before reading it.
//!
//! # Reproducible randomness
//!
//! [`DeterministicRng`] is SplitMix64: `from_seed`, `from_state`/`state`, `next_u64`,
//! unbiased `next_below` (rejection sampling; `upper == 0` is [`RngError::ZeroUpper`])
//! and `next_bool`. It is reproducible across platforms and **not cryptographic**; never
//! use it for keys, tokens or anything needing unpredictability.
//!
//! # Limits
//!
//! | Limit | Value |
//! |-------|-------|
//! | [`MAX_BOX_CELLS`] | 1,048,576 broad-phase cells per spawned/added box |
//! | [`MAX_FRAMES`] | 250,000 frames per replay |
//! | [`MAX_COMMANDS_PER_FRAME`] | 1,024 commands per frame |
//! | [`MAX_FRAME_COMMAND_BYTES`] | 64 KiB encoded command bytes per frame |
//! | [`MAX_SIGNAL_BYTES`] | 1,024 UTF-8 bytes per signal |
//! | [`MAX_INITIAL_WORLD_BYTES`] | 8 MiB initial scene text |
//! | [`MAX_REPLAY_BYTES`] | 16 MiB encoded replay file |
//! | [`MAX_DT_NS`] | 1 second fixed step |
//!
//! # Out of scope
//!
//! No physics solver changes, no renderer/GUI, no real audio device, no networking, no
//! encryption or authentication (the digests and checksums are not cryptographic), no
//! serde support, and no automatic capture of frame-loop input: the caller supplies the
//! command list for each fixed step.
//!
//! # Example
//!
//! ```
//! use trit_replay::{ReplayCommand, ReplayRecorder};
//! use trit_world::World;
//!
//! let mut world = World::new(2_000);
//! world.zone_mut(1); // zones exist before replay commands target them
//! let mut recorder = ReplayRecorder::new(&world, 1_000_000_000 / 60).unwrap();
//! let digest = recorder
//!     .step(
//!         &mut world,
//!         &[ReplayCommand::SpawnBox {
//!             zone: 1,
//!             center_mm: [0, 100, 0],
//!             half_mm: [50, 50, 50],
//!             velocity_mm_s: [600, 0, 0],
//!             mass: 1,
//!             asset: 0,
//!         }],
//!     )
//!     .unwrap();
//! let replay = recorder.finish();
//!
//! let bytes = replay.to_bytes();
//! let decoded = trit_replay::Replay::from_bytes(&bytes).unwrap();
//! let report = decoded.play().unwrap();
//! assert!(report.is_clean());
//! assert_eq!(report.final_digest, digest);
//! assert_eq!(decoded.frames()[0].digest(), digest);
//! ```
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod codec;
mod command;
mod digest;
mod error;
mod net_codec;
mod net_replay;
mod replay;
mod rng;
mod runtime_codec;
mod runtime_replay;
mod scene_codec;
mod scene_command;
mod scene_replay;

pub use command::{apply_command, ReplayCommand, ReplayEffect, MAX_BOX_CELLS};
pub use digest::{digest_world, WorldDigest};
pub use error::{ParseDigestError, ReplayError, RngError};
pub use net_replay::{
    digest_net_runtime, NetInput, NetReplayDivergence, NetReplayError, NetReplayFrame,
    NetReplayReport, SceneNetReplay, SceneNetReplayRecorder,
};
pub use replay::{
    Replay, ReplayDivergence, ReplayEffectCounts, ReplayFrame, ReplayRecorder, ReplayReport,
};
pub use rng::DeterministicRng;
pub use runtime_replay::{
    digest_scene_runtime, RuntimeReplayDivergence, RuntimeReplayError, RuntimeReplayFrame,
    RuntimeReplayReport, SceneRuntimeReplay, SceneRuntimeReplayRecorder,
};
pub use scene_command::{
    apply_scene_command, SceneReplayCommand, SceneReplayEffect, SceneReplayEffectCounts,
};
pub use scene_replay::{
    digest_scene, SceneReplay, SceneReplayDivergence, SceneReplayError, SceneReplayFrame,
    SceneReplayRecorder, SceneReplayReport,
};

/// Maximum number of frames one recording may hold.
///
/// Combined with the 28-byte fixed frame header this bounds an empty-frame replay to
/// 7 MB, below [`MAX_REPLAY_BYTES`].
pub const MAX_FRAMES: usize = 250_000;

/// Maximum number of commands in one frame.
pub const MAX_COMMANDS_PER_FRAME: usize = 1_024;

/// Maximum encoded command bytes in one frame (tag bytes and payloads).
///
/// A single `Signal` costs `5 + payload` bytes; a `SpawnBox` costs 93 bytes.
pub const MAX_FRAME_COMMAND_BYTES: usize = 64 * 1024;

/// Maximum UTF-8 byte length of one `Signal` payload.
pub const MAX_SIGNAL_BYTES: usize = 1_024;

/// Maximum byte length of the initial world scene text a recording may capture.
pub const MAX_INITIAL_WORLD_BYTES: usize = 8 * 1024 * 1024;

/// Maximum byte length of an encoded replay file (header, initial text and all frames).
pub const MAX_REPLAY_BYTES: usize = 16 * 1024 * 1024;

/// Maximum byte length of an encoded generic scene replay file (header, initial
/// scene text and all frames).
pub const MAX_SCENE_REPLAY_BYTES: usize = 16 * 1024 * 1024;

/// Maximum accepted fixed replay step, in nanoseconds (one second).
///
/// Steps must be in `1..=MAX_DT_NS`; zero is [`ReplayError::ZeroDt`] and larger values
/// are refused before a tick to avoid pathological solver sub-stepping. The
/// runtime replay format applies the same range.
pub const MAX_DT_NS: u64 = 1_000_000_000;

/// Maximum byte length of the initial runtime checkpoint text a runtime replay
/// may capture (32 MiB, equal to the scene runtime checkpoint limit).
pub const MAX_INITIAL_RUNTIME_BYTES: usize = 32 * 1024 * 1024;

/// Maximum byte length of an encoded runtime replay file (header, initial
/// checkpoint text and all frames).
pub const MAX_RUNTIME_REPLAY_BYTES: usize = 64 * 1024 * 1024;

/// Maximum number of network inputs recorded in one replay frame.
pub const MAX_NET_INPUTS_PER_FRAME: usize = 256;

/// Maximum total encoded payload bytes of the inputs of one network replay frame.
pub const MAX_NET_FRAME_INPUT_BYTES: usize = 64 * 1024;

/// Maximum byte length of an encoded network replay file (header, initial
/// checkpoint text and all frames).
pub const MAX_NET_REPLAY_BYTES: usize = 64 * 1024 * 1024;
