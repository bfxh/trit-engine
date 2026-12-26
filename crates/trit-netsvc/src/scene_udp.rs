//! Reliable UDP data plane for the scene service (direct and NAT modes).
//!
//! # Handshake and routing
//!
//! Control traffic (TLS handshake, authentication, `Join`/`JoinResume`,
//! `Welcome`, leases, `RequestFull`, `Leave`, UDP offers) always stays on the
//! TCP/TLS transport. When both sides configure UDP:
//!
//! 1. The client binds its UDP endpoint (direct mode) or establishes a
//!    `trit_netsvc::nat::UdpChannel` through [`establish_udp_channel`] (NAT
//!    mode), then sends `UdpOffer { addr }` on TLS after `Welcome`.
//! 2. The server allocates a unique non-zero connection id, creates a
//!    [`ReliableConnection`], registers the peer and answers with
//!    `UdpAccept { conn_id, addr }` on TLS.
//! 3. Both endpoints send a 24-byte application handshake (`TRITUDP1` magic,
//!    session token, client id) through the reliable layer. Once the client
//!    receives the server's handshake the data plane switches: `Input`, `Ack`,
//!    `Snapshot`, `CommandAck` and `Reject` messages travel as complete `TRSC`
//!    frames inside reliable messages; `RequestFull`, `Leave`, `JoinResume`,
//!    `UdpDisable` and all join/lease traffic stay on TLS.
//!
//! # Direct mode
//!
//! The server owns one non-blocking UDP socket; client datagrams are routed by
//! source address. Many clients share the socket, each with its own
//! `ReliableConnection`.
//!
//! # NAT mode
//!
//! `SceneUdpClientConfig { use_nat_channel: true, nat: Some(config) }` makes
//! the client call [`establish_udp_channel`] on connect (direct punching first,
//! relay fallback inside `trit-nat`). The server side is configured with
//! `SceneUdpServerConfig::nat`, and the server also establishes its channel
//! with [`establish_udp_channel`] when the service is created. One NAT channel
//! serves one client; the reliable `max_datagram_bytes` must fit the channel's
//! `max_payload()` (for the default relay limit of 1200 bytes including the
//! 26-byte relay header the safe value is `<= 1024`).
//!
//! # Fallback
//!
//! With `fallback_to_tls` (default `true`) a client whose UDP setup, offer or
//! handshake fails silently keeps using TLS and counts a fallback. A client can
//! also suspend UDP explicitly (`suspend_udp`), which sends `UdpDisable` over
//! TLS; the server removes the peer, counts a fallback and continues on TLS.
//! Symmetrically, when a server peer fails (send error, retransmission
//! exhaustion, explicit suspend) the server queues `UdpDisable` on TLS and
//! continues over TLS. `resume_udp` starts a fresh offer/handshake.

use std::fmt;
use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use trit_netcode::{ReliableConfig, ReliableConnection, ReliableError};

use crate::error::NetServiceError;
use crate::nat::{establish_udp_channel, NatUdpConfig, UdpChannel};
use crate::scene_error::SceneNetError;
use crate::scene_wire::{
    encode_client_message, ClientMessage, SceneClientId, SceneRejectCode, SceneSessionToken,
};

mod client;
mod config;
mod hello;
mod server;

pub(crate) use self::client::ClientUdp;
use self::config::*;
pub use self::config::{
    SceneUdpClientConfig, SceneUdpServerConfig, SceneUdpServerNatConfig, SceneUdpStats,
};
pub(crate) use self::hello::{decode_udp_hello, encode_udp_hello};
pub use self::hello::{
    DEFAULT_UDP_HANDSHAKE_TIMEOUT, SCENE_UDP_HELLO_BYTES, SCENE_UDP_HELLO_MAGIC,
    UDP_RELAY_MAX_PAYLOAD,
};
pub(crate) use self::server::ServerUdp;

#[cfg(test)]
mod tests {
    use super::*;
    use trit_nat::{RelayConfig, RelayServer};

    fn loopback(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[test]
    fn hello_roundtrip_and_rejection() {
        let session = SceneSessionToken::new(7).unwrap();
        let client = SceneClientId::new(3).unwrap();
        let hello = encode_udp_hello(session, client);
        assert_eq!(hello.len(), SCENE_UDP_HELLO_BYTES);
        assert_eq!(decode_udp_hello(&hello), Some((session, client)));
        assert_eq!(decode_udp_hello(&hello[..23]), None);
        let mut bad_magic = hello;
        bad_magic[0] = b'X';
        assert_eq!(decode_udp_hello(&bad_magic), None);
        let mut zero_session = hello;
        zero_session[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(decode_udp_hello(&zero_session), None);
        let session = SceneSessionToken::new(1).unwrap();
        let client = SceneClientId::new(1).unwrap();
        let _ = (session, client);
    }

    #[test]
    fn configs_validate_and_nat_debug_redacts_token() {
        let server = SceneUdpServerConfig::direct(loopback(0));
        assert!(server.validate().is_ok());
        let client = SceneUdpClientConfig::direct(loopback(0));
        assert!(client.fallback_to_tls);
        assert!(client.validate().is_ok());

        let nat_server = SceneUdpServerConfig {
            bind_addr: loopback(0),
            reliable: ReliableConfig {
                max_datagram_bytes: 1024,
                ..ReliableConfig::default()
            },
            nat: Some(SceneUdpServerNatConfig {
                bind_addr: loopback(0),
                relay_server: loopback(9),
                peer_addr: loopback(10),
                token: [0xab; 16],
                max_direct_attempts: 1,
                attempt_timeout: Duration::from_millis(10),
            }),
        };
        assert!(nat_server.validate().is_ok());
        let debug = format!("{:?}", nat_server.nat.as_ref().unwrap());
        assert!(debug.contains("redacted"));
        assert!(!debug.contains("abab"));
        let nat_client = SceneUdpClientConfig {
            reliable: ReliableConfig {
                max_datagram_bytes: 1024,
                ..ReliableConfig::default()
            },
            ..SceneUdpClientConfig::direct(loopback(0)).with_nat(NatUdpConfig::new(
                loopback(0),
                loopback(9),
                loopback(10),
                [0xab; 16],
                1,
            ))
        };
        assert!(nat_client.validate().is_ok());
        // Default reliable datagram size does not fit the relay budget.
        let too_big_client = SceneUdpClientConfig::direct(loopback(0)).with_nat(NatUdpConfig::new(
            loopback(0),
            loopback(9),
            loopback(10),
            [0xab; 16],
            1,
        ));
        assert!(matches!(
            too_big_client.validate(),
            Err(SceneNetError::Config(_))
        ));
        let too_big = SceneUdpServerConfig {
            reliable: ReliableConfig::default(),
            ..nat_server
        };
        assert!(matches!(too_big.validate(), Err(SceneNetError::Config(_))));
        let missing_nat = SceneUdpClientConfig {
            use_nat_channel: true,
            nat: None,
            ..SceneUdpClientConfig::direct(loopback(0))
        };
        assert!(matches!(
            missing_nat.validate(),
            Err(SceneNetError::Config(_))
        ));
    }

    #[test]
    fn server_and_client_configs_cover_bad_budgets() {
        let bad_reliable = ReliableConfig {
            max_datagram_bytes: 10,
            ..ReliableConfig::default()
        };
        assert!(matches!(
            SceneUdpServerConfig {
                bind_addr: loopback(0),
                reliable: bad_reliable,
                nat: None,
            }
            .validate(),
            Err(SceneNetError::Config(_))
        ));
        let zero_timeout = SceneUdpClientConfig {
            handshake_timeout: Duration::ZERO,
            ..SceneUdpClientConfig::direct(loopback(0))
        };
        assert!(matches!(
            zero_timeout.validate(),
            Err(SceneNetError::Config(_))
        ));
        let _ = RelayServer::bind(loopback(0), RelayConfig::default()).unwrap();
        let _ = trit_nat::NatError::TooLarge;
    }
}
