//! **L3 · link** — server-authoritative commands, full snapshots, a bounded
//! versioned wire protocol and blocking TCP framing.
//!
//! This crate is the non-physics multiplayer foundation. [`AuthoritativeServer`]
//! owns the [`trit_world::World`], the fixed `dt_ns` and the tick counter. A
//! joining client receives a server-assigned, never-reused [`ClientId`],
//! [`SessionToken`] and real world body. Clients can only send a velocity
//! intent, a sequence number and an optional non-movement [`Action`]; the server
//! validates, clamps, applies at most one latest command per client per tick in
//! ascending client id order, ticks the existing world solver unchanged, and
//! emits full snapshots read back from the actual player bodies. [`Replica`] is
//! a read-only client view that applies those snapshots.
//!
//! # Not implemented (and not pretended)
//!
//! No UDP transport, no client-side prediction or rollback, no encryption,
//! authentication or MAC, no NAT traversal, no cross-server authority transfer,
//! no delta compression, no chat, no async runtime or background server thread,
//! and no rendering or front end. Session tokens are deterministic counters and
//! the frame checksum is FNV-1a error detection: neither is a security
//! mechanism. Use a trusted transport (for example loopback or a secure tunnel)
//! for anything else.
//!
//! # Driving the authority
//!
//! The caller owns [`AuthoritativeServer`] on one thread and drives time
//! explicitly; nothing ticks in the background.
//!
//! 1. Read frames with [`read_frame`] / [`FrameChannel::recv`] and pass decoded
//!    messages to [`AuthoritativeServer::handle_message`], writing returned
//!    messages back with [`write_frame`] / [`FrameChannel::send`]. On EOF or a
//!    transport error call [`AuthoritativeServer::leave`] for that connection's
//!    session, so the body is despawned and the slot is freed.
//! 2. Call [`AuthoritativeServer::tick`] once per fixed step (`dt_ns`). Apply
//!    or forward the returned [`TickReport::acks`] (`CommandAck` records the
//!    `processed_seq` applied for each client).
//! 3. Call [`AuthoritativeServer::snapshots`] to build one full snapshot per
//!    connected client and send each to its recipient. Send a full snapshot
//!    after a `Join` as well (handled automatically when the join arrives
//!    through `handle_message`); that is also how a reconnect is restored.
//! 4. Feed each client's `Input` and `Ack` messages back into the authority.
//!    The blocking helpers in [`FrameChannel`] and [`connect_tcp`] cover the
//!    transport side; one blocking example is in the crate tests.
//!
//! ```
//! use trit_link::{AuthoritativeServer, ClientId, Join, Message, ServerConfig};
//!
//! let mut server = AuthoritativeServer::new(ServerConfig::default()).unwrap();
//! let replies = server.handle_message(Message::Join(Join {
//!     client: ClientId::NONE,
//!     name: "alice".to_owned(),
//! }));
//! // Welcome then a full Snapshot.
//! assert!(matches!(replies[0], Message::Welcome(_)));
//! assert!(matches!(replies[1], Message::Snapshot(_)));
//!
//! let report = server.tick().unwrap();
//! assert_eq!(report.tick, 1);
//! let snapshots = server.snapshots().unwrap();
//! assert_eq!(snapshots.len(), 1);
//! ```
//!
//! # Protocol rules
//!
//! * **Wire**: magic `TRLK`, version `1`, type, payload length, FNV-1a 32
//!   checksum, payload. Inbound declared length is validated against
//!   [`Limits::max_frame_bytes`] before any payload buffer is allocated; bad
//!   magic/version/type, truncation, trailing bytes, bad checksum, invalid UTF-8
//!   and oversized strings/player lists are rejected. The wire types and
//!   functions below document the byte layout.
//! * **Sequences**: per session, the first accepted `seq` is `1`; later ones
//!   must satisfy `last_accepted < seq <= last_accepted + seq_window`. Gaps are
//!   allowed; zero, duplicate or older sequences are `StaleSequence`; too far
//!   ahead is `SequenceTooFarAhead`. A rejected input consumes no sequence, so
//!   the same `seq` can be retried; an accepted input is superseded by a newer
//!   one. There is no sequence replay buffer and no UDP retransmission: TCP
//!   delivers frames in order, and any dropped frame is superseded by the next
//!   intent. Velocity is clamped per axis to `max_speed_mm_s` and the clamp is
//!   reported in [`SubmitOutcome::Queued`] and `CommandAck::clamped`.
//! * **Ticks**: each `tick()` applies only the newest pending command per
//!   client (older ones are counted as superseded), in ascending client id
//!   order, at most `max_commands_per_tick` (the rest are dropped and lost, not
//!   deferred), writes velocity through `World::set_velocity`, applies the idle
//!   policy (default [`IdlePolicy::Zero`], which zeroes velocity to avoid a
//!   stuck key), then calls `World::tick(dt_ns)` once. Ticks are strictly
//!   server-monotonic and no client message can name a tick or a position.
//! * **Snapshots** are always full: every connected player in ascending client
//!   id order with body id, centre, velocity, `last_seq` and `connected`. On
//!   join (including reconnect) the server answers `Welcome` plus a full
//!   snapshot. [`Replica`] rejects wrong client/session, ticks before the
//!   welcome, duplicate or regressing snapshots, invalid/duplicate players and
//!   a roster missing its own client, keeping a bounded rolling history.
//! * **Acks**: `Ack { tick }` must not regress and must not exceed the newest
//!   tick for which the server built a snapshot for that client. Only the
//!   highest acked tick is stored per session (bounded ack tracking). A lost or
//!   delayed ack leaves it behind; the next full snapshot supersedes older
//!   ones, and the caller/transport owns any timeout policy because the
//!   authority has no clock.
//!
//! # Limits and security
//!
//! Every count is bounded by configuration: `max_clients`, pending commands per
//! client, commands per tick, speed cap, command frame bytes and snapshot frame
//! bytes ([`ServerConfig`] validation proves the worst-case snapshot fits). No
//! randomness, wall clock or floating point participates in the simulation. The
//! only inputs that reach the world are validated velocities for the session's
//! own body; there is no client message that writes a position, body id, tick
//! or other world state.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod authority;
mod ids;
mod replica;
mod tcp;
mod wire;

pub use authority::{
    AuthoritativeServer, ConfigError, IdlePolicy, LeaveInfo, ServerConfig, ServerError,
    SubmitOutcome, TickReport, DEFAULT_DT_NS, DEFAULT_MAX_CLIENTS, DEFAULT_MAX_COMMANDS_PER_TICK,
    DEFAULT_MAX_COMMAND_BYTES, DEFAULT_MAX_PENDING_PER_CLIENT, DEFAULT_MAX_SNAPSHOT_BYTES,
    DEFAULT_MAX_SPEED_MM_S, DEFAULT_SEQ_WINDOW,
};
pub use ids::{ClientId, SessionToken};
pub use replica::{Replica, ReplicaError, DEFAULT_REPLICA_HISTORY};
pub use tcp::{configure_tcp_stream, connect_tcp, frame_tcp, FrameChannel};
pub use wire::{
    decode, encode, read_frame, snapshot_frame_len, write_frame, Ack, Action, CommandAck, Hello,
    Input, Join, Leave, Limits, Message, PlayerSnapshot, Reject, RejectCode, Snapshot, Welcome,
    WireError, DEFAULT_MAX_FRAME_BYTES, DEFAULT_MAX_PLAYERS, HEADER_LEN, INPUT_FRAME_LEN, MAGIC,
    MAX_DETAIL_BYTES, MAX_NAME_BYTES, MIN_SNAPSHOT_FRAME_LEN, PLAYER_SNAPSHOT_BYTES,
    PROTOCOL_VERSION, TYPE_ACK, TYPE_COMMAND_ACK, TYPE_HELLO, TYPE_INPUT, TYPE_JOIN, TYPE_LEAVE,
    TYPE_REJECT, TYPE_SNAPSHOT, TYPE_WELCOME,
};
