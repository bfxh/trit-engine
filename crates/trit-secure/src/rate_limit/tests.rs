//! `tests` for `rate_limit.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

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
