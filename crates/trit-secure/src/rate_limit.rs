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

mod limiter;
mod types;

pub use self::limiter::RateLimiter;
use self::types::*;
pub use self::types::{
    RateLimitConfig, RateLimited, DEFAULT_BASE_BACKOFF, DEFAULT_MAX_BACKOFF, DEFAULT_MAX_ENTRIES,
    DEFAULT_MAX_FAILURES, DEFAULT_WINDOW, MAX_ENTRIES_LIMIT, MAX_FAILURES_LIMIT,
    MAX_RATE_LIMIT_DURATION,
};

#[cfg(test)]
mod tests;
