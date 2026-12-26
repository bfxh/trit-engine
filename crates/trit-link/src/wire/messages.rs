//! `Action`, `RejectCode`, `Message` and per-message payload records.
//!
//! Split out of `wire.rs` in round 107; same code, own module.

use super::*;

/// A client's optional non-movement action attached to an [`Input`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    /// No action; the input is purely a movement intent.
    #[default]
    None,
    /// Request a voluntary disconnect.
    ///
    /// The authority validates client, session and sequence, then removes the
    /// session and despawns the body exactly like `Leave`; the input's velocity
    /// is not queued. The action never moves, teleports or otherwise edits a
    /// body.
    Disconnect,
}

impl Action {
    /// Wire value of this action.
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Disconnect => 1,
        }
    }

    /// Parse a wire action byte; `None` for an unknown value.
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::None),
            1 => Some(Self::Disconnect),
            _ => None,
        }
    }
}

/// Machine-readable reason carried by a [`Reject`] message.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectCode {
    /// The server already holds `max_clients` connected players.
    ServerFull = 1,
    /// The requested client id was already issued (active or retired).
    DuplicateClientId = 2,
    /// The requested client id has never been issued; only the server assigns ids.
    ClientIdNotServerAssigned = 3,
    /// A `Hello` or `Join` name exceeds the configured bound.
    NameTooLong = 4,
    /// The client id is not currently connected (never joined or already left).
    UnknownClient = 5,
    /// The session token does not match the active session for that client.
    BadSession = 6,
    /// The input sequence is zero, a duplicate or older than the last accepted one.
    StaleSequence = 7,
    /// The input sequence is further ahead than the configured window allows.
    SequenceTooFarAhead = 8,
    /// The client's bounded pending queue is full; retry with the same sequence.
    QueueFull = 9,
    /// An `Ack` tick is lower than the highest tick already acknowledged.
    AckRegressed = 10,
    /// An `Ack` tick exceeds the newest snapshot the server has built for the client.
    AckFuture = 11,
    /// The message type is not valid in the direction it was received.
    UnexpectedMessage = 12,
    /// The authority cannot serve the request right now (id/sequence exhaustion or
    /// an internal world/body mismatch).
    Unavailable = 13,
}

impl RejectCode {
    /// Wire value of this code.
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Parse a wire code byte; `None` for an unknown value.
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::ServerFull),
            2 => Some(Self::DuplicateClientId),
            3 => Some(Self::ClientIdNotServerAssigned),
            4 => Some(Self::NameTooLong),
            5 => Some(Self::UnknownClient),
            6 => Some(Self::BadSession),
            7 => Some(Self::StaleSequence),
            8 => Some(Self::SequenceTooFarAhead),
            9 => Some(Self::QueueFull),
            10 => Some(Self::AckRegressed),
            11 => Some(Self::AckFuture),
            12 => Some(Self::UnexpectedMessage),
            13 => Some(Self::Unavailable),
            _ => None,
        }
    }

    /// A short, static, human-readable description (at most [`MAX_DETAIL_BYTES`]).
    pub const fn message(self) -> &'static str {
        match self {
            Self::ServerFull => "server full",
            Self::DuplicateClientId => "client id already issued",
            Self::ClientIdNotServerAssigned => "client id is server assigned",
            Self::NameTooLong => "name too long",
            Self::UnknownClient => "unknown client",
            Self::BadSession => "bad session token",
            Self::StaleSequence => "stale or duplicate sequence",
            Self::SequenceTooFarAhead => "sequence outside window",
            Self::QueueFull => "pending queue full",
            Self::AckRegressed => "ack tick regressed",
            Self::AckFuture => "ack tick is in the future",
            Self::UnexpectedMessage => "unexpected message",
            Self::Unavailable => "authority unavailable",
        }
    }
}

impl fmt::Display for RejectCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

/// A framed protocol message.
///
/// Client-to-server: `Hello`, `Join`, `Input`, `Ack`, `Leave`. Server-to-client:
/// `Welcome`, `Snapshot`, `CommandAck`, `Reject`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// Optional, state-free greeting sent before joining.
    Hello(Hello),
    /// Request to join. `client` must be [`ClientId::NONE`]; the server assigns one.
    Join(Join),
    /// Server response to an accepted `Join`: identity, body, session and tick.
    Welcome(Welcome),
    /// A movement intent (plus optional action) from a joined client.
    Input(Input),
    /// A full snapshot of every connected player, read from the authority's world.
    Snapshot(Snapshot),
    /// Client acknowledgement of the newest snapshot tick it applied.
    Ack(Ack),
    /// Server record of the input sequence applied for one client in one tick.
    CommandAck(CommandAck),
    /// A request was refused; carries a [`RejectCode`] and no state change.
    Reject(Reject),
    /// Voluntary disconnect; removes the session and despawns the body.
    Leave(Leave),
}

impl Message {
    /// Wire type byte of this message.
    pub fn type_id(&self) -> u8 {
        match self {
            Self::Hello(_) => TYPE_HELLO,
            Self::Join(_) => TYPE_JOIN,
            Self::Welcome(_) => TYPE_WELCOME,
            Self::Input(_) => TYPE_INPUT,
            Self::Snapshot(_) => TYPE_SNAPSHOT,
            Self::Ack(_) => TYPE_ACK,
            Self::CommandAck(_) => TYPE_COMMAND_ACK,
            Self::Reject(_) => TYPE_REJECT,
            Self::Leave(_) => TYPE_LEAVE,
        }
    }
}

/// Optional greeting sent before `Join`; carries no authority state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hello {
    /// Display name; bounded by [`Limits::max_name_bytes`] and [`MAX_NAME_BYTES`].
    pub name: String,
}

/// Request to create a session and spawn a player body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Join {
    /// Claimed client id. Must be [`ClientId::NONE`]: the server owns the id space.
    /// Any non-zero value is rejected (`DuplicateClientId` if already issued,
    /// `ClientIdNotServerAssigned` otherwise).
    pub client: ClientId,
    /// Optional display name, validated against [`MAX_NAME_BYTES`].
    pub name: String,
}

/// Server response to an accepted `Join`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Welcome {
    /// Server-assigned client id for this session.
    pub client: ClientId,
    /// World body id spawned for the player.
    pub body: u64,
    /// Server-assigned session token (deterministic, not a security credential).
    pub session: SessionToken,
    /// Authority tick at the moment the session was created.
    pub tick: u64,
}

/// Client movement intent. Carries no position, body id or authoritative tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    /// Client id the session belongs to.
    pub client: ClientId,
    /// Session token that must match the active session for `client`.
    pub session: SessionToken,
    /// Strictly increasing input sequence; the first accepted value is `1`.
    pub seq: u64,
    /// Requested velocity, millimetres per second. Clamped per axis by the server.
    pub velocity_mm_s: [i64; 3],
    /// Optional non-movement action.
    pub action: Action,
}

/// Authoritative state of one connected player's body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerSnapshot {
    /// Client id of the player.
    pub client: ClientId,
    /// World body id of the player.
    pub body: u64,
    /// Body centre after the latest tick, millimetres.
    pub center_mm: [i64; 3],
    /// Body velocity after the latest tick, millimetres per second.
    pub velocity_mm_s: [i64; 3],
    /// Highest input sequence the server has applied for this player (`0` if none).
    pub last_seq: u64,
    /// Whether the player is connected. Full snapshots from this authority list
    /// connected players only, so this is `true` for every record it emits.
    pub connected: bool,
}

/// A complete snapshot of the authoritative world for one recipient session.
///
/// Snapshots are full, never deltas: `players` is the whole connected roster in
/// ascending client id order. [`Snapshot::snapshot_seq`] is a globally
/// increasing server counter; [`Snapshot::tick`] is the authority tick whose
/// end state the bodies reflect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Recipient client id.
    pub client: ClientId,
    /// Recipient session token.
    pub session: SessionToken,
    /// Authority tick at which the snapshot was built.
    pub tick: u64,
    /// Strictly increasing snapshot sequence number (starts at `1`).
    pub snapshot_seq: u64,
    /// Every connected player, in ascending client id order.
    pub players: Vec<PlayerSnapshot>,
}

/// Client acknowledgement of the newest snapshot tick it applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ack {
    /// Client id the session belongs to.
    pub client: ClientId,
    /// Session token that must match the active session for `client`.
    pub session: SessionToken,
    /// Snapshot tick being acknowledged. Must not regress and must not exceed the
    /// newest tick for which a snapshot was built for this client.
    pub tick: u64,
}

/// Server acknowledgement of the input applied for one client in one tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandAck {
    /// Client whose input was applied.
    pub client: ClientId,
    /// Session token of that client.
    pub session: SessionToken,
    /// Tick at which the input took effect.
    pub tick: u64,
    /// Input sequence that was applied at `tick`.
    pub processed_seq: u64,
    /// Velocity actually written to the body (after clamping).
    pub velocity_mm_s: [i64; 3],
    /// Whether the submitted velocity was clamped to the configured speed cap.
    pub clamped: bool,
}

/// Refusal of a request. No state is changed by the refused request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reject {
    /// Machine-readable reason.
    pub code: RejectCode,
    /// Client id the refusal refers to, when known.
    pub client: ClientId,
    /// Session token the refusal refers to, when known.
    pub session: SessionToken,
    /// Short static description of `code`, bounded by [`Limits::max_detail_bytes`].
    pub detail: String,
}

/// Voluntary disconnect request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leave {
    /// Client id the session belongs to.
    pub client: ClientId,
    /// Session token that must match the active session for `client`.
    pub session: SessionToken,
}
