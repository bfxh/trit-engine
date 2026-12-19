//! Generic scene replay: errors, frames, recordings, playback and digests.
//!
//! [`SceneReplayRecorder`] captures a [`trit_scene::Scene`]'s canonical text and
//! digest and records fixed-step command frames. [`SceneReplay::play`] rebuilds
//! the scene from that text, checks the initial digest, applies every frame's
//! commands with [`apply_scene_command`], optionally runs a caller-supplied
//! deterministic `advance` hook, and compares the resulting scene digest with the
//! recorded one. Scenes have no physics tick, so `step`/`play` never advance time
//! on their own: use [`SceneReplayRecorder::step_with`] and
//! [`SceneReplay::play_with`] to run deterministic systems between the commands
//! and the digest.

use std::fmt;
use std::io;

use trit_scene::{Scene, SceneError};

use crate::digest::{digest_text, WorldDigest};
use crate::scene_codec::{
    scene_command_encoded_len, scene_initial_payload_len, SCENE_FRAME_OVERHEAD, SCENE_HEADER_LEN,
};
use crate::scene_command::{apply_scene_command, SceneReplayCommand, SceneReplayEffectCounts};
use crate::{
    MAX_COMMANDS_PER_FRAME, MAX_DT_NS, MAX_FRAMES, MAX_FRAME_COMMAND_BYTES,
    MAX_INITIAL_WORLD_BYTES, MAX_SCENE_REPLAY_BYTES, MAX_SIGNAL_BYTES,
};

/// Why a scene command, a recording step, playback, binary decoding, digests or
/// a file operation failed.
///
/// Command failures leave the scene untouched; a failed
/// [`SceneReplayRecorder::step`] restores the scene to the exact state (including
/// its event queue and `next_id`) it had before the step and records no frame.
#[derive(Debug)]
pub enum SceneReplayError {
    /// A scene file could not be read or atomically written.
    Io(io::Error),
    /// A scene command failed validation or the underlying scene API returned an
    /// error (missing entity, cycle, invalid component, bad transform, prefab
    /// error, scene text parse error, ...).
    Scene(SceneError),
    /// A size or count limit was exceeded while applying, recording, encoding or
    /// decoding.
    ///
    /// `what` names the limited quantity: `"dt_ns"`, `"initial scene text bytes"`,
    /// `"frames"`, `"commands per frame"`, `"frame bytes"`, `"signal bytes"`,
    /// `"scene replay bytes"`, or a decoded field such as `"name bytes"`,
    /// `"prefab text bytes"`, `"value depth"`, `"value nodes"`,
    /// `"collection entries"`, `"string bytes"` or `"value text bytes"`.
    LimitExceeded {
        /// What was limited.
        what: &'static str,
        /// Value that was rejected.
        value: u64,
        /// Largest accepted value.
        max: u64,
    },
    /// `dt_ns` was zero; a fixed replay step must advance time.
    ZeroDt,
    /// A stored initial digest did not match the digest of its initial scene text.
    InitialDigestMismatch {
        /// Digest recorded with (or stored beside) the replay.
        expected: WorldDigest,
        /// Digest recomputed from the initial scene text.
        actual: WorldDigest,
    },
    /// Playback diverged from the recorded frame digests.
    ///
    /// Returned by [`SceneReplayReport::into_result`];
    /// [`SceneReplay::play`] and [`SceneReplay::play_with`] themselves return the
    /// report and let the caller inspect [`SceneReplayReport::divergence`].
    Diverged(SceneReplayDivergence),
    /// Binary replay data did not start with the `TRITSCENEREPLAY` magic.
    BadMagic,
    /// Binary replay data carries a format version this crate does not understand.
    UnsupportedVersion(u32),
    /// Binary replay data ended before the declared structure was complete.
    Truncated,
    /// Binary replay data had bytes left after the last frame.
    TrailingBytes {
        /// Number of unread bytes left after decoding.
        extra: usize,
    },
    /// A frame command used an unknown tag byte.
    UnknownCommandTag(u8),
    /// A component value used an unknown value tag byte.
    UnknownValueTag(u8),
    /// An encoded optional entity/string/transform presence byte was neither `0`
    /// nor `1`.
    InvalidOptionTag(u8),
    /// An encoded boolean byte was neither `0` nor `1`.
    InvalidBool(u8),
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
}

impl fmt::Display for SceneReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "scene replay file: {error}"),
            Self::Scene(error) => write!(f, "scene: {error}"),
            Self::LimitExceeded { what, value, max } => {
                write!(f, "{what} {value} exceeds limit {max}")
            }
            Self::ZeroDt => write!(f, "dt_ns must be greater than zero"),
            Self::InitialDigestMismatch { expected, actual } => {
                write!(
                    f,
                    "initial digest mismatch: expected {expected}, actual {actual}"
                )
            }
            Self::Diverged(divergence) => match &divergence.command_error {
                Some(error) => write!(
                    f,
                    "scene replay diverged at frame {}: expected {}, actual {} (command failed: {error})",
                    divergence.frame, divergence.expected, divergence.actual
                ),
                None => write!(
                    f,
                    "scene replay diverged at frame {}: expected {}, actual {}",
                    divergence.frame, divergence.expected, divergence.actual
                ),
            },
            Self::BadMagic => write!(f, "not a trit scene replay: bad magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported scene replay format version {version}")
            }
            Self::Truncated => write!(f, "scene replay data is truncated"),
            Self::TrailingBytes { extra } => {
                write!(
                    f,
                    "scene replay data has {extra} trailing bytes after the last frame"
                )
            }
            Self::UnknownCommandTag(tag) => write!(f, "unknown scene replay command tag {tag}"),
            Self::UnknownValueTag(tag) => write!(f, "unknown component value tag {tag}"),
            Self::InvalidOptionTag(tag) => write!(f, "invalid option tag {tag}"),
            Self::InvalidBool(value) => write!(f, "invalid boolean byte {value}"),
            Self::InvalidUtf8 => write!(f, "scene replay string is not valid UTF-8"),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "scene replay checksum mismatch: expected {expected:016x}, actual {actual:016x}"
            ),
            Self::DuplicateFrame(frame) => {
                write!(
                    f,
                    "scene replay frame index {frame} is duplicated or out of order"
                )
            }
            Self::FrameGap { expected, found } => {
                write!(
                    f,
                    "scene replay frame index {found} skips the expected index {expected}"
                )
            }
        }
    }
}

impl std::error::Error for SceneReplayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Scene(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SceneError> for SceneReplayError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

impl From<io::Error> for SceneReplayError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// 128-bit digest of a scene's canonical text.
///
/// Hashes [`Scene::to_text`] with FNV-1a 128 and returns the same
/// [`WorldDigest`] type used by the world replay. It is a **non-cryptographic**
/// change detector for comparing scene states and locating replay divergence; it
/// is not a signature, MAC or collision-resistant hash.
pub fn digest_scene(scene: &Scene) -> WorldDigest {
    digest_text(&scene.to_text())
}

/// Validate a fixed scene replay step: `1..=MAX_DT_NS` nanoseconds.
pub(crate) fn validate_scene_dt(dt_ns: u64) -> Result<(), SceneReplayError> {
    if dt_ns == 0 {
        return Err(SceneReplayError::ZeroDt);
    }
    if dt_ns > MAX_DT_NS {
        return Err(SceneReplayError::LimitExceeded {
            what: "dt_ns",
            value: dt_ns,
            max: MAX_DT_NS,
        });
    }
    Ok(())
}

/// One recorded scene frame: the commands applied and the digest after them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneReplayFrame {
    /// Zero-based frame index; consecutive in every valid recording.
    pub(crate) index: u64,
    /// Commands applied, in order, before the digest was computed.
    pub(crate) commands: Vec<SceneReplayCommand>,
    /// Digest of the scene after the commands (and optional advance hook).
    pub(crate) digest: WorldDigest,
}

impl SceneReplayFrame {
    /// Zero-based frame index. Frames in a replay are numbered `0, 1, 2, ...`.
    pub fn frame(&self) -> u64 {
        self.index
    }

    /// Commands applied, in order, in this frame.
    pub fn commands(&self) -> &[SceneReplayCommand] {
        &self.commands
    }

    /// Expected scene digest after this frame's commands and advance hook.
    pub fn digest(&self) -> WorldDigest {
        self.digest
    }
}

/// A finished scene recording: initial text, fixed step, frames and digests.
///
/// Construct one with [`SceneReplayRecorder::finish`] or decode one with
/// [`SceneReplay::from_bytes`] / [`SceneReplay::load`]. A replay is plain data:
/// it does not own a scene, so it can be played any number of times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneReplay {
    /// Canonical scene text before frame 0.
    pub(crate) initial_text: String,
    /// Digest of `initial_text`; checked again when the replay is played.
    pub(crate) initial_digest: WorldDigest,
    /// Fixed step length in nanoseconds.
    pub(crate) dt_ns: u64,
    /// Recorded frames, indexed `0..frames.len()`.
    pub(crate) frames: Vec<SceneReplayFrame>,
}

impl SceneReplay {
    /// Recorded frames in playback order.
    pub fn frames(&self) -> &[SceneReplayFrame] {
        &self.frames
    }

    /// Fixed step length of every frame, in nanoseconds.
    pub fn dt_ns(&self) -> u64 {
        self.dt_ns
    }

    /// Digest of the initial scene text, recorded before frame 0.
    pub fn initial_digest(&self) -> WorldDigest {
        self.initial_digest
    }

    /// Canonical scene text before frame 0.
    pub fn initial_text(&self) -> &str {
        &self.initial_text
    }

    /// Number of frames.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether the replay has no frames (an initial scene and nothing else).
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Play the replay from its initial scene text and return a report.
    ///
    /// The scene is rebuilt with [`Scene::from_text`], its digest is compared
    /// with [`SceneReplay::initial_digest`] (a mismatch is
    /// [`SceneReplayError::InitialDigestMismatch`]), and every frame is played
    /// through [`apply_scene_command`] with no advance hook (scenes have no
    /// automatic tick).
    ///
    /// When a frame's digest differs from the recorded digest, playback stops
    /// immediately and the report carries the divergence (frame index, expected
    /// digest, actual digest, `command_error = None`), how many frames completed,
    /// the digest of the scene at the stop and effect counts. A command that
    /// fails during playback is treated the same way: the report diverges at that
    /// frame with the digest of the current scene as `actual` and
    /// `command_error = Some(error.to_string())`. A clean report has
    /// `divergence == None`, `frames_played == len()` and `final_digest` equal to
    /// the last expected digest (or the initial digest when there are no frames).
    ///
    /// Playback never modifies the replay, so the same `&self` can be played
    /// repeatedly.
    pub fn play(&self) -> Result<SceneReplayReport, SceneReplayError> {
        self.play_inner(|_, _| {})
    }

    /// Play the replay like [`SceneReplay::play`], calling `advance(&mut scene,
    /// dt_ns)` after each frame's commands and before that frame's digest.
    ///
    /// Record with [`SceneReplayRecorder::step_with`] using the same
    /// deterministic advance logic to reproduce external systems (for example
    /// incrementing a component on every step); those mutations are part of the
    /// frame digest. Any mutation made by a different advance (or injected in
    /// tests) makes the frame digest differ and playback stops with a divergence
    /// whose `frame` is that frame's index and `command_error == None`.
    ///
    /// The advance hook is called once per frame that reaches it, after all
    /// commands of that frame applied successfully; it is not called for a frame
    /// whose command failed or for frames after a divergence. The replay is not
    /// modified, so it can be played again.
    pub fn play_with<F: FnMut(&mut Scene, u64)>(
        &self,
        advance: F,
    ) -> Result<SceneReplayReport, SceneReplayError> {
        self.play_inner(advance)
    }

    fn play_inner<F: FnMut(&mut Scene, u64)>(
        &self,
        mut advance: F,
    ) -> Result<SceneReplayReport, SceneReplayError> {
        let mut scene = Scene::from_text(&self.initial_text)?;
        let actual_initial = digest_scene(&scene);
        if actual_initial != self.initial_digest {
            return Err(SceneReplayError::InitialDigestMismatch {
                expected: self.initial_digest,
                actual: actual_initial,
            });
        }
        let mut effects = SceneReplayEffectCounts::default();
        for (index, frame) in self.frames.iter().enumerate() {
            for command in &frame.commands {
                match apply_scene_command(&mut scene, command) {
                    Ok(effect) => effects.record(&effect),
                    Err(error) => {
                        let actual = digest_scene(&scene);
                        return Ok(SceneReplayReport {
                            frames_played: index,
                            final_digest: actual,
                            divergence: Some(SceneReplayDivergence {
                                frame: index,
                                expected: frame.digest,
                                actual,
                                command_error: Some(error.to_string()),
                            }),
                            effects,
                        });
                    }
                }
            }
            advance(&mut scene, self.dt_ns);
            let actual = digest_scene(&scene);
            if actual != frame.digest {
                return Ok(SceneReplayReport {
                    frames_played: index,
                    final_digest: actual,
                    divergence: Some(SceneReplayDivergence {
                        frame: index,
                        expected: frame.digest,
                        actual,
                        command_error: None,
                    }),
                    effects,
                });
            }
        }
        let final_digest = digest_scene(&scene);
        Ok(SceneReplayReport {
            frames_played: self.frames.len(),
            final_digest,
            divergence: None,
            effects,
        })
    }
}

/// Where and how scene playback first differed from the recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneReplayDivergence {
    /// Zero-based index of the frame whose digest differed or whose command
    /// failed to apply.
    pub frame: usize,
    /// Digest recorded for that frame.
    pub expected: WorldDigest,
    /// Digest computed during playback when playback stopped.
    pub actual: WorldDigest,
    /// Error text of the command that failed to apply, or `None` when every
    /// command applied and only the digest differed.
    pub command_error: Option<String>,
}

/// Outcome of [`SceneReplay::play`] / [`SceneReplay::play_with`].
///
/// A clean report has `divergence == None`, `frames_played == replay.len()` and
/// `final_digest` equal to the last expected digest (or the initial digest for an
/// empty replay). Use [`SceneReplayReport::is_clean`] or consume it with
/// [`SceneReplayReport::into_result`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneReplayReport {
    /// Number of frames that completed (commands applied, advance run and digest
    /// matched).
    pub frames_played: usize,
    /// Digest of the playback scene when playback stopped; on a clean run this is
    /// the final recorded digest.
    pub final_digest: WorldDigest,
    /// The first divergence, if playback did not match the recording.
    pub divergence: Option<SceneReplayDivergence>,
    /// Counts of successful command effects observed during playback.
    pub effects: SceneReplayEffectCounts,
}

impl SceneReplayReport {
    /// Whether playback matched every recorded digest.
    pub fn is_clean(&self) -> bool {
        self.divergence.is_none()
    }

    /// Turn a diverged report into [`SceneReplayError::Diverged`], passing a
    /// clean report through.
    pub fn into_result(self) -> Result<SceneReplayReport, SceneReplayError> {
        match self.divergence {
            Some(divergence) => Err(SceneReplayError::Diverged(divergence)),
            None => Ok(self),
        }
    }
}

/// Records a scene's fixed-step command frames into a [`SceneReplay`].
///
/// The recorder captures the scene's canonical text and digest on creation.
/// Unlike the world recorder there is no implicit tick: [`SceneReplayRecorder::step`]
/// only applies commands and digests; [`SceneReplayRecorder::step_with`] lets the
/// caller run deterministic systems before the digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneReplayRecorder {
    initial_text: String,
    initial_digest: WorldDigest,
    dt_ns: u64,
    frames: Vec<SceneReplayFrame>,
    /// Exact encoded payload byte length accumulated so far, kept in sync with
    /// the codec so the total-file budget is checked in O(1) per step.
    encoded_payload_len: usize,
}

impl SceneReplayRecorder {
    /// Start a recording of `scene` with a fixed step of `dt_ns` nanoseconds.
    ///
    /// `dt_ns` must be in `1..=MAX_DT_NS`; zero is [`SceneReplayError::ZeroDt`]
    /// and a larger value is [`SceneReplayError::LimitExceeded`] with
    /// `what == "dt_ns"`.
    ///
    /// The scene's canonical text is captured with [`Scene::try_to_text`] and
    /// must be at most [`MAX_INITIAL_WORLD_BYTES`] bytes
    /// ([`SceneReplayError::LimitExceeded`] with `what == "initial scene text
    /// bytes"` otherwise); scene text errors map to [`SceneReplayError::Scene`].
    pub fn new(scene: &Scene, dt_ns: u64) -> Result<Self, SceneReplayError> {
        validate_scene_dt(dt_ns)?;
        let initial_text = scene.try_to_text()?;
        if initial_text.len() > MAX_INITIAL_WORLD_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "initial scene text bytes",
                value: initial_text.len() as u64,
                max: MAX_INITIAL_WORLD_BYTES as u64,
            });
        }
        let initial_digest = digest_text(&initial_text);
        let encoded_payload_len = scene_initial_payload_len(initial_text.len());
        Ok(Self {
            initial_text,
            initial_digest,
            dt_ns,
            frames: Vec::new(),
            encoded_payload_len,
        })
    }

    /// Record one frame with no advance hook and return the post-frame digest.
    ///
    /// Equivalent to [`SceneReplayRecorder::step_with`] with a no-op advance
    /// closure: `commands` are applied in order, the scene is digested, and the
    /// frame is appended. If any command fails, the scene is restored from the
    /// whole-scene backup taken before the first command (entities, components,
    /// hierarchy, `next_id`, event queue and `dropped_events`), no frame is
    /// appended, the frame counter does not advance, and the command's error is
    /// returned.
    ///
    /// Budgets are checked before the scene is touched:
    ///
    /// - at most [`MAX_FRAMES`] frames in the recording;
    /// - at most [`MAX_COMMANDS_PER_FRAME`] commands per frame;
    /// - at most [`MAX_FRAME_COMMAND_BYTES`] encoded command bytes per frame;
    /// - at most [`crate::MAX_SIGNAL_BYTES`] UTF-8 bytes per signal;
    /// - at most [`MAX_SCENE_REPLAY_BYTES`] encoded bytes for the whole replay.
    pub fn step(
        &mut self,
        scene: &mut Scene,
        commands: &[SceneReplayCommand],
    ) -> Result<WorldDigest, SceneReplayError> {
        self.step_with(scene, commands, |_, _| {})
    }

    /// Record one frame, calling `advance(scene, dt_ns)` after all commands
    /// applied successfully and before the frame digest is computed.
    ///
    /// Scenes have no built-in tick, so `advance` is where the caller runs
    /// deterministic game systems (for example incrementing a component on every
    /// fixed step); any change it makes is part of the frame digest and must be
    /// reproduced by [`SceneReplay::play_with`] for a clean playback.
    ///
    /// If a command fails, the scene is restored from the whole-scene backup and
    /// `advance` is **not** called; no frame is appended and the frame counter
    /// does not advance. If `advance` itself panics, the panic propagates and is
    /// the caller's responsibility: the recorder does not catch it and no frame
    /// is appended for that step (the scene may be partially modified).
    ///
    /// Budget checks are identical to [`SceneReplayRecorder::step`].
    pub fn step_with<F: FnMut(&mut Scene, u64)>(
        &mut self,
        scene: &mut Scene,
        commands: &[SceneReplayCommand],
        mut advance: F,
    ) -> Result<WorldDigest, SceneReplayError> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(SceneReplayError::LimitExceeded {
                what: "frames",
                value: (self.frames.len() as u64).saturating_add(1),
                max: MAX_FRAMES as u64,
            });
        }
        if commands.len() > MAX_COMMANDS_PER_FRAME {
            return Err(SceneReplayError::LimitExceeded {
                what: "commands per frame",
                value: commands.len() as u64,
                max: MAX_COMMANDS_PER_FRAME as u64,
            });
        }
        let mut command_bytes = 0usize;
        for command in commands {
            if let SceneReplayCommand::Signal(text) = command {
                if text.len() > MAX_SIGNAL_BYTES {
                    return Err(SceneReplayError::LimitExceeded {
                        what: "signal bytes",
                        value: text.len() as u64,
                        max: MAX_SIGNAL_BYTES as u64,
                    });
                }
            }
            command_bytes = command_bytes.saturating_add(scene_command_encoded_len(command));
        }
        if command_bytes > MAX_FRAME_COMMAND_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "frame bytes",
                value: command_bytes as u64,
                max: MAX_FRAME_COMMAND_BYTES as u64,
            });
        }
        let frame_bytes = SCENE_FRAME_OVERHEAD.saturating_add(command_bytes);
        let total_bytes = SCENE_HEADER_LEN
            .saturating_add(self.encoded_payload_len)
            .saturating_add(frame_bytes);
        if total_bytes > MAX_SCENE_REPLAY_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "scene replay bytes",
                value: total_bytes as u64,
                max: MAX_SCENE_REPLAY_BYTES as u64,
            });
        }

        let backup = scene.clone();
        for command in commands {
            if let Err(error) = apply_scene_command(scene, command) {
                *scene = backup;
                return Err(error);
            }
        }
        advance(scene, self.dt_ns);
        let digest = digest_scene(scene);
        let frame = SceneReplayFrame {
            index: self.frames.len() as u64,
            commands: commands.to_vec(),
            digest,
        };
        self.frames.push(frame);
        self.encoded_payload_len = self.encoded_payload_len.saturating_add(frame_bytes);
        Ok(digest)
    }

    /// Finish the recording and return the playable, serializable [`SceneReplay`].
    pub fn finish(self) -> SceneReplay {
        SceneReplay {
            initial_text: self.initial_text,
            initial_digest: self.initial_digest,
            dt_ns: self.dt_ns,
            frames: self.frames,
        }
    }
}
