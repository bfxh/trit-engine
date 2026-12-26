//! `SceneRuntimeReplay` record and impl.
//!
//! Split out of `runtime_replay.rs` in round 107; same code, own module.

use super::*;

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

    pub(super) fn play_inner<F: FnMut(usize, &mut SceneRuntime)>(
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
