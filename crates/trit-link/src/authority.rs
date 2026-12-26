//! Server-authoritative sessions, commands, ticks and full snapshots.
//!
//! [`AuthoritativeServer`] owns the [`World`] and is the only thing allowed to
//! change it. Clients never send positions, body ids or authoritative ticks:
//! an [`Input`] carries a velocity intent, a sequence number and an optional
//! non-movement [`Action`]. The server validates client, session and sequence,
//! clamps velocity to the configured cap, queues the command in a bounded
//! per-client pending queue and applies at most the latest legal command per
//! client per tick, in ascending client id order, before calling
//! [`World::tick`] once with the configured fixed `dt_ns`.
//!
//! # Tick driving and rules
//!
//! The crate has no background thread, timer or async runtime. The caller owns
//! the server and drives it:
//!
//! 1. Feed decoded client messages through [`AuthoritativeServer::handle_message`]
//!    (or the individual `join`, `submit_command`, `ack_snapshot`, `leave`
//!    methods) and send the returned messages back.
//! 2. Call [`AuthoritativeServer::tick`] once per fixed step. It drains each
//!    session's pending queue, applies the latest legal command per client
//!    (up to `max_commands_per_tick`, ascending client id order), sets every
//!    other connected body's velocity according to [`IdlePolicy`], then ticks
//!    the world exactly once. The returned [`TickReport`] carries one
//!    [`CommandAck`] per applied command with its `processed_seq`.
//! 3. Call [`AuthoritativeServer::snapshots`] (or `snapshot_for`) to build full
//!    snapshots and send them. A snapshot is read from the live world bodies
//!    after the tick, so `tick`, player states and `last_seq` always agree.
//! 4. On EOF, timeout or `Leave`, call [`AuthoritativeServer::leave`] (the
//!    `Leave` message and `Input` with [`Action::Disconnect`] do it for you) so
//!    the session is removed and the body is despawned.
//!
//! Sequence window: the first accepted `seq` for a session is `1`; every later
//! `seq` must satisfy `last_accepted < seq <= last_accepted + seq_window`.
//! Gaps are allowed on purpose (inputs are replaceable intents, not a byte
//! stream), so retransmission is simple: a rejected input did not consume its
//! sequence and may be retried with the same `seq`; an accepted input is only
//! superseded by a newer `seq`. Duplicate or older sequences are rejected as
//! stale. There is no per-sequence replay buffer and no UDP retransmission
//! layer: TCP already delivers frames in order, and if an application drops a
//! frame the next input supersedes it.
//!
//! Late commands: commands accepted between two ticks wait in the bounded
//! pending queue. At the tick boundary only the newest queued command per client
//! is considered; older queued commands are counted in
//! [`TickReport::superseded_commands`] and never applied. If the per-tick
//! budget is exhausted, the remaining commands (higher client ids first, since
//! ordering is ascending) are counted in [`TickReport::dropped_commands`] and
//! are lost; their sequences never become `processed_seq`, and those bodies
//! follow the idle policy for that tick. A dropped command does not linger into
//! the next tick. With the default [`IdlePolicy::Zero`], a client with no
//! applied command this tick has its velocity zeroed before the world ticks, so
//! a key that stops sending input does not stick.
//!
//! Acks: an [`Ack`] may only name a tick for which the server has built a
//! snapshot for that client and which is not lower than the previously acked
//! tick. Re-acking the same tick is idempotent; a lower tick is
//! `AckRegressed`, a higher tick than the newest snapshot built for the client
//! is `AckFuture`. The server keeps only two bounded values per session (the
//! highest tick acked and the highest tick for which a snapshot was built); it
//! keeps no snapshot history or per-tick ack map. Because the authority has no
//! clock, ack or snapshot timeouts are the caller's responsibility; under TCP a
//! slow or lost ack simply leaves `acked_tick` behind, and the next full
//! snapshot supersedes the previous one without any delta repair.
//!
//! Determinism: no randomness, wall clock or floating point takes part in the
//! simulation. Ticks, id and token allocation and snapshot sequences are
//! strictly increasing integers owned by the server; a client cannot name an
//! authoritative tick.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use trit_kernel::ZoneId;
use trit_world::{Aabb, World, WorldStats};

use crate::ids::{ClientId, SessionToken};
use crate::wire::{
    snapshot_frame_len, Ack, Action, CommandAck, Hello, Input, Join, Limits, Message,
    PlayerSnapshot, Reject, RejectCode, Snapshot, Welcome, INPUT_FRAME_LEN, MAX_DETAIL_BYTES,
    MAX_NAME_BYTES,
};

mod config;
mod server;
mod types;

pub use self::config::{
    ConfigError, IdlePolicy, ServerConfig, DEFAULT_DT_NS, DEFAULT_MAX_CLIENTS,
    DEFAULT_MAX_COMMANDS_PER_TICK, DEFAULT_MAX_COMMAND_BYTES, DEFAULT_MAX_PENDING_PER_CLIENT,
    DEFAULT_MAX_SNAPSHOT_BYTES, DEFAULT_MAX_SPEED_MM_S, DEFAULT_SEQ_WINDOW,
};
pub use self::server::AuthoritativeServer;
use self::types::*;
pub use self::types::{LeaveInfo, ServerError, SubmitOutcome, TickReport};
