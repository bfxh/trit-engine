//! Fixed-step world time. M0 intentionally has no wall-clock time.

use std::fmt;

use crate::error::KernelError;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tick(pub u64);

impl fmt::Display for Tick {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tick:{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldTime {
    tick: Tick,
    tick_hz: u32,
}

impl WorldTime {
    pub fn new(tick_hz: u32) -> Result<Self, KernelError> {
        if tick_hz == 0 {
            return Err(KernelError::ZeroTickRate);
        }
        Ok(Self {
            tick: Tick(0),
            tick_hz,
        })
    }

    pub fn tick(&self) -> Tick {
        self.tick
    }

    pub fn tick_hz(&self) -> u32 {
        self.tick_hz
    }

    pub fn seconds(&self) -> f64 {
        self.tick.0 as f64 / self.tick_hz as f64
    }

    pub fn advance(&mut self) -> Result<Tick, KernelError> {
        self.tick.0 = self.tick.0.checked_add(1).ok_or(KernelError::Overflow)?;
        Ok(self.tick)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_starts_at_zero_and_advances_deterministically() {
        let mut time = WorldTime::new(60).unwrap();
        assert_eq!(time.tick(), Tick(0));
        assert_eq!(time.advance().unwrap(), Tick(1));
        assert!((time.seconds() - 1.0 / 60.0).abs() < 1e-12);
    }

    #[test]
    fn zero_tick_rate_is_rejected() {
        assert_eq!(WorldTime::new(0).unwrap_err(), KernelError::ZeroTickRate);
    }

    #[test]
    fn tick_overflow_is_explicit() {
        let mut time = WorldTime::new(60).unwrap();
        time.tick = Tick(u64::MAX);
        assert_eq!(time.advance().unwrap_err(), KernelError::Overflow);
    }
}
