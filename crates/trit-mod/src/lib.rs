//! **L3 · scripting and mod host** — manifest governance, deterministic bytecode scripts
//! and bounded command hooks.
//!
//! Scope (std-only, no external crates):
//! - [`manifest`]: restricted TOML `mod.toml`, IDs, SemVer constraints and API ranges;
//! - [`script`]: deterministic integer/bool script language compiled to bytecode with
//!   per-hook budgets;
//! - [`host`]: directory scanning, dependency/conflict/cycle checks, capability allowlist,
//!   stable load order, fingerprint compatibility manifests and an output-only command queue.
//! - [`scene_bridge`]: typed generic-scene commands, validation, atomic batch application,
//!   bounded command queue and the [`SceneCommandQueue`] used by scene mods.
//! - [`scene_host`]: [`SceneModHost`], the generic-scene counterpart of [`ModHost`] that runs
//!   scene-dialect scripts and applies their command batches atomically to a
//!   [`trit_scene::Scene`].
//!
//! Explicit non-goals, so nothing here pretends to be them:
//! - no WASM engine, no native library loading, no encryption or signatures (the fingerprint
//!   is a deterministic non-cryptographic digest used only for server/client comparison);
//! - capability allowlists are admission control, not a security sandbox: the interpreter has
//!   no file, time, random or network opcodes at all, and host code stays in-process;
//! - canonical entry checks resolve symlinks once; they do not defend against a concurrent
//!   untrusted writer replacing files between check and read;
//! - the host never holds a mutable world: hooks only emit [`Command`] or
//!   [`SceneModCommand`] values, and applying them is the caller's job (the scene host's
//!   `tick` applies through the atomic scene bridge).
//!
//! # Example: `mod.toml`
//!
//! ```toml
//! id = "example:door"
//! version = "1.0.0"
//! kind = "script"
//! api = "trit-1.0"
//! side = "both"
//! authority = "server"
//! determinism = "D1"
//! load_phase = "runtime"
//! entry = { script = "scripts/door.trit" }
//!
//! [capabilities]
//! read = ["world.zone"]
//! write = ["world.entity.command"]
//! ```
//!
//! # Example: script
//!
//! ```text
//! fn on_load {
//!   emit signal(text = "door ready")
//! }
//! fn on_tick {
//!   if tick == 1 {
//!     emit spawn_box(zone = 1, center = [0, 500, 0], half = [50, 50, 50], velocity = [0, 0, 0], mass = 1)
//!   }
//! }
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod host;
pub mod manifest;
pub mod scene_bridge;
pub mod scene_host;
pub mod script;

pub use host::{
    stable_load_order, CommandOrigin, Compatibility, DiagCode, Diagnostic, Fingerprint, HostConfig,
    LoadError, LoadedMod, Mismatch, ModEntry, ModHost, QueuedCommand,
};
pub use manifest::{
    parse_manifest, ApiReq, ApiVersion, Authority, Capabilities, ConstraintOp, Determinism, Entry,
    Kind, LoadPhase, Manifest, ManifestError, ManifestErrorCode, ModId, Side, Version, VersionReq,
};
pub use scene_bridge::{
    apply_scene_commands, validate_command, validate_command_with_limits, SceneBridgeEffect,
    SceneBridgeError, SceneBridgeLimits, SceneBridgeReport, SceneCommandQueue, SceneModCommand,
    SceneQueueError, MAX_PENDING_SCENE_COMMANDS, MAX_SCENE_COMMANDS_PER_BATCH,
    MAX_SCENE_NAME_BYTES, MAX_SCENE_SIGNAL_BYTES,
};
pub use scene_host::{
    QueuedSceneCommand, SceneBridgeFailure, SceneModEvent, SceneModHost, SceneTickReport,
};
pub use script::{
    Budgets, Command, CommandKind, CompileError, Hook, Op, RuntimeError, SceneCommandKind, Script,
    ScriptState, Value,
};
