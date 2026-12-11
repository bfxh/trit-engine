//! Layer L3 — the game's states, above the frame loop.
//!
//! A frame loop answers "what happens in one frame". A game also needs to answer
//! "should this frame happen at all", and that answer is not a bool: a loading
//! screen, a menu, a paused game, a dedicated server and a running match are
//! different things, and each of them has a different opinion about ticking and
//! presenting.
//!
//! ```text
//! Boot ──► Running ──► Paused
//!            │  ▲        │
//!            ▼  └────────┘
//!         Headless
//!            │
//!            ▼
//!        Shutdown  (from any state; terminal)
//! ```
//!
//! Four rules, and they are enforced here rather than by convention:
//!
//! - **Ticking** happens in `Running` and `Headless`. `Paused` freezes the world;
//!   `Boot` has no world yet; `Shutdown` is over.
//! - **Presenting** happens in `Running` only. `Paused` keeps the last presented
//!   frame on screen — a swapchain already behaves that way, so pausing costs
//!   nothing and does not need a "draw the same frame again" path.
//! - **`Headless` is the server/benchmark state**: the world advances, no snapshot
//!   is built, no frame is submitted. It is the named form of
//!   [`Runtime::set_render_enabled(false)`](crate::Runtime::set_render_enabled).
//! - **`Shutdown` is terminal.** No transition leaves it; a loop that is asked to
//!   run a frame after shutdown returns an error instead of silently doing nothing.
//!
//! Illegal transitions are an error, not a silent no-op: a menu that tries to go
//! from `Boot` straight to `Paused` is a bug in the menu, and the cheapest place
//! to find it is the call site.

use std::error::Error;
use std::fmt;

/// What the game is doing, as far as the frame loop is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GameState {
    /// Before the first scene exists: no tick, no present.
    Boot,
    /// The normal state: tick and present.
    Running,
    /// Frozen: no tick, no present; the screen keeps the last frame.
    Paused,
    /// Tick without presenting — dedicated server, benchmark, "render off" toggle.
    Headless,
    /// Terminal: nothing ticks, nothing presents, nothing transitions out.
    Shutdown,
}

impl GameState {
    /// One-word name, for logs and error messages.
    pub fn name(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Headless => "headless",
            Self::Shutdown => "shutdown",
        }
    }

    /// Whether a frame in this state runs a simulation step.
    pub fn ticks(self) -> bool {
        matches!(self, Self::Running | Self::Headless)
    }

    /// Whether a frame in this state builds and submits a frame.
    pub fn presents(self) -> bool {
        matches!(self, Self::Running)
    }

    /// Whether this state can still change.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Shutdown)
    }

    /// Whether `self -> next` is a legal transition.
    pub fn can_go_to(self, next: GameState) -> bool {
        use GameState::{Boot, Headless, Paused, Running, Shutdown};
        matches!(
            (self, next),
            (Boot, Running)
                | (Boot, Shutdown)
                | (Running, Paused)
                | (Running, Headless)
                | (Running, Shutdown)
                | (Paused, Running)
                | (Paused, Shutdown)
                | (Headless, Running)
                | (Headless, Shutdown)
        )
    }
}

/// A transition that the state machine refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitionError {
    /// State the machine was in.
    pub from: GameState,
    /// State the caller asked for.
    pub to: GameState,
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "illegal state transition: {} -> {}",
            self.from.name(),
            self.to.name()
        )
    }
}

impl Error for TransitionError {}

/// The current state and the only way to change it.
#[derive(Clone, Copy, Debug)]
pub struct StateMachine {
    state: GameState,
}

impl Default for StateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl StateMachine {
    /// A machine that starts in [`GameState::Running`].
    ///
    /// The loop is built with a scene graph and a camera already, so "ready to
    /// run" is the honest default; embedding code that wants a startup gate can
    /// [`StateMachine::boot`] instead and hold the first tick until assets load.
    pub fn new() -> Self {
        Self {
            state: GameState::Running,
        }
    }

    /// A machine that starts in [`GameState::Boot`].
    pub fn boot() -> Self {
        Self {
            state: GameState::Boot,
        }
    }

    /// Current state.
    pub fn state(&self) -> GameState {
        self.state
    }

    /// Move to `next`, or return the pair that was refused.
    ///
    /// Returns the state the machine is in afterwards, which is `next` on success
    /// and the unchanged state on failure — so `set_state` is total and callers do
    /// not need to keep their own copy.
    pub fn try_transition(&mut self, next: GameState) -> Result<GameState, TransitionError> {
        if self.state.can_go_to(next) {
            self.state = next;
            Ok(self.state)
        } else {
            Err(TransitionError {
                from: self.state,
                to: next,
            })
        }
    }

    /// Force the state without a legality check, for replaying a recorded session.
    ///
    /// Still refuses to leave [`GameState::Shutdown`]: replaying a session must not
    /// resurrect a shut-down loop.
    pub fn replay_to(&mut self, next: GameState) -> Result<GameState, TransitionError> {
        if self.state.is_terminal() {
            return Err(TransitionError {
                from: self.state,
                to: next,
            });
        }
        self.state = next;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use GameState::{Boot, Headless, Paused, Running, Shutdown};

    #[test]
    fn boot_reaches_running_but_not_paused() {
        let mut m = StateMachine::boot();
        assert_eq!(m.state(), Boot);
        assert!(m.try_transition(Paused).is_err());
        assert_eq!(m.state(), Boot);
        assert_eq!(m.try_transition(Running).unwrap(), Running);
    }

    #[test]
    fn paused_is_a_dead_end_for_ticks_and_pixels() {
        let mut m = StateMachine::new();
        m.try_transition(Paused).unwrap();
        assert!(!m.state().ticks());
        assert!(!m.state().presents());
        // Pause must not silently become "headless": those are different promises.
        assert!(m.try_transition(Headless).is_err());
        assert_eq!(m.try_transition(Running).unwrap(), Running);
    }

    #[test]
    fn headless_ticks_without_presenting() {
        let mut m = StateMachine::new();
        m.try_transition(Headless).unwrap();
        assert!(m.state().ticks());
        assert!(!m.state().presents());
        assert_eq!(m.try_transition(Running).unwrap(), Running);
    }

    #[test]
    fn shutdown_is_terminal() {
        let mut m = StateMachine::new();
        m.try_transition(Shutdown).unwrap();
        assert!(m.state().is_terminal());
        assert!(!m.state().ticks());
        assert!(!m.state().presents());
        assert!(m.try_transition(Running).is_err());
        assert!(m.replay_to(Running).is_err());
    }

    #[test]
    fn every_state_can_shut_down_and_nothing_else() {
        for from in [Boot, Running, Paused, Headless] {
            assert!(from.can_go_to(Shutdown), "{from:?}");
        }
        assert!(!Shutdown.can_go_to(Shutdown));
        assert!(!Shutdown.can_go_to(Running));
        // Self-transitions are refused on purpose: they hide "already there" bugs
        // and would make the return value of try_transition ambiguous.
        for s in [Boot, Running, Paused, Headless, Shutdown] {
            assert!(!s.can_go_to(s), "{s:?}");
        }
    }

    #[test]
    fn replay_can_skip_legality_but_not_shutdown() {
        let mut m = StateMachine::boot();
        assert_eq!(m.replay_to(Headless).unwrap(), Headless);
        m.try_transition(Shutdown).unwrap();
        assert!(m.replay_to(Headless).is_err());
    }
}
