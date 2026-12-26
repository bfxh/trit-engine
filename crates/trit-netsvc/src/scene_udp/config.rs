//! UDP stats/config records and NAT error-mapping helpers.
//!
//! Split out of `scene_udp.rs` in round 107; same code, own module.

use super::*;

/// Cumulative UDP data-plane statistics of a scene server or client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneUdpStats {
    /// Whether a UDP data plane is configured.
    pub enabled: bool,
    /// Whether a reliable UDP data plane is currently active (handshake done).
    pub active: bool,
    /// Datagrams sent through the UDP transport.
    pub packets_sent: u64,
    /// Valid datagrams received from the UDP transport.
    pub packets_received: u64,
    /// Reliable messages (handshake + frames) sent through the data plane.
    pub messages_sent: u64,
    /// Reliable messages (frames, excluding the handshake) received through
    /// the data plane.
    pub messages_received: u64,
    /// Fallbacks to TLS (failed setup, send errors, explicit disable, peer
    /// disable, retransmission exhaustion).
    pub fallbacks: u64,
    /// Completed UDP handshakes.
    pub handshakes: u64,
}

/// Server-side NAT channel configuration (relay fallback or direct punch).
///
/// Mirrors the fields of [`NatUdpConfig`]; the shared token is redacted from
/// `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct SceneUdpServerNatConfig {
    /// Local UDP bind address for the NAT channel (punch/relay socket).
    pub bind_addr: SocketAddr,
    /// Relay server address used when direct punching is exhausted.
    pub relay_server: SocketAddr,
    /// Direct peer candidate address (may be an unreachable placeholder to
    /// force relay fallback).
    pub peer_addr: SocketAddr,
    /// Shared 128-bit punch/relay token (must match the client's NAT config).
    pub token: [u8; 16],
    /// Number of direct punch attempts (`1..=MAX_DIRECT_ATTEMPTS`).
    pub max_direct_attempts: u32,
    /// Wait budget of one direct punch attempt.
    pub attempt_timeout: Duration,
}

impl fmt::Debug for SceneUdpServerNatConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SceneUdpServerNatConfig")
            .field("bind_addr", &self.bind_addr)
            .field("relay_server", &self.relay_server)
            .field("peer_addr", &self.peer_addr)
            .field("token", &"<redacted>")
            .field("max_direct_attempts", &self.max_direct_attempts)
            .field("attempt_timeout", &self.attempt_timeout)
            .finish()
    }
}

impl SceneUdpServerNatConfig {
    /// Converts to the `trit-netsvc` NAT config used for
    /// [`establish_udp_channel`].
    #[must_use]
    pub fn to_nat_config(&self) -> NatUdpConfig {
        NatUdpConfig::new(
            self.bind_addr,
            self.relay_server,
            self.peer_addr,
            self.token,
            self.max_direct_attempts,
        )
        .with_attempt_timeout(self.attempt_timeout)
    }

    pub(super) fn validate(&self) -> Result<(), SceneNetError> {
        let config = self.to_nat_config();
        config
            .validate()
            .map_err(|error| SceneNetError::Config(format!("udp nat config: {error}")))
    }
}

/// Server-side UDP data-plane configuration (`SceneServerConfig::udp`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneUdpServerConfig {
    /// Direct-mode UDP socket bind address (ignored when `nat` is set).
    pub bind_addr: SocketAddr,
    /// Reliable connection configuration shared with clients.
    pub reliable: ReliableConfig,
    /// Optional NAT channel configuration; when set the server establishes one
    /// `UdpChannel` at service creation and serves one NAT client.
    pub nat: Option<SceneUdpServerNatConfig>,
}

impl SceneUdpServerConfig {
    /// Direct-mode configuration with the default reliable settings.
    #[must_use]
    pub fn direct(bind_addr: SocketAddr) -> Self {
        Self {
            bind_addr,
            reliable: ReliableConfig::default(),
            nat: None,
        }
    }

    /// Checks the reliable config, the NAT config (when present) and that the
    /// reliable datagram size can travel through a NAT channel.
    pub fn validate(&self) -> Result<(), SceneNetError> {
        self.reliable
            .validate()
            .map_err(|error| SceneNetError::Config(format!("udp reliable config: {error}")))?;
        if let Some(nat) = &self.nat {
            nat.validate()?;
            if self.reliable.max_datagram_bytes > UDP_RELAY_MAX_PAYLOAD {
                return Err(SceneNetError::Config(format!(
                    "udp reliable max_datagram_bytes {} exceeds the NAT relay payload budget {UDP_RELAY_MAX_PAYLOAD}",
                    self.reliable.max_datagram_bytes
                )));
            }
        }
        Ok(())
    }
}

/// Client-side UDP data-plane configuration (`SceneClientConfig::udp`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneUdpClientConfig {
    /// Local UDP bind address for direct mode (use port `0`).
    pub local_bind: SocketAddr,
    /// Reliable connection configuration; must match the server's config.
    pub reliable: ReliableConfig,
    /// When `true`, the client establishes its data channel through
    /// [`establish_udp_channel`] using `nat` instead of a direct socket.
    pub use_nat_channel: bool,
    /// NAT channel configuration used when `use_nat_channel` is `true`.
    pub nat: Option<NatUdpConfig>,
    /// Fall back to TLS silently when UDP setup/handshake/send fails
    /// (default `true`).
    pub fallback_to_tls: bool,
    /// Budget for the offer + handshake before falling back (when
    /// `fallback_to_tls` is `true`).
    pub handshake_timeout: Duration,
}

impl SceneUdpClientConfig {
    /// Direct-mode configuration with the default reliable settings, fallback
    /// enabled and [`DEFAULT_UDP_HANDSHAKE_TIMEOUT`].
    #[must_use]
    pub fn direct(local_bind: SocketAddr) -> Self {
        Self {
            local_bind,
            reliable: ReliableConfig::default(),
            use_nat_channel: false,
            nat: None,
            fallback_to_tls: true,
            handshake_timeout: DEFAULT_UDP_HANDSHAKE_TIMEOUT,
        }
    }

    /// Enables NAT mode with `nat` as the channel configuration.
    #[must_use]
    pub fn with_nat(mut self, nat: NatUdpConfig) -> Self {
        self.use_nat_channel = true;
        self.nat = Some(nat);
        self
    }

    /// Checks the reliable config, handshake timeout and NAT configuration.
    pub fn validate(&self) -> Result<(), SceneNetError> {
        self.reliable
            .validate()
            .map_err(|error| SceneNetError::Config(format!("udp reliable config: {error}")))?;
        if self.handshake_timeout.is_zero()
            || Instant::now().checked_add(self.handshake_timeout).is_none()
        {
            return Err(SceneNetError::Config(
                "udp handshake_timeout is out of range".to_owned(),
            ));
        }
        if self.use_nat_channel {
            let nat = self.nat.as_ref().ok_or_else(|| {
                SceneNetError::Config(
                    "udp use_nat_channel requires SceneUdpClientConfig::nat".to_owned(),
                )
            })?;
            nat.validate()
                .map_err(|error| SceneNetError::Config(format!("udp nat config: {error}")))?;
            if self.reliable.max_datagram_bytes > UDP_RELAY_MAX_PAYLOAD {
                return Err(SceneNetError::Config(format!(
                    "udp reliable max_datagram_bytes {} exceeds the NAT relay payload budget {UDP_RELAY_MAX_PAYLOAD}",
                    self.reliable.max_datagram_bytes
                )));
            }
        }
        Ok(())
    }
}

/// Sends one datagram through an established UDP channel, mapping errors.
pub(super) fn nat_send(channel: &UdpChannel, datagram: &[u8]) -> Result<(), SceneNetError> {
    channel
        .send(datagram)
        .map_err(|error| SceneNetError::Udp(format!("nat channel send failed: {error}")))
}

pub(super) fn transport_error(error: NetServiceError) -> SceneNetError {
    match error {
        NetServiceError::Config(detail) => SceneNetError::Config(format!("udp nat: {detail}")),
        other => SceneNetError::Udp(format!("udp nat: {other}")),
    }
}

pub(super) fn map_nat_error(error: &SceneNetError) -> bool {
    // Any UDP transport failure is a fallback candidate; configuration errors
    // are not.
    !matches!(error, SceneNetError::Config(_))
}
