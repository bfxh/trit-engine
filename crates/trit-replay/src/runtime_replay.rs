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

/// Why a runtime replay recording, playback, digest, binary decode or file
/// operation failed.
///
/// Failed recording steps leave the runtime rolled back (the runtime owns step
/// atomicity) and never append a frame; playback failures return a
/// [`RuntimeReplayReport`] for divergence and only use the error type for
/// set-up, limit, codec and I/O failures.
#[derive(Debug)]
pub enum RuntimeReplayError {
    /// A runtime replay file could not be read or atomically written.
    Io(io::Error),
    /// The scene runtime returned an error, for example
    /// [`SceneRuntimeError::InvalidCheckpoint`] when capturing a digest or
    /// [`SceneRuntimeError::SystemFailed`] when a recorded step failed.
    Runtime(SceneRuntimeError),
    /// A size or count limit was exceeded while recording, encoding or
    /// decoding.
    ///
    /// `what` names the limited quantity: `"dt_ns"`, `"frames"`,
    /// `"initial checkpoint bytes"` or `"runtime replay bytes"`.
    LimitExceeded {
        /// What was limited.
        what: &'static str,
        /// Value that was rejected.
        value: u64,
        /// Largest accepted value.
        max: u64,
    },
    /// A fixed step in the replay data was zero.
    ///
    /// Runtime fixed steps must be in `1..=MAX_DT_NS`; zero is rejected when
    /// decoding binary replay data. A runtime constructed through
    /// [`SceneRuntime::new`] can never have a zero fixed step.
    ZeroDt,
    /// The destination runtime's fixed step is not the replay's fixed step.
    ///
    /// `expected` is the fixed step recorded by the replay (or recorder) and
    /// `found` is the fixed step of the runtime passed to the operation. The
    /// runtime is not modified when this is returned.
    FixedStepMismatch {
        /// Fixed step recorded by the recording or replay, in nanoseconds.
        expected: u64,
        /// Fixed step of the runtime that was passed in, in nanoseconds.
        found: u64,
    },
    /// A stored initial digest did not match the digest of its initial
    /// checkpoint text.
    InitialDigestMismatch {
        /// Digest recorded with (or stored beside) the replay.
        expected: WorldDigest,
        /// Digest recomputed from the initial checkpoint.
        actual: WorldDigest,
    },
    /// Playback diverged from the recorded frame digests.
    ///
    /// Returned by [`RuntimeReplayReport::into_result`];
    /// [`SceneRuntimeReplay::play`] and [`SceneRuntimeReplay::play_with`]
    /// themselves return the report and let the caller inspect
    /// [`RuntimeReplayReport::divergence`].
    Diverged(RuntimeReplayDivergence),
    /// Binary replay data did not start with the `TRITSCENERTREPLAY` magic.
    BadMagic,
    /// Binary replay data carries a format version this crate does not
    /// understand.
    UnsupportedVersion(u32),
    /// Binary replay data ended before the declared structure was complete.
    Truncated,
    /// Binary replay data had bytes left after the last frame.
    TrailingBytes {
        /// Number of unread bytes left after decoding.
        extra: usize,
    },
    /// A string field was not valid UTF-8.
    InvalidUtf8,
    /// The whole-file checksum did not match the data.
    ///
    /// The checksum is a non-cryptographic FNV-1a 64 change detector, not a
    /// signature.
    ChecksumMismatch {
        /// Checksum stored in the file.
        expected: u64,
        /// Checksum computed from the payload that followed the checksum field.
        actual: u64,
    },
    /// A frame repeated, or went back to, an already seen frame index.
    DuplicateFrame(u64),
    /// Frame indices did not continue consecutively from `0`.
    FrameGap {
        /// Index the decoder expected next.
        expected: u64,
        /// Index found in the data.
        found: u64,
    },
    /// The stored initial checkpoint text was not valid checkpoint text (or
    /// could not be canonicalized).
    InvalidInitialCheckpoint(String),
}

impl fmt::Display for RuntimeReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "runtime replay file: {error}"),
            Self::Runtime(error) => write!(f, "scene runtime: {error}"),
            Self::LimitExceeded { what, value, max } => {
                write!(f, "{what} {value} exceeds limit {max}")
            }
            Self::ZeroDt => f.write_str("dt_ns must be greater than zero"),
            Self::FixedStepMismatch { expected, found } => write!(
                f,
                "fixed step mismatch: replay expects {expected} ns, runtime has {found} ns"
            ),
            Self::InitialDigestMismatch { expected, actual } => {
                write!(
                    f,
                    "initial digest mismatch: expected {expected}, actual {actual}"
                )
            }
            Self::Diverged(divergence) => match &divergence.error {
                Some(error) => write!(
                    f,
                    "runtime replay diverged at frame {}: expected {}, actual {} (step failed: {error})",
                    divergence.frame, divergence.expected, divergence.actual
                ),
                None => write!(
                    f,
                    "runtime replay diverged at frame {}: expected {}, actual {}",
                    divergence.frame, divergence.expected, divergence.actual
                ),
            },
            Self::BadMagic => f.write_str("not a trit scene runtime replay: bad magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported runtime replay format version {version}")
            }
            Self::Truncated => f.write_str("runtime replay data is truncated"),
            Self::TrailingBytes { extra } => write!(
                f,
                "runtime replay data has {extra} trailing bytes after the last frame"
            ),
            Self::InvalidUtf8 => f.write_str("runtime replay string is not valid UTF-8"),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "runtime replay checksum mismatch: expected {expected:016x}, actual {actual:016x}"
            ),
            Self::DuplicateFrame(frame) => write!(
                f,
                "runtime replay frame index {frame} is duplicated or out of order"
            ),
            Self::FrameGap { expected, found } => write!(
                f,
                "runtime replay frame index {found} skips the expected index {expected}"
            ),
            Self::InvalidInitialCheckpoint(reason) => {
                write!(f, "invalid initial runtime checkpoint: {reason}")
            }
        }
    }
}

impl std::error::Error for RuntimeReplayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Runtime(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for RuntimeReplayError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<SceneRuntimeError> for RuntimeReplayError {
    fn from(error: SceneRuntimeError) -> Self {
        Self::Runtime(error)
    }
}

/// 128-bit digest of a runtime's complete persistent state.
///
/// Hashes the exact bytes of `runtime.checkpoint()?.try_to_text()?` with
/// FNV-1a 128 and returns the same [`WorldDigest`] type used by the world and
/// scene replays. The checkpoint text covers the canonical scene (hierarchy,
/// transforms, components, names, visibility), named resources, the runtime
/// event queue (capacity, records, counters, sequence numbers and
/// subscriptions), named timers, the simulation clock, the accumulator
/// remainder and the dropped-step counter. It does **not** cover the schedule,
/// systems or system-private state.
///
/// The digest is a **non-cryptographic** change detector for comparing states
/// and locating replay divergence; it is not a signature, MAC or
/// collision-resistant hash. Returns [`RuntimeReplayError::Runtime`] when the
/// runtime state cannot be captured as a valid checkpoint (for example an
/// accumulator at or above the fixed step) or its text exceeds the checkpoint
/// size limit.
pub fn digest_scene_runtime(runtime: &SceneRuntime) -> Result<WorldDigest, RuntimeReplayError> {
    let checkpoint = runtime.checkpoint().map_err(RuntimeReplayError::Runtime)?;
    let text = checkpoint
        .try_to_text()
        .map_err(RuntimeReplayError::Runtime)?;
    Ok(digest_text(&text))
}

/// Validate a fixed replay step: `1..=MAX_DT_NS` nanoseconds.
pub(crate) fn validate_runtime_dt(dt_ns: u64) -> Result<(), RuntimeReplayError> {
    if dt_ns == 0 {
        return Err(RuntimeReplayError::ZeroDt);
    }
    if dt_ns > MAX_DT_NS {
        return Err(RuntimeReplayError::LimitExceeded {
            what: "dt_ns",
            value: dt_ns,
            max: MAX_DT_NS,
        });
    }
    Ok(())
}

/// One recorded runtime frame: its index and the runtime digest after the step.
///
/// Frames in a valid recording are numbered `0, 1, 2, ...`. The per-step
/// [`trit_scene_runtime::StepReport`] is intentionally not stored in the frame
/// or in the binary format: it is derived data and can be observed from the
/// return value of [`SceneRuntime::step`] or recomputed during playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeReplayFrame {
    /// Zero-based frame index; consecutive in every valid recording.
    pub(crate) index: u64,
    /// Digest of the runtime after this frame's step (and optional hook).
    pub(crate) digest: WorldDigest,
}

impl RuntimeReplayFrame {
    /// Zero-based frame index. Frames in a replay are numbered `0, 1, 2, ...`.
    pub fn frame(&self) -> u64 {
        self.index
    }

    /// Expected runtime digest after this frame's step (and optional hook).
    pub fn digest(&self) -> WorldDigest {
        self.digest
    }
}

/// A finished runtime recording: initial checkpoint, fixed step, frames and
/// digests.
///
/// Construct one with [`SceneRuntimeReplayRecorder::finish`] or decode one
/// with [`SceneRuntimeReplay::from_bytes`] / [`SceneRuntimeReplay::load`]. A
/// replay is plain data: it does not own a runtime, so it can be played any
/// number of times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneRuntimeReplay {
    /// Canonical checkpoint text of the runtime before frame 0.
    pub(crate) initial_checkpoint_text: String,
    /// Digest of `initial_checkpoint_text`; checked again when played.
    pub(crate) initial_digest: WorldDigest,
    /// Fixed step length in nanoseconds.
    pub(crate) fixed_dt_ns: u64,
    /// Recorded frames, indexed `0..frames.len()`.
    pub(crate) frames: Vec<RuntimeReplayFrame>,
}

impl SceneRuntimeReplay {
    /// Recorded frames in playback order.
    pub fn frames(&self) -> &[RuntimeReplayFrame] {
        &self.frames
    }

    /// Fixed step length of every frame, in nanoseconds.
    pub fn fixed_dt_ns(&self) -> u64 {
        self.fixed_dt_ns
    }

    /// Digest of the initial checkpoint text, recorded before frame 0.
    pub fn initial_digest(&self) -> WorldDigest {
        self.initial_digest
    }

    /// Canonical checkpoint text of the runtime before frame 0.
    pub fn initial_checkpoint_text(&self) -> &str {
        &self.initial_checkpoint_text
    }

    /// Number of frames.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether the replay has no frames (an initial checkpoint and nothing
    /// else).
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Play the replay into `runtime` and return a report.
    ///
    /// Order of work:
    ///
    /// 1. The destination runtime's fixed step must equal
    ///    [`SceneRuntimeReplay::fixed_dt_ns`], otherwise
    ///    [`RuntimeReplayError::FixedStepMismatch`] is returned before anything
    ///    is modified.
    /// 2. The initial checkpoint text is parsed with
    ///    [`SceneRuntimeCheckpoint::from_text`] (failure is
    ///    [`RuntimeReplayError::InvalidInitialCheckpoint`]) and restored into
    ///    `runtime` with [`SceneRuntime::restore_checkpoint`] (failure is
    ///    [`RuntimeReplayError::Runtime`] and leaves `runtime` unchanged).
    /// 3. The restored runtime is digested with [`digest_scene_runtime`] and
    ///    compared with [`SceneRuntimeReplay::initial_digest`]; a mismatch is
    ///    [`RuntimeReplayError::InitialDigestMismatch`] (the runtime already
    ///    holds the restored initial checkpoint at that point).
    /// 4. Every frame runs one [`SceneRuntime::step`] and digests the runtime.
    ///    A step failure stops playback with a divergence whose `error` is
    ///    `Some(error.to_string())` and whose `actual` digest is the rolled-back
    ///    state (= the previous frame's state, or the initial state for frame
    ///    0). A digest mismatch stops playback with a divergence whose `error`
    ///    is `None`.
    ///
    /// On a clean run `divergence == None`, `frames_played == len()` and
    /// `final_digest` equals the last expected digest (or the initial digest
    /// when the replay has no frames). Playback only borrows the replay, so
    /// the same replay can be played repeatedly; each call restores the initial
    /// checkpoint first.
    pub fn play(
        &self,
        runtime: &mut SceneRuntime,
    ) -> Result<RuntimeReplayReport, RuntimeReplayError> {
        self.play_inner(runtime, |_, _| {})
    }

    /// Play the replay like [`SceneRuntimeReplay::play`], calling
    /// `after_step(frame_index, &mut runtime)` after each successful
    /// [`SceneRuntime::step`] and before that frame's digest is computed.
    ///
    /// Record with [`SceneRuntimeReplayRecorder::step_with`] using the same
    /// deterministic hook to reproduce external state changes; those mutations
    /// are part of the frame digest. Any different mutation makes the frame
    /// digest differ and playback stops with a divergence whose `frame` is that
    /// frame's index and whose `error` is `None`.
    ///
    /// The hook is called once per frame whose step succeeded and that reaches
    /// the digest; it is not called for a frame whose step failed or for frames
    /// after a divergence. The replay itself is not modified, so it can be
    /// played again.
    pub fn play_with<F: FnMut(usize, &mut SceneRuntime)>(
        &self,
        runtime: &mut SceneRuntime,
        after_step: F,
    ) -> Result<RuntimeReplayReport, RuntimeReplayError> {
        self.play_inner(runtime, after_step)
    }

    fn play_inner<F: FnMut(usize, &mut SceneRuntime)>(
        &self,
        runtime: &mut SceneRuntime,
        mut after_step: F,
    ) -> Result<RuntimeReplayReport, RuntimeReplayError> {
        if runtime.fixed_dt_ns() != self.fixed_dt_ns {
            return Err(RuntimeReplayError::FixedStepMismatch {
                expected: self.fixed_dt_ns,
                found: runtime.fixed_dt_ns(),
            });
        }
        let checkpoint = SceneRuntimeCheckpoint::from_text(&self.initial_checkpoint_text)
            .map_err(|error| RuntimeReplayError::InvalidInitialCheckpoint(error.to_string()))?;
        runtime
            .restore_checkpoint(&checkpoint)
            .map_err(RuntimeReplayError::Runtime)?;
        let actual_initial = digest_scene_runtime(runtime)?;
        if actual_initial != self.initial_digest {
            return Err(RuntimeReplayError::InitialDigestMismatch {
                expected: self.initial_digest,
                actual: actual_initial,
            });
        }
        let mut frames_played = 0usize;
        for (index, frame) in self.frames.iter().enumerate() {
            match runtime.step() {
                Ok(_report) => {
                    after_step(index, runtime);
                    let actual = digest_scene_runtime(runtime)?;
                    if actual != frame.digest {
                        return Ok(RuntimeReplayReport {
                            frames_played,
                            final_digest: actual,
                            divergence: Some(RuntimeReplayDivergence {
                                frame: index,
                                expected: frame.digest,
                                actual,
                                error: None,
                            }),
                        });
                    }
                    frames_played += 1;
                }
                Err(error) => {
                    let actual = digest_scene_runtime(runtime)?;
                    return Ok(RuntimeReplayReport {
                        frames_played,
                        final_digest: actual,
                        divergence: Some(RuntimeReplayDivergence {
                            frame: index,
                            expected: frame.digest,
                            actual,
                            error: Some(error.to_string()),
                        }),
                    });
                }
            }
        }
        let final_digest = digest_scene_runtime(runtime)?;
        Ok(RuntimeReplayReport {
            frames_played: self.frames.len(),
            final_digest,
            divergence: None,
        })
    }
}

/// Where and how runtime playback first differed from the recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeReplayDivergence {
    /// Zero-based index of the frame whose digest differed or whose step
    /// failed.
    pub frame: usize,
    /// Digest recorded for that frame.
    pub expected: WorldDigest,
    /// Digest computed during playback when playback stopped.
    pub actual: WorldDigest,
    /// Error text of the [`SceneRuntime::step`] that failed, or `None` when
    /// the step succeeded and only the digest differed.
    pub error: Option<String>,
}

/// Outcome of [`SceneRuntimeReplay::play`] /
/// [`SceneRuntimeReplay::play_with`].
///
/// A clean report has `divergence == None`, `frames_played == replay.len()` and
/// `final_digest` equal to the last expected digest (or the initial digest for
/// an empty replay). Use [`RuntimeReplayReport::is_clean`] or consume it with
/// [`RuntimeReplayReport::into_result`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeReplayReport {
    /// Number of frames that completed successfully and matched their recorded
    /// digest.
    pub frames_played: usize,
    /// Digest of the playback runtime when playback stopped; on a clean run
    /// this is the final recorded digest.
    pub final_digest: WorldDigest,
    /// The first divergence, if playback did not match the recording.
    pub divergence: Option<RuntimeReplayDivergence>,
}

impl RuntimeReplayReport {
    /// Whether playback matched every recorded digest.
    pub fn is_clean(&self) -> bool {
        self.divergence.is_none()
    }

    /// Turn a diverged report into [`RuntimeReplayError::Diverged`], passing a
    /// clean report through.
    pub fn into_result(self) -> Result<RuntimeReplayReport, RuntimeReplayError> {
        match self.divergence {
            Some(divergence) => Err(RuntimeReplayError::Diverged(divergence)),
            None => Ok(self),
        }
    }
}

/// Records a runtime's fixed steps into a [`SceneRuntimeReplay`].
///
/// The recorder captures the runtime's canonical checkpoint text and digest on
/// creation. Each [`SceneRuntimeReplayRecorder::step`] runs exactly one
/// [`SceneRuntime::step`] on the supplied runtime and appends that step's
/// digest. See the [module documentation](self) for the exact recording,
/// failure and limit semantics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneRuntimeReplayRecorder {
    initial_checkpoint_text: String,
    initial_digest: WorldDigest,
    fixed_dt_ns: u64,
    frames: Vec<RuntimeReplayFrame>,
    /// Exact encoded payload byte length accumulated so far, kept in sync with
    /// the codec so the total-file budget is checked in O(1) per step.
    encoded_payload_len: usize,
}

impl SceneRuntimeReplayRecorder {
    /// Start a recording of `runtime` at its current fixed step.
    ///
    /// The runtime's command is captured with [`SceneRuntime::checkpoint`]
    /// (failure maps to [`RuntimeReplayError::Runtime`]) and serialized with
    /// [`SceneRuntimeCheckpoint::try_to_text`]; text larger than
    /// [`MAX_INITIAL_RUNTIME_BYTES`] (32 MiB) is refused with
    /// [`RuntimeReplayError::LimitExceeded`] (`what == "initial checkpoint
    /// bytes"`). The fixed step is stored and every later `step` requires the
    /// runtime to still use it.
    pub fn new(runtime: &SceneRuntime) -> Result<Self, RuntimeReplayError> {
        let fixed_dt_ns = runtime.fixed_dt_ns();
        validate_runtime_dt(fixed_dt_ns)?;
        let checkpoint = runtime.checkpoint().map_err(RuntimeReplayError::Runtime)?;
        let initial_checkpoint_text = match checkpoint.try_to_text() {
            Ok(text) => text,
            Err(SceneRuntimeError::CheckpointTooLarge { bytes, .. }) => {
                return Err(RuntimeReplayError::LimitExceeded {
                    what: "initial checkpoint bytes",
                    value: bytes as u64,
                    max: MAX_INITIAL_RUNTIME_BYTES as u64,
                });
            }
            Err(error) => return Err(RuntimeReplayError::Runtime(error)),
        };
        if initial_checkpoint_text.len() > MAX_INITIAL_RUNTIME_BYTES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "initial checkpoint bytes",
                value: initial_checkpoint_text.len() as u64,
                max: MAX_INITIAL_RUNTIME_BYTES as u64,
            });
        }
        let initial_digest = digest_text(&initial_checkpoint_text);
        let encoded_payload_len = runtime_initial_payload_len(initial_checkpoint_text.len());
        Ok(Self {
            initial_checkpoint_text,
            initial_digest,
            fixed_dt_ns,
            frames: Vec::new(),
            encoded_payload_len,
        })
    }

    /// Record one fixed step with no post-step hook and return its digest.
    ///
    /// Equivalent to [`SceneRuntimeReplayRecorder::step_with`] with a no-op
    /// hook. Returns [`RuntimeReplayError::LimitExceeded`] before touching the
    /// runtime when the recording is full or would exceed the encoded size
    /// limit, [`RuntimeReplayError::FixedStepMismatch`] before touching the
    /// runtime when its fixed step changed, and [`RuntimeReplayError::Runtime`]
    /// when [`SceneRuntime::step`] fails (the runtime has rolled the step back
    /// and no frame is appended).
    pub fn step(&mut self, runtime: &mut SceneRuntime) -> Result<WorldDigest, RuntimeReplayError> {
        self.step_inner(runtime, |_| {})
    }

    /// Record one fixed step, calling `after_step(runtime)` after the step
    /// succeeded and before the frame digest is computed.
    ///
    /// The hook's mutations are part of the recorded frame digest; use
    /// [`SceneRuntimeReplay::play_with`] with the same deterministic hook to
    /// reproduce them. The hook is **not** called when [`SceneRuntime::step`]
    /// fails. A panic inside the hook propagates and is the caller's
    /// responsibility: the recorder does not catch it and no frame is appended
    /// for that step (the runtime and hook may be partially modified).
    ///
    /// Budget checks are identical to [`SceneRuntimeReplayRecorder::step`] and
    /// happen before the runtime is touched.
    pub fn step_with<F: FnMut(&mut SceneRuntime)>(
        &mut self,
        runtime: &mut SceneRuntime,
        after_step: F,
    ) -> Result<WorldDigest, RuntimeReplayError> {
        self.step_inner(runtime, after_step)
    }

    fn step_inner<F: FnMut(&mut SceneRuntime)>(
        &mut self,
        runtime: &mut SceneRuntime,
        mut after_step: F,
    ) -> Result<WorldDigest, RuntimeReplayError> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "frames",
                value: (self.frames.len() as u64).saturating_add(1),
                max: MAX_FRAMES as u64,
            });
        }
        let total_bytes = RUNTIME_HEADER_LEN
            .saturating_add(self.encoded_payload_len)
            .saturating_add(RUNTIME_FRAME_SIZE);
        if total_bytes > MAX_RUNTIME_REPLAY_BYTES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "runtime replay bytes",
                value: total_bytes as u64,
                max: MAX_RUNTIME_REPLAY_BYTES as u64,
            });
        }
        if runtime.fixed_dt_ns() != self.fixed_dt_ns {
            return Err(RuntimeReplayError::FixedStepMismatch {
                expected: self.fixed_dt_ns,
                found: runtime.fixed_dt_ns(),
            });
        }
        runtime.step().map_err(RuntimeReplayError::Runtime)?;
        after_step(runtime);
        let digest = digest_scene_runtime(runtime)?;
        let frame = RuntimeReplayFrame {
            index: self.frames.len() as u64,
            digest,
        };
        self.frames.push(frame);
        self.encoded_payload_len = self.encoded_payload_len.saturating_add(RUNTIME_FRAME_SIZE);
        Ok(digest)
    }

    /// Finish the recording and return the playable, serializable
    /// [`SceneRuntimeReplay`].
    pub fn finish(self) -> SceneRuntimeReplay {
        SceneRuntimeReplay {
            initial_checkpoint_text: self.initial_checkpoint_text,
            initial_digest: self.initial_digest,
            fixed_dt_ns: self.fixed_dt_ns,
            frames: self.frames,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_scene::Scene;

    fn empty_runtime(dt: u64) -> SceneRuntime {
        SceneRuntime::new(Scene::new(), dt).unwrap()
    }

    fn empty_replay(runtime: &SceneRuntime) -> SceneRuntimeReplay {
        SceneRuntimeReplayRecorder::new(runtime).unwrap().finish()
    }

    #[test]
    fn play_rejects_invalid_initial_checkpoint_before_touching_runtime() {
        let mut runtime = empty_runtime(100);
        let replay = SceneRuntimeReplay {
            initial_checkpoint_text: "not a checkpoint\n".to_owned(),
            initial_digest: WorldDigest::from_bytes([0; 16]),
            fixed_dt_ns: 100,
            frames: Vec::new(),
        };
        let before = runtime.checkpoint().unwrap().to_text();
        match replay.play(&mut runtime) {
            Err(RuntimeReplayError::InvalidInitialCheckpoint(reason)) => {
                assert!(!reason.is_empty());
            }
            other => panic!("expected InvalidInitialCheckpoint, got {other:?}"),
        }
        assert_eq!(runtime.checkpoint().unwrap().to_text(), before);
    }

    #[test]
    fn play_reports_initial_digest_mismatch_without_modifying_replay() {
        let mut runtime = empty_runtime(100);
        let good = empty_replay(&runtime);
        let wrong = WorldDigest::from_bytes([0x5a; 16]);
        assert_ne!(wrong, good.initial_digest());
        let replay = SceneRuntimeReplay {
            initial_checkpoint_text: good.initial_checkpoint_text.clone(),
            initial_digest: wrong,
            fixed_dt_ns: good.fixed_dt_ns,
            frames: good.frames.clone(),
        };
        runtime.scene_mut().spawn_named("stale").unwrap();
        match replay.play(&mut runtime) {
            Err(RuntimeReplayError::InitialDigestMismatch { expected, actual }) => {
                assert_eq!(expected, wrong);
                assert_eq!(actual, good.initial_digest());
            }
            other => panic!("expected InitialDigestMismatch, got {other:?}"),
        }
        // Restore happened before the digest check, so the runtime now holds
        // the replay's initial checkpoint.
        assert_eq!(
            runtime.checkpoint().unwrap().to_text(),
            replay.initial_checkpoint_text
        );
    }

    #[test]
    fn play_maps_restore_fixed_step_mismatch_to_runtime_error() {
        let source = empty_runtime(100);
        let replay = empty_replay(&source);
        let mut runtime = empty_runtime(200);
        // Bypass the replay's own fixed-step precheck by claiming the runtime's
        // fixed step while the initial checkpoint still has 100 ns.
        let replay = SceneRuntimeReplay {
            fixed_dt_ns: 200,
            ..replay
        };
        let before = runtime.checkpoint().unwrap().to_text();
        match replay.play(&mut runtime) {
            Err(RuntimeReplayError::Runtime(SceneRuntimeError::CheckpointFixedStepMismatch {
                expected,
                found,
            })) => {
                assert_eq!(expected, 200);
                assert_eq!(found, 100);
            }
            other => panic!("expected Runtime(CheckpointFixedStepMismatch), got {other:?}"),
        }
        assert_eq!(runtime.checkpoint().unwrap().to_text(), before);
    }

    #[test]
    fn recorder_rejects_frame_and_size_limits_before_touching_runtime() {
        let mut runtime = empty_runtime(100);
        let before = runtime.checkpoint().unwrap().to_text();

        let mut recorder = SceneRuntimeReplayRecorder::new(&runtime).unwrap();
        recorder.frames = vec![
            RuntimeReplayFrame {
                index: 0,
                digest: WorldDigest::from_bytes([0; 16]),
            };
            MAX_FRAMES
        ];
        match recorder.step(&mut runtime) {
            Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "frames");
                assert_eq!(value, MAX_FRAMES as u64 + 1);
                assert_eq!(max, MAX_FRAMES as u64);
            }
            other => panic!("expected frames limit, got {other:?}"),
        }
        assert_eq!(runtime.checkpoint().unwrap().to_text(), before);

        let mut recorder = SceneRuntimeReplayRecorder::new(&runtime).unwrap();
        recorder.encoded_payload_len = MAX_RUNTIME_REPLAY_BYTES;
        match recorder.step(&mut runtime) {
            Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "runtime replay bytes");
                assert!(value > MAX_RUNTIME_REPLAY_BYTES as u64);
                assert_eq!(max, MAX_RUNTIME_REPLAY_BYTES as u64);
            }
            other => panic!("expected replay bytes limit, got {other:?}"),
        }
        assert_eq!(runtime.checkpoint().unwrap().to_text(), before);
    }

    #[test]
    fn save_rejects_oversized_replay_before_writing_anything() {
        use std::fs;
        use std::path::PathBuf;

        struct Guard(PathBuf);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let base = PathBuf::from("D:/tmp");
        let _ = fs::create_dir_all(&base);
        let dir = base.join(format!(
            "trit-replay-runtime-test-{}-unit",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let _guard = Guard(dir.clone());
        let target = dir.join("oversized.tritreplay");
        fs::write(&target, b"old bytes").unwrap();

        let replay = SceneRuntimeReplay {
            initial_checkpoint_text: String::new(),
            initial_digest: WorldDigest::from_bytes([0; 16]),
            fixed_dt_ns: 1,
            frames: vec![
                RuntimeReplayFrame {
                    index: 0,
                    digest: WorldDigest::from_bytes([0; 16]),
                };
                MAX_FRAMES + 1
            ],
        };
        match replay.save(&target) {
            Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "frames");
                assert_eq!(value, (MAX_FRAMES + 1) as u64);
                assert_eq!(max, MAX_FRAMES as u64);
            }
            other => panic!("expected frames limit, got {other:?}"),
        }
        assert_eq!(fs::read(&target).unwrap(), b"old bytes");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }
}
