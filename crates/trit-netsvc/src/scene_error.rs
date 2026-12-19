//! Error type shared by the scene protocol, the scene server service, the
//! scene client service and the kinematic prediction helpers.
//!
//! Every fallible public entry point of the scene service layer returns
//! [`SceneNetError`]. Transport, wire, netcode, scene, runtime and rollback
//! failures are wrapped as dedicated variants so callers can match on the
//! layer that refused an operation; [`SceneNetError::source`] exposes the
//! wrapped error. Error messages are safe to log: they never contain PSK
//! secrets or passwords.

use std::fmt;
use std::io;

use trit_netcode::{NetcodeError, RollbackError};
use trit_scene::SceneError;
use trit_scene_runtime::SceneRuntimeError;
use trit_secure::SecureError;

use crate::scene_wire::{SceneRejection, SceneWireError};

/// Error returned by every fallible operation of the scene service layer.
#[derive(Debug)]
#[non_exhaustive]
pub enum SceneNetError {
    /// Socket, thread or general transport I/O failure.
    Io(io::Error),
    /// The `trit-secure` layer refused an operation or the TLS transport
    /// failed (handshake, authentication, frame caps, I/O).
    Secure(SecureError),
    /// A scene protocol frame failed strict wire decoding or encoding.
    Wire(SceneWireError),
    /// A `trit-netcode` snapshot, delta, codec or history operation failed
    /// (for example a delta base mismatch, invalid delta or snapshot limit).
    Netcode(NetcodeError),
    /// A `trit-scene` operation failed (invalid component name or value,
    /// invalid transform, ...).
    Scene(SceneError),
    /// A `trit-scene-runtime` operation failed (for example a step whose
    /// schedule or system failed and was rolled back).
    Runtime(SceneRuntimeError),
    /// A `trit-netcode` rollback predictor operation failed (pending
    /// overflow, simulation overflow, acknowledged sequence beyond sent, ...).
    Rollback(RollbackError),
    /// Authentication failed: credentials were rejected by the secure layer.
    Auth(String),
    /// The peer violated the scene service protocol (unexpected message,
    /// connection closed during a handshake, bad carrier envelope, ...).
    Protocol(String),
    /// The scene server refused a request with a scene [`SceneRejection`].
    Rejected(SceneRejection),
    /// The local kinematic payload or velocity is invalid (missing or unknown
    /// field, wrong type, out-of-range velocity).
    InvalidInput(String),
    /// Entity prediction was requested but is not available: prediction is
    /// not configured, the configured entity is missing from the latest
    /// snapshot, or no snapshot containing it has arrived yet. The message
    /// explains which case applies.
    PredictionNotReady(String),
    /// An operation exceeded its configured time budget.
    Timeout,
    /// The service or connection is already closed.
    Closed,
    /// A local configuration value is invalid.
    Config(String),
    /// A `trit-replay` network replay operation failed (recording start,
    /// checkpoint or input apply).
    Replay(trit_replay::NetReplayError),
    /// A reliable UDP data-plane operation failed.
    Udp(String),
}

impl fmt::Display for SceneNetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "i/o error: {error}"),
            Self::Secure(error) => write!(f, "secure error: {error}"),
            Self::Wire(error) => write!(f, "scene wire error: {error}"),
            Self::Netcode(error) => write!(f, "netcode error: {error}"),
            Self::Scene(error) => write!(f, "scene error: {error}"),
            Self::Runtime(error) => write!(f, "scene runtime error: {error}"),
            Self::Rollback(error) => write!(f, "rollback error: {error}"),
            Self::Auth(detail) => write!(f, "authentication error: {detail}"),
            Self::Protocol(detail) => write!(f, "protocol error: {detail}"),
            Self::Rejected(rejection) => write!(f, "request rejected: {rejection}"),
            Self::InvalidInput(detail) => write!(f, "invalid input: {detail}"),
            Self::PredictionNotReady(detail) => write!(f, "prediction not ready: {detail}"),
            Self::Timeout => f.write_str("operation timed out"),
            Self::Closed => f.write_str("service is closed"),
            Self::Config(detail) => write!(f, "invalid configuration: {detail}"),
            Self::Replay(error) => write!(f, "network replay error: {error}"),
            Self::Udp(detail) => write!(f, "udp data plane error: {detail}"),
        }
    }
}

impl std::error::Error for SceneNetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Secure(error) => Some(error),
            Self::Wire(error) => Some(error),
            Self::Netcode(error) => Some(error),
            Self::Scene(error) => Some(error),
            Self::Runtime(error) => Some(error),
            Self::Rollback(error) => Some(error),
            Self::Replay(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for SceneNetError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<SecureError> for SceneNetError {
    fn from(error: SecureError) -> Self {
        Self::Secure(error)
    }
}

impl From<SceneWireError> for SceneNetError {
    fn from(error: SceneWireError) -> Self {
        Self::Wire(error)
    }
}

impl From<NetcodeError> for SceneNetError {
    fn from(error: NetcodeError) -> Self {
        Self::Netcode(error)
    }
}

impl From<SceneError> for SceneNetError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

impl From<SceneRuntimeError> for SceneNetError {
    fn from(error: SceneRuntimeError) -> Self {
        Self::Runtime(error)
    }
}

impl From<RollbackError> for SceneNetError {
    fn from(error: RollbackError) -> Self {
        Self::Rollback(error)
    }
}

impl From<trit_replay::NetReplayError> for SceneNetError {
    fn from(error: trit_replay::NetReplayError) -> Self {
        Self::Replay(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene_wire::SceneRejectCode;

    #[test]
    fn display_and_source_cover_the_error_variants() {
        let cases: Vec<(SceneNetError, &str, bool)> = vec![
            (
                SceneNetError::Io(io::Error::other("boom")),
                "i/o error",
                true,
            ),
            (
                SceneNetError::Secure(SecureError::AuthFailed),
                "secure error",
                true,
            ),
            (
                SceneNetError::Wire(SceneWireError::Truncated),
                "scene wire error",
                true,
            ),
            (
                SceneNetError::Netcode(NetcodeError::BaseMismatch {
                    expected: 1,
                    got: 2,
                }),
                "netcode error",
                true,
            ),
            (
                SceneNetError::Scene(SceneError::EntityNotFound(trit_scene::EntityId(1))),
                "scene error",
                true,
            ),
            (
                SceneNetError::Runtime(SceneRuntimeError::InvalidMaxSteps),
                "scene runtime error",
                true,
            ),
            (
                SceneNetError::Rollback(RollbackError::InvalidFixedStep(0)),
                "rollback error",
                true,
            ),
            (
                SceneNetError::Auth("bad credentials".to_owned()),
                "authentication error",
                false,
            ),
            (
                SceneNetError::Protocol("oops".to_owned()),
                "protocol error",
                false,
            ),
            (
                SceneNetError::Rejected(SceneRejection {
                    seq: Some(3),
                    code: SceneRejectCode::StaleSequence,
                    message: "stale".to_owned(),
                }),
                "rejected",
                false,
            ),
            (
                SceneNetError::InvalidInput("bad".to_owned()),
                "invalid input",
                false,
            ),
            (
                SceneNetError::PredictionNotReady("missing".to_owned()),
                "prediction not ready",
                false,
            ),
            (SceneNetError::Timeout, "timed out", false),
            (SceneNetError::Closed, "closed", false),
            (
                SceneNetError::Config("bad".to_owned()),
                "invalid configuration",
                false,
            ),
        ];
        for (error, needle, has_source) in cases {
            let text = error.to_string();
            assert!(
                text.contains(needle),
                "display {text:?} does not mention {needle:?}"
            );
            assert_eq!(
                std::error::Error::source(&error).is_some(),
                has_source,
                "unexpected source for {text:?}"
            );
        }
    }
}
