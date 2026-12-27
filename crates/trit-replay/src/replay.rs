//! Recording, frames, playback reports and divergence detection.
//!
//! A [`ReplayRecorder`] captures one world's canonical scene text and digest, then
//! records every fixed-dt frame of commands together with the post-tick digest.
//! [`Replay::play`] rebuilds the world from the initial text, checks the initial
//! digest, replays each frame through the same [`apply_command`] function and the
//! same `World::tick`, and compares the resulting digest with the recorded one.

use trit_world::World;

use crate::codec::{command_encoded_len, initial_payload_len, FRAME_OVERHEAD, HEADER_LEN};
use crate::command::{apply_command, ReplayCommand, ReplayEffect};
use crate::digest::{digest_text, digest_world, WorldDigest};
use crate::error::ReplayError;
use crate::{
    MAX_COMMANDS_PER_FRAME, MAX_DT_NS, MAX_FRAMES, MAX_FRAME_COMMAND_BYTES,
    MAX_INITIAL_WORLD_BYTES, MAX_REPLAY_BYTES,
};

/// One recorded frame: the commands applied before the tick and the digest after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayFrame {
    /// Zero-based frame index; consecutive in every valid recording.
    pub(crate) index: u64,
    /// Commands applied, in order, before the tick.
    pub(crate) commands: Vec<ReplayCommand>,
    /// Digest of the world after the commands and the tick.
    pub(crate) digest: WorldDigest,
}

impl ReplayFrame {
    /// Zero-based frame index. Frames in a replay are numbered `0, 1, 2, ...`.
    pub fn frame(&self) -> u64 {
        self.index
    }

    /// Commands applied, in order, before this frame's tick.
    pub fn commands(&self) -> &[ReplayCommand] {
        &self.commands
    }

    /// Expected world digest after this frame's commands and tick.
    pub fn digest(&self) -> WorldDigest {
        self.digest
    }
}

/// A finished recording: initial world text, fixed step, frames and digests.
///
/// Construct one with [`ReplayRecorder::finish`] or decode one with
/// [`Replay::from_bytes`] / [`Replay::load`]. A replay is plain data: it does not
/// own a world, so it can be played any number of times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replay {
    /// Canonical scene text of the world before frame 0.
    pub(crate) initial_text: String,
    /// Digest of `initial_text`; checked again when the replay is played.
    pub(crate) initial_digest: WorldDigest,
    /// Fixed tick length in nanoseconds.
    pub(crate) dt_ns: u64,
    /// Recorded frames, indexed `0..frames.len()`.
    pub(crate) frames: Vec<ReplayFrame>,
}

impl Replay {
    /// Recorded frames in playback order.
    pub fn frames(&self) -> &[ReplayFrame] {
        &self.frames
    }

    /// Fixed tick length of every frame, in nanoseconds.
    pub fn dt_ns(&self) -> u64 {
        self.dt_ns
    }

    /// Digest of the initial world text, recorded before frame 0.
    pub fn initial_digest(&self) -> WorldDigest {
        self.initial_digest
    }

    /// Canonical scene text of the world before frame 0.
    pub fn initial_text(&self) -> &str {
        &self.initial_text
    }

    /// Number of frames.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether the replay has no frames (an initial world and nothing else).
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Play the replay from its initial world text and return a report.
    ///
    /// The world is rebuilt with [`World::from_scene_text`], its digest is compared
    /// with [`Replay::initial_digest`] (a mismatch is
    /// [`ReplayError::InitialDigestMismatch`]), and every frame is played with
    /// [`apply_command`] followed by `World::tick(dt_ns)`.
    ///
    /// When a frame's post-tick digest differs from the recorded digest, playback
    /// stops immediately and the report carries the divergence (frame index,
    /// expected digest, actual digest), how many frames finished, the digest of the
    /// world at the stop and effect counts. A command that fails during playback is
    /// treated the same way: the report diverges at that frame with the digest of
    /// the current world as `actual`. A clean report has `divergence == None`,
    /// `frames_played == len()` and `final_digest` equal to the last expected digest
    /// (or the initial digest when there are no frames).
    ///
    /// Use [`Replay::play_with`] to run a hook after each tick.
    pub fn play(&self) -> Result<ReplayReport, ReplayError> {
        self.play_inner(|_, _| {})
    }

    /// Play the replay like [`Replay::play`], calling `hook(frame, &mut world)`
    /// after each frame's tick and before that frame's digest is computed.
    ///
    /// The hook is meant for instrumentation and tests: it can observe the world
    /// (for example capture scene text) or inject external changes to prove that
    /// divergence detection works. **Any** mutation made by the hook is part of the
    /// world state that is digested; unless it happens to reproduce the recorded
    /// state, the frame's digest differs and playback stops with a divergence whose
    /// `frame` is the hook's frame index. The hook runs once per frame that reaches
    /// its tick; it is not called for frames after a divergence.
    ///
    /// The replay itself is not modified, so it can be played again.
    pub fn play_with<F: FnMut(usize, &mut World)>(
        &mut self,
        hook: F,
    ) -> Result<ReplayReport, ReplayError> {
        self.play_inner(hook)
    }

    fn play_inner<F: FnMut(usize, &mut World)>(
        &self,
        mut hook: F,
    ) -> Result<ReplayReport, ReplayError> {
        let mut world = World::from_scene_text(&self.initial_text)?;
        let actual_initial = digest_world(&world);
        if actual_initial != self.initial_digest {
            return Err(ReplayError::InitialDigestMismatch {
                expected: self.initial_digest,
                actual: actual_initial,
            });
        }
        let mut effects = ReplayEffectCounts::default();
        for (index, frame) in self.frames.iter().enumerate() {
            let mut failed = false;
            for command in &frame.commands {
                match apply_command(&mut world, command) {
                    Ok(effect) => effects.record(&effect),
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                let actual = digest_world(&world);
                return Ok(ReplayReport {
                    divergence: Some(ReplayDivergence {
                        frame: index,
                        expected: frame.digest,
                        actual,
                    }),
                    frames_played: index,
                    final_digest: actual,
                    initial_digest: self.initial_digest,
                    effects,
                });
            }
            world.tick(self.dt_ns);
            hook(index, &mut world);
            let actual = digest_world(&world);
            if actual != frame.digest {
                return Ok(ReplayReport {
                    divergence: Some(ReplayDivergence {
                        frame: index,
                        expected: frame.digest,
                        actual,
                    }),
                    frames_played: index,
                    final_digest: actual,
                    initial_digest: self.initial_digest,
                    effects,
                });
            }
        }
        let final_digest = digest_world(&world);
        Ok(ReplayReport {
            divergence: None,
            frames_played: self.frames.len(),
            final_digest,
            initial_digest: self.initial_digest,
            effects,
        })
    }
}

/// Where and how playback first differed from the recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayDivergence {
    /// Zero-based index of the frame whose post-tick digest differed (or whose
    /// command failed to apply).
    pub frame: usize,
    /// Digest recorded for that frame.
    pub expected: WorldDigest,
    /// Digest computed during playback when playback stopped.
    pub actual: WorldDigest,
}

/// Counts of successful command effects observed during playback.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayEffectCounts {
    /// Bodies spawned (`ReplayEffect::Body`).
    pub bodies_spawned: u64,
    /// Statics added (`ReplayEffect::Static`).
    pub statics_added: u64,
    /// Force fields added (`ReplayEffect::Field`).
    pub fields_added: u64,
    /// Joints added (`ReplayEffect::Joint`).
    pub joints_added: u64,
    /// Triggers added (`ReplayEffect::Trigger`).
    pub triggers_added: u64,
    /// Bodies, statics or fields changed or removed (`ReplayEffect::Changed`).
    pub changed: u64,
    /// Signals emitted (`ReplayEffect::Signal`), including those from frames before
    /// a divergence.
    pub signals: u64,
}

impl ReplayEffectCounts {
    fn record(&mut self, effect: &ReplayEffect) {
        match effect {
            ReplayEffect::Body(_) => self.bodies_spawned += 1,
            ReplayEffect::Static(_) => self.statics_added += 1,
            ReplayEffect::Field(_) => self.fields_added += 1,
            ReplayEffect::Joint(_) => self.joints_added += 1,
            ReplayEffect::Trigger(_) => self.triggers_added += 1,
            ReplayEffect::Changed => self.changed += 1,
            ReplayEffect::Signal(_) => self.signals += 1,
        }
    }
}

/// Outcome of [`Replay::play`] / [`Replay::play_with`].
///
/// A clean report has `divergence == None`, `frames_played == replay.len()` and
/// `final_digest` equal to the last expected digest (or the initial digest for an
/// empty replay). Use [`ReplayReport::is_clean`] or consume it with
/// [`ReplayReport::into_result`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayReport {
    /// The first divergence, if playback did not match the recording.
    pub divergence: Option<ReplayDivergence>,
    /// Number of frames that completed (commands applied, ticked and digest matched).
    pub frames_played: usize,
    /// Digest of the playback world when playback stopped; on a clean run this is
    /// the final recorded digest.
    pub final_digest: WorldDigest,
    /// Digest of the initial world text, checked before frame 0.
    pub initial_digest: WorldDigest,
    /// Counts of successful command effects observed during playback.
    pub effects: ReplayEffectCounts,
}

impl ReplayReport {
    /// Whether playback matched every recorded digest.
    pub fn is_clean(&self) -> bool {
        self.divergence.is_none()
    }

    /// Turn a diverged report into [`ReplayError::Diverged`], passing a clean report through.
    pub fn into_result(self) -> Result<ReplayReport, ReplayError> {
        match self.divergence {
            Some(divergence) => Err(ReplayError::Diverged(divergence)),
            None => Ok(self),
        }
    }
}

/// Records a world's fixed-step command frames into a [`Replay`].
///
/// The recorder captures the world's canonical scene text and digest on creation;
/// it rejects a world whose text cannot be reloaded (for example one containing
/// zone `0`) so that every finished replay is playable or fails with a clear
/// divergence instead of a rollback failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayRecorder {
    initial_text: String,
    initial_digest: WorldDigest,
    dt_ns: u64,
    frames: Vec<ReplayFrame>,
    /// Exact encoded payload byte length accumulated so far, kept in sync with the
    /// codec so the total-file budget is checked in O(1) per step.
    encoded_payload_len: usize,
}

/// Validate a fixed replay step: `1..=MAX_DT_NS` nanoseconds.
pub(crate) fn validate_dt(dt_ns: u64) -> Result<(), ReplayError> {
    if dt_ns == 0 {
        return Err(ReplayError::ZeroDt);
    }
    if dt_ns > MAX_DT_NS {
        return Err(ReplayError::LimitExceeded {
            what: "dt_ns",
            value: dt_ns,
            max: MAX_DT_NS,
        });
    }
    Ok(())
}

impl ReplayRecorder {
    /// Start a recording of `world` with a fixed tick length of `dt_ns` nanoseconds.
    ///
    /// `dt_ns` must be in `1..=MAX_DT_NS`; zero is [`ReplayError::ZeroDt`], a larger
    /// value is [`ReplayError::LimitExceeded`] with `what == "dt_ns"`.
    ///
    /// The world's canonical scene text is captured as the initial state and must
    /// parse back to the same text ([`ReplayError::Scene`] otherwise, for example
    /// when the world contains zone `0`); its byte length is bounded by
    /// [`MAX_INITIAL_WORLD_BYTES`].
    pub fn new(world: &World, dt_ns: u64) -> Result<Self, ReplayError> {
        validate_dt(dt_ns)?;
        let initial_text = world.to_scene_text();
        if initial_text.len() > MAX_INITIAL_WORLD_BYTES {
            return Err(ReplayError::LimitExceeded {
                what: "initial world text bytes",
                value: initial_text.len() as u64,
                max: MAX_INITIAL_WORLD_BYTES as u64,
            });
        }
        let expected = digest_text(&initial_text);
        let reloaded = World::from_scene_text(&initial_text)?;
        let actual = digest_world(&reloaded);
        if actual != expected {
            return Err(ReplayError::InitialDigestMismatch { expected, actual });
        }
        let encoded_payload_len = initial_payload_len(initial_text.len());
        Ok(Self {
            initial_text,
            initial_digest: expected,
            dt_ns,
            frames: Vec::new(),
            encoded_payload_len,
        })
    }

    /// Record one frame and return the post-tick digest.
    ///
    /// The current world is snapshotted as scene text, `commands` are applied in
    /// order with [`apply_command`], and `world.tick(dt_ns)` advances the world.
    /// Only then is the frame appended: its index is the previous frame count, its
    /// commands are copied and its digest is `digest_world(world)`.
    ///
    /// If any command fails, the world is restored from the snapshot with
    /// [`World::from_scene_text`] (so ids, counters and ticks return to their
    /// pre-step values), no frame is appended, the frame counter does not advance
    /// and the command's error is returned. Restoring through scene text resets
    /// transient state the text does not carry (for example solver contact history).
    ///
    /// A frame with an empty command slice is valid: it just ticks and records a
    /// digest. Budgets are checked before the world is touched:
    ///
    /// - at most [`MAX_FRAMES`] frames in the recording;
    /// - at most [`MAX_COMMANDS_PER_FRAME`] commands per frame;
    /// - at most [`MAX_FRAME_COMMAND_BYTES`] encoded command bytes per frame;
    /// - at most [`MAX_REPLAY_BYTES`] encoded bytes for the whole replay;
    /// - at most [`crate::MAX_SIGNAL_BYTES`] bytes per signal (checked by
    ///   [`apply_command`], after the snapshot has been taken so it still rolls back).
    pub fn step(
        &mut self,
        world: &mut World,
        commands: &[ReplayCommand],
    ) -> Result<WorldDigest, ReplayError> {
        if self.frames.len() >= MAX_FRAMES {
            return Err(ReplayError::LimitExceeded {
                what: "frames",
                value: (self.frames.len() as u64).saturating_add(1),
                max: MAX_FRAMES as u64,
            });
        }
        if commands.len() > MAX_COMMANDS_PER_FRAME {
            return Err(ReplayError::LimitExceeded {
                what: "commands per frame",
                value: commands.len() as u64,
                max: MAX_COMMANDS_PER_FRAME as u64,
            });
        }
        let command_bytes = commands.iter().fold(0usize, |total, command| {
            total.saturating_add(command_encoded_len(command))
        });
        if command_bytes > MAX_FRAME_COMMAND_BYTES {
            return Err(ReplayError::LimitExceeded {
                what: "frame bytes",
                value: command_bytes as u64,
                max: MAX_FRAME_COMMAND_BYTES as u64,
            });
        }
        let frame_bytes = FRAME_OVERHEAD.saturating_add(command_bytes);
        let total_bytes = HEADER_LEN
            .saturating_add(self.encoded_payload_len)
            .saturating_add(frame_bytes);
        if total_bytes > MAX_REPLAY_BYTES {
            return Err(ReplayError::LimitExceeded {
                what: "replay bytes",
                value: total_bytes as u64,
                max: MAX_REPLAY_BYTES as u64,
            });
        }

        let snapshot = world.to_scene_text();
        for command in commands {
            if let Err(error) = apply_command(world, command) {
                *world = World::from_scene_text(&snapshot)?;
                return Err(error);
            }
        }
        world.tick(self.dt_ns);
        let digest = digest_world(world);
        let frame = ReplayFrame {
            index: self.frames.len() as u64,
            commands: commands.to_vec(),
            digest,
        };
        self.frames.push(frame);
        self.encoded_payload_len = self.encoded_payload_len.saturating_add(frame_bytes);
        Ok(digest)
    }

    /// Finish the recording and return the playable, serializable [`Replay`].
    pub fn finish(self) -> Replay {
        Replay {
            initial_text: self.initial_text,
            initial_digest: self.initial_digest,
            dt_ns: self.dt_ns,
            frames: self.frames,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_SIGNAL_BYTES;

    fn seeded_world() -> World {
        let mut world = World::new(2_000);
        world.zone_mut(1);
        world
    }

    #[test]
    fn failed_command_during_play_is_reported_as_divergence() {
        let world = seeded_world();
        let initial_text = world.to_scene_text();
        let initial_digest = digest_world(&world);
        let expected = WorldDigest::from_bytes([0xaa; 16]);
        let replay = Replay {
            initial_text,
            initial_digest,
            dt_ns: 1_000_000,
            frames: vec![ReplayFrame {
                index: 0,
                commands: vec![ReplayCommand::SetVelocity {
                    zone: 1,
                    body: 1,
                    velocity_mm_s: [1, 2, 3],
                }],
                digest: expected,
            }],
        };
        let report = replay.play().expect("play returns a report");
        assert!(!report.is_clean());
        let divergence = report.divergence.expect("divergence");
        assert_eq!(divergence.frame, 0);
        assert_eq!(divergence.expected, expected);
        // The command failed before the tick, so the world is still the initial state.
        assert_eq!(divergence.actual, initial_digest);
        assert_eq!(report.frames_played, 0);
        assert_eq!(report.final_digest, initial_digest);
        assert_eq!(report.effects, ReplayEffectCounts::default());
        match report.into_result() {
            Err(ReplayError::Diverged(diverged)) => assert_eq!(diverged, divergence),
            other => panic!("expected Diverged, got {other:?}"),
        }
    }

    #[test]
    fn initial_digest_mismatch_is_an_error() {
        let world = seeded_world();
        let initial_text = world.to_scene_text();
        let actual = digest_world(&world);
        let wrong = WorldDigest::from_bytes([0x11; 16]);
        let replay = Replay {
            initial_text,
            initial_digest: wrong,
            dt_ns: 1_000_000,
            frames: Vec::new(),
        };
        match replay.play() {
            Err(ReplayError::InitialDigestMismatch {
                expected,
                actual: got,
            }) => {
                assert_eq!(expected, wrong);
                assert_eq!(got, actual);
            }
            other => panic!("expected InitialDigestMismatch, got {other:?}"),
        }
    }

    #[test]
    fn step_enforces_frame_and_total_byte_budgets_before_touching_the_world() {
        let mut world = seeded_world();
        let before = world.to_scene_text();
        let mut recorder = ReplayRecorder::new(&world, 1_000_000).unwrap();

        // Command-count budget.
        let many = vec![ReplayCommand::Signal(String::new()); MAX_COMMANDS_PER_FRAME + 1];
        match recorder.step(&mut world, &many) {
            Err(ReplayError::LimitExceeded {
                what: "commands per frame",
                value,
                max,
            }) => {
                assert_eq!(value, (MAX_COMMANDS_PER_FRAME + 1) as u64);
                assert_eq!(max, MAX_COMMANDS_PER_FRAME as u64);
            }
            other => panic!("expected commands-per-frame limit, got {other:?}"),
        }
        assert_eq!(world.to_scene_text(), before);
        assert!(recorder.frames.is_empty());

        // Frame byte budget: 64 max-size signals exceed the 64 KiB frame budget
        // while staying under the command-count budget.
        let big = vec![ReplayCommand::Signal("x".repeat(MAX_SIGNAL_BYTES)); 64];
        match recorder.step(&mut world, &big) {
            Err(ReplayError::LimitExceeded {
                what: "frame bytes",
                value,
                ..
            }) => {
                assert_eq!(value, (64 * (1 + 4 + MAX_SIGNAL_BYTES)) as u64);
            }
            other => panic!("expected frame-bytes limit, got {other:?}"),
        }
        assert_eq!(world.to_scene_text(), before);
        assert!(recorder.frames.is_empty());

        // Total replay byte budget.
        recorder.encoded_payload_len = MAX_REPLAY_BYTES;
        match recorder.step(&mut world, &[]) {
            Err(ReplayError::LimitExceeded {
                what: "replay bytes",
                value,
                max,
            }) => {
                assert!(value > max);
                assert_eq!(max, MAX_REPLAY_BYTES as u64);
            }
            other => panic!("expected replay-bytes limit, got {other:?}"),
        }
        assert_eq!(world.to_scene_text(), before);
        assert!(recorder.frames.is_empty());
        assert_eq!(world.ticks(), 0);
    }

    #[test]
    fn step_enforces_frame_count_budget() {
        let mut world = seeded_world();
        let before = world.to_scene_text();
        let mut recorder = ReplayRecorder::new(&world, 1_000_000).unwrap();
        recorder.frames = (0..MAX_FRAMES)
            .map(|index| ReplayFrame {
                index: index as u64,
                commands: Vec::new(),
                digest: WorldDigest::from_bytes([0; 16]),
            })
            .collect();
        match recorder.step(&mut world, &[]) {
            Err(ReplayError::LimitExceeded {
                what: "frames",
                value,
                max,
            }) => {
                assert_eq!(value, (MAX_FRAMES as u64) + 1);
                assert_eq!(max, MAX_FRAMES as u64);
            }
            other => panic!("expected frames limit, got {other:?}"),
        }
        assert_eq!(recorder.frames.len(), MAX_FRAMES);
        assert_eq!(world.to_scene_text(), before);
        assert_eq!(world.ticks(), 0);
    }
}
