//! Error type shared by the server service, the client service and the NAT
//! UDP channel helpers.
//!
//! Every fallible public entry point of this crate returns
//! [`NetServiceError`]. Transport, authority, replica, predictor, NAT and
//! secure-layer failures are wrapped as dedicated variants so callers can match
//! on the layer that refused an operation; [`NetServiceError::source`] exposes
//! the wrapped error. Error messages are safe to log: they never contain PSK
//! secrets, passwords or password hashes.

use std::fmt;
use std::io;

use trit_link::{ConfigError, Reject, ReplicaError, ServerError, WireError};
use trit_nat::NatError;
use trit_predict::PredictionError;
use trit_secure::SecureError;

/// Error returned by every fallible operation of `trit-netsvc`.
#[derive(Debug)]
#[non_exhaustive]
pub enum NetServiceError {
    /// Socket, thread or general transport I/O failure.
    Io(io::Error),
    /// A `trit-link` frame failed wire decoding or encoding.
    Wire(WireError),
    /// The `trit-secure` layer refused an operation: TLS handshake or material
    /// failure, rejected credentials, rate limiting, link frame size caps or
    /// message I/O errors.
    Secure(SecureError),
    /// The `trit-link` authority refused an operation.
    Link(ServerError),
    /// `trit-link` refused the supplied [`trit_link::ServerConfig`].
    LinkConfig(ConfigError),
    /// A `trit-link` [`trit_link::Replica`] refused a welcome or snapshot.
    Replica(ReplicaError),
    /// A `trit-predict` [`trit_predict::Predictor`] refused a prediction,
    /// configuration or snapshot.
    Predict(PredictionError),
    /// A `trit-nat` operation failed (UDP socket, punch, relay or config).
    Nat(NatError),
    /// Authentication failed: credentials were rejected by the secure layer or
    /// the peer could not be authenticated.
    Auth(String),
    /// The peer violated the service protocol (unexpected message, closed
    /// connection during a handshake, snapshot before welcome, ...).
    Protocol(String),
    /// The authoritative server refused a request with a `trit-link`
    /// [`Reject`] message.
    Rejected(Reject),
    /// An operation exceeded its configured time budget.
    Timeout,
    /// The service or connection is already closed.
    Closed,
    /// A local configuration value is invalid.
    Config(String),
}

impl fmt::Display for NetServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "i/o error: {error}"),
            Self::Wire(error) => write!(f, "wire error: {error}"),
            Self::Secure(error) => write!(f, "secure error: {error}"),
            Self::Link(error) => write!(f, "link authority error: {error}"),
            Self::LinkConfig(error) => write!(f, "link server config error: {error}"),
            Self::Replica(error) => write!(f, "replica error: {error}"),
            Self::Predict(error) => write!(f, "prediction error: {error}"),
            Self::Nat(error) => write!(f, "nat error: {error}"),
            Self::Auth(detail) => write!(f, "authentication error: {detail}"),
            Self::Protocol(detail) => write!(f, "protocol error: {detail}"),
            Self::Rejected(reject) => {
                write!(f, "request rejected: {} ({})", reject.code, reject.detail)
            }
            Self::Timeout => f.write_str("operation timed out"),
            Self::Closed => f.write_str("service is closed"),
            Self::Config(detail) => write!(f, "invalid configuration: {detail}"),
        }
    }
}

impl std::error::Error for NetServiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Wire(error) => Some(error),
            Self::Secure(error) => Some(error),
            Self::Link(error) => Some(error),
            Self::LinkConfig(error) => Some(error),
            Self::Replica(error) => Some(error),
            Self::Predict(error) => Some(error),
            Self::Nat(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for NetServiceError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<WireError> for NetServiceError {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

impl From<SecureError> for NetServiceError {
    fn from(error: SecureError) -> Self {
        Self::Secure(error)
    }
}

impl From<ServerError> for NetServiceError {
    fn from(error: ServerError) -> Self {
        Self::Link(error)
    }
}

impl From<ConfigError> for NetServiceError {
    fn from(error: ConfigError) -> Self {
        Self::LinkConfig(error)
    }
}

impl From<ReplicaError> for NetServiceError {
    fn from(error: ReplicaError) -> Self {
        Self::Replica(error)
    }
}

impl From<PredictionError> for NetServiceError {
    fn from(error: PredictionError) -> Self {
        Self::Predict(error)
    }
}

impl From<NatError> for NetServiceError {
    fn from(error: NatError) -> Self {
        Self::Nat(error)
    }
}

/// Whether `error` reports a socket read/write timeout (platform dependent
/// `WouldBlock` or `TimedOut`).
pub(crate) fn is_timeout_io(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// Whether `error` is a steady-state socket read timeout of a
/// `trit-secure` connection (as opposed to a TLS, framing or EOF failure).
pub(crate) fn is_timeout_secure(error: &SecureError) -> bool {
    match error {
        SecureError::Io(inner) => is_timeout_io(inner),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_link::{ClientId, RejectCode, SessionToken};

    #[test]
    fn display_and_source_cover_every_variant() {
        let cases: Vec<(NetServiceError, &str)> = vec![
            (NetServiceError::Io(io::Error::other("boom")), "i/o error"),
            (NetServiceError::Wire(WireError::Truncated), "wire error"),
            (
                NetServiceError::Secure(SecureError::AuthFailed),
                "secure error",
            ),
            (
                NetServiceError::Link(ServerError::ServerFull),
                "link authority error",
            ),
            (
                NetServiceError::LinkConfig(ConfigError::ZeroTick),
                "link server config error",
            ),
            (NetServiceError::Replica(ReplicaError::NotJoined), "replica"),
            (
                NetServiceError::Predict(PredictionError::InvalidConfig),
                "prediction error",
            ),
            (
                NetServiceError::Nat(NatError::InvalidConfig("x")),
                "nat error",
            ),
            (NetServiceError::Auth("bad credentials".to_owned()), "auth"),
            (NetServiceError::Protocol("oops".to_owned()), "protocol"),
            (
                NetServiceError::Rejected(Reject {
                    code: RejectCode::ServerFull,
                    client: ClientId::NONE,
                    session: SessionToken::NONE,
                    detail: "server full".to_owned(),
                }),
                "server full",
            ),
            (NetServiceError::Timeout, "timed out"),
            (NetServiceError::Closed, "closed"),
            (
                NetServiceError::Config("bad".to_owned()),
                "invalid configuration",
            ),
        ];
        for (error, needle) in cases {
            let text = error.to_string();
            assert!(
                text.contains(needle),
                "display {text:?} does not mention {needle:?}"
            );
            // Every wrapped error keeps its source; the flat variants do not.
            match &error {
                NetServiceError::Auth(_)
                | NetServiceError::Protocol(_)
                | NetServiceError::Rejected(_)
                | NetServiceError::Timeout
                | NetServiceError::Closed
                | NetServiceError::Config(_) => {
                    assert!(std::error::Error::source(&error).is_none())
                }
                _ => assert!(std::error::Error::source(&error).is_some()),
            }
        }
    }

    #[test]
    fn timeout_classification() {
        assert!(is_timeout_io(&io::Error::new(
            io::ErrorKind::WouldBlock,
            "x"
        )));
        assert!(is_timeout_io(&io::Error::new(io::ErrorKind::TimedOut, "x")));
        assert!(!is_timeout_io(&io::Error::other("x")));
        assert!(is_timeout_secure(&SecureError::Io(io::Error::new(
            io::ErrorKind::TimedOut,
            "x"
        ))));
        assert!(!is_timeout_secure(&SecureError::AuthFailed));
    }
}
