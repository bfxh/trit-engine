//! `SceneRuntimeReplayRecorder` record and impl.
//!
//! Split out of `runtime_replay.rs` in round 107; same code, own module.

use super::*;

/// Records a runtime's fixed steps into a [`SceneRuntimeReplay`].
///
/// The recorder captures the runtime's canonical checkpoint text and digest on
/// creation. Each [`SceneRuntimeReplayRecorder::step`] runs exactly one
/// [`SceneRuntime::step`] on the supplied runtime and appends that step's
/// digest. See the [module documentation](self) for the exact recording,
/// failure and limit semantics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneRuntimeReplayRecorder {
    pub(super) initial_checkpoint_text: String,
    pub(super) initial_digest: WorldDigest,
    pub(super) fixed_dt_ns: u64,
    pub(super) frames: Vec<RuntimeReplayFrame>,
    /// Exact encoded payload byte length accumulated so far, kept in sync with
    /// the codec so the total-file budget is checked in O(1) per step.
    pub(super) encoded_payload_len: usize,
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

    pub(super) fn step_inner<F: FnMut(&mut SceneRuntime)>(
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
