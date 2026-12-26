//! Transport constants and `SecureConfig`.
//!
//! Split out of `transport.rs` in round 107; same code, own module.

use super::*;

/// Default budget for one connection's TLS handshake plus authentication on
/// the server, and upper bound on the same phase for the client.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Default socket read/write timeout of an established [`SecureConnection`].
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Configuration for [`SecureServer`] and [`SecureConnector`].
///
/// [`SecureConfig::default`] uses [`DEFAULT_HANDSHAKE_TIMEOUT`],
/// [`DEFAULT_IO_TIMEOUT`], [`crate::MAX_AUTH_FRAME_BYTES`],
/// [`trit_link::Limits::default`], and [`RateLimitConfig::default`].
///
/// A server holds its configuration behind interior mutability;
/// [`SecureServer::update_config`] replaces the snapshot used for future
/// `accept` calls. A connector's configuration is fixed at construction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecureConfig {
    /// Wall-clock budget for the TLS handshake plus the authentication
    /// exchange of one connection.
    ///
    /// The server bounds every `accept` handshake+auth phase by this value.
    /// The client uses `min(connect timeout, handshake_timeout)` as the budget
    /// for the TLS handshake and authentication after the TCP connection is
    /// established.
    pub handshake_timeout: Duration,
    /// Socket read and write timeout applied to every I/O operation of an
    /// established connection after TLS and authentication have completed.
    pub io_timeout: Duration,
    /// Maximum total size of one authentication frame including its two-byte
    /// length prefix. Must be in
    /// `MIN_AUTH_FRAME_BYTES..=MAX_AUTH_FRAME_BYTES` (102..=512).
    ///
    /// Password frames carry up to 128 password bytes plus 4 framing bytes,
    /// so password authentication needs `max_auth_frame_bytes >= 134`; the
    /// default 512 covers every password accepted by the default policy.
    pub max_auth_frame_bytes: usize,
    /// Decode limits for inbound `trit-link` frames and size cap for outbound
    /// `trit-link` frames carried inside TLS.
    pub limits: Limits,
    /// Authentication failure rate limiting applied by [`SecureServer::accept`]
    /// (ignored by [`SecureConnector`]). See [`RateLimitConfig`].
    pub rate_limit: RateLimitConfig,
}

impl Default for SecureConfig {
    fn default() -> Self {
        Self {
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            io_timeout: DEFAULT_IO_TIMEOUT,
            max_auth_frame_bytes: auth::MAX_AUTH_FRAME_BYTES,
            limits: Limits::default(),
            rate_limit: RateLimitConfig::default(),
        }
    }
}

impl SecureConfig {
    /// Check that timeouts are non-zero, `max_auth_frame_bytes` is within
    /// `MIN_AUTH_FRAME_BYTES..=MAX_AUTH_FRAME_BYTES`,
    /// `limits.max_frame_bytes` can hold at least a link header, and
    /// `rate_limit` is valid.
    pub fn validate(&self) -> Result<(), SecureError> {
        if self.handshake_timeout.is_zero() {
            return Err(SecureError::InvalidConfig(
                "handshake_timeout must be non-zero".to_owned(),
            ));
        }
        if self.io_timeout.is_zero() {
            return Err(SecureError::InvalidConfig(
                "io_timeout must be non-zero".to_owned(),
            ));
        }
        if Instant::now().checked_add(self.handshake_timeout).is_none()
            || Instant::now().checked_add(self.io_timeout).is_none()
        {
            return Err(SecureError::InvalidConfig(
                "timeout duration is too large".to_owned(),
            ));
        }
        if self.max_auth_frame_bytes < auth::MIN_AUTH_FRAME_BYTES
            || self.max_auth_frame_bytes > auth::MAX_AUTH_FRAME_BYTES
        {
            return Err(SecureError::InvalidConfig(format!(
                "max_auth_frame_bytes must be between {} and {}",
                auth::MIN_AUTH_FRAME_BYTES,
                auth::MAX_AUTH_FRAME_BYTES
            )));
        }
        if self.limits.max_frame_bytes < trit_link::HEADER_LEN {
            return Err(SecureError::InvalidConfig(format!(
                "limits.max_frame_bytes must be at least {}",
                trit_link::HEADER_LEN
            )));
        }
        self.rate_limit.validate()?;
        Ok(())
    }
}
