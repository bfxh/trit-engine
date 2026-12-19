//! Authentication rate limiting: per-IP and per-username failure accounting
//! with exponential lockouts and bounded memory.
//!
//! [`RateLimiter`] never reads the wall clock. Every operation takes an
//! [`Instant`] supplied by the caller, so unit tests drive it deterministically
//! while [`crate::SecureServer`] passes real timestamps.
//!
//! # Semantics
//!
//! * Two independent kinds of buckets exist: one per peer [`IpAddr`] and one
//!   per valid username. A failure with `Some(username)` is counted against
//!   both buckets; a failure with `None` (or an invalid username, which is
//!   never tracked as a user bucket) only against the IP bucket.
//! * Failures are counted inside a fixed window that starts at the first
//!   failure of the bucket. Reaching `max_failures` starts a lockout of
//!   `base_backoff`. Every further failure recorded while the lockout is
//!   active escalates the backoff (`base_backoff * 2^(strikes-1)`, capped at
//!   `max_backoff`). When a lockout expires, reaching `max_failures` again
//!   triggers the next, longer lockout. Once a full `window` has passed
//!   without an active lockout, both the failure counter and the backoff
//!   strikes reset.
//! * [`RateLimiter::check`] fails with [`RateLimited`] while either the IP
//!   bucket or the username bucket is locked.
//! * [`RateLimiter::record_success`] removes both the IP bucket and the
//!   username bucket. Clearing the IP bucket favors availability on shared
//!   NAT addresses (a legitimate login is not punished for an attacker behind
//!   the same IP); the per-username buckets of other accounts are untouched,
//!   so cross-user guessing stays bounded per account.
//! * Memory is bounded by `max_entries` buckets in total. When a new bucket is
//!   needed at capacity, the least recently seen unlocked bucket is evicted;
//!   if every bucket is locked, the bucket whose lock expires first is
//!   evicted. Buckets therefore never grow without bound.
//! * Time going backwards is handled conservatively: each bucket remembers
//!   the latest `Instant` it has seen and evaluates timestamps against
//!   `max(now, last_seen)`, so a clock rollback can neither panic nor unlock a
//!   bucket early.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use crate::auth::validate_username;
use crate::error::SecureError;

/// Default number of failures that triggers a lockout: 10.
pub const DEFAULT_MAX_FAILURES: u32 = 10;
/// Default failure-counting window: 60 seconds.
pub const DEFAULT_WINDOW: Duration = Duration::from_secs(60);
/// Default first lockout: 1 second.
pub const DEFAULT_BASE_BACKOFF: Duration = Duration::from_secs(1);
/// Default longest lockout: 300 seconds.
pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(300);
/// Default maximum number of tracked buckets (IPs plus usernames): 4096.
pub const DEFAULT_MAX_ENTRIES: usize = 4096;
/// Largest accepted `max_failures`.
pub const MAX_FAILURES_LIMIT: u32 = 1_000_000;
/// Largest accepted `window`, `base_backoff`, or `max_backoff`: one year.
pub const MAX_RATE_LIMIT_DURATION: Duration = Duration::from_secs(365 * 24 * 60 * 60);
/// Largest accepted `max_entries`.
pub const MAX_ENTRIES_LIMIT: usize = 1_000_000;

/// Configuration for [`RateLimiter`] and `SecureConfig::rate_limit`.
///
/// [`RateLimitConfig::default`] uses [`DEFAULT_MAX_FAILURES`],
/// [`DEFAULT_WINDOW`], [`DEFAULT_BASE_BACKOFF`], [`DEFAULT_MAX_BACKOFF`], and
/// [`DEFAULT_MAX_ENTRIES`]. All values are validated by
/// [`RateLimitConfig::validate`]; zero values, `max_backoff < base_backoff`,
/// and values above the documented hard limits are rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateLimitConfig {
    /// Failures within `window` that trigger a lockout. Must be `1..=MAX_FAILURES_LIMIT`.
    pub max_failures: u32,
    /// Duration of the failure-counting window. Must be non-zero and at most
    /// [`MAX_RATE_LIMIT_DURATION`].
    pub window: Duration,
    /// Backoff applied by the first lockout. Must be non-zero and at most
    /// [`MAX_RATE_LIMIT_DURATION`].
    pub base_backoff: Duration,
    /// Upper bound for the exponential backoff. Must be at least
    /// `base_backoff` and at most [`MAX_RATE_LIMIT_DURATION`].
    pub max_backoff: Duration,
    /// Maximum number of tracked buckets (IP addresses plus usernames). Must
    /// be `1..=MAX_ENTRIES_LIMIT`.
    pub max_entries: usize,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            max_failures: DEFAULT_MAX_FAILURES,
            window: DEFAULT_WINDOW,
            base_backoff: DEFAULT_BASE_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }
}

impl RateLimitConfig {
    /// Check that every bound is non-zero and within the hard limits.
    pub fn validate(&self) -> Result<(), SecureError> {
        if self.max_failures == 0 || self.max_failures > MAX_FAILURES_LIMIT {
            return Err(SecureError::InvalidConfig(format!(
                "rate_limit.max_failures must be between 1 and {MAX_FAILURES_LIMIT}"
            )));
        }
        if self.max_entries == 0 || self.max_entries > MAX_ENTRIES_LIMIT {
            return Err(SecureError::InvalidConfig(format!(
                "rate_limit.max_entries must be between 1 and {MAX_ENTRIES_LIMIT}"
            )));
        }
        if self.window.is_zero() || self.window > MAX_RATE_LIMIT_DURATION {
            return Err(SecureError::InvalidConfig(
                "rate_limit.window must be non-zero and at most one year".to_owned(),
            ));
        }
        if self.base_backoff.is_zero() || self.base_backoff > MAX_RATE_LIMIT_DURATION {
            return Err(SecureError::InvalidConfig(
                "rate_limit.base_backoff must be non-zero and at most one year".to_owned(),
            ));
        }
        if self.max_backoff < self.base_backoff || self.max_backoff > MAX_RATE_LIMIT_DURATION {
            return Err(SecureError::InvalidConfig(
                "rate_limit.max_backoff must be at least base_backoff and at most one year"
                    .to_owned(),
            ));
        }
        let now = Instant::now();
        if now.checked_add(self.window).is_none()
            || now.checked_add(self.base_backoff).is_none()
            || now.checked_add(self.max_backoff).is_none()
        {
            return Err(SecureError::InvalidConfig(
                "rate_limit duration is too large".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Returned by [`RateLimiter::check`] while a peer, username, or both are
/// locked out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateLimited {
    /// Remaining lockout duration at the time of the check.
    pub retry_after: Duration,
}

impl fmt::Display for RateLimited {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rate limited; retry after {:?}", self.retry_after)
    }
}

impl std::error::Error for RateLimited {}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum RateKey {
    Ip(IpAddr),
    User(String),
}

impl RateKey {
    /// Invalid usernames are never turned into user buckets (the protocol
    /// rejects them before authentication, and arbitrary caller strings must
    /// not grow the table).
    fn user(username: &str) -> Option<Self> {
        if validate_username(username).is_ok() {
            Some(Self::User(username.to_owned()))
        } else {
            None
        }
    }
}

#[derive(Clone, Debug)]
struct Entry {
    failures: u32,
    window_start: Instant,
    strikes: u32,
    locked_until: Option<Instant>,
    last_seen: Instant,
}

impl Entry {
    /// Conservative "now": never earlier than the latest timestamp this
    /// bucket has observed, so clock rollback cannot unlock early.
    fn effective_now(&self, now: Instant) -> Instant {
        if now < self.last_seen {
            self.last_seen
        } else {
            now
        }
    }

    fn remaining_lock(&self, now: Instant) -> Option<Duration> {
        let effective = self.effective_now(now);
        self.locked_until.and_then(|until| {
            if until > effective {
                Some(until.saturating_duration_since(effective))
            } else {
                None
            }
        })
    }
}

fn add_instant(now: Instant, duration: Duration) -> Instant {
    // Durations are capped at one year by `RateLimitConfig::validate`, so this
    // only falls back on a saturated `Instant` (practically unreachable).
    now.checked_add(duration).unwrap_or(now)
}

fn backoff_for(config: &RateLimitConfig, strikes: u32) -> Duration {
    let mut backoff = config.base_backoff;
    let mut remaining = strikes.saturating_sub(1);
    while remaining > 0 && backoff < config.max_backoff {
        backoff = match backoff.checked_mul(2) {
            Some(next) => next.min(config.max_backoff),
            None => config.max_backoff,
        };
        remaining -= 1;
    }
    backoff.min(config.max_backoff)
}

/// Bounded, caller-clocked authentication rate limiter.
///
/// The limiter keeps independent per-IP and per-username buckets, counts
/// failures inside a fixed [`RateLimitConfig::window`], starts an exponential
/// backoff lockout on reaching [`RateLimitConfig::max_failures`] (doubling
/// from [`RateLimitConfig::base_backoff`] up to
/// [`RateLimitConfig::max_backoff`] on each further strike), clears both
/// buckets of an authenticated peer on success, and bounds its table at
/// [`RateLimitConfig::max_entries`] buckets by evicting the least recently
/// seen unlocked bucket (or the earliest-expiring lock when all are locked).
/// Timestamps earlier than a bucket's last seen time are evaluated
/// conservatively as the last seen time, so clock rollback never unlocks a
/// bucket early. Every method takes the current [`Instant`] from the caller.
pub struct RateLimiter {
    config: RateLimitConfig,
    entries: BTreeMap<RateKey, Entry>,
}

impl fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RateLimiter")
            .field("config", &self.config)
            .field("len", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl RateLimiter {
    /// Create an empty limiter after validating `config`.
    pub fn new(config: RateLimitConfig) -> Result<Self, SecureError> {
        config.validate()?;
        Ok(Self {
            config,
            entries: BTreeMap::new(),
        })
    }

    /// The limiter's configuration.
    pub fn config(&self) -> &RateLimitConfig {
        &self.config
    }

    /// Number of tracked buckets (IP addresses plus usernames).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no bucket is tracked.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Check whether `peer` and the optional `username` may attempt
    /// authentication at `now`.
    ///
    /// Returns [`RateLimited`] with the longest remaining lockout when the IP
    /// bucket, the username bucket, or both are locked. Invalid usernames are
    /// not tracked as user buckets; only the IP bucket is checked for them.
    /// `check` does not mutate the limiter.
    pub fn check(
        &self,
        peer: IpAddr,
        username: Option<&str>,
        now: Instant,
    ) -> Result<(), RateLimited> {
        let mut retry: Option<Duration> = None;
        let mut consider = |key: RateKey| {
            if let Some(entry) = self.entries.get(&key) {
                if let Some(remaining) = entry.remaining_lock(now) {
                    retry = Some(match retry {
                        Some(current) => current.max(remaining),
                        None => remaining,
                    });
                }
            }
        };
        consider(RateKey::Ip(peer));
        if let Some(key) = username.and_then(RateKey::user) {
            consider(key);
        }
        match retry {
            Some(retry_after) => Err(RateLimited { retry_after }),
            None => Ok(()),
        }
    }

    /// Record one authentication failure for `peer` and optionally `username`
    /// at `now`.
    ///
    /// Both the IP bucket and (when the username is valid) the username bucket
    /// are updated independently. Reaching `max_failures` triggers or extends
    /// the exponential lockout as described in the module documentation.
    pub fn record_failure(&mut self, peer: IpAddr, username: Option<&str>, now: Instant) {
        self.record_key_failure(RateKey::Ip(peer), now);
        if let Some(key) = username.and_then(RateKey::user) {
            self.record_key_failure(key, now);
        }
    }

    /// Record a successful authentication for `peer` and optionally `username`
    /// at `now`, clearing the IP bucket and the username bucket completely.
    ///
    /// Clearing the IP bucket avoids punishing legitimate users behind a
    /// shared address; see the module documentation for the tradeoff.
    pub fn record_success(&mut self, peer: IpAddr, username: Option<&str>, _now: Instant) {
        self.entries.remove(&RateKey::Ip(peer));
        if let Some(key) = username.and_then(RateKey::user) {
            self.entries.remove(&key);
        }
    }

    /// Remove every bucket that is neither locked nor inside an active failure
    /// window at `now`. Returns the number of removed buckets.
    pub fn prune(&mut self, now: Instant) -> usize {
        let before = self.entries.len();
        let window = self.config.window;
        self.entries.retain(|_, entry| {
            if entry.remaining_lock(now).is_some() {
                return true;
            }
            let effective = entry.effective_now(now);
            match entry.window_start.checked_add(window) {
                Some(end) => effective < end,
                None => true,
            }
        });
        before - self.entries.len()
    }

    fn record_key_failure(&mut self, key: RateKey, now: Instant) {
        if !self.entries.contains_key(&key) {
            self.make_room(now);
        }
        let config = &self.config;
        let entry = self.entries.entry(key).or_insert_with(|| Entry {
            failures: 0,
            window_start: now,
            strikes: 0,
            locked_until: None,
            last_seen: now,
        });
        let now = entry.effective_now(now);
        entry.last_seen = now;

        let window_expired = match entry.window_start.checked_add(config.window) {
            Some(end) => now >= end,
            None => false,
        };
        let locked_now = entry.locked_until.is_some_and(|until| until > now);
        if !locked_now && window_expired {
            entry.failures = 0;
            entry.strikes = 0;
            entry.window_start = now;
            entry.locked_until = None;
        }

        if entry.locked_until.is_some_and(|until| until > now) {
            // Failure recorded while already locked (a caller that bypassed
            // `check` or a concurrent attempt): escalate and extend.
            entry.strikes = entry.strikes.saturating_add(1);
            let backoff = backoff_for(config, entry.strikes);
            entry.locked_until = Some(add_instant(now, backoff));
        } else {
            entry.failures = entry.failures.saturating_add(1);
            if entry.failures >= config.max_failures {
                entry.failures = 0;
                entry.strikes = entry.strikes.saturating_add(1);
                let backoff = backoff_for(config, entry.strikes);
                entry.locked_until = Some(add_instant(now, backoff));
            }
        }
    }

    /// Evict one bucket when the table is full.
    ///
    /// Preference order: the least recently seen unlocked bucket (ties broken
    /// by key order); if every bucket is locked, the bucket whose lock expires
    /// first (ties broken by least recently seen, then key order).
    fn make_room(&mut self, now: Instant) {
        if self.entries.len() < self.config.max_entries {
            return;
        }
        let mut unlocked: Option<(Instant, RateKey)> = None;
        let mut locked: Option<(Instant, Instant, RateKey)> = None;
        for (key, entry) in &self.entries {
            let effective = entry.effective_now(now);
            match entry.locked_until {
                Some(until) if until > effective => {
                    let candidate = (until, entry.last_seen);
                    let better = match &locked {
                        Some((best_until, best_seen, _)) => candidate < (*best_until, *best_seen),
                        None => true,
                    };
                    if better {
                        locked = Some((until, entry.last_seen, key.clone()));
                    }
                }
                _ => {
                    let better = match &unlocked {
                        Some((best_seen, _)) => entry.last_seen < *best_seen,
                        None => true,
                    };
                    if better {
                        unlocked = Some((entry.last_seen, key.clone()));
                    }
                }
            }
        }
        let victim = unlocked
            .map(|(_, key)| key)
            .or_else(|| locked.map(|(_, _, key)| key));
        if let Some(key) = victim {
            self.entries.remove(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(127, 0, 0, last))
    }

    fn config() -> RateLimitConfig {
        RateLimitConfig {
            max_failures: 3,
            window: Duration::from_secs(60),
            base_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(8),
            max_entries: 16,
        }
    }

    fn new_limiter(config: RateLimitConfig) -> RateLimiter {
        RateLimiter::new(config).expect("valid config")
    }

    #[test]
    fn default_config_is_valid_and_round_trips() {
        let default = RateLimitConfig::default();
        assert_eq!(default.max_failures, DEFAULT_MAX_FAILURES);
        assert_eq!(default.window, DEFAULT_WINDOW);
        assert_eq!(default.base_backoff, DEFAULT_BASE_BACKOFF);
        assert_eq!(default.max_backoff, DEFAULT_MAX_BACKOFF);
        assert_eq!(default.max_entries, DEFAULT_MAX_ENTRIES);
        assert_eq!(default.max_failures, 10);
        assert_eq!(default.window, Duration::from_secs(60));
        assert_eq!(default.base_backoff, Duration::from_secs(1));
        assert_eq!(default.max_backoff, Duration::from_secs(300));
        assert_eq!(default.max_entries, 4096);
        assert!(default.validate().is_ok());

        let mut bad = default.clone();
        bad.max_failures = 0;
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = default.clone();
        bad.max_failures = MAX_FAILURES_LIMIT + 1;
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = default.clone();
        bad.window = Duration::ZERO;
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = default.clone();
        bad.window = MAX_RATE_LIMIT_DURATION + Duration::from_secs(1);
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = default.clone();
        bad.base_backoff = Duration::ZERO;
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = default.clone();
        bad.max_backoff = Duration::from_millis(500);
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = default.clone();
        bad.max_backoff = MAX_RATE_LIMIT_DURATION + Duration::from_secs(1);
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = default.clone();
        bad.max_entries = 0;
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        bad = default.clone();
        bad.max_entries = MAX_ENTRIES_LIMIT + 1;
        assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
        assert!(matches!(
            RateLimiter::new(bad),
            Err(SecureError::InvalidConfig(_))
        ));

        assert!(new_limiter(default).is_empty());
        assert_eq!(new_limiter(RateLimitConfig::default()).len(), 0);
    }

    #[test]
    fn threshold_window_and_lock_expiry() {
        let base = Instant::now();
        let mut limiter = new_limiter(config());
        let alice = Some("alice");

        assert!(limiter.check(ip(1), alice, base).is_ok());
        limiter.record_failure(ip(1), alice, base);
        limiter.record_failure(ip(1), alice, base + Duration::from_secs(1));
        assert!(limiter
            .check(ip(1), alice, base + Duration::from_secs(2))
            .is_ok());

        // Third failure inside the window triggers a 1s lockout on both buckets.
        let t = base + Duration::from_secs(2);
        limiter.record_failure(ip(1), alice, t);
        let err = limiter.check(ip(1), alice, t).expect_err("locked");
        assert_eq!(err.retry_after, Duration::from_millis(1000));
        let err = limiter
            .check(ip(1), Some("bob"), t + Duration::from_millis(250))
            .expect_err("IP bucket locked");
        assert_eq!(err.retry_after, Duration::from_millis(750));
        let err = limiter
            .check(ip(2), alice, t + Duration::from_millis(500))
            .expect_err("user bucket locked");
        assert_eq!(err.retry_after, Duration::from_millis(500));
        assert!(limiter.check(ip(2), Some("bob"), t).is_ok());
        // Just before expiry still locked, at expiry unlocked.
        assert!(limiter
            .check(ip(1), alice, t + Duration::from_millis(999))
            .is_err());
        assert!(limiter
            .check(ip(1), alice, t + Duration::from_millis(1000))
            .is_ok());

        // Two more failures in the same window do not lock; the third does.
        let t2 = t + Duration::from_millis(1000);
        limiter.record_failure(ip(1), alice, t2);
        limiter.record_failure(ip(1), alice, t2 + Duration::from_secs(1));
        assert!(limiter
            .check(ip(1), alice, t2 + Duration::from_secs(1))
            .is_ok());
        limiter.record_failure(ip(1), alice, t2 + Duration::from_secs(2));
        let err = limiter
            .check(ip(1), alice, t2 + Duration::from_secs(2))
            .expect_err("second lockout");
        // Second strike doubles the backoff.
        assert_eq!(err.retry_after, Duration::from_secs(2));
    }

    #[test]
    fn window_expiry_resets_failures_and_strikes() {
        let base = Instant::now();
        let mut limiter = new_limiter(config());
        let ip1 = ip(1);
        let alice = Some("alice");

        // First strike: 3 failures, 1s lock.
        for _ in 0..3 {
            limiter.record_failure(ip1, alice, base);
        }
        assert!(limiter.check(ip1, alice, base).is_err());
        // Wait out the lock and the whole window (last_seen = base, window 60s).
        let later = base + Duration::from_secs(60);
        assert!(limiter.check(ip1, alice, later).is_ok());
        // Only 2 failures in the fresh window must not lock.
        limiter.record_failure(ip1, alice, later);
        limiter.record_failure(ip1, alice, later + Duration::from_secs(1));
        assert!(limiter
            .check(ip1, alice, later + Duration::from_secs(2))
            .is_ok());
        // Third failure locks with the base backoff again (strikes reset).
        let t = later + Duration::from_secs(2);
        limiter.record_failure(ip1, alice, t);
        let err = limiter.check(ip1, alice, t).expect_err("locked");
        assert_eq!(err.retry_after, Duration::from_secs(1));
    }

    #[test]
    fn backoff_grows_exponentially_and_caps() {
        let base = Instant::now();
        let mut limiter = new_limiter(config());
        let ip1 = ip(1);
        let alice = Some("alice");
        let mut t = base;

        // Strike 1 at t: 1s lock.
        for _ in 0..3 {
            limiter.record_failure(ip1, alice, t);
        }
        let expected = [1u64, 2, 4, 8, 8, 8];
        for (index, seconds) in expected.into_iter().enumerate() {
            let err = limiter.check(ip1, alice, t).expect_err("locked");
            assert_eq!(
                err.retry_after,
                Duration::from_secs(seconds),
                "strike {}",
                index + 1
            );
            t += Duration::from_secs(seconds);
            assert!(
                limiter.check(ip1, alice, t).is_ok(),
                "expired at strike {}",
                index + 1
            );
            if index + 1 < expected.len() {
                // Another burst of failures inside the same window triggers the
                // next strike with the doubled backoff.
                for _ in 0..3 {
                    limiter.record_failure(ip1, alice, t);
                }
            }
        }
    }

    #[test]
    fn failure_during_active_lock_escalates_backoff() {
        let base = Instant::now();
        let mut limiter = new_limiter(config());
        let ip1 = ip(1);
        let alice = Some("alice");
        for _ in 0..3 {
            limiter.record_failure(ip1, alice, base);
        }
        assert_eq!(
            limiter.check(ip1, alice, base).unwrap_err().retry_after,
            Duration::from_secs(1)
        );
        // A second failure while locked escalates to 2s from that instant.
        let t = base + Duration::from_millis(500);
        limiter.record_failure(ip1, alice, t);
        assert_eq!(
            limiter.check(ip1, alice, t).unwrap_err().retry_after,
            Duration::from_secs(2)
        );
        // And another one at the same instant doubles again.
        limiter.record_failure(ip1, alice, t);
        assert_eq!(
            limiter.check(ip1, alice, t).unwrap_err().retry_after,
            Duration::from_secs(4)
        );
    }

    #[test]
    fn success_clears_ip_and_user_buckets() {
        let base = Instant::now();
        let mut limiter = new_limiter(config());
        let ip1 = ip(1);
        let alice = Some("alice");

        limiter.record_failure(ip1, alice, base);
        limiter.record_failure(ip1, alice, base);
        assert_eq!(limiter.len(), 2); // one IP bucket, one user bucket
        limiter.record_success(ip1, alice, base);
        assert!(limiter.is_empty());
        assert_eq!(limiter.len(), 0);

        // After the reset two failures are harmless again.
        limiter.record_failure(ip1, alice, base);
        limiter.record_failure(ip1, alice, base);
        assert!(limiter.check(ip1, alice, base).is_ok());

        // Success on a different username clears the IP bucket too, but not
        // the locked bucket of the attacked account.
        limiter.record_failure(ip1, alice, base);
        limiter.record_failure(ip1, alice, base);
        limiter.record_failure(ip1, alice, base);
        assert!(limiter.check(ip1, Some("bob"), base).is_err()); // IP lock
        assert!(limiter.check(ip(2), alice, base).is_err()); // user lock
        limiter.record_success(ip1, Some("bob"), base);
        assert!(limiter.check(ip1, Some("bob"), base).is_ok());
        assert!(limiter.check(ip1, Some("carol"), base).is_ok());
        assert!(limiter.check(ip(2), alice, base).is_err());
    }

    #[test]
    fn ip_and_user_buckets_are_independent() {
        let base = Instant::now();
        let mut limiter = new_limiter(config());

        // One failure each from two different IPs against the same user:
        // user bucket reaches 2 (below threshold), IP buckets have 1 each.
        limiter.record_failure(ip(1), Some("bob"), base);
        limiter.record_failure(ip(2), Some("bob"), base);
        assert!(limiter.check(ip(1), Some("bob"), base).is_ok());
        assert!(limiter.check(ip(2), Some("bob"), base).is_ok());
        assert!(limiter.check(ip(3), Some("bob"), base).is_ok());

        // A third failure for bob from a fresh IP locks the user globally but
        // not that IP's own bucket.
        limiter.record_failure(ip(3), Some("bob"), base);
        assert!(limiter.check(ip(4), Some("bob"), base).is_err());
        assert!(limiter.check(ip(3), Some("bob"), base).is_err()); // user bucket
        assert!(limiter.check(ip(3), Some("alice"), base).is_ok()); // IP(3) below threshold
        assert!(limiter.check(ip(4), Some("alice"), base).is_ok());

        // IP-only failures (username None) lock only the IP bucket.
        limiter.record_failure(ip(5), None, base);
        limiter.record_failure(ip(5), None, base);
        limiter.record_failure(ip(5), None, base);
        assert!(limiter.check(ip(5), Some("alice"), base).is_err());
        assert!(limiter.check(ip(5), None, base).is_err());
        assert!(limiter.check(ip(6), Some("alice"), base).is_ok());
    }

    #[test]
    fn invalid_usernames_are_not_tracked_as_user_buckets() {
        let base = Instant::now();
        let mut limiter = new_limiter(config());
        limiter.record_failure(ip(1), Some("bad name"), base);
        limiter.record_failure(ip(1), Some(""), base);
        limiter.record_failure(ip(1), Some(&"x".repeat(65)), base);
        // Three IP-only failures hit the threshold and lock IP 1...
        assert!(limiter.check(ip(1), Some("bad name"), base).is_err());
        // ...but no user bucket was ever created.
        assert_eq!(limiter.len(), 1);
    }

    #[test]
    fn capacity_is_bounded_and_evicts_oldest_unlocked() {
        let base = Instant::now();
        let mut cfg = config();
        cfg.max_failures = 2;
        cfg.base_backoff = Duration::from_secs(100);
        cfg.max_backoff = Duration::from_secs(1000);
        cfg.max_entries = 3;
        let mut limiter = new_limiter(cfg);

        // IP 1 is locked at t=0; IP 2 and IP 3 each have one failure (not
        // locked) at t=1 and t=2.
        limiter.record_failure(ip(1), None, base);
        limiter.record_failure(ip(1), None, base);
        limiter.record_failure(ip(2), None, base + Duration::from_secs(1));
        limiter.record_failure(ip(3), None, base + Duration::from_secs(2));
        assert_eq!(limiter.len(), 3);

        // IP 4 needs room: the least recently seen unlocked entry (IP 2) is
        // evicted; the locked IP 1 stays, and IP 3 / IP 4 are below threshold.
        let t4 = base + Duration::from_secs(3);
        limiter.record_failure(ip(4), None, t4);
        assert_eq!(limiter.len(), 3);
        assert!(limiter.check(ip(1), None, t4).is_err());
        assert!(limiter.check(ip(2), None, t4).is_ok());
        assert!(limiter.check(ip(3), None, t4).is_ok());
        assert!(limiter.check(ip(4), None, t4).is_ok());

        // Hammering with many distinct IPs never exceeds the bound.
        for last in 10..200u8 {
            limiter.record_failure(ip(last), Some("alice"), t4);
            assert!(limiter.len() <= 3, "len {} exceeded cap", limiter.len());
        }
        assert_eq!(limiter.len(), 3);
    }

    #[test]
    fn capacity_eviction_when_all_entries_are_locked_picks_earliest_expiry() {
        let base = Instant::now();
        let mut cfg = config();
        cfg.max_failures = 1;
        cfg.base_backoff = Duration::from_secs(100);
        cfg.max_backoff = Duration::from_secs(1000);
        cfg.max_entries = 3;
        let mut limiter = new_limiter(cfg);

        // Lock IP 1 at t=0 (until 100s), IP 2 at t=1 (until 101s), IP 3 at
        // t=2 (until 102s).
        limiter.record_failure(ip(1), None, base);
        limiter.record_failure(ip(2), None, base + Duration::from_secs(1));
        limiter.record_failure(ip(3), None, base + Duration::from_secs(2));
        assert_eq!(limiter.len(), 3);

        // IP 4 at t=3: every entry is locked, so the earliest-expiring lock
        // (IP 1, 100s) is evicted; IP 4 is locked until 103s.
        let t = base + Duration::from_secs(3);
        limiter.record_failure(ip(4), None, t);
        assert_eq!(limiter.len(), 3);
        let probe = base + Duration::from_secs(4);
        assert!(
            limiter.check(ip(1), None, probe).is_ok(),
            "IP 1 was evicted"
        );
        assert!(limiter.check(ip(2), None, probe).is_err());
        assert!(limiter.check(ip(3), None, probe).is_err());
        assert!(limiter.check(ip(4), None, probe).is_err());
    }

    #[test]
    fn capacity_eviction_prefers_oldest_across_mixed_keys() {
        let base = Instant::now();
        let mut cfg = config();
        cfg.max_failures = 5;
        cfg.max_entries = 3;
        let mut limiter = new_limiter(cfg);

        // Keys: IP(1) at t=0, User("alice") at t=1, IP(2) at t=2.
        limiter.record_failure(ip(1), None, base);
        limiter.record_failure(ip(2), Some("alice"), base + Duration::from_secs(1)); // IP(2) at t=1, alice at t=1
        limiter.record_failure(ip(3), None, base + Duration::from_secs(2)); // evicts oldest: IP(1) (t=0)
        assert_eq!(limiter.len(), 3);
        // IP(1) was evicted: a new failure on IP(1) counts as its first (no lock at 5).
        for _ in 0..4 {
            limiter.record_failure(ip(1), None, base + Duration::from_secs(3));
        }
        assert!(limiter
            .check(ip(1), None, base + Duration::from_secs(3))
            .is_ok());
    }

    #[test]
    fn prune_keeps_locked_and_active_entries() {
        let base = Instant::now();
        let mut limiter = new_limiter(config());
        let ip1 = ip(1);
        let ip2 = ip(2);
        let ip3 = ip(3);

        // IP 1: single failure, unlocked, window expires at t=60.
        limiter.record_failure(ip1, None, base);
        // IP 2: locked for 1s at t=0; window expires at t=60.
        for _ in 0..3 {
            limiter.record_failure(ip2, None, base);
        }
        // IP 3: failures at t=100 (window runs to t=160).
        limiter.record_failure(ip3, None, base + Duration::from_secs(100));

        assert_eq!(limiter.len(), 3);
        // At t=30 nothing can be pruned (IP 2's lock expired but its window and
        // strikes are still live; IP 1 window active).
        assert_eq!(limiter.prune(base + Duration::from_secs(30)), 0);
        // At t=60 IP 1's window expired and it is unlocked -> pruned. IP 2's
        // window also expired and its lock is over -> pruned. IP 3 stays.
        assert_eq!(limiter.prune(base + Duration::from_secs(60)), 2);
        assert_eq!(limiter.len(), 1);
        // Active locks are never pruned even far in the future relative to
        // their window.
        let mut limiter = new_limiter(config());
        for _ in 0..3 {
            limiter.record_failure(ip1, None, base);
        }
        assert_eq!(limiter.prune(base), 0);
        assert_eq!(limiter.len(), 1);
        assert!(limiter.check(ip1, None, base).is_err());
        // Once the lock expires and the window has passed, prune removes it.
        assert_eq!(limiter.prune(base + Duration::from_secs(61)), 1);
        assert!(limiter.is_empty());
    }

    #[test]
    fn clock_rollback_is_conservative() {
        let base = Instant::now();
        let mut limiter = new_limiter(config());
        let ip1 = ip(1);
        let alice = Some("alice");

        let locked_at = base + Duration::from_secs(10);
        for _ in 0..3 {
            limiter.record_failure(ip1, alice, locked_at);
        }
        // A timestamp before the lock was created must not unlock anything.
        let earlier = base + Duration::from_secs(5);
        let err = limiter
            .check(ip1, alice, earlier)
            .expect_err("still locked");
        assert_eq!(err.retry_after, Duration::from_secs(1));

        // Recording a failure with a rolled-back clock keeps the conservative
        // timestamp and escalates the lock instead of resetting state.
        limiter.record_failure(ip1, alice, earlier);
        let err = limiter.check(ip1, alice, locked_at).expect_err("locked");
        assert_eq!(err.retry_after, Duration::from_secs(2));
        // Window expiry cannot be triggered by a rolled-back timestamp either.
        assert_eq!(limiter.prune(earlier), 0);
        assert_eq!(limiter.len(), 2);

        // Normal forward time still unlocks after the extended 2s backoff.
        let after = locked_at + Duration::from_secs(2);
        assert!(limiter.check(ip1, alice, after).is_ok());
    }

    #[test]
    fn types_are_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<RateLimiter>();
        assert_send_sync::<RateLimitConfig>();
        assert_send_sync::<RateLimited>();
    }
}
