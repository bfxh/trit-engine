//! Error types for the secure transport, the authentication protocol, and
//! rate limiting.

use std::fmt;
use std::io;
use std::time::Duration;

use trit_link::WireError;

/// Failure while encoding, decoding, or sequencing an authentication frame.
#[derive(Debug)]
#[non_exhaustive]
pub enum AuthError {
    /// Input ended in the middle of an authentication frame (partial length
    /// prefix, partial body, or a frame whose fixed fields are too short).
    Truncated,
    /// The peer closed the stream cleanly before the authentication exchange
    /// reached its final frame.
    UnexpectedEof,
    /// A declared or encoded authentication frame exceeds the configured cap.
    FrameTooLarge {
        /// Frame size in bytes, including the two-byte length prefix.
        len: usize,
        /// Configured maximum in bytes.
        limit: usize,
    },
    /// Bytes remain after the declared frame or after the fields of a payload.
    TrailingBytes {
        /// Number of unexpected bytes.
        extra: usize,
    },
    /// The frame kind byte is not one of the seven authentication frame kinds.
    InvalidKind {
        /// The unknown kind byte.
        kind: u8,
    },
    /// A well-formed frame arrived in a state where the protocol requires a
    /// different frame (wrong direction, skipped step, or wrong type).
    UnexpectedFrame {
        /// Frame required by the current protocol state.
        expected: &'static str,
        /// Frame that was actually received.
        found: &'static str,
    },
    /// The frame version byte is not the supported version (`3`).
    UnsupportedVersion {
        /// The version byte that was found.
        found: u8,
    },
    /// The `AuthHello` method byte is not a defined authentication method
    /// (`1` = PSK, `2` = password).
    UnknownMethod {
        /// The unknown method byte.
        method: u8,
    },
    /// The client asked for an authentication method that the server is not
    /// configured to accept (for example a PSK hello against a password-only
    /// server).
    MethodMismatch {
        /// Methods the server accepts.
        expected: &'static str,
        /// Method requested by the client.
        requested: &'static str,
    },
    /// The username field is empty, longer than 64 bytes, not valid UTF-8, or
    /// contains a byte outside `[A-Za-z0-9_.-]`.
    InvalidName,
    /// A nonce field was 32 zero bytes.
    InvalidNonce,
    /// A password field is empty, longer than the hard 128-byte cap, or not
    /// valid UTF-8.
    InvalidPassword,
    /// A fixed-size field carries a value the protocol does not define (for
    /// example an unknown reject reason or password-accept status).
    MalformedFrame,
    /// The underlying transport failed while reading or writing an auth frame.
    Io(io::Error),
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated authentication frame"),
            Self::UnexpectedEof => f.write_str("connection closed before authentication completed"),
            Self::FrameTooLarge { len, limit } => {
                write!(
                    f,
                    "authentication frame of {len} bytes exceeds limit {limit}"
                )
            }
            Self::TrailingBytes { extra } => {
                write!(f, "{extra} trailing bytes in authentication frame")
            }
            Self::InvalidKind { kind } => write!(f, "unknown authentication frame kind {kind}"),
            Self::UnexpectedFrame { expected, found } => {
                write!(f, "expected {expected} frame, received {found}")
            }
            Self::UnsupportedVersion { found } => {
                write!(f, "unsupported authentication version {found}")
            }
            Self::UnknownMethod { method } => write!(f, "unknown authentication method {method}"),
            Self::MethodMismatch {
                expected,
                requested,
            } => {
                write!(
                    f,
                    "authentication method {requested} is not enabled (server expects {expected})"
                )
            }
            Self::InvalidName => f.write_str("invalid username"),
            Self::InvalidNonce => f.write_str("invalid all-zero nonce"),
            Self::InvalidPassword => f.write_str("invalid password field"),
            Self::MalformedFrame => f.write_str("malformed authentication frame"),
            Self::Io(error) => write!(f, "authentication I/O error: {error}"),
        }
    }
}

impl std::error::Error for AuthError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// Error returned by every fallible operation of this crate.
///
/// None of the variants carry private key bytes, shared secrets, passwords, or
/// password hashes; messages are safe to log.
#[derive(Debug)]
#[non_exhaustive]
pub enum SecureError {
    /// PEM material for a server identity, a client identity, or a trust
    /// anchor was empty, malformed, carried the wrong kind of item, or was
    /// rejected by rustls.
    TlsMaterial(String),
    /// A [`crate::SecureConfig`] value, a timeout, a limit, a password policy,
    /// or a rate-limit configuration is invalid.
    InvalidConfig(String),
    /// `server_name` is not a syntactically valid DNS name or IP address.
    InvalidServerName,
    /// A username is empty, longer than 64 bytes, or not ASCII `[A-Za-z0-9_.-]`.
    InvalidUsername,
    /// A password is empty, exceeds the hard 128-byte cap, or is outside the
    /// bounds of the configured [`crate::PasswordPolicy`].
    InvalidPassword,
    /// A password hash passed to [`crate::PasswordStore::set_hash`] is not a
    /// valid Argon2id version 19 PHC string with 32-byte output, or uses
    /// parameters outside the accepted bounds. The detail string never
    /// contains the hash itself.
    InvalidPasswordHash(String),
    /// [`crate::AuthStore::insert`] was called for a username that already
    /// exists.
    DuplicateUser,
    /// [`crate::AuthStore::insert`] would exceed the store's configured bound.
    AuthStoreFull {
        /// Maximum number of users the store accepts.
        limit: usize,
    },
    /// [`crate::PasswordStore::set_password`] or
    /// [`crate::PasswordStore::set_hash`] would add a new user beyond the
    /// store's configured bound.
    PasswordStoreFull {
        /// Maximum number of users the store accepts.
        limit: usize,
    },
    /// A rotation or retirement call named a user that is not present in the
    /// [`crate::AuthStore`].
    UnknownUser,
    /// [`crate::AuthStore::rotate_psk`] would exceed the per-user PSK key
    /// limit. The existing keys are left untouched.
    PskKeyLimitExceeded {
        /// Maximum number of PSK keys kept per user.
        limit: usize,
    },
    /// [`crate::AuthStore::retire_psk`] (or the server-level wrapper) was
    /// asked to remove the user's current PSK key, or the reserved key id `0`.
    CannotRetireCurrentPskKey,
    /// The store-wide monotonic PSK key id counter is exhausted and no new
    /// key id can be allocated.
    PskKeyIdExhausted,
    /// A PSK rotation/query was requested on a server whose
    /// [`crate::ServerAuth`] configuration has no PSK store.
    NoPskStore,
    /// A password update/removal was requested on a server whose
    /// [`crate::ServerAuth`] configuration has no password store.
    NoPasswordStore,
    /// A client-root rotation was requested on a server that is not
    /// configured for mutual TLS (it has no client trust roots).
    NotMtlsServer,
    /// TLS configuration or handshake failed: untrusted certificate, name
    /// mismatch, missing or untrusted client certificate on an mTLS listener,
    /// protocol violation, alert received, and similar rustls rejections.
    Tls(String),
    /// Authentication did not complete: the server rejected the credentials
    /// (unknown user, wrong secret, or wrong password), or the client received
    /// a missing or invalid server confirmation. The server intentionally does
    /// not distinguish an unknown user from wrong credentials.
    AuthFailed,
    /// The authentication exchange violated the frame protocol (bad length,
    /// wrong version, unknown or mismatched method, unexpected frame,
    /// malformed username or password field, zero nonce, ...).
    Auth(AuthError),
    /// The peer is locked out after repeated failures. `retry_after` is the
    /// remaining lockout at the time of the check; the failed connection is
    /// not served and the listener remains usable.
    RateLimited {
        /// Remaining lockout duration.
        retry_after: Duration,
    },
    /// An outbound link message encodes to more bytes than
    /// `SecureConfig::limits.max_frame_bytes`.
    LinkFrameTooLarge {
        /// Encoded frame size in bytes.
        len: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// An inbound link frame failed bounded decoding by `trit-link`.
    Link(WireError),
    /// Secure randomness, HMAC setup, or Argon2id hashing failed.
    Crypto(String),
    /// Socket or transport I/O error, including read/write timeouts and
    /// connections closed without a clean TLS shutdown.
    Io(io::Error),
}

impl fmt::Display for SecureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TlsMaterial(detail) => write!(f, "TLS material error: {detail}"),
            Self::InvalidConfig(detail) => write!(f, "invalid secure configuration: {detail}"),
            Self::InvalidServerName => f.write_str("invalid server name"),
            Self::InvalidUsername => f.write_str("invalid username"),
            Self::InvalidPassword => f.write_str("invalid password"),
            Self::InvalidPasswordHash(detail) => write!(f, "invalid password hash: {detail}"),
            Self::DuplicateUser => f.write_str("user already exists in auth store"),
            Self::AuthStoreFull { limit } => {
                write!(f, "auth store is full (limit {limit} users)")
            }
            Self::PasswordStoreFull { limit } => {
                write!(f, "password store is full (limit {limit} users)")
            }
            Self::UnknownUser => f.write_str("user does not exist in auth store"),
            Self::PskKeyLimitExceeded { limit } => {
                write!(f, "PSK key limit exceeded (limit {limit} keys per user)")
            }
            Self::CannotRetireCurrentPskKey => f.write_str("cannot retire the current PSK key"),
            Self::PskKeyIdExhausted => f.write_str("PSK key id space is exhausted"),
            Self::NoPskStore => f.write_str("server authentication has no PSK store"),
            Self::NoPasswordStore => f.write_str("server authentication has no password store"),
            Self::NotMtlsServer => f.write_str("server is not configured for mutual TLS"),
            Self::Tls(detail) => write!(f, "TLS error: {detail}"),
            Self::AuthFailed => f.write_str("authentication failed"),
            Self::Auth(error) => write!(f, "authentication protocol error: {error}"),
            Self::RateLimited { retry_after } => {
                write!(f, "rate limited; retry after {retry_after:?}")
            }
            Self::LinkFrameTooLarge { len, limit } => {
                write!(f, "link frame of {len} bytes exceeds limit {limit}")
            }
            Self::Link(error) => write!(f, "link frame error: {error}"),
            Self::Crypto(detail) => write!(f, "cryptographic operation failed: {detail}"),
            Self::Io(error) => write!(f, "I/O error: {error}"),
        }
    }
}

impl std::error::Error for SecureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Auth(error) => Some(error),
            Self::Link(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<AuthError> for SecureError {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

impl From<WireError> for SecureError {
    fn from(error: WireError) -> Self {
        match error {
            WireError::Io(error) => classify_io(error),
            other => Self::Link(other),
        }
    }
}

impl From<io::Error> for SecureError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Turn an `io::Error` into a [`SecureError`].
///
/// rustls reports TLS record and alert failures as `io::ErrorKind::InvalidData`
/// wrapping a [`rustls::Error`]; those become [`SecureError::Tls`] so TLS
/// rejections stay distinguishable from socket errors (timeouts, resets, EOF).
pub(crate) fn classify_io(error: io::Error) -> SecureError {
    let is_rustls = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
        .is_some();
    if is_rustls {
        SecureError::Tls(error.to_string())
    } else {
        SecureError::Io(error)
    }
}
