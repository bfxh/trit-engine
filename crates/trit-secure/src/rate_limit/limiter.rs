//! `RateLimiter` and its impl.
//!
//! Split out of `rate_limit.rs` in round 107; same code, own module.

use super::*;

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
    pub(super) config: RateLimitConfig,
    pub(super) entries: BTreeMap<RateKey, Entry>,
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

    pub(super) fn record_key_failure(&mut self, key: RateKey, now: Instant) {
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
    pub(super) fn make_room(&mut self, now: Instant) {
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
