//! Per-client bandwidth budgets for scene snapshot broadcasts.
//!
//! [`SceneBandwidthBudget`] enables a deterministic per-client token bucket on
//! the scene server. Every client starts with a full bucket of `burst_bytes`
//! (default: `bytes_per_second`) tokens. Each authoritative tick refills the
//! bucket by `bytes_per_second * tick_interval_ns` byte-nanoseconds before the
//! tick's snapshot is encoded (so `step_once` consumes exactly one tick of
//! refill as well), capped at `burst_bytes`; tokens are tracked in
//! byte-nanoseconds so fractional bytes per tick accumulate exactly without
//! floating point.
//!
//! Only periodic tick snapshot broadcasts are budgeted. The cost of one
//! snapshot is the byte length of its encoded `TRITNCD1` payload
//! (`SceneSnapshot::encoded.len()`, the `Snapshot` message payload). When that
//! cost exceeds the client's available tokens the snapshot is skipped for that
//! tick: the client's acknowledged baseline and `force_full` state are left
//! untouched, the skip is counted in `snapshots_throttled` and
//! `bandwidth_bytes_throttled`, and the next tick with enough tokens sends a
//! delta against the still-retained acknowledged baseline (no state is lost).
//!
//! Control and small frames — `Welcome`, `CommandAck`, `Reject`, join/resume
//! snapshots and `RequestFull` replies — bypass the budget and do not consume
//! tokens. Buckets are independent per session, so a slow or throttled client
//! never affects the snapshots of other clients. Without
//! `SceneServerConfig::bandwidth` no budget is applied.

use std::collections::BTreeMap;

use crate::scene_error::SceneNetError;
use crate::scene_wire::SceneClientId;

/// Byte-nanoseconds per byte (one second is `1_000_000_000` nanoseconds).
const NANO: i128 = 1_000_000_000;

/// Bandwidth budget configuration of the scene server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneBandwidthBudget {
    /// Sustained snapshot bytes allowed per second; must be non-zero.
    pub bytes_per_second: u64,
    /// Bucket capacity in bytes; `None` (default) equals `bytes_per_second`;
    /// `Some(0)` is rejected.
    pub burst_bytes: Option<u64>,
}

impl SceneBandwidthBudget {
    /// Builds a budget with the default burst (`bytes_per_second`).
    #[must_use]
    pub fn new(bytes_per_second: u64) -> Self {
        Self {
            bytes_per_second,
            burst_bytes: None,
        }
    }

    /// The effective bucket capacity in bytes.
    #[must_use]
    pub fn burst(&self) -> u64 {
        self.burst_bytes.unwrap_or(self.bytes_per_second)
    }

    /// Checks that the rate and burst are non-zero.
    pub fn validate(&self) -> Result<(), SceneNetError> {
        if self.bytes_per_second == 0 {
            return Err(SceneNetError::Config(
                "bandwidth bytes_per_second must be non-zero".to_owned(),
            ));
        }
        if self.burst() == 0 {
            return Err(SceneNetError::Config(
                "bandwidth burst_bytes must be non-zero".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Deterministic token bucket of one client (tokens are byte-nanoseconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TokenBucket {
    tokens: i128,
    capacity: i128,
    refill_per_tick: i128,
}

impl TokenBucket {
    /// Builds a full bucket for the given budget and tick interval.
    pub(crate) fn new(budget: &SceneBandwidthBudget, tick_interval_ns: u64) -> Self {
        let capacity = i128::from(budget.burst()).saturating_mul(NANO);
        let refill_per_tick =
            i128::from(budget.bytes_per_second).saturating_mul(i128::from(tick_interval_ns));
        Self {
            tokens: capacity,
            capacity,
            refill_per_tick,
        }
    }

    /// Applies one tick's refill, capped at the burst capacity.
    pub(crate) fn refill(&mut self) {
        self.tokens = self
            .tokens
            .saturating_add(self.refill_per_tick)
            .min(self.capacity);
    }

    /// Available whole bytes (for inspection and tests).
    #[cfg(test)]
    pub(crate) fn available_bytes(&self) -> u64 {
        u64::try_from(self.tokens / NANO).unwrap_or(0)
    }

    /// Tries to consume `bytes` from the bucket; returns whether it fit.
    pub(crate) fn try_consume(&mut self, bytes: usize) -> bool {
        let cost = i128::from(bytes as u64).saturating_mul(NANO);
        if cost > self.tokens {
            return false;
        }
        self.tokens -= cost;
        true
    }
}

/// Per-session bucket table kept by the scene server.
#[derive(Debug, Default)]
pub(crate) struct BandwidthState {
    buckets: BTreeMap<SceneClientId, TokenBucket>,
}

impl BandwidthState {
    /// Creates a full bucket for a fresh session.
    pub(crate) fn add_client(
        &mut self,
        client: SceneClientId,
        budget: &SceneBandwidthBudget,
        tick_interval_ns: u64,
    ) {
        self.buckets
            .insert(client, TokenBucket::new(budget, tick_interval_ns));
    }

    /// Refills every client bucket once for a tick.
    pub(crate) fn refill_all(&mut self) {
        for bucket in self.buckets.values_mut() {
            bucket.refill();
        }
    }

    /// Tries to charge `bytes` to one client's bucket.
    pub(crate) fn try_consume(&mut self, client: SceneClientId, bytes: usize) -> bool {
        match self.buckets.get_mut(&client) {
            Some(bucket) => bucket.try_consume(bytes),
            None => true,
        }
    }

    /// Available whole bytes of one client (for tests).
    #[cfg(test)]
    pub(crate) fn available_bytes(&self, client: SceneClientId) -> Option<u64> {
        self.buckets.get(&client).map(TokenBucket::available_bytes)
    }

    /// Drops the bucket of a removed session.
    pub(crate) fn remove(&mut self, client: SceneClientId) {
        self.buckets.remove(&client);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_validation_and_burst_default() {
        let budget = SceneBandwidthBudget::new(1_000);
        assert_eq!(budget.burst(), 1_000);
        assert_eq!(budget.burst_bytes, None);
        assert!(budget.validate().is_ok());
        let custom = SceneBandwidthBudget {
            bytes_per_second: 100,
            burst_bytes: Some(500),
        };
        assert_eq!(custom.burst(), 500);
        assert!(custom.validate().is_ok());
        for bad in [
            SceneBandwidthBudget::new(0),
            SceneBandwidthBudget {
                bytes_per_second: 100,
                burst_bytes: Some(0),
            },
        ] {
            assert!(matches!(bad.validate(), Err(SceneNetError::Config(_))));
        }
    }

    #[test]
    fn token_bucket_refills_with_fractional_accumulation_and_caps_at_burst() {
        // 10 bytes/s over a 16_666_666 ns tick = 0.16666666 bytes/tick.
        let budget = SceneBandwidthBudget {
            bytes_per_second: 10,
            burst_bytes: Some(3),
        };
        let mut bucket = TokenBucket::new(&budget, 16_666_666);
        assert_eq!(bucket.available_bytes(), 3);
        assert!(bucket.try_consume(3));
        assert_eq!(bucket.available_bytes(), 0);
        assert!(!bucket.try_consume(1));

        // Six ticks accumulate 0.99999996 bytes: still not one whole byte.
        for _ in 0..6 {
            bucket.refill();
        }
        assert_eq!(bucket.available_bytes(), 0);
        assert!(!bucket.try_consume(1));
        // The seventh tick crosses one byte (1.16666662) -> exactly 1 usable.
        bucket.refill();
        assert_eq!(bucket.available_bytes(), 1);
        assert!(bucket.try_consume(1));
        assert_eq!(bucket.available_bytes(), 0);
        // Enough ticks to overflow are capped at the burst capacity.
        for _ in 0..100 {
            bucket.refill();
        }
        assert_eq!(bucket.available_bytes(), 3, "capped at burst");
    }

    #[test]
    fn bandwidth_state_is_per_client() {
        let budget = SceneBandwidthBudget::new(10);
        let mut state = BandwidthState::default();
        let a = SceneClientId::new(1).unwrap();
        let b = SceneClientId::new(2).unwrap();
        state.add_client(a, &budget, 1_000_000_000);
        state.add_client(b, &budget, 1_000_000_000);
        assert!(state.try_consume(a, 10));
        assert!(!state.try_consume(a, 1));
        assert!(state.try_consume(b, 10), "b has its own bucket");
        state.refill_all();
        assert_eq!(state.available_bytes(a), Some(10));
        state.remove(a);
        assert_eq!(state.available_bytes(a), None);
        assert!(state.try_consume(a, 1_000), "missing bucket is unlimited");
    }
}
