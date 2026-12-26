//! `AnimationStateMachine`: advancing, sampling and state snapshots.
//!
//! Split out of `state.rs` in round 107; same code, own module.

use super::*;

impl AnimationStateMachine {
    /// Advances the machine by `dt_ns` real nanoseconds and returns what
    /// happened.
    ///
    /// The internal player advances first (playback time, markers, crossfade
    /// progress), then the transitions are evaluated once in registration
    /// order against the post-advance state. See the module documentation for
    /// the full semantics. At most one transition fires per call.
    pub fn advance(&mut self, dt_ns: u64) -> StateAdvanceReport {
        let player_report = self.player.advance(dt_ns);
        self.last_fired_markers
            .clone_from(&player_report.fired_markers);
        let mut report = StateAdvanceReport {
            current_state: self.current.clone(),
            previous_state: None,
            transitioned: false,
            transition_finished: player_report.transition_finished,
            fired_markers: player_report.fired_markers,
        };
        let Some(current_name) = self.current.clone() else {
            return report;
        };
        let Some(player_state) = self.player.state() else {
            return report;
        };
        if !self.states.contains_key(&current_name) {
            return report;
        }
        let clip_duration_ns = self.active_duration_ns;
        let mut chosen: Option<usize> = None;
        for (index, transition) in self.transitions.iter().enumerate() {
            if !transition.from.matches(&current_name) || transition.to == current_name {
                continue;
            }
            let holds = match transition.logic {
                TransitionLogic::All => transition.conditions.iter().all(|condition| {
                    condition_holds(
                        condition,
                        &self.parameters,
                        &self.triggers,
                        &player_state,
                        clip_duration_ns,
                    )
                }),
                TransitionLogic::Any => transition.conditions.iter().any(|condition| {
                    condition_holds(
                        condition,
                        &self.parameters,
                        &self.triggers,
                        &player_state,
                        clip_duration_ns,
                    )
                }),
            };
            if holds {
                chosen = Some(index);
                break;
            }
        }
        let Some(index) = chosen else {
            return report;
        };
        let transition = self.transitions[index].clone();
        let Some(target) = self.states.get(&transition.to).cloned() else {
            return report;
        };
        let target_duration_ns = self
            .player
            .clip(&target.clip)
            .map_or(0, AnimationClip::duration_ns);
        let started = self.player.play(
            &target.clip,
            PlayOptions {
                loop_mode: target.loop_mode,
                fade_ns: transition.fade_ns,
                restart: true,
                speed_q16: target.speed_q16,
            },
        );
        if started.is_err() {
            return report;
        }
        self.active_duration_ns = target_duration_ns;
        for condition in &transition.conditions {
            if let TransitionCondition::Trigger { parameter } = condition {
                self.triggers.remove(parameter);
            }
        }
        self.previous = Some(current_name.clone());
        self.current = Some(transition.to.clone());
        report.previous_state = Some(current_name);
        report.transitioned = true;
        report.current_state = self.current.clone();
        report
    }

    /// Samples the current (possibly crossfading) pose without touching a
    /// scene.
    pub fn current_pose(&self) -> Result<ClipPose, AnimError> {
        self.player.current_pose()
    }

    /// Samples the current pose and applies it to `scene` atomically by
    /// delegating to [`AnimationPlayer::apply`] (see [`crate::apply_pose`]).
    ///
    /// # Errors
    ///
    /// Sampling and scene errors are returned unchanged; on a scene error the
    /// scene is restored verbatim.
    pub fn apply(&self, scene: &mut Scene) -> Result<ApplyReport, AnimError> {
        self.player.apply(scene)
    }

    /// Moves the active layer's raw playhead to `time_ns` (clamped to the
    /// active clip's duration), delegating to [`AnimationPlayer::seek`].
    ///
    /// Markers at or before the new position are treated as already passed
    /// and are not fired retroactively. `ExitTime` conditions use the seeked
    /// playback progress on the next advance.
    ///
    /// # Errors
    ///
    /// Returns [`AnimError::NoActiveClip`] when no state is active.
    pub fn seek(&mut self, time_ns: u64) -> Result<(), AnimError> {
        self.player.seek(time_ns)
    }

    // ------------------------------------------------------------------
    // Read-only queries
    // ------------------------------------------------------------------

    /// Name of the current state, if any.
    #[must_use]
    pub fn current_state(&self) -> Option<&str> {
        self.current.as_deref()
    }

    /// The state that was active before the current state (the source of the
    /// most recent transition or `start_state` switch). Persists across
    /// advances until the next transition; `None` before the first switch.
    #[must_use]
    pub fn previous_state(&self) -> Option<&str> {
        self.previous.as_deref()
    }

    /// Name of the active clip in the internal player, if any. While a
    /// crossfade is running this is the incoming (target state's) clip.
    #[must_use]
    pub fn active_clip(&self) -> Option<&str> {
        self.player.active_clip()
    }

    /// Whether a crossfade is currently in progress in the internal player.
    #[must_use]
    pub fn is_transitioning(&self) -> bool {
        self.player.state().is_some_and(|state| state.fading)
    }

    /// Clip-local playback time of the active layer after loop mapping, in
    /// `[0, duration_ns]`, or `None` when no state is active.
    #[must_use]
    pub fn state_time_ns(&self) -> Option<u64> {
        self.player.state().map(|state| state.clip_time_ns)
    }

    /// Raw playhead position of the active layer in nanoseconds, or `None`
    /// when no state is active.
    #[must_use]
    pub fn state_position_ns(&self) -> Option<u64> {
        self.player.state().map(|state| state.position_ns)
    }

    /// A snapshot of the internal player's active layer.
    #[must_use]
    pub fn player_state(&self) -> Option<PlayerState> {
        self.player.state()
    }

    /// Markers reported by the most recent [`Self::advance`] call (empty
    /// before the first advance).
    #[must_use]
    pub fn fired_markers(&self) -> &[FiredMarker] {
        &self.last_fired_markers
    }

    // ------------------------------------------------------------------
    // Crate-internal accessors used by the text codec
    // ------------------------------------------------------------------

    pub(crate) fn player_internal(&self) -> &AnimationPlayer {
        &self.player
    }

    pub(crate) fn states_internal(&self) -> &BTreeMap<String, StateDef> {
        &self.states
    }

    pub(crate) fn next_transition_id_internal(&self) -> u64 {
        self.next_transition_id
    }

    pub(crate) fn triggers_internal(&self) -> &BTreeSet<String> {
        &self.triggers
    }

    pub(crate) fn active_duration_ns_internal(&self) -> u64 {
        self.active_duration_ns
    }

    pub(crate) fn from_restore(restore: StateMachineRestore) -> Self {
        Self {
            player: restore.player,
            states: restore.states,
            transitions: restore.transitions,
            next_transition_id: restore.next_transition_id,
            parameters: restore.parameters,
            triggers: restore.triggers,
            current: restore.current,
            previous: restore.previous,
            active_duration_ns: restore.active_duration_ns,
            last_fired_markers: restore.last_fired_markers,
        }
    }
}
