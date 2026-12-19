//! Shared helpers for the `trit-netsvc` integration tests: real loopback TCP,
//! rcgen self-signed certificates, short secure timeouts so the blocking
//! service loops react quickly, and drive helpers that pump the server while a
//! client thread is blocked in connect/reconnect/poll.

#![allow(dead_code)]

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::thread;
use std::time::{Duration, Instant};

use rcgen::{generate_simple_self_signed, CertifiedKey};
use trit_link::{Message, ServerConfig, MAX_NAME_BYTES};
use trit_netsvc::{
    ClientAuth, ClientService, ClientServiceConfig, NetServiceError, ServerService,
    ServerServiceConfig,
};
use trit_secure::{
    AuthCredentials, AuthStore, PasswordCredentials, PasswordHasherConfig, PasswordPolicy,
    PasswordStore, RateLimitConfig, SecureConfig, SecureConnection, SecureConnector, SecureError,
    SecureServer, ServerIdentity, AUTH_SECRET_LEN, MAX_AUTH_FRAME_BYTES,
};

/// PSK secret of the test user `alice`.
pub const SECRET_A: [u8; AUTH_SECRET_LEN] = [0xA1; AUTH_SECRET_LEN];
/// PSK secret of the test user `bob` / `mallory`.
pub const SECRET_B: [u8; AUTH_SECRET_LEN] = [0xB2; AUTH_SECRET_LEN];
/// A PSK secret no test user has.
pub const SECRET_WRONG: [u8; AUTH_SECRET_LEN] = [0xEE; AUTH_SECRET_LEN];

/// Password of the test user `alice`.
pub const PASSWORD_A: &str = "correct horse battery";
/// Password of the test user `bob`.
pub const PASSWORD_B: &str = "battery staple menu";
/// A password no test user has.
pub const PASSWORD_WRONG: &str = "wrong horse battery";

/// Steady-state socket timeout (and therefore service-loop polling granularity)
/// for both test servers and test connectors.
pub const IO_TIMEOUT: Duration = Duration::from_millis(12);
/// Upper bound for waiting on any driven condition.
pub const WAIT: Duration = Duration::from_secs(8);

/// Self-signed server certificate valid for `localhost`, used as its own trust
/// root by the test connector.
pub struct TestIdentity {
    pub cert_pem: String,
    pub key_pem: String,
}

pub fn test_identity() -> TestIdentity {
    let CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["localhost".to_owned()]).expect("generate certificate");
    TestIdentity {
        cert_pem: cert.pem(),
        key_pem: key_pair.serialize_pem(),
    }
}

pub fn server_identity(id: &TestIdentity) -> ServerIdentity {
    ServerIdentity::from_pem(&id.cert_pem, &id.key_pem).expect("valid server identity")
}

/// Lenient failure threshold so tests that deliberately produce several
/// authentication failures from loopback never trip the per-IP lockout.
pub fn lenient_rate_limit() -> RateLimitConfig {
    RateLimitConfig {
        max_failures: 10_000,
        window: Duration::from_secs(60),
        base_backoff: Duration::from_millis(20),
        max_backoff: Duration::from_millis(50),
        max_entries: 4096,
    }
}

/// Secure config for a test server: short steady-state timeout, snapshot-sized
/// link limits and a lenient rate limiter.
pub fn server_secure_config(server: &ServerConfig) -> SecureConfig {
    SecureConfig {
        handshake_timeout: Duration::from_secs(3),
        io_timeout: IO_TIMEOUT,
        max_auth_frame_bytes: MAX_AUTH_FRAME_BYTES,
        limits: server.outbound_limits(),
        rate_limit: lenient_rate_limit(),
    }
}

/// Secure config for a test connector: short steady-state timeout and
/// snapshot-sized link limits.
pub fn connector_secure_config(server: &ServerConfig) -> SecureConfig {
    SecureConfig {
        handshake_timeout: Duration::from_secs(3),
        io_timeout: IO_TIMEOUT,
        max_auth_frame_bytes: MAX_AUTH_FRAME_BYTES,
        limits: server.outbound_limits(),
        rate_limit: RateLimitConfig::default(),
    }
}

pub fn connector_for(id: &TestIdentity) -> SecureConnector {
    SecureConnector::new_with_config(
        &id.cert_pem,
        connector_secure_config(&ServerConfig::default()),
    )
    .expect("build connector")
}

pub fn psk_store(entries: &[(&str, [u8; AUTH_SECRET_LEN])]) -> AuthStore {
    let mut store = AuthStore::new();
    for (name, secret) in entries {
        store.insert(name, *secret).expect("insert psk user");
    }
    store
}

/// Low-cost Argon2id policy for tests only (production default is 19 MiB and
/// two passes).
pub fn password_store(entries: &[(&str, &str)]) -> PasswordStore {
    let policy = PasswordPolicy {
        min_bytes: 8,
        max_bytes: 128,
        hasher: PasswordHasherConfig::new(8, 1, 1),
    };
    let mut store = PasswordStore::with_policy(policy).expect("password store");
    for (name, password) in entries {
        store.set_password(name, password).expect("set password");
    }
    store
}

pub fn psk_auth(name: &str, secret: [u8; AUTH_SECRET_LEN]) -> ClientAuth {
    ClientAuth::Psk(AuthCredentials::new(name, secret).expect("valid psk credentials"))
}

pub fn password_auth(name: &str, password: &str) -> ClientAuth {
    ClientAuth::Password(
        PasswordCredentials::new(name, password).expect("valid password credentials"),
    )
}

/// Service config for deterministic tests: leases as requested, but no
/// automatic tick schedule (ticks are driven with `step_once`).
pub fn manual_service_config(lease_ticks: u64) -> ServerServiceConfig {
    ServerServiceConfig {
        lease_ticks,
        tick_interval: Duration::from_secs(3600),
        ..ServerServiceConfig::default()
    }
}

/// Server config with distinct spawn positions (client `n` at
/// `[(n - 1) * 1000, 0, 0]`) and the default 60 Hz step.
pub fn test_server_config() -> ServerConfig {
    ServerConfig {
        spawn_center_mm: [0, 0, 0],
        spawn_spacing_mm: 1_000,
        ..ServerConfig::default()
    }
}

/// Bind a PSK `SecureServer` on loopback and wrap it in a `ServerService`.
pub fn start_psk_server(
    id: &TestIdentity,
    store: AuthStore,
    server_config: ServerConfig,
    service_config: ServerServiceConfig,
) -> (ServerService, SocketAddr) {
    let secure = SecureServer::bind_with_config(
        "127.0.0.1:0",
        server_identity(id),
        store,
        server_secure_config(&server_config),
    )
    .expect("bind secure server");
    let addr = secure.local_addr().expect("local addr");
    let service = ServerService::new(secure, server_config, service_config).expect("service");
    (service, addr)
}

/// Bind a password `SecureServer` on loopback and wrap it in a
/// `ServerService`.
pub fn start_password_server(
    id: &TestIdentity,
    store: PasswordStore,
    server_config: ServerConfig,
    service_config: ServerServiceConfig,
) -> (ServerService, SocketAddr) {
    let secure = SecureServer::bind_password_with_config(
        "127.0.0.1:0",
        server_identity(id),
        store,
        server_secure_config(&server_config),
    )
    .expect("bind secure password server");
    let addr = secure.local_addr().expect("local addr");
    let service = ServerService::new(secure, server_config, service_config).expect("service");
    (service, addr)
}

pub fn client_config() -> ClientServiceConfig {
    ClientServiceConfig {
        connect_timeout: Duration::from_secs(3),
        ..ClientServiceConfig::default()
    }
}

pub fn connect_client(
    id: &TestIdentity,
    addr: SocketAddr,
    join_name: &str,
    auth: ClientAuth,
) -> Result<ClientService, NetServiceError> {
    ClientService::connect(connector_for(id), addr, join_name, auth, client_config())
}

/// Drive `step` until it returns `true` or [`WAIT`] elapses.
pub fn drive_until<F: FnMut() -> bool>(mut step: F) -> bool {
    let deadline = Instant::now() + WAIT;
    loop {
        if step() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
    }
}

/// Run `work` on a scoped thread while pumping `server.poll` on this thread.
///
/// Needed whenever the worker blocks waiting for the server (connect,
/// reconnect, auto-reconnect inside `poll`) because the server ticks and IO
/// are driven by the caller.
pub fn run_while_driving_server<T: Send>(
    server: &mut ServerService,
    work: impl FnOnce() -> T + Send,
) -> T {
    thread::scope(|scope| {
        let handle = scope.spawn(work);
        while !handle.is_finished() {
            let _ = server.poll(Duration::from_millis(2));
        }
        handle.join().expect("driven worker thread panicked")
    })
}

/// Pump both services once (server non-blocking-ish, client with a short
/// budget) and report whether `condition` holds afterwards.
pub fn pump(
    server: &mut ServerService,
    client: &mut ClientService,
    mut condition: impl FnMut(&ServerService, &ClientService) -> bool,
) -> bool {
    let _ = server.poll(Duration::from_millis(2));
    let _ = client.poll(Duration::from_millis(10));
    condition(server, client)
}

/// Pump until `condition` holds for `(server, client)` or [`WAIT`] elapses.
pub fn pump_until(
    server: &mut ServerService,
    client: &mut ClientService,
    condition: impl FnMut(&ServerService, &ClientService) -> bool,
) -> bool {
    let mut condition = condition;
    drive_until(|| pump(server, client, &mut condition))
}

/// Read one message on a raw secure connection, retrying on the short socket
/// read timeout until a message arrives or [`WAIT`] elapses. Panics with the
/// transport error on EOF/timeout/failure (test helper).
pub fn raw_recv_message(connection: &mut SecureConnection) -> Message {
    let deadline = Instant::now() + WAIT;
    loop {
        match connection.recv_message() {
            Ok(Some(message)) => return message,
            Ok(None) => panic!("raw connection closed before a message arrived"),
            Err(SecureError::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                if Instant::now() >= deadline {
                    panic!("raw connection timed out waiting for a message: {error}");
                }
            }
            Err(error) => panic!("raw connection failed: {error}"),
        }
    }
}

/// Whether a raw secure connection has ended (clean close or error, not a
/// read timeout).
pub fn raw_connection_ended(connection: &mut SecureConnection) -> bool {
    match connection.recv_message() {
        Ok(Some(_)) => false,
        Ok(None) => true,
        Err(SecureError::Io(error))
            if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
        {
            false
        }
        Err(_) => true,
    }
}

/// Assert-friendly helper: a join name that fits the link bound.
pub fn name_within_bound(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
}
