//! UDP hello packet magic, size and encode/decode helpers.
//!
//! Split out of `scene_udp.rs` in round 107; same code, own module.

use super::*;

/// Magic prefix of the reliable data-plane handshake message.
pub const SCENE_UDP_HELLO_MAGIC: &[u8; 8] = b"TRITUDP1";

/// Length of the handshake message in bytes (`magic + session + client`).
pub const SCENE_UDP_HELLO_BYTES: usize = 24;

/// Default UDP handshake budget used by [`SceneUdpClientConfig::direct`].
pub const DEFAULT_UDP_HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(2_000);

/// Maximum datagram payload of the default relay (`1200 - 26` bytes).
pub const UDP_RELAY_MAX_PAYLOAD: usize = 1024;

/// Encodes the application-level UDP handshake message.
pub(crate) fn encode_udp_hello(
    session: SceneSessionToken,
    client: SceneClientId,
) -> [u8; SCENE_UDP_HELLO_BYTES] {
    let mut out = [0u8; SCENE_UDP_HELLO_BYTES];
    out[..8].copy_from_slice(SCENE_UDP_HELLO_MAGIC);
    out[8..16].copy_from_slice(&session.get().to_le_bytes());
    out[16..24].copy_from_slice(&client.get().to_le_bytes());
    out
}

/// Decodes the UDP handshake message; `None` for anything else.
pub(crate) fn decode_udp_hello(bytes: &[u8]) -> Option<(SceneSessionToken, SceneClientId)> {
    if bytes.len() != SCENE_UDP_HELLO_BYTES || &bytes[..8] != SCENE_UDP_HELLO_MAGIC {
        return None;
    }
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[8..16]);
    let session = SceneSessionToken::new(u64::from_le_bytes(raw))?;
    raw.copy_from_slice(&bytes[16..24]);
    let client = SceneClientId::new(u64::from_le_bytes(raw))?;
    Some((session, client))
}
