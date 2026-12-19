//! End-to-end mutual TLS tests over real loopback TCP and rustls:
//! rcgen CA-signed server and client certificates, mandatory client
//! certificate verification, peer certificate evidence, failure isolation,
//! and non-mTLS compatibility.

mod common;

use common::*;
use trit_secure::{
    AuthCredentials, ClientIdentity, PasswordCredentials, SecureConnector, SecureError,
    SecureServer, ServerAuth,
};

#[test]
fn mtls_psk_success_exposes_verified_peer_certificates() {
    let ca = TestCa::new("trit-secure test CA");
    let ca_pem = ca.cert_pem();
    let server_id = ca.issue_server();
    let client_id = ca.issue_client("client-1");
    let server_cert_hash = cert_sha256_hex(&server_id.cert_pem);
    let client_cert_hash = cert_sha256_hex(&client_id.cert_pem);

    let identity = identity_of(&server_id);
    let store = psk_store(&[("alice", SECRET_A)]);
    let config = test_config();
    let bind_ca = ca_pem.clone();
    let server = spawn_bound_server(
        move || {
            SecureServer::bind_mtls_with_config("127.0.0.1:0", identity, store, &bind_ca, config)
        },
        |server| {
            let mut conn = server.accept().expect("accept mTLS PSK client");
            assert!(!conn.is_client());
            let peer = conn.peer_identity().to_owned();
            let has_cert = conn.has_peer_certificate();
            let cert_hash = conn.peer_cert_sha256();
            let message = conn.recv_message().expect("recv message").expect("message");
            let hello_ok = matches!(message, trit_link::Message::Hello(_));
            let eof = conn.recv_message().expect("clean eof");
            (peer, has_cert, cert_hash, hello_ok, eof.is_none())
        },
    );
    let addr = server.addr;

    // ClientIdentity parses PEM and redacts the private key in Debug.
    let identity_value =
        ClientIdentity::from_pem(&client_id.cert_pem, &client_id.key_pem).expect("client identity");
    assert_eq!(identity_value.certificate_count(), 1);
    let debug = format!("{identity_value:?}");
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains("PRIVATE KEY"));
    let key_body_line = client_id
        .key_pem
        .lines()
        .find(|line| !line.starts_with("-----"))
        .expect("key body line");
    assert!(!debug.contains(key_body_line));
    drop(identity_value);

    let connector =
        SecureConnector::with_client_identity(&ca_pem, &client_id.cert_pem, &client_id.key_pem)
            .expect("mTLS connector");
    let debug = format!("{connector:?}");
    assert!(!debug.contains("PRIVATE KEY"));
    assert!(!debug.contains(key_body_line));

    let creds = AuthCredentials::new("alice", SECRET_A).unwrap();
    let mut client = connector
        .connect(addr, "localhost", &creds, T)
        .expect("mTLS PSK connect");
    assert_eq!(client.peer_identity(), "alice");
    assert!(client.is_client());
    assert!(client.has_peer_certificate());
    assert_eq!(client.peer_cert_sha256(), Some(server_cert_hash));
    let sha = client.peer_cert_sha256().expect("server cert hash");
    assert_eq!(sha.len(), 64);
    assert!(sha
        .chars()
        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    client
        .send_message(&trit_link::Message::Hello(trit_link::Hello {
            name: "alice".to_owned(),
        }))
        .expect("send hello");
    drop(client);

    let (peer, has_cert, cert_hash, hello_ok, clean_eof) = server.finish();
    assert_eq!(peer, "alice");
    assert!(has_cert);
    assert_eq!(cert_hash, Some(client_cert_hash));
    assert!(hello_ok);
    assert!(clean_eof);
}

#[test]
fn mtls_rejects_missing_wrong_ca_and_self_signed_clients_then_accepts_valid() {
    let ca = TestCa::new("trusted client CA");
    let other_ca = TestCa::new("untrusted client CA");
    let ca_pem = ca.cert_pem();
    let server_id = ca.issue_server();
    let valid_client = ca.issue_client("client-ok");
    let wrong_ca_client = other_ca.issue_client("client-wrong-ca");
    let self_signed_client = test_identity();
    let valid_client_hash = cert_sha256_hex(&valid_client.cert_pem);

    let identity = identity_of(&server_id);
    let store = psk_store(&[("alice", SECRET_A)]);
    let config = test_config();
    let bind_ca = ca_pem.clone();
    let server = spawn_bound_server(
        move || {
            SecureServer::bind_mtls_with_config("127.0.0.1:0", identity, store, &bind_ca, config)
        },
        |server| {
            (0..4)
                .map(|_| {
                    server
                        .accept()
                        .map(|conn| (conn.peer_identity().to_owned(), conn.peer_cert_sha256()))
                        .map_err(|error| {
                            (
                                error.to_string(),
                                matches!(error, SecureError::AuthFailed | SecureError::Auth(_)),
                            )
                        })
                })
                .collect::<Vec<_>>()
        },
    );
    let addr = server.addr;
    let creds = AuthCredentials::new("alice", SECRET_A).unwrap();

    // 1. No client certificate at all: the mTLS server rejects the handshake.
    let no_cert_connector = SecureConnector::new(&ca_pem).expect("plain connector");
    let error = no_cert_connector
        .connect(addr, "localhost", &creds, T)
        .expect_err("missing client certificate must be rejected");
    drop(error);

    // 2. Client certificate issued by a different CA.
    let wrong_ca_connector = SecureConnector::with_client_identity(
        &ca_pem,
        &wrong_ca_client.cert_pem,
        &wrong_ca_client.key_pem,
    )
    .expect("connector with wrong-CA client identity");
    let error = wrong_ca_connector
        .connect(addr, "localhost", &creds, T)
        .expect_err("client certificate from another CA must be rejected");
    drop(error);

    // 3. Self-signed client leaf (not a CA in the server's trust store).
    let self_signed_connector = SecureConnector::with_client_identity(
        &ca_pem,
        &self_signed_client.cert_pem,
        &self_signed_client.key_pem,
    )
    .expect("connector with self-signed client identity");
    let error = self_signed_connector
        .connect(addr, "localhost", &creds, T)
        .expect_err("self-signed client leaf must be rejected");
    drop(error);

    // 4. The same listener still accepts a valid CA-signed client.
    let valid_connector = SecureConnector::with_client_identity(
        &ca_pem,
        &valid_client.cert_pem,
        &valid_client.key_pem,
    )
    .expect("connector with valid client identity");
    let client = valid_connector
        .connect(addr, "localhost", &creds, T)
        .expect("valid mTLS client after rejections");
    assert_eq!(client.peer_identity(), "alice");
    assert!(client.has_peer_certificate());
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 4);
    for outcome in &outcomes[..3] {
        let (message, was_auth_error) = outcome
            .as_ref()
            .expect_err("rejected client certificate must not yield a connection");
        assert!(
            !*was_auth_error,
            "rejection must happen at the TLS layer, not authentication: {message}"
        );
    }
    assert_eq!(
        outcomes[3],
        Ok(("alice".to_owned(), Some(valid_client_hash)))
    );
}

#[test]
fn mtls_password_success_and_failures() {
    let ca = TestCa::new("mTLS password CA");
    let ca_pem = ca.cert_pem();
    let server_id = ca.issue_server();
    let client_id = ca.issue_client("client-pw");
    let server_cert_hash = cert_sha256_hex(&server_id.cert_pem);
    let client_cert_hash = cert_sha256_hex(&client_id.cert_pem);

    let identity = identity_of(&server_id);
    let store = password_store(&[("alice", "correct horse battery")]);
    let bind_ca = ca_pem.clone();
    // Exercises the `bind_password_mtls` convenience entry point.
    let server = spawn_bound_server(
        move || SecureServer::bind_password_mtls("127.0.0.1:0", identity, store, &bind_ca),
        |server| {
            (0..3)
                .map(|_| {
                    server
                        .accept()
                        .map(|conn| (conn.peer_identity().to_owned(), conn.peer_cert_sha256()))
                        .map_err(|error| error.to_string())
                })
                .collect::<Vec<_>>()
        },
    );
    let addr = server.addr;

    // 1. Valid client certificate, wrong password: authentication fails after
    //    the TLS layer succeeded.
    let mtls_connector =
        SecureConnector::with_client_identity(&ca_pem, &client_id.cert_pem, &client_id.key_pem)
            .expect("mTLS connector");
    let wrong = PasswordCredentials::new("alice", "wrong horse battery").unwrap();
    let error = mtls_connector
        .connect_password(addr, "localhost", &wrong, T)
        .expect_err("wrong password must fail");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    // 2. Correct password but no client certificate: TLS rejects first, the
    //    password is never verified.
    let plain_connector = SecureConnector::new(&ca_pem).expect("plain connector");
    let good = PasswordCredentials::new("alice", "correct horse battery").unwrap();
    let error = plain_connector
        .connect_password(addr, "localhost", &good, T)
        .expect_err("missing client certificate must fail before password auth");
    assert!(
        !matches!(error, SecureError::AuthFailed),
        "missing client certificate should fail at TLS, got AuthFailed"
    );

    // 3. Valid client certificate and correct password.
    let mut client = mtls_connector
        .connect_password(addr, "localhost", &good, T)
        .expect("mTLS password connect");
    assert_eq!(client.peer_identity(), "alice");
    assert!(client.has_peer_certificate());
    assert_eq!(client.peer_cert_sha256(), Some(server_cert_hash));
    client
        .send_message(&trit_link::Message::Hello(trit_link::Hello {
            name: "alice".to_owned(),
        }))
        .expect("send hello");
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 3);
    let first = outcomes[0].as_ref().expect_err("wrong password");
    assert!(first.contains("authentication failed"), "got {first}");
    let second = outcomes[1].as_ref().expect_err("missing client cert");
    assert!(
        second.contains("TLS") || second.contains("I/O"),
        "got {second}"
    );
    assert_eq!(
        outcomes[2],
        Ok(("alice".to_owned(), Some(client_cert_hash)))
    );
}

#[test]
fn mtls_material_validation_and_client_identity_errors() {
    let ca = TestCa::new("validation CA");
    let ca_pem = ca.cert_pem();
    let server_id = ca.issue_server();
    let client_id = ca.issue_client("client");
    let other_client = ca.issue_client("other-client");

    // Server client-root PEM must be non-empty, certificate-only, and usable.
    let bad_roots = [
        String::new(),
        "   \n\t".to_owned(),
        "not pem at all".to_owned(),
        client_id.key_pem.clone(),
        "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".to_owned(),
    ];
    for bad in &bad_roots {
        let identity = identity_of(&server_id);
        assert!(
            matches!(
                SecureServer::bind_mtls("127.0.0.1:0", identity, psk_store(&[]), bad),
                Err(SecureError::TlsMaterial(_))
            ),
            "bind_mtls accepted roots {bad:?}"
        );
        let identity = identity_of(&server_id);
        let store = password_store(&[]);
        assert!(
            matches!(
                SecureServer::bind_password_mtls("127.0.0.1:0", identity, store, bad),
                Err(SecureError::TlsMaterial(_))
            ),
            "bind_password_mtls accepted roots {bad:?}"
        );
        let identity = identity_of(&server_id);
        let auth = ServerAuth::psk(psk_store(&[]));
        let config = test_config();
        assert!(matches!(
            SecureServer::bind_mtls_with_auth("127.0.0.1:0", identity, auth, bad, config),
            Err(SecureError::TlsMaterial(_))
        ));
    }

    // Client identity PEM errors.
    for bad in ["", "   ", "not pem"] {
        assert!(matches!(
            ClientIdentity::from_pem(bad, &client_id.key_pem),
            Err(SecureError::TlsMaterial(_))
        ));
        assert!(matches!(
            ClientIdentity::from_pem(&client_id.cert_pem, bad),
            Err(SecureError::TlsMaterial(_))
        ));
        assert!(matches!(
            SecureConnector::with_client_identity(&ca_pem, bad, &client_id.key_pem),
            Err(SecureError::TlsMaterial(_))
        ));
        assert!(matches!(
            SecureConnector::with_client_identity(&ca_pem, &client_id.cert_pem, bad),
            Err(SecureError::TlsMaterial(_))
        ));
        assert!(matches!(
            SecureConnector::with_client_identity(bad, &client_id.cert_pem, &client_id.key_pem),
            Err(SecureError::TlsMaterial(_))
        ));
    }
    // Swapped/mismatched key is rejected at connector construction.
    assert!(matches!(
        SecureConnector::with_client_identity(&ca_pem, &client_id.key_pem, &client_id.key_pem),
        Err(SecureError::TlsMaterial(_))
    ));
    assert!(matches!(
        SecureConnector::with_client_identity(&ca_pem, &client_id.cert_pem, &other_client.key_pem),
        Err(SecureError::TlsMaterial(_))
    ));
    // Invalid config is rejected before any TLS material handling.
    let mut bad_config = test_config();
    bad_config.handshake_timeout = std::time::Duration::ZERO;
    assert!(matches!(
        SecureServer::bind_mtls_with_config(
            "127.0.0.1:0",
            identity_of(&server_id),
            psk_store(&[]),
            &ca_pem,
            bad_config.clone()
        ),
        Err(SecureError::InvalidConfig(_))
    ));
    assert!(matches!(
        SecureConnector::with_client_identity_and_config(
            &ca_pem,
            &client_id.cert_pem,
            &client_id.key_pem,
            bad_config
        ),
        Err(SecureError::InvalidConfig(_))
    ));

    // Valid material still works.
    assert!(ClientIdentity::from_pem(&client_id.cert_pem, &client_id.key_pem).is_ok());
    assert!(SecureConnector::with_client_identity(
        &ca_pem,
        &client_id.cert_pem,
        &client_id.key_pem
    )
    .is_ok());
}

#[test]
fn mtls_server_trusts_multiple_client_roots() {
    let ca_server = TestCa::new("server CA");
    let ca_client_a = ca_server.cert_pem();
    let ca_client_b = TestCa::new("second client CA");
    let server_id = ca_server.issue_server();
    let client_a = ca_server.issue_client("client-server-ca");
    let client_b = ca_client_b.issue_client("client-second-ca");
    let client_a_hash = cert_sha256_hex(&client_a.cert_pem);
    let client_b_hash = cert_sha256_hex(&client_b.cert_pem);
    let client_roots = format!("{}{}", ca_server.cert_pem(), ca_client_b.cert_pem());

    let identity = identity_of(&server_id);
    let store = psk_store(&[("alice", SECRET_A)]);
    let roots_for_bind = client_roots.clone();
    // Exercises the `bind_mtls` convenience entry point (default config).
    let server = spawn_bound_server(
        move || SecureServer::bind_mtls("127.0.0.1:0", identity, store, &roots_for_bind),
        |server| {
            (0..2)
                .map(|_| {
                    server
                        .accept()
                        .map(|conn| (conn.peer_identity().to_owned(), conn.peer_cert_sha256()))
                        .map_err(|error| error.to_string())
                })
                .collect::<Vec<_>>()
        },
    );
    let addr = server.addr;
    let creds = AuthCredentials::new("alice", SECRET_A).unwrap();

    // Client verifies the server with the server CA only, presents a client
    // certificate issued by the second CA that the server trusts.
    let connector_b =
        SecureConnector::with_client_identity(&ca_client_a, &client_b.cert_pem, &client_b.key_pem)
            .expect("client from second CA");
    let client = connector_b
        .connect(addr, "localhost", &creds, T)
        .expect("client certificate from second trusted root");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    // Client from the first CA, using the explicit-config constructor.
    let connector_a = SecureConnector::with_client_identity_and_config(
        &ca_client_a,
        &client_a.cert_pem,
        &client_a.key_pem,
        test_config(),
    )
    .expect("client from first CA");
    let client = connector_a
        .connect(addr, "localhost", &creds, T)
        .expect("client certificate from first trusted root");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0], Ok(("alice".to_owned(), Some(client_b_hash))));
    assert_eq!(outcomes[1], Ok(("alice".to_owned(), Some(client_a_hash))));
}

#[test]
fn non_mtls_server_ignores_client_certificate() {
    let server_id = test_identity();
    let ca = TestCa::new("unrelated CA");
    let client_id = ca.issue_client("ignored-client");
    let identity = identity_of(&server_id);
    let store = psk_store(&[("alice", SECRET_A)]);
    let config = test_config();
    let server = spawn_bound_server(
        move || SecureServer::bind_with_config("127.0.0.1:0", identity, store, config),
        |server| {
            (0..2)
                .map(|_| {
                    server
                        .accept()
                        .map(|conn| {
                            (
                                conn.peer_identity().to_owned(),
                                conn.has_peer_certificate(),
                                conn.peer_cert_sha256(),
                            )
                        })
                        .map_err(|error| error.to_string())
                })
                .collect::<Vec<_>>()
        },
    );
    let addr = server.addr;
    let creds = AuthCredentials::new("alice", SECRET_A).unwrap();
    let server_cert_hash = cert_sha256_hex(&server_id.cert_pem);

    // A connector configured with a client certificate still succeeds against
    // a plain server, which never requests one.
    let with_cert = SecureConnector::with_client_identity(
        &server_id.cert_pem,
        &client_id.cert_pem,
        &client_id.key_pem,
    )
    .expect("connector with client identity");
    let client = with_cert
        .connect(addr, "localhost", &creds, T)
        .expect("client cert ignored by plain server");
    assert_eq!(client.peer_identity(), "alice");
    assert!(client.has_peer_certificate());
    assert_eq!(client.peer_cert_sha256(), Some(server_cert_hash.clone()));
    drop(client);

    // The classic no-certificate connector behaves exactly as before.
    let plain = connector_for(&server_id);
    let client = plain
        .connect(addr, "localhost", &creds, T)
        .expect("plain connect");
    assert_eq!(client.peer_identity(), "alice");
    assert_eq!(client.peer_cert_sha256(), Some(server_cert_hash));
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0], Ok(("alice".to_owned(), false, None)));
    assert_eq!(outcomes[1], Ok(("alice".to_owned(), false, None)));
}

#[test]
fn mtls_client_still_verifies_server_certificate_and_name() {
    let ca = TestCa::new("server CA");
    let ca_pem = ca.cert_pem();
    let other_ca = TestCa::new("unrelated CA");
    let server_id = ca.issue_server();
    let client_id = ca.issue_client("client-verifies-server");
    let identity = identity_of(&server_id);
    let store = psk_store(&[("alice", SECRET_A)]);
    let config = test_config();
    let bind_ca = ca_pem.clone();
    let server = spawn_bound_server(
        move || {
            SecureServer::bind_mtls_with_config("127.0.0.1:0", identity, store, &bind_ca, config)
        },
        |server| {
            (0..4)
                .map(|_| {
                    server
                        .accept()
                        .map(|conn| conn.peer_identity().to_owned())
                        .map_err(|error| error.to_string())
                })
                .collect::<Vec<_>>()
        },
    );
    let addr = server.addr;
    let creds = AuthCredentials::new("alice", SECRET_A).unwrap();

    // Client identity does not weaken server trust: wrong root fails.
    let wrong_root = SecureConnector::with_client_identity(
        &other_ca.cert_pem(),
        &client_id.cert_pem,
        &client_id.key_pem,
    )
    .expect("connector with unrelated root");
    let error = wrong_root
        .connect(addr, "localhost", &creds, T)
        .expect_err("untrusted server must fail despite valid client identity");
    assert!(matches!(error, SecureError::Tls(_)), "got {error:?}");

    // Correct root but wrong hostname / IP literal fail name verification.
    let connector =
        SecureConnector::with_client_identity(&ca_pem, &client_id.cert_pem, &client_id.key_pem)
            .expect("mTLS connector");
    let error = connector
        .connect(addr, "other.example", &creds, T)
        .expect_err("hostname mismatch must fail");
    assert!(matches!(error, SecureError::Tls(_)), "got {error:?}");
    let error = connector
        .connect(addr, "127.0.0.1", &creds, T)
        .expect_err("IP SAN mismatch must fail");
    assert!(matches!(error, SecureError::Tls(_)), "got {error:?}");

    // Valid server name and root still succeed on the same listener.
    let client = connector
        .connect(addr, "localhost", &creds, T)
        .expect("valid mTLS connect after TLS failures");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 4);
    assert!(outcomes[0].is_err());
    assert!(outcomes[1].is_err());
    assert!(outcomes[2].is_err());
    assert_eq!(outcomes[3], Ok("alice".to_owned()));
}
