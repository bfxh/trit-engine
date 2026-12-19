//! Deterministic network input replay for authoritative scene runtimes.
//!
//! A network session does not replay commands one by one; every fixed step the
//! authority collects the inputs accepted from its clients, applies them in
//! arrival order through the same handler and steps the [`SceneRuntime`]. This
//! module records exactly that sequence:
//!
//! * [`NetInput`] is one client input: an arbitrary network source id (`u64`,
//!   for example a scene client id) plus a validated [`ComponentValue`] payload.
//! * [`SceneNetReplayRecorder::record_step`] checkpoints the runtime, calls the
//!   caller-supplied `apply` closure for every input in order, runs
//!   [`SceneRuntime::step`] and appends a [`NetReplayFrame`] with the inputs and
//!   the digest of the runtime after the step. Any apply or step failure
//!   restores the checkpoint, appends no frame and returns the error
//!   ([`NetReplayError::ApplyFailed`] / [`NetReplayError::Runtime`]).
//! * [`SceneNetReplay::play`] restores the recorded initial checkpoint into a
//!   caller-supplied runtime (which must carry the same schedule and systems),
//!   verifies the initial digest and replays every frame through the same
//!   `apply` closure plus `runtime.step()`, comparing post-frame digests. The
//!   first apply failure, step failure or digest mismatch stops playback and is
//!   reported in [`NetReplayReport::divergence`]; playback only borrows the
//!   replay so it can be repeated.
//!
//! Digests are FNV-1a 128-bit hashes of the canonical runtime checkpoint text
//! (`runtime.checkpoint()?.try_to_text()?`), the same non-cryptographic change
//! detector used by [`crate::digest_scene_runtime`]. The checkpoint covers the
//! scene, resources, events, timers, clock, accumulator and dropped steps; it
//! does not cover the schedule, systems or system-private state, so playback
//! requires the caller to mount the same systems with the same private state.
//!
//! [`SceneNetReplay`] also has a strict version-1 binary format
//! ([`crate::net_codec`], magic `TRITSCENENETREPLAY`, FNV-1a 64 whole-file
//! checksum) with [`SceneNetReplay::to_bytes`], [`SceneNetReplay::from_bytes`],
//! [`SceneNetReplay::save`] and [`SceneNetReplay::load`].

use std::fmt;
use std::io;

use trit_scene::ComponentValue;
use trit_scene_runtime::{SceneRuntime, SceneRuntimeCheckpoint, SceneRuntimeError};

use crate::digest::{digest_text, WorldDigest};
use crate::net_codec::{
    encoded_value_len, net_initial_payload_len, NET_FRAME_OVERHEAD, NET_HEADER_LEN,
};
use crate::{
    MAX_DT_NS, MAX_FRAMES, MAX_INITIAL_RUNTIME_BYTES, MAX_NET_FRAME_INPUT_BYTES,
    MAX_NET_INPUTS_PER_FRAME, MAX_NET_REPLAY_BYTES,
};

/// Why network replay recording, playback, encoding, decoding or file access
/// failed.
#[derive(Debug)]
pub enum NetReplayError {
    /// A replay file could not be read or atomically written.
    Io(io::Error),
    /// The scene runtime returned an error (checkpoint, step, restore).
    Runtime(SceneRuntimeError),
    /// A size or count limit was exceeded while recording, encoding or
    /// decoding.
    LimitExceeded {
        /// What was limited (`"frames"`, `"inputs per frame"`, `"frame input
        /// bytes"`, `"dt_ns"`, `"initial checkpoint bytes"`, `"net replay
        /// bytes"`, ...).
        what: &'static str,
        /// Value that was rejected.
        value: u64,
        /// Largest accepted value.
        max: u64,
    },
    /// A fixed step was zero.
    ZeroDt,
    /// The runtime's fixed step is not the replay's fixed step.
    FixedStepMismatch {
        /// Fixed step recorded by the replay, in nanoseconds.
        expected: u64,
        /// Fixed step of the runtime passed in, in nanoseconds.
        found: u64,
    },
    /// A stored initial digest did not match the digest of its checkpoint text.
    InitialDigestMismatch {
        /// Digest recorded/stored with the replay.
        expected: WorldDigest,
        /// Digest recomputed from the initial checkpoint.
        actual: WorldDigest,
    },
    /// A recorded apply closure returned an error; the runtime was restored and
    /// no frame was appended.
    ApplyFailed {
        /// Frame index the failed step would have had.
        frame: usize,
        /// Network source id of the failing input.
        client: u64,
        /// Error text returned by the apply closure.
        error: String,
    },
    /// Playback diverged from the recorded frame digests or failed to apply.
    ///
    /// Returned by [`NetReplayReport::into_result`]; [`SceneNetReplay::play`]
    /// itself returns the report and lets callers inspect the divergence.
    Diverged(NetReplayDivergence),
    /// An input payload failed [`ComponentValue::validate`] or encoding.
    InvalidPayload {
        /// Network source id of the offending input.
        client: u64,
        /// Human-readable detail.
        error: String,
    },
    /// Binary data did not start with the `TRITSCENENETREPLAY` magic.
    BadMagic,
    /// Binary data carries an unsupported format version.
    UnsupportedVersion(u32),
    /// Binary data ended before the declared structure was complete.
    Truncated,
    /// Binary data had bytes left after the last frame.
    TrailingBytes {
        /// Number of unread bytes.
        extra: usize,
    },
    /// A string field was not valid UTF-8.
    InvalidUtf8,
    /// The whole-file checksum did not match.
    ///
    /// The checksum is a non-cryptographic FNV-1a 64 change detector, not a
    /// signature.
    ChecksumMismatch {
        /// Checksum stored in the data.
        expected: u64,
        /// Checksum computed from the payload.
        actual: u64,
    },
    /// A component value used an unknown tag byte.
    UnknownValueTag(u8),
    /// A boolean byte was neither `0` nor `1`.
    InvalidBool(u8),
    /// A component value failed decoding or validation.
    InvalidValue(String),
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

impl fmt::Display for NetReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "network replay file: {error}"),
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
            Self::ApplyFailed {
                frame,
                client,
                error,
            } => write!(
                f,
                "input apply failed in frame {frame} for client {client}: {error}"
            ),
            Self::Diverged(divergence) => match &divergence.error {
                Some(error) => write!(
                    f,
                    "network replay diverged at frame {}: expected {}, actual {} ({error})",
                    divergence.frame, divergence.expected, divergence.actual
                ),
                None => write!(
                    f,
                    "network replay diverged at frame {}: expected {}, actual {}",
                    divergence.frame, divergence.expected, divergence.actual
                ),
            },
            Self::InvalidPayload { client, error } => {
                write!(f, "invalid input payload from client {client}: {error}")
            }
            Self::BadMagic => f.write_str("not a trit scene network replay: bad magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported network replay format version {version}")
            }
            Self::Truncated => f.write_str("network replay data is truncated"),
            Self::TrailingBytes { extra } => write!(
                f,
                "network replay data has {extra} trailing bytes after the last frame"
            ),
            Self::InvalidUtf8 => f.write_str("network replay string is not valid UTF-8"),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "network replay checksum mismatch: expected {expected:016x}, actual {actual:016x}"
            ),
            Self::UnknownValueTag(tag) => write!(f, "unknown component value tag {tag}"),
            Self::InvalidBool(value) => write!(f, "invalid boolean byte {value}"),
            Self::InvalidValue(detail) => write!(f, "invalid component value: {detail}"),
            Self::DuplicateFrame(frame) => write!(
                f,
                "network replay frame index {frame} is duplicated or out of order"
            ),
            Self::FrameGap { expected, found } => write!(
                f,
                "network replay frame index {found} skips the expected index {expected}"
            ),
            Self::InvalidInitialCheckpoint(reason) => {
                write!(f, "invalid initial runtime checkpoint: {reason}")
            }
        }
    }
}

impl std::error::Error for NetReplayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Runtime(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for NetReplayError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<SceneRuntimeError> for NetReplayError {
    fn from(error: SceneRuntimeError) -> Self {
        Self::Runtime(error)
    }
}

/// One client input recorded in a network replay frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetInput {
    /// Network source id (for example the numeric scene client id).
    pub client: u64,
    /// Validated component value payload.
    pub payload: ComponentValue,
}

impl NetInput {
    /// Builds a validated network input.
    ///
    /// Fails with [`NetReplayError::InvalidPayload`] when `payload` violates
    /// [`ComponentValue::validate`].
    pub fn new(client: u64, payload: ComponentValue) -> Result<Self, NetReplayError> {
        payload
            .validate()
            .map_err(|error| NetReplayError::InvalidPayload {
                client,
                error: error.to_string(),
            })?;
        Ok(Self { client, payload })
    }
}

/// One recorded network frame: the inputs applied and the digest after the step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetReplayFrame {
    pub(crate) index: u64,
    pub(crate) inputs: Vec<NetInput>,
    pub(crate) digest: WorldDigest,
}

impl NetReplayFrame {
    /// Zero-based frame index (`0, 1, 2, ...` in valid recordings).
    pub fn frame(&self) -> u64 {
        self.index
    }

    /// Alias for [`NetReplayFrame::frame`].
    pub fn index(&self) -> u64 {
        self.index
    }

    /// Inputs applied, in order, before the runtime step and digest.
    pub fn inputs(&self) -> &[NetInput] {
        &self.inputs
    }

    /// Runtime digest after this frame's inputs and step.
    pub fn digest(&self) -> WorldDigest {
        self.digest
    }
}

/// 128-bit digest of a runtime's persistent state (checkpoint text).
///
/// Non-cryptographic FNV-1a change detector; see the module documentation.
pub fn digest_net_runtime(runtime: &SceneRuntime) -> Result<WorldDigest, NetReplayError> {
    let checkpoint = runtime.checkpoint().map_err(NetReplayError::Runtime)?;
    let text = checkpoint.try_to_text().map_err(NetReplayError::Runtime)?;
    Ok(digest_text(&text))
}

pub(crate) fn validate_net_dt(dt_ns: u64) -> Result<(), NetReplayError> {
    if dt_ns == 0 {
        return Err(NetReplayError::ZeroDt);
    }
    if dt_ns > MAX_DT_NS {
        return Err(NetReplayError::LimitExceeded {
            what: "dt_ns",
            value: dt_ns,
            max: MAX_DT_NS,
        });
    }
    Ok(())
}

/// Where and how network playback first differed from the recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetReplayDivergence {
    /// Zero-based index of the frame that diverged or failed.
    pub frame: usize,
    /// Digest recorded for that frame.
    pub expected: WorldDigest,
    /// Digest computed during playback when playback stopped.
    pub actual: WorldDigest,
    /// Apply or step error text, or `None` when only the digest differed.
    pub error: Option<String>,
}

/// Outcome of [`SceneNetReplay::play`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetReplayReport {
    /// Number of frames that applied, stepped and matched their digest.
    pub frames_played: usize,
    /// Digest of the playback runtime when playback stopped.
    pub final_digest: WorldDigest,
    /// The first divergence, if playback did not match the recording.
    pub divergence: Option<NetReplayDivergence>,
}

impl NetReplayReport {
    /// Whether playback matched every recorded digest.
    pub fn is_clean(&self) -> bool {
        self.divergence.is_none()
    }

    /// Turn a divergent report into [`NetReplayError::Diverged`].
    pub fn into_result(self) -> Result<Self, NetReplayError> {
        match self.divergence {
            Some(divergence) => Err(NetReplayError::Diverged(divergence)),
            None => Ok(self),
        }
    }
}

/// A finished network recording: initial checkpoint, fixed step, frames and
/// digests. Plain data; playable any number of times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneNetReplay {
    pub(crate) initial_checkpoint_text: String,
    pub(crate) initial_digest: WorldDigest,
    pub(crate) fixed_dt_ns: u64,
    pub(crate) frames: Vec<NetReplayFrame>,
}

impl SceneNetReplay {
    /// Canonical checkpoint text of the runtime before frame 0.
    pub fn initial_checkpoint_text(&self) -> &str {
        &self.initial_checkpoint_text
    }

    /// Digest of the initial checkpoint text.
    pub fn initial_digest(&self) -> WorldDigest {
        self.initial_digest
    }

    /// Fixed step of the recorded runtime, in nanoseconds.
    pub fn fixed_dt_ns(&self) -> u64 {
        self.fixed_dt_ns
    }

    /// Recorded frames in playback order.
    pub fn frames(&self) -> &[NetReplayFrame] {
        &self.frames
    }

    /// Number of recorded frames.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether the replay has no frames.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Play the replay into `runtime` with the given input apply closure.
    ///
    /// The destination runtime's fixed step must match
    /// [`SceneNetReplay::fixed_dt_ns`], its persistent state is replaced by the
    /// recorded initial checkpoint, the initial digest is verified, and every
    /// frame applies its inputs in order through `apply` and then calls
    /// [`SceneRuntime::step`]. Apply/step failures and digest mismatches stop
    /// playback with a divergence report; playback only borrows the replay.
    pub fn play<F>(
        &self,
        runtime: &mut SceneRuntime,
        mut apply: F,
    ) -> Result<NetReplayReport, NetReplayError>
    where
        F: FnMut(&mut SceneRuntime, u64, &ComponentValue) -> Result<(), String>,
    {
        if runtime.fixed_dt_ns() != self.fixed_dt_ns {
            return Err(NetReplayError::FixedStepMismatch {
                expected: self.fixed_dt_ns,
                found: runtime.fixed_dt_ns(),
            });
        }
        let checkpoint = SceneRuntimeCheckpoint::from_text(&self.initial_checkpoint_text)
            .map_err(|error| NetReplayError::InvalidInitialCheckpoint(error.to_string()))?;
        runtime
            .restore_checkpoint(&checkpoint)
            .map_err(NetReplayError::Runtime)?;
        let actual_initial = digest_net_runtime(runtime)?;
        if actual_initial != self.initial_digest {
            return Err(NetReplayError::InitialDigestMismatch {
                expected: self.initial_digest,
                actual: actual_initial,
            });
        }
        let mut frames_played = 0usize;
        for (index, frame) in self.frames.iter().enumerate() {
            for input in &frame.inputs {
                if let Err(error) = apply(runtime, input.client, &input.payload) {
                    let actual = digest_net_runtime(runtime)?;
                    return Ok(NetReplayReport {
                        frames_played,
                        final_digest: actual,
                        divergence: Some(NetReplayDivergence {
                            frame: index,
                            expected: frame.digest,
                            actual,
                            error: Some(format!("client {}: {error}", input.client)),
                        }),
                    });
                }
            }
            match runtime.step() {
                Ok(_) => {}
                Err(error) => {
                    let actual = digest_net_runtime(runtime)?;
                    return Ok(NetReplayReport {
                        frames_played,
                        final_digest: actual,
                        divergence: Some(NetReplayDivergence {
                            frame: index,
                            expected: frame.digest,
                            actual,
                            error: Some(error.to_string()),
                        }),
                    });
                }
            }
            let actual = digest_net_runtime(runtime)?;
            if actual != frame.digest {
                return Ok(NetReplayReport {
                    frames_played,
                    final_digest: actual,
                    divergence: Some(NetReplayDivergence {
                        frame: index,
                        expected: frame.digest,
                        actual,
                        error: None,
                    }),
                });
            }
            frames_played += 1;
        }
        let final_digest = digest_net_runtime(runtime)?;
        Ok(NetReplayReport {
            frames_played,
            final_digest,
            divergence: None,
        })
    }
}

/// Records authoritative fixed steps with their network inputs into a
/// [`SceneNetReplay`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneNetReplayRecorder {
    initial_checkpoint_text: String,
    initial_digest: WorldDigest,
    fixed_dt_ns: u64,
    frames: Vec<NetReplayFrame>,
    encoded_payload_len: usize,
}

impl SceneNetReplayRecorder {
    /// Captures the initial checkpoint and digest of `runtime`.
    ///
    /// The checkpoint text must not exceed
    /// [`crate::MAX_INITIAL_RUNTIME_BYTES`]; the fixed step is the runtime's
    /// own `fixed_dt_ns` (validated to be in `1..=MAX_DT_NS`).
    pub fn new(runtime: &SceneRuntime) -> Result<Self, NetReplayError> {
        let fixed_dt_ns = runtime.fixed_dt_ns();
        validate_net_dt(fixed_dt_ns)?;
        let checkpoint = runtime.checkpoint().map_err(NetReplayError::Runtime)?;
        let initial_checkpoint_text = checkpoint.try_to_text().map_err(NetReplayError::Runtime)?;
        if initial_checkpoint_text.len() > MAX_INITIAL_RUNTIME_BYTES {
            return Err(NetReplayError::LimitExceeded {
                what: "initial checkpoint bytes",
                value: initial_checkpoint_text.len() as u64,
                max: MAX_INITIAL_RUNTIME_BYTES as u64,
            });
        }
        let initial_digest = digest_text(&initial_checkpoint_text);
        let encoded_payload_len = net_initial_payload_len(initial_checkpoint_text.len());
        Ok(Self {
            initial_checkpoint_text,
            initial_digest,
            fixed_dt_ns,
            frames: Vec::new(),
            encoded_payload_len,
        })
    }

    /// Number of recorded frames so far.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether no frame has been recorded yet.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Fixed step recorded with this recorder, in nanoseconds.
    pub fn fixed_dt_ns(&self) -> u64 {
        self.fixed_dt_ns
    }

    /// Records one fixed step: validates every input, checkpoints the runtime,
    /// applies `inputs` in order through `apply`, calls
    /// [`SceneRuntime::step`], digests the runtime and appends a frame.
    ///
    /// Budgets are checked before the runtime is touched: at most
    /// [`crate::MAX_FRAMES`] frames, at most
    /// [`crate::MAX_NET_INPUTS_PER_FRAME`] inputs per frame, at most
    /// [`crate::MAX_NET_FRAME_INPUT_BYTES`] encoded payload bytes per frame and
    /// at most [`crate::MAX_NET_REPLAY_BYTES`] encoded replay bytes in total.
    /// On an apply failure ([`NetReplayError::ApplyFailed`]) or a runtime step
    /// failure ([`NetReplayError::Runtime`]) the runtime is restored from the
    /// checkpoint taken before the first input, no frame is appended and the
    /// frame counter does not advance.
    pub fn record_step<F>(
        &mut self,
        runtime: &mut SceneRuntime,
        inputs: &[NetInput],
        mut apply: F,
    ) -> Result<WorldDigest, NetReplayError>
    where
        F: FnMut(&mut SceneRuntime, u64, &ComponentValue) -> Result<(), String>,
    {
        let frame_index = self.frames.len();
        if frame_index >= MAX_FRAMES {
            return Err(NetReplayError::LimitExceeded {
                what: "frames",
                value: (frame_index as u64).saturating_add(1),
                max: MAX_FRAMES as u64,
            });
        }
        if inputs.len() > MAX_NET_INPUTS_PER_FRAME {
            return Err(NetReplayError::LimitExceeded {
                what: "inputs per frame",
                value: inputs.len() as u64,
                max: MAX_NET_INPUTS_PER_FRAME as u64,
            });
        }
        if runtime.fixed_dt_ns() != self.fixed_dt_ns {
            return Err(NetReplayError::FixedStepMismatch {
                expected: self.fixed_dt_ns,
                found: runtime.fixed_dt_ns(),
            });
        }
        let mut input_bytes = 0usize;
        for input in inputs {
            input
                .payload
                .validate()
                .map_err(|error| NetReplayError::InvalidPayload {
                    client: input.client,
                    error: error.to_string(),
                })?;
            input_bytes = input_bytes.saturating_add(encoded_value_len(&input.payload)?);
        }
        if input_bytes > MAX_NET_FRAME_INPUT_BYTES {
            return Err(NetReplayError::LimitExceeded {
                what: "frame input bytes",
                value: input_bytes as u64,
                max: MAX_NET_FRAME_INPUT_BYTES as u64,
            });
        }
        let frame_bytes = NET_FRAME_OVERHEAD
            .saturating_add(inputs.len().saturating_mul(8))
            .saturating_add(input_bytes);
        let total = NET_HEADER_LEN
            .saturating_add(self.encoded_payload_len)
            .saturating_add(frame_bytes);
        if total > MAX_NET_REPLAY_BYTES {
            return Err(NetReplayError::LimitExceeded {
                what: "net replay bytes",
                value: total as u64,
                max: MAX_NET_REPLAY_BYTES as u64,
            });
        }

        let backup = runtime.checkpoint().map_err(NetReplayError::Runtime)?;
        for input in inputs {
            if let Err(error) = apply(runtime, input.client, &input.payload) {
                runtime
                    .restore_checkpoint(&backup)
                    .map_err(NetReplayError::Runtime)?;
                return Err(NetReplayError::ApplyFailed {
                    frame: frame_index,
                    client: input.client,
                    error,
                });
            }
        }
        if let Err(error) = runtime.step() {
            runtime
                .restore_checkpoint(&backup)
                .map_err(NetReplayError::Runtime)?;
            return Err(NetReplayError::Runtime(error));
        }
        let digest = match digest_net_runtime(runtime) {
            Ok(digest) => digest,
            Err(error) => {
                runtime
                    .restore_checkpoint(&backup)
                    .map_err(NetReplayError::Runtime)?;
                return Err(error);
            }
        };
        self.frames.push(NetReplayFrame {
            index: frame_index as u64,
            inputs: inputs.to_vec(),
            digest,
        });
        self.encoded_payload_len = self.encoded_payload_len.saturating_add(frame_bytes);
        Ok(digest)
    }

    /// Finishes the recording and returns the playable replay.
    pub fn finish(self) -> SceneNetReplay {
        SceneNetReplay {
            initial_checkpoint_text: self.initial_checkpoint_text,
            initial_digest: self.initial_digest,
            fixed_dt_ns: self.fixed_dt_ns,
            frames: self.frames,
        }
    }
}
