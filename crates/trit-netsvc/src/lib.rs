//! **L3 · netsvc** — runnable authoritative server/client service loops over
//! `trit-link`, `trit-secure`, `trit-predict` and `trit-nat`, with session
//! leases and reconnect, plus a generic `SceneRuntime` scene service over the
//! same TLS transport with delta snapshots and generic entity prediction.
//!
//! This crate is the assembly layer: it wires the blocking TLS transport of
//! `trit-secure`, the authoritative simulation and snapshots of `trit-link`,
//! the client-side prediction and reconciliation of `trit-predict` and the
//! UDP hole-punching/relay helper of `trit-nat` into real, testable service
//! loops, and it adds a parallel, independent scene service built on
//! `trit-scene`, `trit-scene-runtime` and `trit-netcode` (delta snapshots and
//! rollback prediction). It adds nothing to the simulation itself and owns no
//! rendering or frame-loop concepts.
//!
//! # Pieces
//!
//! * [`ServerService`] — accepts real TCP/TLS connections through a caller
//!   configured [`trit_secure::SecureServer`] (PSK, password or mutual TLS),
//!   drives one [`trit_link::AuthoritativeServer`], runs the link protocol
//!   (`Hello`, `Join`, `Input`, `Ack`, `Leave`), broadcasts full snapshots
//!   after every tick, applies per-connection backpressure, and implements
//!   session **leases** ([`LeaseRecord`]) so a client whose transport dropped
//!   can reconnect within a tick budget and resume the same client id, session
//!   token, body and display name. See [`server`] for the threading model.
//! * [`ClientService`] — connects and authenticates over TCP/TLS, joins, keeps
//!   a [`trit_link::Replica`] and a [`trit_predict::Predictor`] in sync with
//!   snapshots, sends predicted inputs, acks snapshots, and reconnects on
//!   demand (or automatically within a bounded budget). See [`client`].
//! * [`SceneServerService`] — the generic scene service: accepts the same
//!   authenticated TCP/TLS connections, drives a caller-owned
//!   [`trit_scene_runtime::SceneRuntime`] on the caller's thread, speaks the
//!   independent `TRSC` scene protocol ([`scene_wire`]) carried in neutral
//!   envelopes over `trit-secure` ([`scene_protocol`]), filters scene
//!   components ([`ReplicationFilter`]), broadcasts `TRITNCD1` full/delta
//!   snapshots from a bounded history, applies per-connection backpressure and
//!   implements leases ([`SceneLeaseRecord`]) keyed by the authenticated
//!   identity. See [`scene_server`].
//! * [`SceneClientService`] — connects, authenticates and joins the scene
//!   service, decodes and applies full/delta snapshots (re-requesting a full
//!   snapshot when a delta baseline is missing), sends generic inputs or
//!   predicted kinematic inputs and reconciles a
//!   `RollbackPredictor<EntityKinematicState>` ([`ScenePredictionConfig`]).
//!   See [`scene_client`].
//! * [`KinematicInputHandler`], [`ResourceInputHandler`] and
//!   [`SceneInputHandler`] — server-side input handlers; [`scene_kinematic`]
//!   defines the shared integer kinematic payload and integration used by both
//!   the server handler and client prediction.
//! * [`SceneNetError`] — one error type for every fallible scene service entry
//!   point.
//! * [`NatUdpConfig`], [`NatUdpSession`], [`UdpChannel`],
//!   [`establish_udp_channel`] — a UDP data-channel helper on top of
//!   `trit-nat::PunchFallback` that tries direct punching first and falls back
//!   to the application-level relay. See [`nat`].
//! * [`NetServiceError`] — one error type for every fallible link service
//!   entry point.
//!
//! # Scene service protocol at a glance
//!
//! The scene protocol is **independent of the old `trit-link` wire format**:
//! every scene frame has magic `TRSC`, a version byte, a kind byte, a bounded
//! payload length and a checksum ([`scene_wire`]). `trit-secure` only moves
//! `trit-link` messages, so scene frames are carried as opaque bytes inside
//! neutral `trit-link` `Snapshot` envelope messages with a 9-byte chunk header
//! and offset-based reassembly ([`scene_protocol`]); the envelope is not a
//! link snapshot and has no link semantics.
//!
//! Client to server: `Join { name }` (display name only; the lease/reconnect
//! key is the authenticated `peer_identity`), `Input { seq, payload }` (the
//! payload is a validated [`trit_scene::ComponentValue`]), `Ack { tick }`,
//! `RequestFull` and `Leave`. Server to client: `Welcome { client_id,
//! session, resumed, tick }`, `Snapshot { tick, acked_input_seq, encoded }`,
//! `CommandAck { seq, accepted, error }` and `Reject { seq, code, message }`.
//! Post-join client frames carry the connection's session token on the wire;
//! inputs, acks, full requests and leaves from unjoined connections or with a
//! mismatching token are refused with `UnexpectedMessage` / `BadSession` and
//! never reach the authoritative layer.
//!
//! # Scene service ticks, replication and prediction
//!
//! * The service drives the runtime on the caller's thread: `step_once`
//!   pumps all queued events and performs exactly one `SceneRuntime::step`;
//!   `poll` performs scheduled ticks; `run` loops until a shutdown flag is
//!   set. A failed runtime step (schedule/system error with rollback) is
//!   recorded in `tick_failures` / `errors` and `last_error`, skips that
//!   tick's replication and does not crash the loop.
//! * After each successful step the [`ReplicationFilter`] builds a
//!   `ReplicationSnapshot` from `runtime.scene()` (entities ascending,
//!   components ascending, entities with empty filtered maps kept). The
//!   snapshot is pushed into a bounded `SnapshotHistory`; every online client
//!   gets `SnapshotHistory::encode_for` against its acknowledged tick, so
//!   clients with a retained baseline receive deltas and otherwise full
//!   snapshots. A full outbox closes only that connection (lease policy).
//! * `Join` / resumed `Join` send `Welcome` plus an immediate full snapshot.
//!   Leases are keyed by the secure identity; the same identity may reconnect
//!   within `lease_ticks` and resumes the same client id, session token,
//!   display name, `last_input_seq` and `acked_tick` (with snapshots forced
//!   full until the next valid ack); a different identity with the same
//!   display name gets a fresh session.
//! * Input handling: `seq` must be strictly greater than `last_input_seq`
//!   (gaps allowed; duplicate/older/zero sequences are refused with
//!   `StaleSequence`). The input handler runs once per accepted sequence
//!   between ticks; on success `last_input_seq` advances and `CommandAck
//!   { accepted: true }` is sent; on handler error the sequence does not
//!   advance and `CommandAck { accepted: false, error }` is sent.
//! * Prediction: [`ScenePredictionConfig`] selects one entity; the client
//!   initializes a `RollbackPredictor<EntityKinematicState>` from the first
//!   snapshot containing it, [`SceneClientService::predict_velocity`] advances
//!   it locally and sends the kinematic input, and each applied snapshot
//!   reconciles it via `on_authoritative(acked_input_seq, tick, baseline)`
//!   (replaying unacknowledged inputs from the authoritative state). The
//!   server-side [`KinematicInputHandler`] integrates with the exact same
//!   `EntityKinematicState::advance` fixed-step rounding, so identical inputs
//!   produce identical positions.
//!
//! # Quick start
//!
//! Server side (the caller binds and configures the `SecureServer` with its
//! identity, auth store, limits and timeouts):
//!
//! ```no_run
//! use std::sync::atomic::AtomicBool;
//! use std::time::Duration;
//! use trit_link::{ServerConfig, DEFAULT_DT_NS};
//! use trit_netsvc::{ServerService, ServerServiceConfig};
//! # fn demo(secure: trit_secure::SecureServer) -> Result<(), trit_netsvc::NetServiceError> {
//! let server_config = ServerConfig::default();
//! let service_config = ServerServiceConfig {
//!     lease_ticks: 300,
//!     tick_interval: Duration::from_nanos(DEFAULT_DT_NS),
//!     ..ServerServiceConfig::default()
//! };
//! let mut service = ServerService::new(secure, server_config, service_config)?;
//! let shutdown = AtomicBool::new(false);
//! // Drives ticks, IO, lease expiry and snapshot broadcast until shutdown.
//! let stats = service.run(&shutdown)?;
//! # let _ = stats;
//! # Ok(())
//! # }
//! ```
//!
//! Client side:
//!
//! ```no_run
//! use std::net::SocketAddr;
//! use trit_netsvc::{ClientAuth, ClientService, ClientServiceConfig};
//! use trit_secure::{AuthCredentials, SecureConnector};
//! # fn demo(
//! #     connector: SecureConnector,
//! #     addr: SocketAddr,
//! #     secret: [u8; 32],
//! # ) -> Result<(), trit_netsvc::NetServiceError> {
//! let credentials = ClientAuth::Psk(AuthCredentials::new("alice", secret).unwrap());
//! let mut client = ClientService::connect(
//!     connector,
//!     addr,
//!     "alice",
//!     credentials,
//!     ClientServiceConfig::default(),
//! )?;
//! client.poll(std::time::Duration::from_millis(20))?;
//! let input = client.send_input([600, 0, 0])?;
//! # let _ = input;
//! # Ok(())
//! # }
//! ```
//!
//! # What this crate does not do
//!
//! * It does not implement TLS, authentication, rate limiting, the simulation,
//!   prediction, punching or relaying; those stay in the lower crates and are
//!   used through their public APIs only.
//! * It does not persist leases or sessions across restarts, transfer sessions
//!   between servers, or run an async runtime.
//! * The UDP channel helper is plaintext and unauthenticated beyond the
//!   128-bit capability token; it is a companion data path, not a replacement
//!   for the TLS service loop, and sensitive datagrams must be protected by
//!   an upper layer.
//! * `ServerService` and `SceneServerService` need background threads because
//!   `trit-secure` is a blocking transport; per-connection responsiveness is
//!   bounded by the `SecureConfig::io_timeout` the caller configured on the
//!   `SecureServer` and `SecureConnector` (see [`server`], [`client`],
//!   [`scene_server`] and [`scene_client`]).
//! * The scene protocol is unrelated to the link protocol: a scene peer must
//!   not be driven with link `Message`s and vice versa (a wrong-direction
//!   frame is a protocol error that closes the connection).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod client;
mod error;
mod lease;
pub mod nat;
pub mod scene_aoi;
pub mod scene_bandwidth;
pub mod scene_client;
pub mod scene_command;
mod scene_error;
pub mod scene_kinematic;
pub mod scene_protocol;
pub mod scene_replication;
pub mod scene_server;
pub mod scene_udp;
pub mod scene_validator;
pub mod scene_wire;
pub mod server;

pub use client::{
    AutoReconnectConfig, ClientAuth, ClientReport, ClientService, ClientServiceConfig, ClientState,
    DisconnectInfo, ReconnectReport, DEFAULT_CONNECT_TIMEOUT, MAX_FRAMES_PER_POLL,
};
pub use error::NetServiceError;
pub use lease::LeaseRecord;
pub use nat::{
    establish_udp_channel, NatUdpConfig, NatUdpSession, UdpChannel, UdpMode,
    DEFAULT_ATTEMPT_TIMEOUT, UDP_CHANNEL_MAX_DATAGRAM,
};
pub use scene_aoi::{
    SceneAoiConfig, DEFAULT_AOI_FOCUS_COMPONENT, DEFAULT_AOI_HYSTERESIS_MM,
    DEFAULT_AOI_MAX_ENTITIES, DEFAULT_AOI_RADIUS_MM,
};
pub use scene_bandwidth::SceneBandwidthBudget;
pub use scene_client::{
    SceneClientConfig, SceneClientReport, SceneClientService, ScenePredictionConfig,
    SceneReconnectReport,
};
pub use scene_command::{
    decode_component_command, encode_component_command, SceneCommandInputHandler,
    SceneComponentCommand, SceneComponentPredictionConfig, SceneComponentState,
};
pub use scene_error::SceneNetError;
pub use scene_kinematic::{
    build_kinematic_payload, parse_kinematic_velocity, validate_kinematic_velocity,
    KinematicInputHandler, KINEMATIC_MAX_SPEED_MM_S, KINEMATIC_VELOCITY_KEY,
};
pub use scene_protocol::{
    read_client_message, read_server_message, send_client_message, send_scene_bytes,
    send_server_message, validate_scene_secure_limits, SceneCarrierReader,
    SCENE_CARRIER_DATA_BYTES, SCENE_CARRIER_FRAME_BYTES, SCENE_CARRIER_HEADER_BYTES,
    SCENE_CARRIER_PLAYERS, SCENE_CARRIER_PLAYER_BYTES, SCENE_CARRIER_TAG,
};
pub use scene_replication::{
    ReplicationFilter, MAX_REPLICATION_FILTER_BYTES, MAX_REPLICATION_FILTER_NAMES,
};
pub use scene_server::{
    ResourceInputHandler, SceneClientInfo, SceneInputHandler, SceneLeaseRecord, SceneServerConfig,
    SceneServerService, SceneServiceReport, SceneServiceStats, DEFAULT_SCENE_HISTORY_CAPACITY,
    DEFAULT_SCENE_LEASE_TICKS, DEFAULT_SCENE_MAX_CLIENTS, DEFAULT_SCENE_MAX_CONNECTIONS,
    DEFAULT_SCENE_OUTBOX_CAPACITY, DEFAULT_SCENE_TICK_INTERVAL_NS, MAX_SCENE_TICK_INTERVAL_NS,
};
pub use scene_udp::{
    SceneUdpClientConfig, SceneUdpServerConfig, SceneUdpServerNatConfig, SceneUdpStats,
    DEFAULT_UDP_HANDSHAKE_TIMEOUT, SCENE_UDP_HELLO_BYTES, SCENE_UDP_HELLO_MAGIC,
    UDP_RELAY_MAX_PAYLOAD,
};
pub use scene_validator::{
    InputRateValidator, SceneInputValidator, ValidatorChain, VelocityLimitValidator,
};
pub use scene_wire::{
    decode_client_message, decode_server_message, encode_client_message, encode_raw_frame,
    encode_server_message, ClientMessage, SceneClientId, SceneCommandAck, SceneRejectCode,
    SceneRejection, SceneSessionToken, SceneSnapshot, SceneWelcome, SceneWireError, ServerMessage,
    KIND_ACK, KIND_COMMAND_ACK, KIND_INPUT, KIND_JOIN, KIND_JOIN_RESUME, KIND_LEAVE, KIND_REJECT,
    KIND_REQUEST_FULL, KIND_SERVER_UDP_DISABLE, KIND_SNAPSHOT, KIND_UDP_ACCEPT, KIND_UDP_DISABLE,
    KIND_UDP_OFFER, KIND_WELCOME, MAX_SCENE_FRAME_BYTES, MAX_SCENE_NAME_BYTES,
    MAX_SCENE_TEXT_BYTES, SCENE_HEADER_LEN, SCENE_MAGIC, SCENE_PROTOCOL_VERSION,
};
pub use server::{
    ClientInfo, ServerService, ServerServiceConfig, ServiceReport, ServiceStats,
    DEFAULT_LEASE_TICKS, DEFAULT_MAX_CONNECTIONS, DEFAULT_OUTBOX_CAPACITY, DEFAULT_TICK_INTERVAL,
};
