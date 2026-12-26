//! `AnimationStateMachine`: construction, clips, states, transitions and their validation.
//!
//! Split out of `state.rs` in round 107; same code, own module.

use super::*;

/// Validates the parts of a transition against a state table, shared by
/// [`AnimationStateMachine::add_transition`] and
/// [`StateMachineDef::add_transition`].
pub(crate) fn validate_transition_parts(
    from: &StateSelector,
    to: &str,
    conditions: &[TransitionCondition],
    states: &BTreeMap<String, StateDef>,
) -> Result<(), AnimError> {
    if !states.contains_key(to) {
        return Err(AnimError::UnknownState(to.to_owned()));
    }
    if let StateSelector::State(source) = from {
        if !states.contains_key(source) {
            return Err(AnimError::UnknownState(source.clone()));
        }
        if source == to {
            return Err(AnimError::InvalidTransition(format!(
                "self transition from state {to:?} is not allowed"
            )));
        }
    }
    if conditions.is_empty() {
        return Err(AnimError::InvalidTransition(
            "a transition requires at least one condition".to_owned(),
        ));
    }
    if conditions.len() > MAX_CONDITIONS_PER_TRANSITION {
        return Err(AnimError::LimitExceeded {
            what: "transition conditions",
            limit: MAX_CONDITIONS_PER_TRANSITION,
            actual: conditions.len(),
        });
    }
    for condition in conditions {
        validate_condition(condition)?;
    }
    Ok(())
}

impl AnimationStateMachine {
    /// Creates an empty state machine with no states, clips, transitions or
    /// parameters.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    // ------------------------------------------------------------------
    // Clip registry (delegates to the internal player)
    // ------------------------------------------------------------------

    /// Registers a clip under its name, replacing and returning any previous
    /// clip with the same name (the same replacement semantics as
    /// [`AnimationPlayer::add_clip`]).
    ///
    /// States reference clips by name and resolve them when entered, so a
    /// replacement is picked up by future state entries while layers that are
    /// already playing keep their snapshot.
    pub fn add_clip(&mut self, clip: AnimationClip) -> Option<AnimationClip> {
        self.player.add_clip(clip)
    }

    /// Looks up a registered clip by name.
    #[must_use]
    pub fn clip(&self, name: &str) -> Option<&AnimationClip> {
        self.player.clip(name)
    }

    /// Registered clip names in ascending order.
    #[must_use]
    pub fn clip_names(&self) -> Vec<&str> {
        self.player.clip_names()
    }

    // ------------------------------------------------------------------
    // States
    // ------------------------------------------------------------------

    /// Registers a state.
    ///
    /// # Validation
    ///
    /// - `name`: 1 to 64 bytes, no control characters, not already registered
    ///   ([`AnimError::InvalidName`], [`AnimError::DuplicateState`]).
    /// - `speed_q16`: strictly positive ([`AnimError::InvalidSpeed`]).
    /// - `clip`: must already be registered ([`AnimError::UnknownClip`]).
    /// - At most [`MAX_STATES`] states ([`AnimError::LimitExceeded`]).
    ///
    /// The first state added to a machine without a current state starts
    /// automatically from position `0` (immediate, no crossfade). Adding
    /// further states does not change the current state.
    pub fn add_state(
        &mut self,
        name: &str,
        clip: &str,
        loop_mode: LoopMode,
        speed_q16: i32,
    ) -> Result<(), AnimError> {
        validate_name("state name", name)?;
        if self.states.contains_key(name) {
            return Err(AnimError::DuplicateState(name.to_owned()));
        }
        if speed_q16 <= 0 {
            return Err(AnimError::InvalidSpeed(speed_q16));
        }
        if self.player.clip(clip).is_none() {
            return Err(AnimError::UnknownClip(clip.to_owned()));
        }
        if self.states.len() >= MAX_STATES {
            return Err(AnimError::LimitExceeded {
                what: "states",
                limit: MAX_STATES,
                actual: self.states.len() + 1,
            });
        }
        let def = StateDef {
            name: name.to_owned(),
            clip: clip.to_owned(),
            loop_mode,
            speed_q16,
        };
        if self.current.is_none() {
            let duration_ns = self.player.clip(clip).map_or(0, AnimationClip::duration_ns);
            self.player.play(
                clip,
                PlayOptions {
                    loop_mode,
                    fade_ns: 0,
                    restart: true,
                    speed_q16,
                },
            )?;
            self.active_duration_ns = duration_ns;
            self.current = Some(name.to_owned());
        }
        self.states.insert(name.to_owned(), def);
        Ok(())
    }

    /// Looks up a state definition by name.
    #[must_use]
    pub fn state(&self, name: &str) -> Option<&StateDef> {
        self.states.get(name)
    }

    /// Registered state names in ascending order.
    #[must_use]
    pub fn state_names(&self) -> Vec<&str> {
        self.states.keys().map(String::as_str).collect()
    }

    /// Number of registered states.
    #[must_use]
    pub fn state_count(&self) -> usize {
        self.states.len()
    }

    /// Switches immediately to the named state, restarting its clip from raw
    /// position `0` without a crossfade.
    ///
    /// The previously current state becomes the previous state; restarting
    /// the state that is already current clears the previous state. Any
    /// running crossfade is cancelled and markers of the new clip start
    /// firing on the next `advance`.
    ///
    /// # Errors
    ///
    /// Returns [`AnimError::UnknownState`] when `name` is not registered.
    pub fn start_state(&mut self, name: &str) -> Result<(), AnimError> {
        let Some(def) = self.states.get(name).cloned() else {
            return Err(AnimError::UnknownState(name.to_owned()));
        };
        let duration_ns = self
            .player
            .clip(&def.clip)
            .map_or(0, AnimationClip::duration_ns);
        self.player.play(
            &def.clip,
            PlayOptions {
                loop_mode: def.loop_mode,
                fade_ns: 0,
                restart: true,
                speed_q16: def.speed_q16,
            },
        )?;
        self.active_duration_ns = duration_ns;
        let old = self.current.replace(def.name);
        self.previous = if old.as_deref() == Some(name) {
            None
        } else {
            old
        };
        Ok(())
    }

    // ------------------------------------------------------------------
    // Transitions
    // ------------------------------------------------------------------

    /// Registers a transition evaluated after all previously registered
    /// transitions.
    ///
    /// # Validation
    ///
    /// - `to` must name a registered state ([`AnimError::UnknownState`]); a
    ///   [`StateSelector::State`] source must be registered too.
    /// - A transition from `State(x)` to `x` is rejected as a self transition
    ///   ([`AnimError::InvalidTransition`]); `Any` transitions are silently
    ///   skipped at run time while their target is the current state.
    /// - `conditions` must contain between `1` and
    ///   [`MAX_CONDITIONS_PER_TRANSITION`] conditions
    ///   ([`AnimError::InvalidTransition`], [`AnimError::LimitExceeded`]).
    ///   Empty conditions are rejected so transitions cannot fire
    ///   unconditionally and cause jitter.
    /// - Every condition is validated: parameter names follow the shared name
    ///   rule, float constants must be finite, `InRange` requires
    ///   `min <= max`, and `ExitTime` thresholds must be `<= 1000`.
    /// - At most [`MAX_TRANSITIONS`] transitions may be registered.
    ///
    /// `fade_ns` is the crossfade duration in real nanoseconds used when the
    /// transition fires (`0` switches immediately).
    pub fn add_transition(
        &mut self,
        from: StateSelector,
        to: impl Into<String>,
        conditions: Vec<TransitionCondition>,
        logic: TransitionLogic,
        fade_ns: u64,
    ) -> Result<TransitionId, AnimError> {
        let to = to.into();
        validate_transition_parts(&from, &to, &conditions, &self.states)?;
        if self.transitions.len() >= MAX_TRANSITIONS {
            return Err(AnimError::LimitExceeded {
                what: "transitions",
                limit: MAX_TRANSITIONS,
                actual: self.transitions.len() + 1,
            });
        }
        let id = TransitionId(self.next_transition_id);
        self.next_transition_id += 1;
        self.transitions.push(TransitionDef {
            id,
            from,
            to,
            conditions,
            logic,
            fade_ns,
        });
        Ok(id)
    }

    /// Removes the transition with the given id, returning whether it existed.
    /// Identifiers are never reused.
    pub fn remove_transition(&mut self, id: TransitionId) -> bool {
        let Some(index) = self
            .transitions
            .iter()
            .position(|transition| transition.id == id)
        else {
            return false;
        };
        self.transitions.remove(index);
        true
    }

    /// Registered transitions in registration order.
    #[must_use]
    pub fn transitions(&self) -> &[TransitionDef] {
        &self.transitions
    }

    /// Looks up a registered transition by id.
    #[must_use]
    pub fn transition(&self, id: TransitionId) -> Option<&TransitionDef> {
        self.transitions
            .iter()
            .find(|transition| transition.id == id)
    }

    // ------------------------------------------------------------------
    // Parameters and triggers
    // ------------------------------------------------------------------
}
