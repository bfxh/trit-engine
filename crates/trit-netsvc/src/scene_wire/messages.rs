//! Scene wire message enums and payload structs.
//!
//! Split out of `scene_wire.rs` in round 107; same code, own module.

use super::*;

/// Client-to-server scene protocol message.
///
/// `Input`, `Ack`, `RequestFull` and `Leave` are sent with the session token
/// of the connection's joined session; [`encode_client_message`] embeds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientMessage {
    /// Request to create or resume a session; `name` is a display name only.
    Join {
        /// Display name, at most [`MAX_SCENE_NAME_BYTES`] bytes.
        name: String,
    },
    /// One input with a strictly increasing sequence and a validated payload.
    Input {
        /// Input sequence; the first accepted value is `1`.
        seq: u64,
        /// Validated component value forwarded to the input handler.
        payload: ComponentValue,
    },
    /// Acknowledgement of the newest snapshot tick the client applied.
    Ack {
        /// Snapshot tick being acknowledged.
        tick: u64,
    },
    /// Request a full snapshot because the client is missing a delta baseline.
    RequestFull,
    /// Voluntary disconnect; the session is removed immediately.
    Leave,
    /// Join request that also announces the client's last replicated tick so
    /// the server can resume the leased session incrementally with a delta
    /// against that tick when its snapshot history still retains it.
    JoinResume {
        /// Display name, at most [`MAX_SCENE_NAME_BYTES`] bytes.
        name: String,
        /// Tick of the snapshot the client still holds (`replicated.tick`).
        resume_tick: u64,
    },
    /// Announces the client's local UDP data-plane endpoint after `Join`.
    UdpOffer {
        /// Local UDP socket address datagrams will be sent from.
        addr: SocketAddr,
    },
    /// Tells the server to stop using UDP for this session and fall back to
    /// TLS (sent over TLS).
    UdpDisable,
}

/// Server response to an accepted `Join`, fresh or resumed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneWelcome {
    /// Server-assigned client id of the session.
    pub client_id: SceneClientId,
    /// Server-assigned session token of the session.
    pub session: SceneSessionToken,
    /// `true` when an existing session was resumed (same client id and
    /// session token), `false` for a fresh session.
    pub resumed: bool,
    /// Server tick at the moment the `Welcome` was issued.
    pub tick: u64,
}

/// Encoded replication snapshot or delta for one client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneSnapshot {
    /// Tick the snapshot describes.
    pub tick: u64,
    /// Highest input sequence the server accepted for this client when the
    /// snapshot was built.
    pub acked_input_seq: u64,
    /// Complete `TRITNCD1` full or delta bytes
    /// (`trit_netcode::EncodedSnapshot::bytes`).
    pub encoded: Vec<u8>,
}

/// Server acknowledgement of one input command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneCommandAck {
    /// Input sequence the acknowledgement refers to.
    pub seq: u64,
    /// Whether the handler accepted and applied the input.
    pub accepted: bool,
    /// Human-readable handler error when `accepted` is `false`, truncated to
    /// [`MAX_SCENE_TEXT_BYTES`].
    pub error: Option<String>,
}

/// Server refusal of a request; no state is changed by a refused request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneRejection {
    /// Input sequence the refusal refers to, when the request was an `Input`.
    pub seq: Option<u64>,
    /// Machine-readable reason.
    pub code: SceneRejectCode,
    /// Human-readable description, at most [`MAX_SCENE_TEXT_BYTES`] bytes.
    pub message: String,
}

impl fmt::Display for SceneRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.seq {
            Some(seq) => write!(f, "{} ({}) [seq {seq}]", self.message, self.code),
            None => write!(f, "{} ({})", self.message, self.code),
        }
    }
}

/// Server-to-client scene protocol message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerMessage {
    /// Session accepted: client id, session token, whether a previous session
    /// was resumed and the current server tick.
    Welcome(SceneWelcome),
    /// One replication snapshot or delta.
    Snapshot(SceneSnapshot),
    /// Result of one `Input`.
    CommandAck(SceneCommandAck),
    /// Refusal of a request.
    Reject(SceneRejection),
    /// Server accepts the client's UDP endpoint: `conn_id` identifies the
    /// shared reliable connection and `addr` is the server's UDP endpoint.
    UdpAccept {
        /// Non-zero connection identifier shared by both reliable endpoints.
        conn_id: u64,
        /// Server UDP endpoint address.
        addr: SocketAddr,
    },
    /// Server tells the client that UDP was disabled and TLS is in use again.
    UdpDisable,
}
