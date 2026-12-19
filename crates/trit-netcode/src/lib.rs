#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! **Generic delta snapshots and generic entity prediction/rollback.**
//!
//! This crate is the first part of the netcode layer: authoritative state
//! replication built on [`trit_scene`] entities and component values, plus a
//! transport-agnostic rollback predictor for client-side entities. It performs
//! no I/O and owns no sockets or timers; reliable UDP transport is a separate
//! layer.
//!
//! # Snapshots and deltas
//!
//! * [`ReplicationSnapshot`] maps [`trit_scene::EntityId`]s to component maps
//!   for one tick. Limits: [`MAX_SNAPSHOT_ENTITIES`] entities,
//!   [`MAX_COMPONENTS_PER_ENTITY`] components per entity and
//!   [`MAX_SNAPSHOT_BYTES`] encoded bytes.
//! * [`compute_delta`] classifies each entity's changes into [`EntityDelta`]
//!   buckets (`added`, `modified`, `removed_components`) and lists removed
//!   entities in [`SnapshotDelta::removed_entities`]. Unchanged existing
//!   entities are omitted.
//! * [`SnapshotDelta::apply`] requires the exact base tick
//!   ([`NetcodeError::BaseMismatch`] otherwise) and reconstructs the current
//!   snapshot, rejecting inconsistent deltas.
//! * [`encode_full`] / [`encode_delta`] produce canonical, deterministic bytes
//!   with magic `TRITNCD1`; [`decode_full`] / [`decode_delta`] /
//!   [`decode_encoded`] strictly validate and reject malformed input.
//!   [`EncodedSnapshot`] carries the bytes with their kind, base tick and tick,
//!   and [`SnapshotHistory::encode_for`] picks a delta when the client's
//!   acknowledged baseline is still retained, falling back to a full snapshot.
//!
//! The exact wire format is documented at the top of `src/codec.rs`: magic
//! `TRITNCD1`, a kind tag (`0` full, `1` delta), a version byte (`1`), then
//! canonical varint/zigzag-encoded fields and tagged component values.
//!
//! # Prediction and rollback
//!
//! [`Predictable`] is implemented by any `Clone + PartialEq` state advanced by
//! an input for a fixed step. [`RollbackPredictor`] predicts locally, keeps a
//! bounded pending queue of inputs, and on [`RollbackPredictor::on_authoritative`]
//! drops acknowledged inputs and replays the rest from the authoritative
//! baseline, reporting whether a misprediction occurred. Every failing call is
//! atomic. [`EntityKinematicState`] and [`EntityMoveInput`] provide integer
//! millimetre kinematics with exact half-away-from-zero rounding, and
//! [`EntityKinematicPredictor`] specialises the predictor for them.

mod codec;
mod error;
pub mod reliable;
mod reliable_packet;
mod rollback;
mod snapshot;

pub use codec::{
    decode_delta, decode_encoded, decode_full, encode_delta, encode_full, DecodedSnapshot,
    EncodedSnapshot, SnapshotHistory, SnapshotKind, DEFAULT_HISTORY_CAPACITY, FORMAT_VERSION,
    MAGIC, MAX_HISTORY_CAPACITY,
};
pub use error::NetcodeError;
pub use reliable::{
    decode_packet, encode_packet, MessageId, PacketKind, ReliableConfig, ReliableConnection,
    ReliableError, ReliablePacket, ReliableStats, DEFAULT_INITIAL_CWND_PACKETS,
    DEFAULT_MAX_CWND_PACKETS, DEFAULT_MAX_DATAGRAM_BYTES, DEFAULT_MAX_MESSAGE_BYTES,
    DEFAULT_MAX_RETRANSMITS, DEFAULT_MAX_SEND_QUEUE_BYTES, DEFAULT_MIN_CWND_PACKETS,
    DEFAULT_RECEIVE_WINDOW_PACKETS, DEFAULT_RTO_INITIAL_NS, DEFAULT_RTO_MAX_NS, DEFAULT_RTO_MIN_NS,
    DEFAULT_SEND_WINDOW_PACKETS, MAGIC as RELIABLE_MAGIC, MAX_DATAGRAM_BYTES,
    MAX_MESSAGE_BYTES_LIMIT, MIN_DATAGRAM_BYTES, PACKET_HEADER_LEN,
    PACKET_VERSION as RELIABLE_PACKET_VERSION,
};
pub use rollback::{
    EntityKinematicPredictor, EntityKinematicState, EntityMoveInput, Predictable, RollbackConfig,
    RollbackError, RollbackPredictor, RollbackReport, DEFAULT_FIXED_DT_NS, DEFAULT_MAX_PENDING,
    MAX_FIXED_DT_NS, MAX_PENDING_INPUTS,
};
pub use snapshot::{
    compute_delta, EntityDelta, ReplicationSnapshot, SnapshotDelta, MAX_COMPONENTS_PER_ENTITY,
    MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_ENTITIES,
};
