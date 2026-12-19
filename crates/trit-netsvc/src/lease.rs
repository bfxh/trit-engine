//! Session leases: bookkeeping for a joined session whose transport went away.
//!
//! A lease is created when a connection that joined a session is lost (clean
//! EOF, TLS error, framing error, backpressure close) while
//! [`crate::ServerServiceConfig::lease_ticks`] is non-zero. The authoritative
//! server keeps the session and its world body alive; the lease records who
//! owns the session, which client/session/body it is and when it expires. While
//! the lease is alive the same authenticated identity may reconnect and resume
//! the session (same [`ClientId`], [`SessionToken`] and body) with a fresh
//! `Welcome` and snapshot.
//!
//! # Expiry rule
//!
//! `expires_at_tick = disconnected_at_tick + lease_ticks` (saturating). After
//! every authority tick `T`, every lease with `T >= expires_at_tick` is expired:
//! the server calls `leave` for that session, despawns the body, forgets the
//! identity binding and counts the event in
//! [`crate::ServiceReport::leases_expired`]. A lease is therefore usable while
//! `current_tick < expires_at_tick`, i.e. for exactly `lease_ticks` ticks after
//! the disconnect tick: with `lease_ticks = 300` and a disconnect at tick `D`
//! the lease survives ticks `D+1 ..= D+299` and expires at tick `D+300`; with
//! `lease_ticks = 1` it expires at the very next tick; with `lease_ticks = 0`
//! no lease is ever created and a disconnect leaves the authority immediately.
//!
//! # Trust boundary
//!
//! The lease key is the **authenticated identity** reported by `trit-secure`
//! ([`trit_secure::SecureConnection::peer_identity`]): the username proven by
//! the PSK challenge-response or the password exchange of the new connection
//! (on a mutual-TLS listener the client certificate is additionally verified
//! by rustls before the username exchange runs). The link-level `Join.name` is
//! only a display name and never authorizes a resume: a different authenticated
//! user that joins with the same display name gets a fresh session, and a
//! reconnect resumes a session only when the new connection authenticated as
//! the same username. The link `SessionToken` is a deterministic counter and
//! not a credential; the secure layer's authentication is what binds a
//! connection to a lease.

use trit_link::{ClientId, SessionToken};

/// A retained session waiting for its owner to reconnect.
///
/// Lease records are immutable snapshots produced by
/// [`crate::ServerService::lease`] / [`crate::ServerService::leases`] and
/// [`crate::ServerService::clients`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaseRecord {
    /// Authenticated identity (secure-layer username) that owns the session.
    pub identity: String,
    /// Server-assigned client id of the retained session.
    pub client: ClientId,
    /// Session token of the retained session (same as before the disconnect).
    pub session: SessionToken,
    /// World body id of the retained session.
    pub body: u64,
    /// Display name the session originally joined with.
    pub name: String,
    /// Authority tick at the moment the disconnect was processed.
    pub disconnected_at_tick: u64,
    /// Authority tick at which the lease expires (`disconnected_at_tick +
    /// lease_ticks`, saturating).
    pub expires_at_tick: u64,
}

impl LeaseRecord {
    /// Whether the lease has expired at authority tick `tick`
    /// (`tick >= expires_at_tick`).
    pub fn is_expired(&self, tick: u64) -> bool {
        tick >= self.expires_at_tick
    }

    /// Authority ticks remaining before expiry at `tick` (saturating, `0` once
    /// expired).
    pub fn remaining_ticks(&self, tick: u64) -> u64 {
        self.expires_at_tick.saturating_sub(tick)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease() -> LeaseRecord {
        LeaseRecord {
            identity: "alice".to_owned(),
            client: ClientId::new(7),
            session: SessionToken::new(3),
            body: 11,
            name: "Alice".to_owned(),
            disconnected_at_tick: 100,
            expires_at_tick: 103,
        }
    }

    #[test]
    fn expiry_boundary_is_inclusive_at_expires_at_tick() {
        let lease = lease();
        assert!(!lease.is_expired(100));
        assert!(!lease.is_expired(102));
        assert!(lease.is_expired(103));
        assert!(lease.is_expired(104));
        assert_eq!(lease.remaining_ticks(100), 3);
        assert_eq!(lease.remaining_ticks(102), 1);
        assert_eq!(lease.remaining_ticks(103), 0);
        assert_eq!(lease.remaining_ticks(500), 0);
    }

    #[test]
    fn saturated_expiry_never_wraps() {
        let lease = LeaseRecord {
            expires_at_tick: u64::MAX,
            disconnected_at_tick: u64::MAX - 1,
            ..lease()
        };
        assert!(!lease.is_expired(u64::MAX - 1));
        assert!(lease.is_expired(u64::MAX));
        assert_eq!(lease.remaining_ticks(u64::MAX - 1), 1);
    }
}
