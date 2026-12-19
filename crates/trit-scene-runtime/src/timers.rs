//! Named runtime timers stored in a deterministic `BTreeMap`.

use std::collections::BTreeMap;

use trit_scene::validate_component_name;

use crate::error::SceneRuntimeError;
use crate::timer::Timer;

/// Maximum number of named timers held by one [`Timers`] collection.
pub const MAX_TIMERS: usize = 1024;

/// Named, validated [`Timer`]s keyed by `[a-z0-9_.-]`, 1..=64 byte names.
///
/// The collection is the runtime-owned companion of [`crate::Timer`]:
///
/// - Every inserted timer is a valid [`Timer`] (its duration is positive and
///   all state invariants hold by construction).
/// - Names follow the component/resource key rule: 1 to 64 bytes of ASCII
///   lowercase letters, digits, `_`, `-` or `.`. An invalid name is rejected
///   with [`SceneRuntimeError::InvalidTimerName`] without changing anything.
/// - Up to [`MAX_TIMERS`] timers may be stored. Adding a new name at capacity
///   fails with [`SceneRuntimeError::LimitExceeded`] (`what == "timers"`);
///   replacing an existing timer is always allowed, even at capacity.
/// - Iteration and [`Timers::tick_all`] visit timers in ascending name order,
///   so all observable behavior is deterministic.
/// - There is no mutable accessor: updating or reconfiguring a timer means
///   inserting a new [`Timer`] value (which returns the previous one), so the
///   stored timer state always comes from [`Timer`]'s own API.
///
/// The runtime stores one `Timers` collection ([`crate::SceneRuntime::timers`])
/// and ticks every timer automatically before systems run on each step; see
/// [`crate::SceneRuntime::step`]. Rollback restores the whole collection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Timers {
    entries: BTreeMap<String, Timer>,
}

impl Timers {
    /// Creates an empty timer collection.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a timer, returning the previous timer with that name.
    ///
    /// The name must satisfy the component-name rule (`[a-z0-9_.-]`,
    /// 1..=64 bytes). Adding a new name when [`MAX_TIMERS`] entries are already
    /// stored fails with [`SceneRuntimeError::LimitExceeded`]. All validation
    /// happens before mutation, so a failed call changes nothing; replacing an
    /// existing name is always allowed, even at capacity.
    pub fn insert(&mut self, name: &str, timer: Timer) -> Result<Option<Timer>, SceneRuntimeError> {
        validate_component_name(name)
            .map_err(|_| SceneRuntimeError::InvalidTimerName(name.to_owned()))?;
        if !self.entries.contains_key(name) && self.entries.len() >= MAX_TIMERS {
            return Err(SceneRuntimeError::LimitExceeded {
                what: "timers",
                limit: MAX_TIMERS,
            });
        }
        Ok(self.entries.insert(name.to_owned(), timer))
    }

    /// Borrows the timer with this name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Timer> {
        self.entries.get(name)
    }

    /// Removes a timer, returning its previous value.
    pub fn remove(&mut self, name: &str) -> Option<Timer> {
        self.entries.remove(name)
    }

    /// Removes every timer.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Whether a timer with this name exists.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    /// Number of stored timers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no timer is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterates `(name, timer)` pairs in ascending name order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Timer)> + '_ {
        self.entries
            .iter()
            .map(|(name, timer)| (name.as_str(), timer))
    }

    /// Advances every timer by `dt_ns` in ascending name order.
    ///
    /// Each timer is ticked exactly once with [`Timer::tick`]. The returned
    /// vector contains one `(name, completed_periods)` pair per stored timer,
    /// in ascending name order; `completed_periods` is `0` for timers that
    /// completed nothing during this tick (paused, already finished, `dt_ns ==
    /// 0`, or not yet due). Ticking mutates the timers in place; the runtime
    /// calls this automatically before systems run on every step and discards
    /// the returned completions.
    pub fn tick_all(&mut self, dt_ns: u64) -> Vec<(String, u32)> {
        self.entries
            .iter_mut()
            .map(|(name, timer)| (name.clone(), timer.tick(dt_ns)))
            .collect()
    }

    /// Validates that stored keys and timer states satisfy all invariants.
    ///
    /// Used by checkpoint restore; not part of the public API.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.entries.len() > MAX_TIMERS {
            return Err(format!(
                "timer count {} exceeds the limit of {MAX_TIMERS}",
                self.entries.len()
            ));
        }
        for (name, timer) in &self.entries {
            validate_component_name(name).map_err(|_| format!("invalid timer name {name:?}"))?;
            timer
                .validate_state()
                .map_err(|message| format!("timer {name:?}: {message}"))?;
        }
        Ok(())
    }
}

impl<'a> IntoIterator for &'a Timers {
    type Item = (&'a str, &'a Timer);
    type IntoIter = Box<dyn Iterator<Item = (&'a str, &'a Timer)> + 'a>;

    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}
