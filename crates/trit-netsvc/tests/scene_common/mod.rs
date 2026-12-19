//! Shared helpers for the scene service integration tests: loopback PSK and
//! password `SecureServer` builders, runtime/entity builders, client
//! connect/pump helpers, and a raw scene protocol peer for crafting frames.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::thread;
use std::time::{Duration, Instant};

use trit_link::ServerConfig;
use trit_netcode::{decode_encoded, DecodedSnapshot, ReplicationSnapshot};
use trit_netsvc::{
    read_server_message, send_client_message, send_scene_bytes, ClientAuth, ClientMessage,
    ReplicationFilter, SceneCarrierReader, SceneClientConfig, SceneClientService,
    SceneInputHandler, SceneNetError, ScenePredictionConfig, SceneServerConfig, SceneServerService,
    SceneSessionToken, SceneWelcome, ServerMessage, MAX_SCENE_TICK_INTERVAL_NS,
};
use trit_scene::{ComponentValue, EntityId, Scene, Transform};
use trit_scene_runtime::SceneRuntime;
use trit_secure::{ClientCredentials, SecureConnection, SecureConnector, SecureServer};

use crate::common::*;

/// Default fixed simulation step used by scene tests (60 Hz, matching
/// `trit_netcode::DEFAULT_FIXED_DT_NS` and the scene server default).
pub const SCENE_DT_NS: u64 = 16_666_666;
/// Tick interval that suspends scheduled ticks while `poll` drives events;
/// ticks are then driven deterministically with `step_once`.
pub const MANUAL_SCENE_TICK_NS: u64 = MAX_SCENE_TICK_INTERVAL_NS;

/// Deterministic scene server config: leases as requested, no scheduled ticks.
pub fn scene_manual_config(lease_ticks: u64) -> SceneServerConfig {
    SceneServerConfig {
        lease_ticks,
        tick_interval_ns: MANUAL_SCENE_TICK_NS,
        ..SceneServerConfig::default()
    }
}

/// Deterministic scene server config with a replication filter.
pub fn scene_manual_config_with(
    lease_ticks: u64,
    replication: ReplicationFilter,
) -> SceneServerConfig {
    SceneServerConfig {
        lease_ticks,
        tick_interval_ns: MANUAL_SCENE_TICK_NS,
        replication,
        ..SceneServerConfig::default()
    }
}

/// Binds a PSK `SecureServer` on loopback with scene-carrier-compatible
/// limits (`ServerConfig::default().outbound_limits()`: 32 players, 16 KiB).
pub fn scene_psk_secure_server(id: &TestIdentity, entries: &[(&str, [u8; 32])]) -> SecureServer {
    SecureServer::bind_with_config(
        "127.0.0.1:0",
        server_identity(id),
        psk_store(entries),
        server_secure_config(&ServerConfig::default()),
    )
    .expect("bind scene psk server")
}

/// Binds a password `SecureServer` on loopback with scene-carrier-compatible
/// limits.
pub fn scene_password_secure_server(id: &TestIdentity, entries: &[(&str, &str)]) -> SecureServer {
    SecureServer::bind_password_with_config(
        "127.0.0.1:0",
        server_identity(id),
        password_store(entries),
        server_secure_config(&ServerConfig::default()),
    )
    .expect("bind scene password server")
}

/// Binds a PSK server and wraps it in a [`SceneServerService`].
pub fn start_scene_server_psk(
    id: &TestIdentity,
    entries: &[(&str, [u8; 32])],
    runtime: SceneRuntime,
    config: SceneServerConfig,
    handler: Box<dyn SceneInputHandler>,
) -> (SceneServerService, SocketAddr) {
    let secure = scene_psk_secure_server(id, entries);
    let addr = secure.local_addr().expect("local addr");
    let service = SceneServerService::new(secure, runtime, config, handler).expect("scene service");
    (service, addr)
}

/// Binds a password server and wraps it in a [`SceneServerService`].
pub fn start_scene_server_password(
    id: &TestIdentity,
    entries: &[(&str, &str)],
    runtime: SceneRuntime,
    config: SceneServerConfig,
    handler: Box<dyn SceneInputHandler>,
) -> (SceneServerService, SocketAddr) {
    let secure = scene_password_secure_server(id, entries);
    let addr = secure.local_addr().expect("local addr");
    let service = SceneServerService::new(secure, runtime, config, handler).expect("scene service");
    (service, addr)
}

/// Empty runtime with the given fixed step.
pub fn new_scene_runtime(dt_ns: u64) -> SceneRuntime {
    SceneRuntime::new(Scene::new(), dt_ns).expect("scene runtime")
}

/// Spawns an entity with a pure translation transform at `translation`.
pub fn spawn_entity(runtime: &mut SceneRuntime, translation: [i64; 3]) -> EntityId {
    let entity = runtime.scene_mut().spawn();
    runtime
        .scene_mut()
        .set_transform(entity, Transform::from_translation(translation))
        .expect("set transform");
    entity
}

/// Runtime with one entity at the origin (for kinematic tests).
pub fn kinematic_runtime(dt_ns: u64) -> (SceneRuntime, EntityId) {
    let mut runtime = new_scene_runtime(dt_ns);
    let entity = spawn_entity(&mut runtime, [0, 0, 0]);
    (runtime, entity)
}

/// Kinematic input payload `Map { "velocity_mm_s": Vec3i(velocity) }`.
pub fn kinematic_map(velocity: [i64; 3]) -> ComponentValue {
    let mut map = BTreeMap::new();
    map.insert("velocity_mm_s".to_owned(), ComponentValue::Vec3i(velocity));
    ComponentValue::Map(map)
}

/// Authoritative entity translation read from the runtime scene.
pub fn entity_translation(runtime: &SceneRuntime, entity: EntityId) -> [i64; 3] {
    runtime
        .scene()
        .transform(entity)
        .expect("entity transform")
        .translation_mm
}

/// Replicated entity translation in a snapshot (identity when no transform
/// component is stored).
pub fn replicated_translation(
    snapshot: &ReplicationSnapshot,
    entity: EntityId,
) -> Option<[i64; 3]> {
    let components = snapshot.get(entity)?;
    match components.get("transform") {
        None => Some([0, 0, 0]),
        Some(value) => Transform::from_component_value(value)
            .ok()
            .map(|transform| transform.translation_mm),
    }
}

/// Replicated component value of one entity.
pub fn replicated_component<'a>(
    snapshot: &'a ReplicationSnapshot,
    entity: EntityId,
    name: &str,
) -> Option<&'a ComponentValue> {
    snapshot.get(entity)?.get(name)
}

/// Scene client config with a short connect timeout and optional prediction.
pub fn scene_client_config(prediction: Option<ScenePredictionConfig>) -> SceneClientConfig {
    SceneClientConfig {
        connect_timeout: Duration::from_secs(3),
        prediction,
        ..SceneClientConfig::default()
    }
}

/// Connects a [`SceneClientService`] using the shared test connector.
pub fn connect_scene_client(
    id: &TestIdentity,
    addr: SocketAddr,
    join_name: &str,
    auth: ClientAuth,
    config: SceneClientConfig,
) -> Result<SceneClientService, SceneNetError> {
    SceneClientService::connect(connector_for(id), addr, join_name, auth, config)
}

/// Runs `work` on a scoped thread while pumping `server.poll` on this thread.
pub fn run_while_driving_scene_server<T: Send>(
    server: &mut SceneServerService,
    work: impl FnOnce() -> T + Send,
) -> T {
    thread::scope(|scope| {
        let handle = scope.spawn(work);
        while !handle.is_finished() {
            let _ = server.poll(Duration::from_millis(2));
        }
        handle.join().expect("driven scene worker thread panicked")
    })
}

/// Pumps the scene server until `condition` holds or [`WAIT`] elapses.
pub fn drive_scene_server_until(
    server: &mut SceneServerService,
    mut condition: impl FnMut(&SceneServerService) -> bool,
) -> bool {
    drive_until(|| {
        let _ = server.poll(Duration::from_millis(2));
        condition(server)
    })
}

/// Pumps both scene services once and reports whether `condition` holds.
pub fn pump_scene(
    server: &mut SceneServerService,
    client: &mut SceneClientService,
    mut condition: impl FnMut(&SceneServerService, &SceneClientService) -> bool,
) -> bool {
    let _ = server.poll(Duration::from_millis(2));
    let _ = client.poll(Duration::from_millis(10));
    condition(server, client)
}

/// Pumps both scene services until `condition` holds or [`WAIT`] elapses.
pub fn pump_scene_until(
    server: &mut SceneServerService,
    client: &mut SceneClientService,
    condition: impl FnMut(&SceneServerService, &SceneClientService) -> bool,
) -> bool {
    let mut condition = condition;
    drive_until(|| pump_scene(server, client, &mut condition))
}

/// Serves a fresh `Vec<u8>` frame for the raw peer helper.
pub fn decode_snapshot(snapshot: &trit_netsvc::SceneSnapshot) -> DecodedSnapshot {
    decode_encoded(&snapshot.encoded).expect("decode snapshot payload")
}

/// Raw scene protocol peer driving frames through the public protocol helpers.
pub struct RawScenePeer {
    pub connection: SecureConnection,
    pub reader: SceneCarrierReader,
}

impl RawScenePeer {
    /// Authenticates a raw connection (PSK or password).
    pub fn connect(id: &TestIdentity, addr: SocketAddr, auth: ClientAuth) -> Self {
        let connector: SecureConnector = connector_for(id);
        let credentials = match &auth {
            ClientAuth::Psk(inner) => ClientCredentials::Psk(inner),
            ClientAuth::Password(inner) => ClientCredentials::Password(inner),
        };
        let connection = connector
            .connect_with(addr, "localhost", credentials, Duration::from_secs(3))
            .expect("raw scene connect");
        Self {
            connection,
            reader: SceneCarrierReader::new(),
        }
    }

    /// Sends one client message with a wire session token.
    pub fn send(&mut self, message: &ClientMessage, session: SceneSessionToken) {
        send_client_message(&mut self.connection, message, session).expect("send scene message");
    }

    /// Sends raw scene frame bytes (for malformed/crafted frames).
    pub fn send_raw(&mut self, frame: &[u8]) {
        send_scene_bytes(&mut self.connection, frame).expect("send raw scene frame");
    }

    /// Receives one server message, retrying on socket timeouts until [`WAIT`].
    pub fn recv(&mut self) -> ServerMessage {
        let deadline = Instant::now() + WAIT;
        loop {
            match read_server_message(&mut self.reader, &mut self.connection) {
                Ok(Some(message)) => return message,
                Ok(None) => panic!("raw scene connection closed before a message arrived"),
                Err(SceneNetError::Timeout) => {
                    if Instant::now() >= deadline {
                        panic!("raw scene connection timed out waiting for a message");
                    }
                }
                Err(error) => panic!("raw scene connection failed: {error}"),
            }
        }
    }

    /// Sends `Join` and returns the `Welcome` plus the decoded full join
    /// snapshot.
    pub fn join(&mut self, name: &str) -> (SceneWelcome, ReplicationSnapshot) {
        self.send(
            &ClientMessage::Join {
                name: name.to_owned(),
            },
            SceneSessionToken::NONE,
        );
        let welcome = match self.recv() {
            ServerMessage::Welcome(welcome) => welcome,
            other => panic!("expected Welcome, got {other:?}"),
        };
        let snapshot_message = match self.recv() {
            ServerMessage::Snapshot(snapshot) => snapshot,
            other => panic!("expected join Snapshot, got {other:?}"),
        };
        let decoded = match decode_snapshot(&snapshot_message) {
            DecodedSnapshot::Full(full) => full,
            other => panic!("expected a full join snapshot, got {other:?}"),
        };
        assert_eq!(decoded.tick, snapshot_message.tick);
        (welcome, decoded)
    }

    /// Whether the server closed this raw connection (clean EOF or error, not
    /// a read timeout).
    pub fn connection_ended(&mut self) -> bool {
        let deadline = Instant::now() + WAIT;
        loop {
            match read_server_message(&mut self.reader, &mut self.connection) {
                Ok(Some(_)) => return false,
                Ok(None) => return true,
                Err(SceneNetError::Timeout) => {
                    if Instant::now() >= deadline {
                        return false;
                    }
                }
                Err(_) => return true,
            }
        }
    }
}

/// Adds four 4096-byte text components to `entity` so full snapshots are large
/// enough to back up a non-reading peer's socket buffers quickly.
pub fn attach_large_blob(runtime: &mut SceneRuntime, entity: EntityId) {
    let blob = ComponentValue::Text("x".repeat(4096));
    for name in ["blob_a", "blob_b", "blob_c", "blob_d"] {
        runtime
            .scene_mut()
            .set_component(entity, name, blob.clone())
            .expect("set blob component");
    }
}
