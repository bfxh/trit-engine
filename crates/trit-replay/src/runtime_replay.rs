//! Fixed-step replay of a [`SceneRuntime`]: digests, recordings, playback,
//! divergence reports and errors.
//!
//! A [`SceneRuntime`] advances deterministically under [`SceneRuntime::step`],
//! and [`SceneRuntime::checkpoint`] captures its complete persistent state as
//! canonical text. This module records a fixed-step run as that initial
//! checkpoint plus the digest of the runtime after every successful step.
//! [`SceneRuntimeReplay::play`] restores the initial checkpoint into a caller
//! supplied runtime, runs the same number of fixed steps and compares the
//! digest after every step with the recorded one.
//!
//! # What is and is not captured
//!
//! [`SceneRuntimeCheckpoint`] contains the scene, resources, runtime events
//! (queue, counters, sequence numbers and subscriptions), timers, clock,
//! accumulator and dropped-step counter, so [`digest_scene_runtime`] covers
//! all of that state. It does **not** contain the [`SceneRuntime::schedule`],
//! the systems, or state stored privately inside systems. Playback therefore
//! requires the caller to mount the same schedule and systems with the same
//! private state in the destination runtime; a missing, extra or differently
//! behaving system is detected as a digest divergence on the first frame where
//! its effects differ. It is never silently ignored.
//!
//! # Recording
//!
//! [`SceneRuntimeReplayRecorder::new`] captures the runtime's checkpoint text
//! (at most [`crate::MAX_INITIAL_RUNTIME_BYTES`] bytes), its fixed step
//! (`fixed_dt_ns`) and its initial digest. [`SceneRuntimeReplayRecorder::step`]
//! runs one [`SceneRuntime::step`] and records the digest of the runtime after
//! that step. Steps are strictly fixed: the replay never stores or supplies an
//! external `dt`; the runtime's own fixed step is used.
//!
//! - If the recording already holds [`crate::MAX_FRAMES`] frames, or the
//!   encoded file would exceed [`crate::MAX_RUNTIME_REPLAY_BYTES`], `step`
//!   fails with [`RuntimeReplayError::LimitExceeded`] before the runtime is
//!   touched.
//! - If `runtime.fixed_dt_ns()` differs from the recorded fixed step, `step`
//!   fails with [`RuntimeReplayError::FixedStepMismatch`] before the runtime
//!   is touched and without appending a frame.
//! - If [`SceneRuntime::step`] fails (a system error, command failure, schedule
//!   error or clock overflow), the runtime has already rolled the step back
//!   (or never started it), the error is returned as
//!   [`RuntimeReplayError::Runtime`], no frame is appended and the frame
//!   counter does not advance. Recording can continue afterwards.
//! - On success the digest is computed with [`digest_scene_runtime`] and a
//!   [`RuntimeReplayFrame`] (`index`, `digest`) is appended.
//!
//! [`SceneRuntimeReplayRecorder::step_with`] runs a caller-supplied
//! `after_step(&mut SceneRuntime)` hook after a successful [`SceneRuntime::step`]
//! and before the digest is computed, so deterministic external edits are part
//! of the frame digest. The hook is not called when the step fails; if the hook
//! panics the panic propagates (it is not caught) and no frame is appended for
//! that step.
//!
//! # Playback
//!
//! [`SceneRuntimeReplay::play`] first checks that the destination runtime's
//! fixed step equals the replay's `fixed_dt_ns`
//! ([`RuntimeReplayError::FixedStepMismatch`], checked before anything is
//! modified). It then parses the stored initial checkpoint with
//! [`SceneRuntimeCheckpoint::from_text`] and restores it with
//! [`SceneRuntime::restore_checkpoint`] (a restore failure is returned as
//! [`RuntimeReplayError::Runtime`] and leaves the runtime unchanged because
//! restore validates before committing). The restored state is digested and
//! compared with the stored initial digest
//! ([`RuntimeReplayError::InitialDigestMismatch`]); note the runtime already
//! holds the restored initial checkpoint when that mismatch is reported.
//!
//! Each frame then calls [`SceneRuntime::step`] and digests the runtime.
//!
//! - A successful step whose digest equals the recorded digest advances
//!   `frames_played` and continues.
//! - A successful step whose digest differs stops playback and returns a
//!   report whose divergence has `frame = index`, `error = None`, the recorded
//!   `expected` digest and the computed `actual` digest.
//! - A failed step stops playback; because the runtime rolls a failed step
//!   back, the divergent state is the state after the previous successful frame
//!   (or the initial state for frame 0). The divergence carries the frame
//!   index, the recorded expected digest, `actual = digest of that rolled-back
//!   state`, and `error = Some(error.to_string())`.
//!
//! [`SceneRuntimeReplay::play_with`] calls `after_step(frame_index, &mut
//! runtime)` after each successful step and before that frame's digest; record
//! with [`SceneRuntimeReplayRecorder::step_with`] using the same deterministic
//! hook to reproduce external state changes. The hook is not called for a frame
//! whose step failed or for frames after a divergence. Playback only borrows
//! the replay (`&self`), so the same replay can be played any number of times;
//! every `play` restores the initial checkpoint first, which also resets
//! whatever state the destination runtime reached in a previous playback.
//!
//! A clean report has `divergence == None`, `frames_played == replay.len()`
//! and `final_digest` equal to the last expected frame digest (or the initial
//! digest when the replay has no frames). Use [`RuntimeReplayReport::is_clean`]
//! or consume it with [`RuntimeReplayReport::into_result`] to turn a divergent
//! report into [`RuntimeReplayError::Diverged`].
//!
//! # Digests
//!
//! [`digest_scene_runtime`] hashes the exact bytes of
//! `runtime.checkpoint()?.try_to_text()?` with 128-bit FNV-1a and returns the
//! same [`WorldDigest`] type used by the world and scene replays. It is a
//! **non-cryptographic** change detector for comparing states and locating the
//! frame where playback diverged; it is not a signature, MAC or
//! collision-resistant hash. Because the checkpoint text is canonical, equal
//! persistent states always produce identical digest input. A runtime whose
//! state cannot be captured (for example an accumulator at or above the fixed
//! step, only reachable through [`SceneRuntime::set_time`]) fails with
//! [`RuntimeReplayError::Runtime`].
//!
//! # Binary format and files
//!
//! [`SceneRuntimeReplay::to_bytes`], [`SceneRuntimeReplay::from_bytes`],
//! [`SceneRuntimeReplay::save`] and [`SceneRuntimeReplay::load`] use an
//! independent versioned little-endian format with magic
//! `TRITSCENERTREPLAY`, version 1, an FNV-1a 64 whole-file checksum and the
//! payload (fixed step, initial checkpoint text, initial digest, consecutive
//! frames of index and digest). See the `runtime_codec` module documentation
//! for the exact layout and validation rules. `to_bytes` checks every limit
//! before allocating, `save` refuses an oversized replay before touching the
//! destination and replaces files atomically through a synced temporary file,
//! and `load` rejects an oversized file from its metadata alone.
//!
//! # Limits
//!
//! | Limit | Value |
//! |-------|-------|
//! | [`crate::MAX_FRAMES`] | 250,000 frames per replay |
//! | [`crate::MAX_INITIAL_RUNTIME_BYTES`] | 32 MiB initial checkpoint text |
//! | [`crate::MAX_RUNTIME_REPLAY_BYTES`] | 64 MiB encoded runtime replay file |
//! | [`crate::MAX_DT_NS`] | 1 second fixed step |
//!
//! # Determinism scope
//!
//! Replay reproduces what the initial checkpoint plus the mounted schedule and
//! systems produce. Systems keep private state that is not part of a
//! checkpoint and is not restored or recorded; mount systems in the same
//! initial state for strict reproducibility. A shared `Arc<Mutex<_>>` or
//! closure counter that advanced during recording must start from the same
//! value during playback. If omitted or different private state influences a
//! step, playback reports a divergence rather than passing silently.

use std::fmt;
use std::io;

use trit_scene_runtime::{SceneRuntime, SceneRuntimeCheckpoint, SceneRuntimeError};

use crate::digest::{digest_text, WorldDigest};
use crate::runtime_codec::{runtime_initial_payload_len, RUNTIME_FRAME_SIZE, RUNTIME_HEADER_LEN};
use crate::{MAX_DT_NS, MAX_FRAMES, MAX_INITIAL_RUNTIME_BYTES, MAX_RUNTIME_REPLAY_BYTES};

mod recorder;
mod scene_replay;
mod types;

pub use self::recorder::SceneRuntimeReplayRecorder;
pub use self::scene_replay::SceneRuntimeReplay;
pub(crate) use self::types::validate_runtime_dt;
pub use self::types::{
    digest_scene_runtime, RuntimeReplayDivergence, RuntimeReplayError, RuntimeReplayFrame,
    RuntimeReplayReport,
};

#[cfg(test)]
mod tests;
