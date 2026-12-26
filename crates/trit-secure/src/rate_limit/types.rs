//! Rate-limit constants, `RateLimitConfig`, `RateLimited`, `RateKey`, `Entry` and backoff helpers.
//!
//! Split out of `rate_limit.rs` in round 107; same code, own module.

use super::*;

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
pub(super) enum RateKey {
    Ip(IpAddr),
    User(String),
}

impl RateKey {
    /// Invalid usernames are never turned into user buckets (the protocol
    /// rejects them before authentication, and arbitrary caller strings must
    /// not grow the table).
    pub(super) fn user(username: &str) -> Option<Self> {
        if validate_username(username).is_ok() {
            Some(Self::User(username.to_owned()))
        } else {
            None
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub(super) failures: u32,
    pub(super) window_start: Instant,
    pub(super) strikes: u32,
    pub(super) locked_until: Option<Instant>,
    pub(super) last_seen: Instant,
}

impl Entry {
    /// Conservative "now": never earlier than the latest timestamp this
    /// bucket has observed, so clock rollback cannot unlock early.
    pub(super) fn effective_now(&self, now: Instant) -> Instant {
        if now < self.last_seen {
            self.last_seen
        } else {
            now
        }
    }

    pub(super) fn remaining_lock(&self, now: Instant) -> Option<Duration> {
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

pub(super) fn add_instant(now: Instant, duration: Duration) -> Instant {
    // Durations are capped at one year by `RateLimitConfig::validate`, so this
    // only falls back on a saturated `Instant` (practically unreachable).
    now.checked_add(duration).unwrap_or(now)
}

pub(super) fn backoff_for(config: &RateLimitConfig, strikes: u32) -> Duration {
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
