use std::collections::BTreeMap;
use std::fmt;

/// A timer handle that is never reused within one runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimerId(u64);

impl TimerId {
    /// The handle's numeric value.
    pub fn get(self) -> u64 {
        self.0
    }
}

/// An invalid interval or an expiration outside the tick clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerError {
    /// A repeating timer must wait at least one tick between firings.
    ZeroInterval,
    /// The timer id or expiration cannot be represented.
    Overflow,
}

impl fmt::Display for TimerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ZeroInterval => "timer interval must be nonzero",
            Self::Overflow => "timer id or expiration overflow",
        })
    }
}

impl std::error::Error for TimerError {}

#[derive(Debug)]
struct Timer {
    due: u64,
    interval: Option<u64>,
}

#[derive(Clone, Debug)]
pub(crate) struct TimerSnapshot {
    pub(crate) elapsed: u64,
    pub(crate) next_id: u64,
    pub(crate) entries: Vec<(u64, u64, Option<u64>)>,
}

#[derive(Debug, Default)]
pub(crate) struct Timers {
    entries: BTreeMap<TimerId, Timer>,
    next_id: u64,
    elapsed: u64,
}

impl Timers {
    pub(crate) fn schedule(
        &mut self,
        delay: u64,
        interval: Option<u64>,
    ) -> Result<TimerId, TimerError> {
        if interval == Some(0) {
            return Err(TimerError::ZeroInterval);
        }
        let due = self
            .elapsed
            .checked_add(delay.max(1))
            .ok_or(TimerError::Overflow)?;
        let next_id = self.next_id.checked_add(1).ok_or(TimerError::Overflow)?;
        let id = TimerId(next_id);
        self.entries.insert(id, Timer { due, interval });
        self.next_id = next_id;
        Ok(id)
    }

    pub(crate) fn cancel(&mut self, id: TimerId) -> bool {
        self.entries.remove(&id).is_some()
    }

    pub(crate) fn contains(&self, id: TimerId) -> bool {
        self.entries.contains_key(&id)
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn snapshot(&self) -> TimerSnapshot {
        TimerSnapshot {
            elapsed: self.elapsed,
            next_id: self.next_id,
            entries: self
                .entries
                .iter()
                .map(|(id, timer)| (id.0, timer.due, timer.interval))
                .collect(),
        }
    }

    pub(crate) fn restore(snapshot: TimerSnapshot) -> Result<Self, TimerError> {
        let TimerSnapshot {
            elapsed,
            next_id,
            entries,
        } = snapshot;
        let mut timers = Self {
            elapsed,
            next_id,
            entries: BTreeMap::new(),
        };
        for (id, due, interval) in entries {
            if interval == Some(0) {
                return Err(TimerError::ZeroInterval);
            }
            if id == 0
                || id > next_id
                || due <= elapsed
                || timers.entries.contains_key(&TimerId(id))
            {
                return Err(TimerError::Overflow);
            }
            timers.entries.insert(TimerId(id), Timer { due, interval });
        }
        Ok(timers)
    }

    pub(crate) fn advance(&mut self) -> Vec<TimerId> {
        self.elapsed = self.elapsed.checked_add(1).expect("timer tick overflow");
        let mut fired = Vec::new();
        self.entries.retain(|id, timer| {
            if timer.due > self.elapsed {
                return true;
            }
            fired.push(*id);
            // An expiration past u64::MAX is outside the runtime's tick axis.
            match timer
                .interval
                .and_then(|interval| timer.due.checked_add(interval))
            {
                Some(due) => {
                    timer.due = due;
                    true
                }
                None => false,
            }
        });
        fired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_shot_fires_once_and_cancelled_handles_are_not_reused() {
        let mut timers = Timers::default();
        let first = timers.schedule(2, None).unwrap();
        let cancelled = timers.schedule(1, None).unwrap();
        assert!(timers.cancel(cancelled));
        assert!(!timers.cancel(cancelled));
        let next = timers.schedule(2, None).unwrap();
        assert!(next > cancelled);
        assert!(timers.advance().is_empty());
        assert_eq!(timers.advance(), vec![first, next]);
        assert!(timers.advance().is_empty());
        assert_eq!(timers.len(), 0);
    }

    #[test]
    fn repeats_start_after_delay_and_keep_their_interval() {
        let mut timers = Timers::default();
        let id = timers.schedule(0, Some(2)).unwrap();
        assert_eq!(timers.advance(), vec![id]);
        assert!(timers.advance().is_empty());
        assert_eq!(timers.advance(), vec![id]);
        assert!(timers.contains(id));
        assert!(timers.cancel(id));
        assert!(timers.advance().is_empty());
    }

    #[test]
    fn invalid_schedules_leave_existing_timers_untouched() {
        let mut timers = Timers::default();
        let id = timers.schedule(1, None).unwrap();
        assert_eq!(timers.schedule(1, Some(0)), Err(TimerError::ZeroInterval));
        timers.advance();
        assert_eq!(timers.schedule(u64::MAX, None), Err(TimerError::Overflow));
        let next = timers.schedule(1, None).unwrap();
        assert_eq!(next.get(), id.get() + 1);
    }
}
