//! Runtime replay error, frame, divergence and report records plus digest / dt helpers.
//!
//! Split out of `runtime_replay.rs` in round 107; same code, own module.

use super::*;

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
