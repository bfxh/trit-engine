//! End-to-end password authentication tests over real loopback TCP and rustls:
//! `PasswordStore` policy/PHC/hash behaviour through the public API, success
//! and uniform failure paths, method dispatch, and server continuation after
//! protocol errors.

mod common;

use std::time::Duration;

use common::*;
use trit_link::{Hello, Message};
use trit_secure::{
    AuthCredentials, ClientCredentials, PasswordCredentials, PasswordHasherConfig, PasswordPolicy,
    PasswordStore, SecureConfig, SecureConnector, SecureError, SecureServer, ServerAuth,
    DEFAULT_MAX_USERS, DEFAULT_PASSWORD_MAX_BYTES, DEFAULT_PASSWORD_MIN_BYTES, MAX_PASSWORD_BYTES,
};

const ALICE_PASSWORD: &str = "correct horse battery";
const BOB_PASSWORD: &str = "p\u{e4}ss w\u{f6}rd \u{5bc6}\u{7801}";

#[test]
fn password_authentication_over_tls_roundtrip_and_peer_identity() {
    let id = test_identity();
    let store = password_store(&[("alice", ALICE_PASSWORD), ("bob", BOB_PASSWORD)]);
    let identity = identity_of(&id);
    // Exercises the `bind_password` convenience entry point (default config).
    let server = spawn_bound_server(
        move || SecureServer::bind_password("127.0.0.1:0", identity, store),
        |server| {
            let mut outcomes = Vec::new();
            for _ in 0..2 {
                let mut conn = server.accept().expect("accept password client");
                let peer = conn.peer_identity().to_owned();
                let has_cert = conn.has_peer_certificate();
                let cert_hash = conn.peer_cert_sha256();
                let message = conn.recv_message().expect("recv message").expect("message");
                let hello_ok = matches!(message, Message::Hello(_));
                let eof = conn.recv_message().expect("clean eof");
                outcomes.push((peer, has_cert, cert_hash, hello_ok, eof.is_none()));
            }
            outcomes
        },
    );
    let addr = server.addr;
    let connector = connector_for(&id);
    let server_cert_hash = cert_sha256_hex(&id.cert_pem);

    // alice via connect_password.
    let alice = PasswordCredentials::new("alice", ALICE_PASSWORD).expect("valid credentials");
    let mut client = connector
        .connect_password(addr, "localhost", &alice, T)
        .expect("alice password connect");
    assert_eq!(client.peer_identity(), "alice");
    assert!(client.is_client());
    assert!(client.has_peer_certificate());
    assert_eq!(client.peer_cert_sha256(), Some(server_cert_hash.clone()));
    let debug = format!("{client:?}");
    assert!(!debug.contains(ALICE_PASSWORD));
    client
        .send_message(&Message::Hello(Hello {
            name: "alice".to_owned(),
        }))
        .expect("send hello");
    drop(client);

    // bob (Unicode and spaces in the password) via the unified connect_with.
    let bob = PasswordCredentials::new("bob", BOB_PASSWORD).expect("valid credentials");
    let mut client = connector
        .connect_with(addr, "localhost", ClientCredentials::Password(&bob), T)
        .expect("bob password connect");
    assert_eq!(client.peer_identity(), "bob");
    assert_eq!(client.peer_cert_sha256(), Some(server_cert_hash));
    client
        .send_message(&Message::Hello(Hello {
            name: "bob".to_owned(),
        }))
        .expect("send hello");
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0].0, "alice");
    assert!(
        !outcomes[0].1,
        "plain listener must not see a client certificate"
    );
    assert_eq!(outcomes[0].2, None);
    assert!(outcomes[0].3);
    assert!(outcomes[0].4);
    assert_eq!(outcomes[1].0, "bob");
    assert!(!outcomes[1].1);
    assert_eq!(outcomes[1].2, None);
    assert!(outcomes[1].3);
    assert!(outcomes[1].4);
}

#[test]
fn wrong_password_unknown_user_and_short_password_fail_uniformly_then_valid_succeeds() {
    let id = test_identity();
    let store = password_store(&[("alice", ALICE_PASSWORD)]);
    let identity = identity_of(&id);
    let config = test_config();
    let server = spawn_bound_server(
        move || SecureServer::bind_password_with_config("127.0.0.1:0", identity, store, config),
        |server| {
            (0..5)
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
    let connector = connector_for(&id);

    // Wrong password for an existing user.
    let wrong = PasswordCredentials::new("alice", "wrong horse battery").unwrap();
    let error = connector
        .connect_password(addr, "localhost", &wrong, T)
        .expect_err("wrong password must fail");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    // Unknown user with the right password of another user.
    let unknown = PasswordCredentials::new("mallory", ALICE_PASSWORD).unwrap();
    let error = connector
        .connect_password(addr, "localhost", &unknown, T)
        .expect_err("unknown user must fail");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    // Password shorter than the policy minimum (but allowed by the client).
    let short = PasswordCredentials::new("alice", "short").unwrap();
    let error = connector
        .connect_password(addr, "localhost", &short, T)
        .expect_err("short password must fail");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    // A PSK client against a password-only server is rejected cleanly.
    let psk = AuthCredentials::new("alice", SECRET_A).unwrap();
    let error = connector
        .connect(addr, "localhost", &psk, T)
        .expect_err("PSK hello against password-only server must fail");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    // The listener remains usable for a valid password client.
    let good = PasswordCredentials::new("alice", ALICE_PASSWORD).unwrap();
    let client = connector
        .connect_password(addr, "localhost", &good, T)
        .expect("valid password after failures");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 5);
    for outcome in &outcomes[..3] {
        let message = outcome
            .as_ref()
            .expect_err("credential failure must not yield a connection");
        assert!(
            message.contains("authentication failed"),
            "unexpected server error: {message}"
        );
    }
    let method_error = outcomes[3]
        .as_ref()
        .expect_err("method mismatch must not yield a connection");
    assert!(
        method_error.contains("authentication"),
        "unexpected method mismatch error: {method_error}"
    );
    assert_eq!(outcomes[4], Ok("alice".to_owned()));

    // Client-side credential bounds: empty and over-128-byte passwords are
    // rejected before any connection is attempted.
    assert!(matches!(
        PasswordCredentials::new("alice", ""),
        Err(SecureError::InvalidPassword)
    ));
    let too_long = "x".repeat(MAX_PASSWORD_BYTES + 1);
    assert!(matches!(
        PasswordCredentials::new("alice", &too_long),
        Err(SecureError::InvalidPassword)
    ));
    for bad_user in ["", "bad name", "a/b", "caf\u{e9}"] {
        assert!(matches!(
            PasswordCredentials::new(bad_user, ALICE_PASSWORD),
            Err(SecureError::InvalidUsername)
        ));
    }
}

#[test]
fn password_client_against_psk_server_is_rejected_and_psk_still_works() {
    let id = test_identity();
    let store = psk_store(&[("alice", SECRET_A)]);
    let identity = identity_of(&id);
    let config = test_config();
    let server = spawn_bound_server(
        move || SecureServer::bind_with_config("127.0.0.1:0", identity, store, config),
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
    let addr = server.addr;
    let connector = connector_for(&id);

    let password = PasswordCredentials::new("alice", ALICE_PASSWORD).unwrap();
    let error = connector
        .connect_password(addr, "localhost", &password, T)
        .expect_err("password hello against PSK-only server must fail");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    let psk = AuthCredentials::new("alice", SECRET_A).unwrap();
    let client = connector
        .connect(addr, "localhost", &psk, T)
        .expect("PSK client still works after mismatch");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 2);
    let message = outcomes[0].as_ref().expect_err("method mismatch");
    assert!(message.contains("authentication"), "got {message}");
    assert_eq!(outcomes[1], Ok("alice".to_owned()));
}

#[test]
fn server_supports_psk_or_password_on_one_listener() {
    let id = test_identity();
    let psk = psk_store(&[("alice", SECRET_A)]);
    let passwords = password_store(&[("bob", ALICE_PASSWORD)]);
    let server_auth = ServerAuth::psk_or_password(psk, passwords);
    let identity = identity_of(&id);
    let config = test_config();
    let server = spawn_bound_server(
        move || SecureServer::bind_with_auth("127.0.0.1:0", identity, server_auth, config),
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
    let connector = connector_for(&id);

    // PSK alice succeeds.
    let alice_psk = AuthCredentials::new("alice", SECRET_A).unwrap();
    let client = connector
        .connect(addr, "localhost", &alice_psk, T)
        .expect("PSK alice");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    // Password bob succeeds.
    let bob_password = PasswordCredentials::new("bob", ALICE_PASSWORD).unwrap();
    let client = connector
        .connect_password(addr, "localhost", &bob_password, T)
        .expect("password bob");
    assert_eq!(client.peer_identity(), "bob");
    drop(client);

    // Password method naming a PSK-only user cannot fall back to PSK.
    let alice_password = PasswordCredentials::new("alice", ALICE_PASSWORD).unwrap();
    let error = connector
        .connect_password(addr, "localhost", &alice_password, T)
        .expect_err("alice has no password");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    // PSK method naming a password-only user cannot fall back to password.
    let bob_psk = AuthCredentials::new("bob", SECRET_B).unwrap();
    let error = connector
        .connect(addr, "localhost", &bob_psk, T)
        .expect_err("bob has no PSK");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 4);
    assert_eq!(outcomes[0], Ok("alice".to_owned()));
    assert_eq!(outcomes[1], Ok("bob".to_owned()));
    assert!(outcomes[2].is_err());
    assert!(outcomes[3].is_err());
}

#[test]
fn set_hash_imported_phc_authenticates_over_tls() {
    let id = test_identity();
    let source = PasswordStore::with_policy(test_password_policy()).expect("source store");
    let phc = source
        .hash_password("imported horse battery")
        .expect("hash password");
    assert!(phc.starts_with("$argon2id$v=19$"));
    let mut target = PasswordStore::with_policy(test_password_policy()).expect("target store");
    target.set_hash("alice", &phc).expect("import valid PHC");
    // Corrupted PHC is rejected and does not disturb imported credentials.
    assert!(matches!(
        target.set_hash("alice", &phc.replace("argon2id", "argon2i")),
        Err(SecureError::InvalidPasswordHash(_))
    ));
    assert!(target.verify_password("alice", "imported horse battery"));

    let identity = identity_of(&id);
    let config = test_config();
    let server = spawn_bound_server(
        move || SecureServer::bind_password_with_config("127.0.0.1:0", identity, target, config),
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
    let addr = server.addr;
    let connector = connector_for(&id);

    let wrong = PasswordCredentials::new("alice", "wrong horse battery").unwrap();
    assert!(matches!(
        connector.connect_password(addr, "localhost", &wrong, T),
        Err(SecureError::AuthFailed)
    ));
    let good = PasswordCredentials::new("alice", "imported horse battery").unwrap();
    let client = connector
        .connect_password(addr, "localhost", &good, T)
        .expect("imported hash authenticates");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let outcomes = server.finish();
    assert!(outcomes[0].is_err());
    assert_eq!(outcomes[1], Ok("alice".to_owned()));
}

#[test]
fn password_store_public_api_defaults_policy_and_errors() {
    // Production defaults are documented values; validation accepts them
    // without running a production-cost hash in this test.
    let default_policy = PasswordPolicy::default();
    assert_eq!(default_policy.min_bytes, DEFAULT_PASSWORD_MIN_BYTES);
    assert_eq!(default_policy.min_bytes, 8);
    assert_eq!(default_policy.max_bytes, DEFAULT_PASSWORD_MAX_BYTES);
    assert_eq!(default_policy.max_bytes, 128);
    assert_eq!(default_policy.hasher, PasswordHasherConfig::default());
    assert_eq!(
        default_policy.hasher,
        PasswordHasherConfig::new(19456, 2, 1)
    );
    assert!(default_policy.validate().is_ok());
    assert_eq!(PasswordHasherConfig::new(8, 1, 1).m_cost_kib, 8);

    let mut store =
        PasswordStore::with_capacity_and_policy(2, test_password_policy()).expect("store");
    assert_eq!(store.capacity(), 2);
    assert!(store.is_empty());
    assert_eq!(store.len(), 0);
    assert_eq!(store.policy(), &test_password_policy());

    // Username and password validation.
    assert!(matches!(
        store.set_password("bad name", ALICE_PASSWORD),
        Err(SecureError::InvalidUsername)
    ));
    for bad_password in ["", "seven77", "x".repeat(129).as_str()] {
        assert!(
            matches!(
                store.set_password("alice", bad_password),
                Err(SecureError::InvalidPassword)
            ),
            "password of {} bytes must be rejected",
            bad_password.len()
        );
    }
    assert!(store.is_empty());

    // Valid password, replacement, capacity, and removal.
    store
        .set_password("alice", "first password")
        .expect("set alice");
    store
        .set_password("bob", "second password")
        .expect("set bob");
    assert_eq!(store.len(), 2);
    assert!(matches!(
        store.set_password("carol", "third password"),
        Err(SecureError::PasswordStoreFull { limit: 2 })
    ));
    store
        .set_password("alice", "replaced password")
        .expect("replace at capacity");
    assert_eq!(store.len(), 2);
    assert!(!store.verify_password("alice", "first password"));
    assert!(store.verify_password("alice", "replaced password"));
    assert!(store.verify_password("bob", "second password"));
    assert!(!store.verify_password("mallory", "second password"));
    assert!(store.remove("bob"));
    assert!(!store.remove("bob"));
    assert_eq!(store.len(), 1);
    store
        .set_password("carol", "third password")
        .expect("room after removal");

    // `hash_password` + `set_hash`: two hashes of the same password differ
    // (random salt) and both verify after import; corrupted PHC is rejected.
    let hash_source = PasswordStore::with_policy(test_password_policy()).expect("hash source");
    let first_hash = hash_source.hash_password("same password").expect("hash");
    let second_hash = hash_source.hash_password("same password").expect("hash");
    assert_ne!(first_hash, second_hash);
    let mut imported = PasswordStore::with_policy(test_password_policy()).expect("store");
    imported.set_hash("alice", &first_hash).expect("import");
    imported.set_hash("bob", &second_hash).expect("import");
    assert!(imported.verify_password("alice", "same password"));
    assert!(imported.verify_password("bob", "same password"));
    for bad in [
        String::new(),
        "not a phc string".to_owned(),
        first_hash.replace("argon2id", "argon2i"),
        first_hash.replace("v=19", "v=16"),
        first_hash.replace("m=8", "m=999999999"),
        first_hash.replace("m=8,t=1,p=1", "t=1,p=1"),
        format!("{first_hash}$extra"),
    ] {
        assert!(
            matches!(
                imported.set_hash("alice", &bad),
                Err(SecureError::InvalidPasswordHash(_))
            ),
            "bad PHC {bad:?} must be rejected"
        );
    }
    assert!(imported.verify_password("alice", "same password"));

    // Debug never prints passwords, hashes, or stored usernames.
    let debug = format!("{imported:?}");
    assert!(debug.contains("PasswordStore"));
    assert!(!debug.contains("$argon2"));
    assert!(!debug.contains("alice"));
    assert!(!debug.contains("same password"));
    let creds = PasswordCredentials::new("alice", "same password").unwrap();
    let debug = format!("{creds:?}");
    assert!(debug.contains("alice"));
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains("same password"));

    // Invalid policy / hasher configurations are rejected.
    assert!(matches!(
        PasswordStore::with_capacity_and_policy(
            4,
            PasswordPolicy {
                min_bytes: 0,
                ..test_password_policy()
            }
        ),
        Err(SecureError::InvalidConfig(_))
    ));
    assert!(matches!(
        PasswordStore::with_policy(PasswordPolicy {
            max_bytes: 129,
            ..test_password_policy()
        }),
        Err(SecureError::InvalidConfig(_))
    ));
    assert!(matches!(
        PasswordStore::with_policy(PasswordPolicy {
            hasher: PasswordHasherConfig::new(0, 1, 1),
            ..test_password_policy()
        }),
        Err(SecureError::InvalidConfig(_))
    ));
    assert_eq!(
        PasswordStore::with_capacity_and_policy(4, test_password_policy())
            .expect("store")
            .capacity(),
        4
    );
    assert_eq!(
        PasswordStore::with_policy(test_password_policy())
            .expect("store")
            .capacity(),
        DEFAULT_MAX_USERS
    );
    assert_eq!(DEFAULT_MAX_USERS, 1024);
}

#[test]
fn password_config_validation_rejects_invalid_rate_limit_through_secure_config() {
    let id = test_identity();
    let mut config = SecureConfig::default();
    config.rate_limit.max_failures = 0;
    assert!(matches!(
        config.validate(),
        Err(SecureError::InvalidConfig(_))
    ));
    let password = PasswordCredentials::new("alice", ALICE_PASSWORD).unwrap();
    let connector = connector_for(&id);
    let unused: std::net::SocketAddr = "127.0.0.1:9".parse().expect("addr");
    assert!(matches!(
        connector.connect_password(unused, "localhost", &password, Duration::ZERO),
        Err(SecureError::InvalidConfig(_))
    ));
    let identity = identity_of(&id);
    let store = password_store(&[("alice", ALICE_PASSWORD)]);
    assert!(matches!(
        SecureServer::bind_password_with_config("127.0.0.1:0", identity, store, config),
        Err(SecureError::InvalidConfig(_))
    ));
    assert!(matches!(
        SecureConnector::new_with_config(&id.cert_pem, {
            let mut bad = test_config();
            bad.rate_limit.max_entries = 0;
            bad
        }),
        Err(SecureError::InvalidConfig(_))
    ));
}
