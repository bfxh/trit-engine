//! Server / submit / tick report records and message identity helpers.
//!
//! Split out of `authority.rs` in round 107; same code, own module.

use super::*;

/// Reason an authority operation was refused.
///
/// Every variant maps to one [`RejectCode`] through [`ServerError::reject_code`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerError {
    /// The server already holds `max_clients` sessions.
    ServerFull,
    /// The `Join` claimed a client id that was already issued, active or retired.
    DuplicateClientId(ClientId),
    /// The `Join` claimed a non-zero client id that was never issued; ids are
    /// server-assigned.
    ClientIdNotServerAssigned(ClientId),
    /// A `Hello` or `Join` name exceeds [`MAX_NAME_BYTES`].
    NameTooLong {
        /// Actual byte length.
        len: usize,
        /// Configured bound.
        limit: usize,
    },
    /// The client is not connected (never joined or already left).
    UnknownClient(ClientId),
    /// The session token does not match the active session.
    BadSession {
        /// Client whose session was addressed.
        client: ClientId,
    },
    /// The sequence is zero, a duplicate or older than the last accepted one.
    StaleSequence {
        /// Client that sent the input.
        client: ClientId,
        /// Rejected sequence.
        seq: u64,
        /// Highest sequence already accepted for the session.
        last_accepted: u64,
    },
    /// The sequence is further ahead than the configured window.
    SequenceTooFarAhead {
        /// Client that sent the input.
        client: ClientId,
        /// Rejected sequence.
        seq: u64,
        /// Highest sequence already accepted for the session.
        last_accepted: u64,
        /// Configured window.
        window: u64,
    },
    /// The client's bounded pending queue is full.
    QueueFull {
        /// Client whose queue was full.
        client: ClientId,
    },
    /// The acknowledged tick is lower than the highest tick already acked.
    AckRegressed {
        /// Client that sent the ack.
        client: ClientId,
        /// Rejected tick.
        tick: u64,
        /// Highest tick already acked.
        last_acked: u64,
    },
    /// The acknowledged tick is higher than the newest snapshot built for the
    /// client (or higher than the authority tick).
    AckFuture {
        /// Client that sent the ack.
        client: ClientId,
        /// Rejected tick.
        tick: u64,
        /// Highest tick the client may acknowledge.
        max_allowed: u64,
    },
    /// No snapshot has been built for the client yet, so no tick can be acked.
    NoSnapshotSent {
        /// Client that sent the ack.
        client: ClientId,
        /// Rejected tick.
        tick: u64,
    },
    /// The monotonic client id space is exhausted.
    ClientIdsExhausted,
    /// The monotonic session token space is exhausted.
    SessionTokensExhausted,
    /// The authority tick counter would overflow.
    TickOverflow,
    /// The snapshot sequence counter would overflow.
    SnapshotSeqExhausted,
    /// The encoded snapshot would exceed `max_snapshot_bytes`.
    SnapshotTooLarge {
        /// Encoded size in bytes.
        encoded: usize,
        /// Configured limit.
        limit: usize,
    },
    /// An active session's body is missing from the authoritative world.
    WorldDesync {
        /// Client whose body is missing.
        client: ClientId,
        /// Missing body id.
        body: u64,
    },
}

impl ServerError {
    /// The [`RejectCode`] this error is reported as on the wire.
    pub fn reject_code(&self) -> RejectCode {
        match self {
            Self::ServerFull => RejectCode::ServerFull,
            Self::DuplicateClientId(_) => RejectCode::DuplicateClientId,
            Self::ClientIdNotServerAssigned(_) => RejectCode::ClientIdNotServerAssigned,
            Self::NameTooLong { .. } => RejectCode::NameTooLong,
            Self::UnknownClient(_) => RejectCode::UnknownClient,
            Self::BadSession { .. } => RejectCode::BadSession,
            Self::StaleSequence { .. } => RejectCode::StaleSequence,
            Self::SequenceTooFarAhead { .. } => RejectCode::SequenceTooFarAhead,
            Self::QueueFull { .. } => RejectCode::QueueFull,
            Self::AckRegressed { .. } => RejectCode::AckRegressed,
            Self::AckFuture { .. } | Self::NoSnapshotSent { .. } => RejectCode::AckFuture,
            Self::ClientIdsExhausted
            | Self::SessionTokensExhausted
            | Self::TickOverflow
            | Self::SnapshotSeqExhausted
            | Self::SnapshotTooLarge { .. }
            | Self::WorldDesync { .. } => RejectCode::Unavailable,
        }
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerFull => f.write_str("server full"),
            Self::DuplicateClientId(client) => write!(f, "client id already issued: {client}"),
            Self::ClientIdNotServerAssigned(client) => {
                write!(f, "client id is server assigned: {client}")
            }
            Self::NameTooLong { len, limit } => {
                write!(f, "name is {len} bytes, limit is {limit}")
            }
            Self::UnknownClient(client) => write!(f, "unknown client: {client}"),
            Self::BadSession { client } => write!(f, "bad session token for {client}"),
            Self::StaleSequence {
                client,
                seq,
                last_accepted,
            } => write!(
                f,
                "stale sequence {seq} for {client}: last accepted is {last_accepted}"
            ),
            Self::SequenceTooFarAhead {
                client,
                seq,
                last_accepted,
                window,
            } => write!(
                f,
                "sequence {seq} for {client} is outside window {window} after {last_accepted}"
            ),
            Self::QueueFull { client } => write!(f, "pending queue full for {client}"),
            Self::AckRegressed {
                client,
                tick,
                last_acked,
            } => write!(
                f,
                "ack tick {tick} for {client} regressed below {last_acked}"
            ),
            Self::AckFuture {
                client,
                tick,
                max_allowed,
            } => write!(f, "ack tick {tick} for {client} exceeds {max_allowed}"),
            Self::NoSnapshotSent { client, tick } => {
                write!(f, "no snapshot sent to {client}; cannot ack tick {tick}")
            }
            Self::ClientIdsExhausted => f.write_str("client id space exhausted"),
            Self::SessionTokensExhausted => f.write_str("session token space exhausted"),
            Self::TickOverflow => f.write_str("authority tick overflow"),
            Self::SnapshotSeqExhausted => f.write_str("snapshot sequence overflow"),
            Self::SnapshotTooLarge { encoded, limit } => {
                write!(f, "snapshot of {encoded} bytes exceeds limit {limit}")
            }
            Self::WorldDesync { client, body } => {
                write!(f, "body {body} of {client} is missing from the world")
            }
        }
    }
}

impl std::error::Error for ServerError {}

/// Result of a validated command submission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// The command was accepted into the bounded pending queue with the given
    /// (possibly clamped) velocity. It will be considered at the next tick.
    Queued {
        /// Accepted sequence number.
        seq: u64,
        /// Velocity actually stored, after per-axis clamping.
        velocity_mm_s: [i64; 3],
        /// Whether clamping changed the submitted velocity.
        clamped: bool,
    },
    /// The input carried [`Action::Disconnect`]; the session and body were
    /// removed instead of queueing its velocity.
    Disconnected {
        /// Body id that was despawned.
        body: u64,
        /// Whether [`World::despawn`] reported that it removed the body.
        despawned: bool,
    },
}

/// Result of removing a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaveInfo {
    /// Client that left.
    pub client: ClientId,
    /// Body id that was despawned.
    pub body: u64,
    /// Whether [`World::despawn`] reported that it removed the body.
    pub despawned: bool,
}

/// What one [`AuthoritativeServer::tick`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TickReport {
    /// Authority tick that was just completed.
    pub tick: u64,
    /// One acknowledgement per applied command, in ascending client id order.
    pub acks: Vec<CommandAck>,
    /// Commands dropped because `max_commands_per_tick` was exhausted.
    ///
    /// They were never applied and will not be retried; the affected bodies
    /// followed the idle policy for this tick.
    pub dropped_commands: usize,
    /// Older queued commands discarded because a newer command from the same
    /// client was preferred this tick.
    pub superseded_commands: usize,
    /// Statistics returned by the single [`World::tick`] call.
    pub stats: WorldStats,
}

#[derive(Debug)]
pub(super) struct Session {
    pub(super) token: SessionToken,
    pub(super) body: u64,
    pub(super) name: String,
    pub(super) pending: VecDeque<PendingCommand>,
    pub(super) last_accepted_seq: u64,
    pub(super) last_processed_seq: u64,
    pub(super) highest_snapshot_tick: Option<u64>,
    pub(super) acked_tick: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PendingCommand {
    pub(super) seq: u64,
    pub(super) velocity_mm_s: [i64; 3],
    pub(super) clamped: bool,
}

pub(super) fn reject_for(error: &ServerError, client: ClientId, session: SessionToken) -> Reject {
    let code = error.reject_code();
    Reject {
        code,
        client,
        session,
        detail: code.message().to_owned(),
    }
}

pub(super) fn message_identity(message: &Message) -> (ClientId, SessionToken) {
    match message {
        Message::Join(join) => (join.client, SessionToken::NONE),
        Message::Welcome(welcome) => (welcome.client, welcome.session),
        Message::Input(input) => (input.client, input.session),
        Message::Snapshot(snapshot) => (snapshot.client, snapshot.session),
        Message::Ack(ack) => (ack.client, ack.session),
        Message::CommandAck(ack) => (ack.client, ack.session),
        Message::Reject(reject) => (reject.client, reject.session),
        Message::Leave(leave) => (leave.client, leave.session),
        Message::Hello(_) => (ClientId::NONE, SessionToken::NONE),
    }
}
