//! Shared helpers for the `trit-secure` integration tests: real loopback TCP,
//! rcgen-generated CA/server/client certificates, bounded waits, and joined
//! server threads.

#![allow(dead_code)]

use std::io::BufReader;
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rcgen::{
    generate_simple_self_signed, BasicConstraints, Certificate, CertificateParams, CertifiedKey,
    DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
};
use sha2::{Digest, Sha256};
use trit_link::Limits;
use trit_secure::{
    AuthStore, PasswordHasherConfig, PasswordPolicy, PasswordStore, RateLimitConfig, SecureConfig,
    SecureConnector, SecureError, SecureServer, ServerIdentity, AUTH_SECRET_LEN,
    MAX_AUTH_FRAME_BYTES,
};

/// Per-test client connect / I/O timeout.
pub const T: Duration = Duration::from_secs(3);
/// Upper bound for waiting on a server thread or its address.
pub const WAIT: Duration = Duration::from_secs(8);

pub const SECRET_A: [u8; AUTH_SECRET_LEN] = [0xA1; AUTH_SECRET_LEN];
pub const SECRET_B: [u8; AUTH_SECRET_LEN] = [0xB2; AUTH_SECRET_LEN];

pub struct TestIdentity {
    pub cert_pem: String,
    pub key_pem: String,
}

/// Self-signed server certificate valid for `localhost` (used as its own
/// trust root by tests that do not need a CA).
pub fn test_identity() -> TestIdentity {
    let CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["localhost".to_owned()]).expect("generate certificate");
    TestIdentity {
        cert_pem: cert.pem(),
        key_pem: key_pair.serialize_pem(),
    }
}

pub fn identity_of(id: &TestIdentity) -> ServerIdentity {
    ServerIdentity::from_pem(&id.cert_pem, &id.key_pem).expect("valid server identity")
}

pub fn connector_for(id: &TestIdentity) -> SecureConnector {
    SecureConnector::new(&id.cert_pem).expect("build connector")
}

pub fn test_config() -> SecureConfig {
    SecureConfig {
        handshake_timeout: T,
        io_timeout: T,
        max_auth_frame_bytes: MAX_AUTH_FRAME_BYTES,
        limits: Limits::default(),
        rate_limit: RateLimitConfig::default(),
    }
}

/// Test configuration with a high failure threshold so tests that
/// deliberately produce many authentication/TLS failures from loopback never
/// trip the per-IP lockout meant for production defaults.
pub fn lenient_config() -> SecureConfig {
    SecureConfig {
        rate_limit: RateLimitConfig {
            max_failures: 100_000,
            window: Duration::from_secs(60),
            base_backoff: Duration::from_millis(50),
            max_backoff: Duration::from_millis(100),
            max_entries: 4096,
        },
        ..test_config()
    }
}

pub fn psk_store(entries: &[(&str, [u8; AUTH_SECRET_LEN])]) -> AuthStore {
    let mut store = AuthStore::new();
    for (name, secret) in entries {
        store.insert(name, *secret).expect("insert user");
    }
    store
}

/// Low-cost Argon2id policy for tests only (production default is 19 MiB,
/// 2 passes). Length bounds are the production defaults (8..=128 bytes).
pub fn test_password_policy() -> PasswordPolicy {
    PasswordPolicy {
        min_bytes: 8,
        max_bytes: 128,
        hasher: PasswordHasherConfig::new(8, 1, 1),
    }
}

pub fn password_store(entries: &[(&str, &str)]) -> PasswordStore {
    let mut store = PasswordStore::with_policy(test_password_policy()).expect("password store");
    for (name, password) in entries {
        store.set_password(name, password).expect("set password");
    }
    store
}

/// Hex-encoded SHA-256 of the first certificate in `cert_pem`.
pub fn cert_sha256_hex(cert_pem: &str) -> String {
    let mut reader = BufReader::new(cert_pem.as_bytes());
    let cert = rustls_pemfile::certs(&mut reader)
        .next()
        .expect("certificate present")
        .expect("certificate DER");
    let digest = Sha256::digest(cert.as_ref());
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[allow(deprecated)]
fn raw_ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// A real TLS client built directly on rustls that verifies the server
/// certificate and hostname but deliberately skips application authentication.
/// Used only by tests that send crafted authentication frames or probe
/// protocol-level rejection.
pub fn raw_tls_client(
    addr: SocketAddr,
    server_cert_pem: &str,
) -> rustls::StreamOwned<rustls::ClientConnection, TcpStream> {
    let mut roots = rustls::RootCertStore::empty();
    let mut reader = BufReader::new(server_cert_pem.as_bytes());
    for cert in rustls_pemfile::certs(&mut reader) {
        roots.add(cert.expect("root cert")).expect("trust anchor");
    }
    let config =
        rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(raw_ring_provider()))
            .with_safe_default_protocol_versions()
            .expect("safe default versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
    let tcp = TcpStream::connect_timeout(&addr, T).expect("raw tls connect");
    tcp.set_read_timeout(Some(T)).expect("raw read timeout");
    tcp.set_write_timeout(Some(T)).expect("raw write timeout");
    let name = rustls::pki_types::ServerName::try_from("localhost")
        .expect("server name")
        .to_owned();
    let conn =
        rustls::ClientConnection::new(std::sync::Arc::new(config), name).expect("client conn");
    let mut stream = rustls::StreamOwned::new(conn, tcp);
    while stream.conn.is_handshaking() {
        let rustls::StreamOwned { conn, sock } = &mut stream;
        conn.complete_io(sock).expect("raw tls handshake");
    }
    stream
}

/// Test certificate authority: self-signed CA certificate plus key that can
/// issue server certificates (SAN `localhost`, serverAuth EKU) and client
/// certificates (clientAuth EKU).
pub struct TestCa {
    cert: Certificate,
    key: KeyPair,
}

impl TestCa {
    pub fn new(common_name: &str) -> Self {
        let key = KeyPair::generate().expect("CA key");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];
        let cert = params.self_signed(&key).expect("CA certificate");
        Self { cert, key }
    }

    pub fn cert_pem(&self) -> String {
        self.cert.pem()
    }

    /// Issue a server certificate signed by this CA with DNS SAN `localhost`.
    pub fn issue_server(&self) -> TestIdentity {
        let key = KeyPair::generate().expect("server key");
        let mut params = CertificateParams::new(vec!["localhost".to_owned()]).expect("params");
        params
            .distinguished_name
            .push(DnType::CommonName, "localhost");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        let cert = params
            .signed_by(&key, &self.cert, &self.key)
            .expect("server certificate");
        TestIdentity {
            cert_pem: cert.pem(),
            key_pem: key.serialize_pem(),
        }
    }

    /// Issue a client certificate signed by this CA with the clientAuth EKU.
    pub fn issue_client(&self, common_name: &str) -> TestIdentity {
        let key = KeyPair::generate().expect("client key");
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        let cert = params
            .signed_by(&key, &self.cert, &self.key)
            .expect("client certificate");
        TestIdentity {
            cert_pem: cert.pem(),
            key_pem: key.serialize_pem(),
        }
    }
}

/// Handle to a server thread. The result is delivered over a channel so a
/// stuck server can never make the test thread hang in `join`; once the result
/// arrives the thread is joined to surface panics and guarantee completion.
pub struct ServerHandle<T> {
    pub addr: SocketAddr,
    pub result: mpsc::Receiver<T>,
    pub join: JoinHandle<()>,
}

impl<T> ServerHandle<T> {
    pub fn finish(self) -> T {
        match self.result.recv_timeout(WAIT) {
            Ok(value) => {
                self.join.join().expect("server thread panicked");
                value
            }
            Err(error) => {
                if self.join.is_finished() {
                    self.join.join().expect("server thread panicked");
                }
                panic!("server thread did not finish within {WAIT:?}: {error}");
            }
        }
    }
}

/// Spawn a thread that binds a [`SecureServer`] with `bind`, publishes its
/// local address, and runs `run(&server)`.
pub fn spawn_bound_server<T: Send + 'static>(
    bind: impl FnOnce() -> Result<SecureServer, SecureError> + Send + 'static,
    run: impl FnOnce(&SecureServer) -> T + Send + 'static,
) -> ServerHandle<T> {
    let (addr_tx, addr_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let join = thread::spawn(move || {
        let server = match bind() {
            Ok(server) => server,
            Err(error) => panic!("bind secure server failed: {error}"),
        };
        let addr = server.local_addr().expect("local addr");
        addr_tx.send(addr).expect("send local addr");
        let value = run(&server);
        let _ = result_tx.send(value);
    });
    let addr = addr_rx.recv_timeout(WAIT).expect("server bind timed out");
    ServerHandle {
        addr,
        result: result_rx,
        join,
    }
}
