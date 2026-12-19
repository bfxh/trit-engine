//! Direct-first UDP punching with automatic upgrade to the relay fallback.
//!
//! [`PunchFallback`] owns one [`PunchSocket`] for direct attempts and one
//! [`RelaySocket`] for the relay fallback. Call [`PunchFallback::attempt_direct`]
//! repeatedly (one step per call, each bounded by the supplied timeout):
//!
//! - While a valid punch packet carrying the shared token arrives, the step
//!   returns [`FallbackOutcome::Direct`] with the observed peer address. The
//!   relay is never registered or contacted afterwards.
//! - If the attempt times out (or the OS reports the peer unreachable), one
//!   direct attempt is consumed and [`FallbackOutcome::Pending`] is returned
//!   while attempts remain.
//! - When the last allowed attempt fails, the fallback automatically sends a
//!   relay `Bind` and returns [`FallbackOutcome::RelayReady`]. Business data
//!   then flows through [`PunchFallback::relay`] via `send`/`recv_timeout`.
//!
//! Relay traffic is plaintext UDP: the relay, and anyone able to observe its
//! path, can read every payload. Sensitive data must be protected by the
//! caller (for example with TLS) above this crate. The fallback is best-effort
//! UDP: nothing here retries relay data, keeps sessions alive or fails over to
//! a second relay.

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

use crate::punch::{PunchKind, PunchSocket, PunchToken};
use crate::relay::{RelaySocket, RelayToken};
use crate::{is_unreachable_io, NatError};

/// Largest accepted value for `max_direct_attempts`.
pub const MAX_DIRECT_ATTEMPTS: u32 = 16;

/// Result of one [`PunchFallback::attempt_direct`] step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackOutcome {
    /// The direct attempt failed while attempts remain; call `attempt_direct` again.
    Pending,
    /// The peer was reached directly at `addr`; the relay was not registered.
    Direct {
        /// Peer source address observed on the valid punch packet.
        addr: SocketAddr,
    },
    /// Direct attempts are exhausted and a relay `Bind` has been sent. Use
    /// [`PunchFallback::relay`] for business data.
    RelayReady,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Direct,
    DirectReached(SocketAddr),
    Relay,
}

/// Direct punch with automatic relay fallback.
///
/// The same 128-bit token bytes authenticate both the direct punch exchange
/// and the relay session; deliver them to the peer over an authenticated
/// channel. `Debug` output redacts the token.
///
/// Typical use:
///
/// 1. Construct with the local bind address, relay server address, peer punch
///    candidate address, shared token and a `max_direct_attempts` budget in
///    `1..=MAX_DIRECT_ATTEMPTS`.
/// 2. Call [`PunchFallback::attempt_direct`] until it returns `Direct` or
///    `RelayReady`.
/// 3. On `Direct { addr }`, exchange business datagrams over
///    [`PunchFallback::direct_socket`] with `addr`. On `RelayReady`, exchange
///    them through [`PunchFallback::relay`] (`send` / `recv_timeout`). Relay
///    payloads are plaintext; encrypt above this crate if needed.
#[derive(Debug)]
pub struct PunchFallback {
    punch: PunchSocket,
    relay: RelaySocket,
    peer: SocketAddr,
    attempts_left: u32,
    phase: Phase,
}

impl PunchFallback {
    /// Binds the punch and relay sockets and prepares a direct-first fallback.
    ///
    /// `bind_addr` is bound for the punch socket; the relay socket binds the
    /// same IP with an ephemeral port (pass port 0 in `bind_addr`, a fixed
    /// port could not be shared by the two sockets). `relay_server` and
    /// `bind_addr` should use the same address family. `max_direct_attempts`
    /// must be in `1..=MAX_DIRECT_ATTEMPTS` or [`NatError::InvalidConfig`] is
    /// returned before any socket is bound. Nothing is sent and the relay is
    /// not registered until direct attempts are exhausted.
    pub fn new(
        bind_addr: impl ToSocketAddrs,
        relay_server: SocketAddr,
        peer_addr: SocketAddr,
        token: RelayToken,
        max_direct_attempts: u32,
    ) -> Result<Self, NatError> {
        if max_direct_attempts == 0 || max_direct_attempts > MAX_DIRECT_ATTEMPTS {
            return Err(NatError::InvalidConfig(
                "max_direct_attempts must be in 1..=16",
            ));
        }
        let punch_token = PunchToken::from_bytes(*token.as_bytes());
        let punch = PunchSocket::bind(&bind_addr, punch_token)?;
        let relay_bind = SocketAddr::new(punch.local_addr()?.ip(), 0);
        let relay = RelaySocket::bind(relay_server, relay_bind, token)?;
        Ok(Self {
            punch,
            relay,
            peer: peer_addr,
            attempts_left: max_direct_attempts,
            phase: Phase::Direct,
        })
    }

    /// Replaces the direct peer candidate address, for example when
    /// signalling delivers a better candidate after construction.
    pub fn set_peer_addr(&mut self, peer_addr: SocketAddr) {
        self.peer = peer_addr;
    }

    /// Direct peer candidate address used for punch requests.
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer
    }

    /// Runs one direct attempt, or the relay upgrade once attempts are spent.
    ///
    /// A direct step sends one fixed punch request to the peer candidate and
    /// waits up to `timeout` for any valid punch packet carrying the shared
    /// token. On success it returns `Direct { addr }` (the observed peer
    /// source address) and the relay stays unregistered; further calls keep
    /// returning the same `Direct` outcome. If the wait times out or the OS
    /// reports the peer unreachable, the attempt is consumed: the next failure
    /// with attempts left returns `Pending`, and the failure of the last
    /// attempt sends a relay `Bind` and returns `RelayReady`. Registration
    /// errors are returned as [`NatError`], the fallback stays out of the relay
    /// phase and the next call retries only the registration. Once
    /// `RelayReady` is reached, further calls return it immediately without
    /// punching or registering again. `timeout == 0` sends the request and
    /// consumes the attempt without waiting. Socket errors other than an
    /// unreachable peer are returned as [`NatError`] with the attempt already
    /// consumed.
    pub fn attempt_direct(&mut self, timeout: Duration) -> Result<FallbackOutcome, NatError> {
        match self.phase {
            Phase::DirectReached(addr) => return Ok(FallbackOutcome::Direct { addr }),
            Phase::Relay => return Ok(FallbackOutcome::RelayReady),
            Phase::Direct => {}
        }
        if self.attempts_left == 0 {
            return self.upgrade_to_relay();
        }
        self.attempts_left -= 1;
        let start = Instant::now();
        match self.punch.send_punch(self.peer, PunchKind::Request) {
            Ok(()) => {}
            Err(error) if is_unreachable_error(&error) => return self.finish_failed_attempt(),
            Err(error) => return Err(error),
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return self.finish_failed_attempt();
        }
        match self.punch.poll_once(remaining) {
            Ok(Some(event)) => {
                let addr = event.addr;
                self.phase = Phase::DirectReached(addr);
                Ok(FallbackOutcome::Direct { addr })
            }
            Ok(None) => self.finish_failed_attempt(),
            Err(error) if is_unreachable_error(&error) => self.finish_failed_attempt(),
            Err(error) => Err(error),
        }
    }

    fn finish_failed_attempt(&mut self) -> Result<FallbackOutcome, NatError> {
        if self.attempts_left > 0 {
            Ok(FallbackOutcome::Pending)
        } else {
            self.upgrade_to_relay()
        }
    }

    fn upgrade_to_relay(&mut self) -> Result<FallbackOutcome, NatError> {
        self.relay.register()?;
        self.phase = Phase::Relay;
        Ok(FallbackOutcome::RelayReady)
    }

    /// Direct punch socket; [`PunchFallback::direct_socket`] exposes its UDP
    /// socket once `Direct` is reached.
    pub fn punch(&self) -> &PunchSocket {
        &self.punch
    }

    /// Relay client socket. Usable for `register`/`send`/`recv_timeout` once
    /// the fallback returned `RelayReady` (it has already sent one `Bind`).
    pub fn relay(&self) -> &RelaySocket {
        &self.relay
    }

    /// Underlying UDP socket of the punch exchange.
    ///
    /// After `Direct { addr }` the caller sends and receives business
    /// datagrams on this socket (for example `send_to(.., addr)` and
    /// `recv_from`). The socket is unconnected and still carries punch
    /// packets, so stray fixed-size punch datagrams may need to be skipped.
    pub fn direct_socket(&self) -> &UdpSocket {
        self.punch.socket()
    }

    /// Direct attempts not yet consumed. A successful direct step also
    /// consumes the attempt it used; the value stays fixed after `RelayReady`.
    pub fn attempts_left(&self) -> u32 {
        self.attempts_left
    }

    /// Whether the fallback has upgraded to the relay (`RelayReady`).
    pub fn using_relay(&self) -> bool {
        self.phase == Phase::Relay
    }

    /// Peer address observed when `Direct` was reached, if it was reached.
    pub fn direct_addr(&self) -> Option<SocketAddr> {
        match self.phase {
            Phase::DirectReached(addr) => Some(addr),
            Phase::Direct | Phase::Relay => None,
        }
    }
}

fn is_unreachable_error(error: &NatError) -> bool {
    matches!(error, NatError::Io(io_error) if is_unreachable_io(io_error))
}
