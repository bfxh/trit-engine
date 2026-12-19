//! End-to-end tests for `trit-secure`: real loopback TCP sockets, real rustls
//! TLS handshakes over rcgen-generated certificates, bounded timeouts on every
//! wait, and one joined server thread per test.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rcgen::{generate_simple_self_signed, CertifiedKey};
use trit_link::{
    encode, AuthoritativeServer, ClientId, Hello, Join, Limits, Message, ServerConfig, WireError,
    HEADER_LEN,
};
use trit_secure::{
    validate_username, AuthCredentials, AuthStore, RateLimitConfig, SecureConfig, SecureConnection,
    SecureConnector, SecureError, SecureServer, ServerIdentity, AUTH_SECRET_LEN,
    DEFAULT_HANDSHAKE_TIMEOUT, DEFAULT_IO_TIMEOUT, DEFAULT_MAX_USERS, MAX_AUTH_FRAME_BYTES,
    MAX_USERNAME_LEN, MIN_AUTH_FRAME_BYTES,
};

/// Per-test I/O and connect timeout (short, so a stuck peer fails fast).
const T: Duration = Duration::from_secs(2);
/// Upper bound for waiting on a server thread or its address.
const WAIT: Duration = Duration::from_secs(5);

const SECRET_A: [u8; AUTH_SECRET_LEN] = [0xA1; AUTH_SECRET_LEN];
const SECRET_B: [u8; AUTH_SECRET_LEN] = [0xB2; AUTH_SECRET_LEN];
const SECRET_C: [u8; AUTH_SECRET_LEN] = [0xC3; AUTH_SECRET_LEN];

struct TestIdentity {
    cert_pem: String,
    key_pem: String,
}

fn test_identity() -> TestIdentity {
    let CertifiedKey { cert, key_pair } =
        generate_simple_self_signed(vec!["localhost".to_owned()]).expect("generate certificate");
    TestIdentity {
        cert_pem: cert.pem(),
        key_pem: key_pair.serialize_pem(),
    }
}

fn identity_of(id: &TestIdentity) -> ServerIdentity {
    ServerIdentity::from_pem(&id.cert_pem, &id.key_pem).expect("valid server identity")
}

fn connector_for(id: &TestIdentity) -> SecureConnector {
    SecureConnector::new(&id.cert_pem).expect("build connector")
}

fn credentials(name: &str, secret: [u8; AUTH_SECRET_LEN]) -> AuthCredentials {
    AuthCredentials::new(name, secret).expect("valid credentials")
}

fn store_with(entries: &[(&str, [u8; AUTH_SECRET_LEN])]) -> AuthStore {
    let mut store = AuthStore::new();
    for (name, secret) in entries {
        store.insert(name, *secret).expect("insert user");
    }
    store
}

fn test_config() -> SecureConfig {
    SecureConfig {
        handshake_timeout: T,
        io_timeout: T,
        max_auth_frame_bytes: MAX_AUTH_FRAME_BYTES,
        limits: Limits::default(),
        rate_limit: RateLimitConfig::default(),
    }
}

/// Handle to a server thread. The result is delivered over a channel so a
/// stuck server can never make the test thread hang in `join`; once the result
/// arrives the thread is joined to surface panics and guarantee completion.
struct ServerHandle<T> {
    addr: SocketAddr,
    result: mpsc::Receiver<T>,
    join: JoinHandle<()>,
}

impl<T> ServerHandle<T> {
    fn finish(self) -> T {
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

fn spawn_server<T: Send + 'static>(
    identity: ServerIdentity,
    store: AuthStore,
    config: SecureConfig,
    run: impl FnOnce(&SecureServer) -> T + Send + 'static,
) -> ServerHandle<T> {
    let (addr_tx, addr_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let join = thread::spawn(move || {
        let server = match SecureServer::bind_with_config("127.0.0.1:0", identity, store, config) {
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

#[allow(deprecated)]
fn raw_ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// A real TLS client built directly on rustls that performs the certificate
/// and hostname verification but deliberately skips the application
/// authentication exchange. Used only to attack the server in tests.
fn raw_tls_client(
    addr: SocketAddr,
    id: &TestIdentity,
) -> rustls::StreamOwned<rustls::ClientConnection, TcpStream> {
    let mut roots = rustls::RootCertStore::empty();
    let mut reader = std::io::BufReader::new(id.cert_pem.as_bytes());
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

#[test]
fn full_join_roundtrip_welcome_snapshot_and_peer_identity() {
    let id = test_identity();
    let store = store_with(&[("alice", SECRET_A)]);
    let server = spawn_server(identity_of(&id), store, test_config(), |server| {
        let mut conn = server.accept().expect("accept authenticated client");
        assert!(!conn.is_client());
        let peer = conn.peer_identity().to_owned();
        let join = conn
            .recv_message()
            .expect("recv join")
            .expect("join present");
        assert!(matches!(join, Message::Join(_)));
        let mut authority = AuthoritativeServer::new(ServerConfig::default()).expect("authority");
        let replies = authority.handle_message(join);
        for reply in &replies {
            conn.send_message(reply).expect("send reply");
        }
        let eof = conn.recv_message().expect("clean eof after client close");
        (peer, replies, eof)
    });
    let addr = server.addr;

    let connector = connector_for(&id);
    let creds = credentials("alice", SECRET_A);
    let mut client = connector
        .connect(addr, "localhost", &creds, T)
        .expect("connect with valid credentials");
    assert_eq!(client.peer_identity(), "alice");
    assert!(client.is_client());

    let join = Message::Join(Join {
        client: ClientId::NONE,
        name: "alice".to_owned(),
    });
    client.send_message(&join).expect("send join");
    let welcome = client
        .recv_message()
        .expect("recv welcome")
        .expect("welcome present");
    let snapshot = client
        .recv_message()
        .expect("recv snapshot")
        .expect("snapshot present");
    assert!(matches!(welcome, Message::Welcome(_)));
    assert!(matches!(snapshot, Message::Snapshot(_)));

    // Strictly equal to what a fresh authority produces for the same Join.
    let expected = AuthoritativeServer::new(ServerConfig::default())
        .expect("authority")
        .handle_message(join);
    assert_eq!(vec![welcome.clone(), snapshot.clone()], expected);
    assert_eq!(expected.len(), 2);

    drop(client); // sends close_notify
    let (peer, replies, eof) = server.finish();
    assert_eq!(peer, "alice");
    assert_eq!(replies, vec![welcome, snapshot]);
    assert!(eof.is_none(), "clean TLS shutdown must yield Ok(None)");
}

#[test]
fn wrong_secret_unknown_user_and_mismatched_keys_fail_without_connection() {
    let id = test_identity();
    let store = store_with(&[("alice", SECRET_A), ("bob", SECRET_B)]);
    let server = spawn_server(identity_of(&id), store, test_config(), |server| {
        let mut outcomes: Vec<Result<String, String>> = Vec::new();
        for _ in 0..6 {
            match server.accept() {
                Ok(mut conn) => {
                    let peer = conn.peer_identity().to_owned();
                    match conn.recv_message() {
                        Ok(None) => outcomes.push(Ok(peer)),
                        Ok(Some(_)) => outcomes.push(Err(format!("{peer}: business message"))),
                        Err(error) => outcomes.push(Err(format!("{peer}: {error}"))),
                    }
                }
                Err(error) => outcomes.push(Err(error.to_string())),
            }
        }
        outcomes
    });
    let addr = server.addr;
    let connector = connector_for(&id);

    // Wrong secret for an existing user, unknown user, and cross-user keys.
    let failures = [
        ("alice", SECRET_B),
        ("carol", SECRET_C),
        ("alice", SECRET_C),
        ("bob", SECRET_A),
    ];
    for (name, secret) in failures {
        let error = connector
            .connect(addr, "localhost", &credentials(name, secret), T)
            .expect_err("authentication must fail");
        assert!(
            matches!(error, SecureError::AuthFailed),
            "expected unified AuthFailed for {name}, got {error:?}"
        );
    }

    // Only the exact username/secret pairs succeed, and peer identity agrees.
    let alice = connector
        .connect(addr, "localhost", &credentials("alice", SECRET_A), T)
        .expect("alice with her own secret");
    assert_eq!(alice.peer_identity(), "alice");
    drop(alice);
    let bob = connector
        .connect(addr, "localhost", &credentials("bob", SECRET_B), T)
        .expect("bob with his own secret");
    assert_eq!(bob.peer_identity(), "bob");
    drop(bob);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 6);
    for outcome in &outcomes[..4] {
        let message = outcome
            .as_ref()
            .expect_err("failed auth must not yield a connection");
        assert!(
            message.contains("authentication failed"),
            "unexpected server error: {message}"
        );
    }
    assert_eq!(outcomes[4], Ok("alice".to_owned()));
    assert_eq!(outcomes[5], Ok("bob".to_owned()));
}

#[test]
fn same_username_in_two_stores_only_matches_its_own_secret() {
    let id = test_identity();
    let server_a = spawn_server(
        identity_of(&id),
        store_with(&[("alice", SECRET_A)]),
        test_config(),
        |server| {
            (0..2)
                .map(|_| {
                    server
                        .accept()
                        .map(|conn| conn.peer_identity().to_owned())
                        .map_err(|error| error.to_string())
                })
                .collect::<Vec<_>>()
        },
    );
    let addr_a = server_a.addr;
    let server_b = spawn_server(
        identity_of(&id),
        store_with(&[("alice", SECRET_B)]),
        test_config(),
        |server| {
            (0..2)
                .map(|_| {
                    server
                        .accept()
                        .map(|conn| conn.peer_identity().to_owned())
                        .map_err(|error| error.to_string())
                })
                .collect::<Vec<_>>()
        },
    );
    let addr_b = server_b.addr;
    let connector = connector_for(&id);

    // Same username "alice", but each server only accepts its own key.
    for (addr, secret) in [(addr_a, SECRET_B), (addr_b, SECRET_A)] {
        let error = connector
            .connect(addr, "localhost", &credentials("alice", secret), T)
            .expect_err("key belongs to the other server");
        assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");
    }
    let ok_a = connector
        .connect(addr_a, "localhost", &credentials("alice", SECRET_A), T)
        .expect("alice with server A's secret");
    assert_eq!(ok_a.peer_identity(), "alice");
    drop(ok_a);
    let ok_b = connector
        .connect(addr_b, "localhost", &credentials("alice", SECRET_B), T)
        .expect("alice with server B's secret");
    assert_eq!(ok_b.peer_identity(), "alice");
    drop(ok_b);

    let outcomes_a = server_a.finish();
    let outcomes_b = server_b.finish();
    assert!(matches!(&outcomes_a[0], Err(message) if message.contains("authentication failed")));
    assert_eq!(outcomes_a[1], Ok("alice".to_owned()));
    assert!(matches!(&outcomes_b[0], Err(message) if message.contains("authentication failed")));
    assert_eq!(outcomes_b[1], Ok("alice".to_owned()));
}

#[test]
fn invalid_usernames_are_rejected_before_any_connection() {
    let too_long = "a".repeat(MAX_USERNAME_LEN + 1);
    let bad_names = [
        "",
        " ",
        "bad name",
        "bad\nname",
        "tab\tname",
        "nul\0name",
        "\u{7f}",
        "caf\u{e9}",
        "\u{7528}\u{6237}",
        "a/b",
        "a@b",
        "a:b",
        too_long.as_str(),
    ];
    for name in bad_names {
        assert!(
            matches!(validate_username(name), Err(SecureError::InvalidUsername)),
            "validate_username accepted {name:?}"
        );
        assert!(
            matches!(
                AuthCredentials::new(name, SECRET_A),
                Err(SecureError::InvalidUsername)
            ),
            "AuthCredentials accepted {name:?}"
        );
        let mut store = AuthStore::new();
        assert!(
            matches!(
                store.insert(name, SECRET_A),
                Err(SecureError::InvalidUsername)
            ),
            "AuthStore accepted {name:?}"
        );
        assert!(store.is_empty());
    }
    let max_len = "b".repeat(MAX_USERNAME_LEN);
    for name in ["a", "A", "0", "aZ09_.-", max_len.as_str()] {
        assert!(validate_username(name).is_ok(), "rejected valid {name:?}");
        assert!(AuthCredentials::new(name, SECRET_A).is_ok());
        let mut store = AuthStore::new();
        assert!(store.insert(name, SECRET_A).is_ok());
        assert_eq!(store.len(), 1);
    }
}

#[test]
fn auth_store_bounds_duplicates_and_removals() {
    let mut store = AuthStore::with_capacity(2);
    assert!(store.is_empty());
    assert_eq!(store.len(), 0);
    assert_eq!(store.capacity(), 2);
    store.insert("alice", SECRET_A).expect("insert alice");
    store.insert("bob", SECRET_B).expect("insert bob");
    assert_eq!(store.len(), 2);

    // Duplicate insert is an explicit error and keeps the old secret.
    assert!(matches!(
        store.insert("alice", SECRET_B),
        Err(SecureError::DuplicateUser)
    ));
    // Capacity is enforced before adding a third user.
    assert!(matches!(
        store.insert("carol", SECRET_C),
        Err(SecureError::AuthStoreFull { limit: 2 })
    ));
    assert!(store.remove("alice"));
    assert!(!store.remove("alice"));
    assert!(!store.remove("never-existed"));
    assert_eq!(store.len(), 1);
    store.insert("carol", SECRET_C).expect("room after removal");
    assert!(matches!(
        store.insert("dave", SECRET_A),
        Err(SecureError::AuthStoreFull { limit: 2 })
    ));
    assert!(matches!(
        store.insert("bad name", SECRET_A),
        Err(SecureError::InvalidUsername)
    ));
    assert_eq!(store.len(), 2);

    // Removing alice means her old credentials are no longer in the store.
    assert!(!store.remove("alice"));
    // Zero-capacity store accepts nobody.
    let mut zero = AuthStore::with_capacity(0);
    assert_eq!(zero.len(), 0);
    assert!(matches!(
        zero.insert("alice", SECRET_A),
        Err(SecureError::AuthStoreFull { limit: 0 })
    ));
    assert_eq!(AuthStore::default().capacity(), DEFAULT_MAX_USERS);
    // Debug output never contains secret bytes or usernames.
    let text = format!("{store:?}");
    assert!(!text.contains("bob"));
    assert!(!text.contains("b2b2"));
    assert!(!text.contains("c3c3"));
}

#[test]
fn untrusted_root_and_hostname_mismatch_fail_and_server_stays_usable() {
    let server_id = test_identity();
    let other_id = test_identity();
    let store = store_with(&[("alice", SECRET_A)]);
    let server = spawn_server(identity_of(&server_id), store, test_config(), |server| {
        (0..4)
            .map(|_| {
                server
                    .accept()
                    .map(|conn| conn.peer_identity().to_owned())
                    .map_err(|error| error.to_string())
            })
            .collect::<Vec<_>>()
    });
    let addr = server.addr;
    let creds = credentials("alice", SECRET_A);

    // 1. Connector trusting only an unrelated self-signed root.
    let wrong_root = SecureConnector::new(&other_id.cert_pem).expect("connector with other root");
    let error = wrong_root
        .connect(addr, "localhost", &creds, T)
        .expect_err("untrusted server certificate must fail");
    assert!(
        matches!(error, SecureError::Tls(_)),
        "expected TLS verification error, got {error:?}"
    );

    // 2. Correct root, wrong server name: the certificate only names localhost.
    let connector = connector_for(&server_id);
    let error = connector
        .connect(addr, "other.example", &creds, T)
        .expect_err("hostname mismatch must fail");
    assert!(
        matches!(error, SecureError::Tls(_)),
        "expected TLS name verification error, got {error:?}"
    );
    // The IP literal is not in the certificate either.
    let error = connector
        .connect(addr, "127.0.0.1", &creds, T)
        .expect_err("IP SAN mismatch must fail");
    assert!(
        matches!(error, SecureError::Tls(_)),
        "expected TLS name verification error, got {error:?}"
    );

    // Malformed or empty server names are rejected before any socket I/O and
    // therefore consume no server accept.
    assert!(matches!(
        connector.connect(addr, "bad name", &creds, T),
        Err(SecureError::InvalidServerName)
    ));
    assert!(matches!(
        connector.connect(addr, "", &creds, T),
        Err(SecureError::InvalidServerName)
    ));

    // 3. The same listener still accepts a correct client afterwards.
    let mut ok = connector
        .connect(addr, "localhost", &creds, T)
        .expect("valid client after failed handshakes");
    assert_eq!(ok.peer_identity(), "alice");
    ok.send_message(&Message::Hello(Hello {
        name: "alice".to_owned(),
    }))
    .expect("send hello on recovered connection");
    drop(ok);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 4);
    assert!(
        outcomes[0].is_err(),
        "untrusted client must fail: {:?}",
        outcomes[0]
    );
    assert!(
        outcomes[1].is_err(),
        "wrong-name client must fail: {:?}",
        outcomes[1]
    );
    assert!(
        outcomes[2].is_err(),
        "wrong-IP client must fail: {:?}",
        outcomes[2]
    );
    assert_eq!(outcomes[3], Ok("alice".to_owned()));
}

#[test]
fn garbage_plaintext_and_unauthenticated_link_frames_never_reach_messages() {
    let id = test_identity();
    let store = store_with(&[("alice", SECRET_A)]);
    let server = spawn_server(identity_of(&id), store, test_config(), |server| {
        let mut outcomes: Vec<Result<String, String>> = Vec::new();
        for _ in 0..4 {
            match server.accept() {
                Ok(mut conn) => {
                    let peer = conn.peer_identity().to_owned();
                    match conn.recv_message() {
                        Ok(Some(_message)) => outcomes.push(Ok(format!("{peer}:message"))),
                        Ok(None) => outcomes.push(Err(format!("{peer}: eof without message"))),
                        Err(error) => outcomes.push(Err(format!("{peer}: {error}"))),
                    }
                }
                Err(error) => outcomes.push(Err(error.to_string())),
            }
        }
        outcomes
    });
    let addr = server.addr;
    let join = Message::Join(Join {
        client: ClientId::NONE,
        name: "alice".to_owned(),
    });
    let join_frame = encode(&join);

    // 1. Garbage bytes on the TLS port.
    {
        let mut raw = TcpStream::connect_timeout(&addr, T).expect("raw connect");
        raw.set_write_timeout(Some(T)).expect("write timeout");
        raw.set_read_timeout(Some(T)).expect("read timeout");
        raw.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .expect("write garbage");
        raw.flush().expect("flush garbage");
        let mut scratch = [0u8; 16];
        let _ = raw.read(&mut scratch);
    }
    // 2. A bare plaintext trit-link Join frame on the TLS port.
    {
        let mut raw = TcpStream::connect_timeout(&addr, T).expect("plaintext connect");
        raw.set_write_timeout(Some(T)).expect("write timeout");
        raw.set_read_timeout(Some(T)).expect("read timeout");
        raw.write_all(&join_frame).expect("write plaintext join");
        raw.flush().expect("flush plaintext join");
        let mut scratch = [0u8; 16];
        let _ = raw.read(&mut scratch);
    }
    // 3. A genuine TLS client that skips authentication and writes a link
    //    Join as its first application bytes.
    {
        let mut tls = raw_tls_client(addr, &id);
        tls.write_all(&join_frame)
            .expect("write unauthenticated join");
        tls.flush().expect("flush unauthenticated join");
        let mut scratch = [0u8; 16];
        let _ = tls.read(&mut scratch);
    }
    // 4. A properly authenticated client still works on the same listener.
    let connector = connector_for(&id);
    let mut client = connector
        .connect(addr, "localhost", &credentials("alice", SECRET_A), T)
        .expect("valid client after attacks");
    client.send_message(&join).expect("send authenticated join");
    assert!(client
        .recv_message()
        .expect("clean EOF from server close")
        .is_none());
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 4);
    assert!(
        outcomes[0].is_err(),
        "garbage must not be accepted: {:?}",
        outcomes[0]
    );
    assert!(
        outcomes[1].is_err(),
        "plaintext must not be accepted: {:?}",
        outcomes[1]
    );
    match &outcomes[2] {
        Err(message) => assert!(
            message.contains("authentication"),
            "unauthenticated TLS client must fail auth, got: {message}"
        ),
        Ok(value) => panic!("unauthenticated TLS client was accepted: {value}"),
    }
    assert_eq!(outcomes[3], Ok("alice:message".to_owned()));
}

#[test]
fn tls_material_parsing_rejects_bad_pem_and_mismatched_keys() {
    let id1 = test_identity();
    let id2 = test_identity();

    // Empty and junk inputs.
    for bad in ["", "   \n\t", "not pem at all"] {
        assert!(matches!(
            ServerIdentity::from_pem(bad, &id1.key_pem),
            Err(SecureError::TlsMaterial(_))
        ));
        assert!(matches!(
            ServerIdentity::from_pem(&id1.cert_pem, bad),
            Err(SecureError::TlsMaterial(_))
        ));
        assert!(matches!(
            SecureConnector::new(bad),
            Err(SecureError::TlsMaterial(_))
        ));
    }
    // Malformed PEM section (bad base64) and missing END marker.
    let bad_base64 = "-----BEGIN CERTIFICATE-----\n!!!!not base64!!!!\n-----END CERTIFICATE-----\n";
    let missing_end = "-----BEGIN CERTIFICATE-----\nAAAA\n";
    for bad in [bad_base64, missing_end] {
        assert!(matches!(
            ServerIdentity::from_pem(bad, &id1.key_pem),
            Err(SecureError::TlsMaterial(_))
        ));
        assert!(matches!(
            ServerIdentity::from_pem(&id1.cert_pem, bad),
            Err(SecureError::TlsMaterial(_))
        ));
        assert!(matches!(
            SecureConnector::new(bad),
            Err(SecureError::TlsMaterial(_))
        ));
    }
    // Missing items and swapped/mixed item kinds.
    assert!(matches!(
        ServerIdentity::from_pem(&id1.key_pem, &id1.key_pem),
        Err(SecureError::TlsMaterial(_))
    ));
    assert!(matches!(
        ServerIdentity::from_pem(&id1.cert_pem, &id1.cert_pem),
        Err(SecureError::TlsMaterial(_))
    ));
    let two_keys = format!("{}{}", id1.key_pem, id2.key_pem);
    assert!(matches!(
        ServerIdentity::from_pem(&id1.cert_pem, &two_keys),
        Err(SecureError::TlsMaterial(_))
    ));
    let cert_and_key = format!("{}{}", id1.cert_pem, id1.key_pem);
    assert!(matches!(
        ServerIdentity::from_pem(&cert_and_key, &id1.key_pem),
        Err(SecureError::TlsMaterial(_))
    ));
    assert!(matches!(
        SecureConnector::new(&id1.key_pem),
        Err(SecureError::TlsMaterial(_))
    ));

    // Structural-but-invalid DER is rejected by rustls/trust anchor parsing.
    let junk_cert_pem = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    assert!(matches!(
        SecureConnector::new(junk_cert_pem),
        Err(SecureError::TlsMaterial(_))
    ));
    let junk_identity =
        ServerIdentity::from_pem(junk_cert_pem, &id1.key_pem).expect("PEM structure parses");
    assert!(matches!(
        SecureServer::bind("127.0.0.1:0", junk_identity, AuthStore::new()),
        Err(SecureError::TlsMaterial(_))
    ));

    // A certificate with a key that does not belong to it is rejected at bind.
    let mismatched = ServerIdentity::from_pem(&id1.cert_pem, &id2.key_pem)
        .expect("PEM structure parses even when the key does not match");
    assert!(matches!(
        SecureServer::bind("127.0.0.1:0", mismatched, AuthStore::new()),
        Err(SecureError::TlsMaterial(_))
    ));

    // A multi-certificate chain (leaf first) is accepted.
    let chain = format!("{}{}", id1.cert_pem, id1.cert_pem);
    let identity = ServerIdentity::from_pem(&chain, &id1.key_pem).expect("multi-cert chain");
    assert_eq!(identity.certificate_count(), 2);

    // Multiple roots in one PEM are all trusted by the connector.
    let roots = format!("{}{}", id1.cert_pem, id2.cert_pem);
    let connector = SecureConnector::new(&roots).expect("two root certificates");
    let server = spawn_server(
        identity_of(&id2),
        store_with(&[("alice", SECRET_A)]),
        test_config(),
        |server| {
            server
                .accept()
                .map(|conn| conn.peer_identity().to_owned())
                .map_err(|error| error.to_string())
        },
    );
    let addr = server.addr;
    let conn = connector
        .connect(addr, "localhost", &credentials("alice", SECRET_A), T)
        .expect("server certified by the second root");
    assert_eq!(conn.peer_identity(), "alice");
    drop(conn);
    assert_eq!(server.finish(), Ok("alice".to_owned()));
}

#[test]
fn identity_debug_redacts_private_key() {
    let id = test_identity();
    let identity = identity_of(&id);
    let text = format!("{identity:?}");
    assert!(text.contains("<redacted>"));
    assert!(!text.contains("PRIVATE KEY"));
    let key_line = id
        .key_pem
        .lines()
        .find(|line| !line.starts_with("-----"))
        .expect("key body line");
    assert!(!text.contains(key_line));
    assert_eq!(identity.certificate_count(), 1);
}

#[test]
fn secure_config_validation_and_limits() {
    let config = SecureConfig::default();
    assert_eq!(config.handshake_timeout, DEFAULT_HANDSHAKE_TIMEOUT);
    assert_eq!(config.io_timeout, DEFAULT_IO_TIMEOUT);
    assert_eq!(config.max_auth_frame_bytes, MAX_AUTH_FRAME_BYTES);
    assert_eq!(config.limits, Limits::default());
    assert!(config.validate().is_ok());

    let mut zero_handshake = config.clone();
    zero_handshake.handshake_timeout = Duration::ZERO;
    assert!(matches!(
        zero_handshake.validate(),
        Err(SecureError::InvalidConfig(_))
    ));

    let mut zero_io = config.clone();
    zero_io.io_timeout = Duration::ZERO;
    assert!(matches!(
        zero_io.validate(),
        Err(SecureError::InvalidConfig(_))
    ));

    let mut auth_too_small = config.clone();
    auth_too_small.max_auth_frame_bytes = MIN_AUTH_FRAME_BYTES - 1;
    assert!(matches!(
        auth_too_small.validate(),
        Err(SecureError::InvalidConfig(_))
    ));

    let mut auth_too_large = config.clone();
    auth_too_large.max_auth_frame_bytes = MAX_AUTH_FRAME_BYTES + 1;
    assert!(matches!(
        auth_too_large.validate(),
        Err(SecureError::InvalidConfig(_))
    ));

    let mut auth_min = config.clone();
    auth_min.max_auth_frame_bytes = MIN_AUTH_FRAME_BYTES;
    assert!(auth_min.validate().is_ok());

    let mut frame_too_small = config.clone();
    frame_too_small.limits.max_frame_bytes = HEADER_LEN - 1;
    assert!(matches!(
        frame_too_small.validate(),
        Err(SecureError::InvalidConfig(_))
    ));

    let id = test_identity();
    assert!(matches!(
        SecureConnector::new_with_config(&id.cert_pem, auth_too_large.clone()),
        Err(SecureError::InvalidConfig(_))
    ));
    assert!(matches!(
        SecureServer::bind_with_config(
            "127.0.0.1:0",
            identity_of(&id),
            AuthStore::new(),
            frame_too_small
        ),
        Err(SecureError::InvalidConfig(_))
    ));

    // Zero connect timeout and malformed server names fail before any TCP I/O.
    let connector = connector_for(&id);
    let creds = credentials("alice", SECRET_A);
    let unused: SocketAddr = "127.0.0.1:9".parse().expect("addr");
    assert!(matches!(
        connector.connect(unused, "localhost", &creds, Duration::ZERO),
        Err(SecureError::InvalidConfig(_))
    ));
    assert!(matches!(
        connector.connect(unused, "bad name", &creds, T),
        Err(SecureError::InvalidServerName)
    ));
    assert!(matches!(
        connector.connect(unused, "localhost", &creds, Duration::ZERO),
        Err(SecureError::InvalidConfig(_))
    ));
}

#[test]
fn minimum_auth_frame_cap_supports_maximum_username_length() {
    let id = test_identity();
    let name = "u".repeat(MAX_USERNAME_LEN);
    let store = store_with(&[(name.as_str(), SECRET_A)]);
    let config = SecureConfig {
        max_auth_frame_bytes: MIN_AUTH_FRAME_BYTES,
        ..test_config()
    };
    let server = spawn_server(identity_of(&id), store, config.clone(), |server| {
        let mut conn = server.accept().expect("accept max-length username");
        let peer = conn.peer_identity().to_owned();
        let join = conn.recv_message().expect("recv join").expect("join");
        let mut authority = AuthoritativeServer::new(ServerConfig::default()).expect("authority");
        for reply in authority.handle_message(join) {
            conn.send_message(&reply).expect("send reply");
        }
        peer
    });
    let addr = server.addr;
    let connector =
        SecureConnector::new_with_config(&id.cert_pem, config).expect("connector with min cap");
    let mut client = connector
        .connect(addr, "localhost", &credentials(&name, SECRET_A), T)
        .expect("connect with 64-byte username at the minimum frame cap");
    assert_eq!(client.peer_identity(), name);
    client
        .send_message(&Message::Join(Join {
            client: ClientId::NONE,
            name: "u".to_owned(),
        }))
        .expect("send join");
    assert!(matches!(
        client.recv_message().expect("welcome").expect("present"),
        Message::Welcome(_)
    ));
    assert!(matches!(
        client.recv_message().expect("snapshot").expect("present"),
        Message::Snapshot(_)
    ));
    drop(client);
    assert_eq!(server.finish(), name);
}

#[test]
fn configured_limits_bound_link_frames_in_both_directions() {
    let id = test_identity();
    let store = store_with(&[("alice", SECRET_A)]);
    let server = spawn_server(identity_of(&id), store, test_config(), |server| {
        let mut conn = server.accept().expect("accept");
        let join = conn.recv_message().expect("recv join").expect("join");
        let mut authority = AuthoritativeServer::new(ServerConfig::default()).expect("authority");
        for reply in authority.handle_message(join) {
            conn.send_message(&reply).expect("server sends reply");
        }
        conn.peer_identity().to_owned()
    });
    let addr = server.addr;
    let client_config = SecureConfig {
        limits: Limits {
            max_frame_bytes: 64,
            ..Limits::default()
        },
        ..test_config()
    };
    let connector =
        SecureConnector::new_with_config(&id.cert_pem, client_config).expect("connector");
    let mut client = connector
        .connect(addr, "localhost", &credentials("alice", SECRET_A), T)
        .expect("connect");

    // Outbound cap: a Hello with a 60-byte name encodes to 78 bytes > 64, and
    // nothing may be written for it.
    let oversized_hello = Message::Hello(Hello {
        name: "x".repeat(60),
    });
    let error = client
        .send_message(&oversized_hello)
        .expect_err("outbound frame above limit");
    assert!(
        matches!(error, SecureError::LinkFrameTooLarge { limit: 64, .. }),
        "got {error:?}"
    );

    // A small Join fits, and so does the Welcome reply.
    client
        .send_message(&Message::Join(Join {
            client: ClientId::NONE,
            name: "al".to_owned(),
        }))
        .expect("small join fits");
    // The failed oversized send wrote nothing, so the first reply is Welcome.
    assert!(matches!(
        client.recv_message().expect("welcome").expect("present"),
        Message::Welcome(_)
    ));
    // The Snapshot reply is 123 bytes and exceeds the client's 64-byte limit.
    let error = client
        .recv_message()
        .expect_err("inbound frame above limit");
    assert!(
        matches!(
            error,
            SecureError::Link(WireError::FrameTooLarge { limit: 64, .. })
        ),
        "got {error:?}"
    );
    drop(client);
    assert_eq!(server.finish(), "alice");
}

#[test]
fn silent_client_times_out_during_handshake_and_server_recovers() {
    let id = test_identity();
    let store = store_with(&[("alice", SECRET_A)]);
    let config = SecureConfig {
        handshake_timeout: Duration::from_millis(500),
        ..test_config()
    };
    let (first_done_tx, first_done_rx) = mpsc::channel();
    let server = spawn_server(identity_of(&id), store, config, move |server| {
        let started = Instant::now();
        let first = server.accept();
        let elapsed = started.elapsed();
        let _ = first_done_tx.send(elapsed);
        let first = first
            .map(|conn| conn.peer_identity().to_owned())
            .map_err(|error| error.to_string());
        let second = server
            .accept()
            .map(|conn| conn.peer_identity().to_owned())
            .map_err(|error| error.to_string());
        (first, elapsed, second)
    });
    let addr = server.addr;

    // Connect and send nothing: the server must give up after its deadline.
    let silent = TcpStream::connect_timeout(&addr, T).expect("silent connect");
    let elapsed = first_done_rx
        .recv_timeout(WAIT)
        .expect("first accept did not finish in time");
    assert!(
        elapsed >= Duration::from_millis(200),
        "server gave up too early: {elapsed:?}"
    );
    assert!(
        elapsed < T,
        "server exceeded its handshake deadline: {elapsed:?}"
    );
    drop(silent);

    // The listener is still healthy for a correct client.
    let connector = connector_for(&id);
    let client = connector
        .connect(addr, "localhost", &credentials("alice", SECRET_A), T)
        .expect("valid client after silent timeout");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let (first, elapsed, second) = server.finish();
    let message = first.expect_err("silent client must fail");
    assert!(
        message.contains("timed out"),
        "expected timeout error, got {message}"
    );
    assert!(elapsed < T);
    assert_eq!(second, Ok("alice".to_owned()));
}

#[test]
fn client_that_completes_tls_but_skips_authentication_times_out() {
    let id = test_identity();
    let store = store_with(&[("alice", SECRET_A)]);
    let config = SecureConfig {
        handshake_timeout: Duration::from_millis(400),
        ..test_config()
    };
    let server = spawn_server(identity_of(&id), store, config, |server| {
        let started = Instant::now();
        let result = server
            .accept()
            .map(|conn| conn.peer_identity().to_owned())
            .map_err(|error| error.to_string());
        (result, started.elapsed())
    });
    let addr = server.addr;

    // Complete only the TLS handshake, then stay silent.
    let raw = raw_tls_client(addr, &id);
    let (result, elapsed) = server.finish();
    let message = result.expect_err("unauthenticated TLS client must fail");
    assert!(
        message.contains("timed out"),
        "expected authentication timeout, got {message}"
    );
    assert!(
        elapsed < T,
        "authentication wait exceeded deadline: {elapsed:?}"
    );
    drop(raw);
}

#[test]
fn public_types_can_move_across_threads() {
    fn assert_send<T: Send>() {}
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SecureServer>();
    assert_send_sync::<SecureConnector>();
    assert_send_sync::<AuthStore>();
    assert_send_sync::<ServerIdentity>();
    assert_send_sync::<AuthCredentials>();
    assert_send_sync::<SecureError>();
    assert_send::<SecureConnection>();
}

#[test]
fn sources_do_not_use_certificate_verification_bypasses() {
    let sources = [
        include_str!("../src/lib.rs"),
        include_str!("../src/auth.rs"),
        include_str!("../src/error.rs"),
        include_str!("../src/transport.rs"),
        include_str!("../src/password.rs"),
        include_str!("../src/rate_limit.rs"),
    ];
    for source in sources {
        for banned in [
            "with_custom_certificate_verifier",
            "ServerCertVerifier",
            "ClientCertVerifier",
            "danger_accept_invalid",
            "dangerous()",
            "verify_server_cert",
        ] {
            assert!(!source.contains(banned), "source contains {banned}");
        }
    }
}
