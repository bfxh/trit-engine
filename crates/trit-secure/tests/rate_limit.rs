//! End-to-end server rate limiting tests over real loopback TCP with short
//! deterministic-enough backoffs: threshold lockout, fast rejection before
//! expensive verification, recovery after backoff, success reset, garbage
//! connection resilience, and hot updates through `&SecureServer`.

mod common;

use std::io::Write;
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use trit_secure::{
    AuthCredentials, AuthStore, PasswordCredentials, RateLimitConfig, SecureConfig, SecureError,
    SecureServer, ServerAuth,
};

const ALICE_PASSWORD: &str = "correct horse battery";

fn limited_config(max_failures: u32, base_backoff_ms: u64) -> SecureConfig {
    SecureConfig {
        rate_limit: RateLimitConfig {
            max_failures,
            window: Duration::from_secs(60),
            base_backoff: Duration::from_millis(base_backoff_ms),
            max_backoff: Duration::from_secs(300),
            max_entries: 64,
        },
        ..test_config()
    }
}

#[test]
fn secure_config_default_rate_limit_and_validation() {
    let config = SecureConfig::default();
    assert_eq!(config.rate_limit, RateLimitConfig::default());
    assert!(config.validate().is_ok());

    let mut bad = SecureConfig::default();
    bad.rate_limit.base_backoff = Duration::ZERO;
    assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
    let mut bad = SecureConfig::default();
    bad.rate_limit.max_backoff = Duration::from_millis(1);
    bad.rate_limit.base_backoff = Duration::from_secs(1);
    assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
    let mut bad = SecureConfig::default();
    bad.rate_limit.max_entries = 0;
    assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
}

#[test]
fn server_rate_limits_same_ip_then_recovers_after_backoff() {
    let id = test_identity();
    let store = password_store(&[("alice", ALICE_PASSWORD)]);
    let identity = identity_of(&id);
    let config = limited_config(2, 200);
    let server = spawn_bound_server(
        move || SecureServer::bind_password_with_config("127.0.0.1:0", identity, store, config),
        |server| {
            let mut outcomes = Vec::new();
            for _ in 0..4 {
                let started = Instant::now();
                let accepted = server.accept().map(|conn| conn.peer_identity().to_owned());
                outcomes.push((accepted, started.elapsed()));
            }
            outcomes
        },
    );
    let addr = server.addr;
    let connector = connector_for(&id);
    let wrong = PasswordCredentials::new("alice", "wrong horse battery").unwrap();
    let good = PasswordCredentials::new("alice", ALICE_PASSWORD).unwrap();

    // Two failures reach max_failures=2 and lock the IP (and alice) for 200ms.
    for attempt in 0..2 {
        let error = connector
            .connect_password(addr, "localhost", &wrong, T)
            .expect_err("wrong password must fail");
        assert!(
            matches!(error, SecureError::AuthFailed),
            "attempt {attempt}: {error:?}"
        );
    }

    // The next connection with the *correct* password is rejected quickly
    // because the limiter is checked before TLS/Argon2 work.
    let error = connector
        .connect_password(addr, "localhost", &good, T)
        .expect_err("locked out peer must be rejected even with the right password");
    drop(error);

    // Wait for the 200ms backoff to expire (with margin for Windows timers).
    thread::sleep(Duration::from_millis(320));

    let client = connector
        .connect_password(addr, "localhost", &good, T)
        .expect("correct password accepted after backoff expired");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 4);
    let first = outcomes[0]
        .0
        .as_ref()
        .expect_err("first wrong password must fail");
    assert!(first.to_string().contains("authentication failed"));
    let second = outcomes[1]
        .0
        .as_ref()
        .expect_err("second wrong password must fail");
    assert!(second.to_string().contains("authentication failed"));

    match &outcomes[2].0 {
        Err(SecureError::RateLimited { retry_after }) => {
            assert!(
                *retry_after > Duration::ZERO,
                "retry_after must be positive"
            );
            assert!(
                *retry_after <= Duration::from_millis(200),
                "retry_after {retry_after:?} exceeds base backoff"
            );
        }
        other => panic!("expected RateLimited on the third connection, got {other:?}"),
    }
    assert!(
        outcomes[2].1 < Duration::from_millis(500),
        "rate-limited accept should return quickly, took {:?}",
        outcomes[2].1
    );
    assert!(
        matches!(&outcomes[3].0, Ok(name) if name == "alice"),
        "fourth connection must succeed after backoff, got {:?}",
        outcomes[3].0
    );
}

#[test]
fn server_success_resets_failure_counters() {
    let id = test_identity();
    let store = password_store(&[("alice", ALICE_PASSWORD)]);
    let identity = identity_of(&id);
    // Long backoff: if a success did not clear the counters, the second failure
    // would accumulate with the first across attempts and lock the IP.
    let config = limited_config(2, 60_000);
    let server = spawn_bound_server(
        move || SecureServer::bind_password_with_config("127.0.0.1:0", identity, store, config),
        |server| {
            (0..6)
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
    let good = PasswordCredentials::new("alice", ALICE_PASSWORD).unwrap();

    for round in 0..3 {
        let error = connector
            .connect_password(addr, "localhost", &wrong, T)
            .expect_err("wrong password");
        assert!(
            matches!(error, SecureError::AuthFailed),
            "round {round}: {error:?}"
        );
        let client = connector
            .connect_password(addr, "localhost", &good, T)
            .unwrap_or_else(|error| {
                panic!("round {round}: success must reset counters: {error:?}")
            });
        assert_eq!(client.peer_identity(), "alice");
        drop(client);
    }

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 6);
    for round in 0..3 {
        let failure = outcomes[round * 2]
            .as_ref()
            .expect_err("wrong password must fail");
        assert!(
            failure.contains("authentication failed"),
            "round {round}: {failure}"
        );
        assert_eq!(outcomes[round * 2 + 1], Ok("alice".to_owned()));
    }
}

#[test]
fn garbage_connections_do_not_permanently_block_legitimate_client() {
    let id = test_identity();
    let store = psk_store(&[("alice", SECRET_A)]);
    let identity = identity_of(&id);
    let config = limited_config(2, 120);
    let server = spawn_bound_server(
        move || SecureServer::bind_with_config("127.0.0.1:0", identity, store, config),
        |server| {
            (0..3)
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

    // Two garbage plaintext connections fail the TLS handshake and reach the
    // failure threshold, causing a short 120ms lockout.
    for _ in 0..2 {
        let mut raw = TcpStream::connect_timeout(&addr, T).expect("raw connect");
        raw.set_write_timeout(Some(T)).expect("write timeout");
        raw.set_read_timeout(Some(T)).expect("read timeout");
        raw.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .expect("write garbage");
        raw.flush().expect("flush garbage");
    }

    // Wait for both handshake failures to be recorded and the short lockout to
    // expire; the listener must still serve a legitimate client afterwards.
    thread::sleep(Duration::from_millis(350));

    let connector = connector_for(&id);
    let creds = AuthCredentials::new("alice", SECRET_A).unwrap();
    let client = connector
        .connect(addr, "localhost", &creds, T)
        .expect("legitimate client after garbage connections");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let outcomes = server.finish();
    assert_eq!(outcomes.len(), 3);
    assert!(outcomes[0].is_err(), "garbage connection must fail");
    assert!(outcomes[1].is_err(), "garbage connection must fail");
    assert_eq!(outcomes[2], Ok("alice".to_owned()));
}

#[test]
fn server_hot_updates_auth_and_config_through_interior_mutability() {
    let id = test_identity();
    let identity = identity_of(&id);
    let store = psk_store(&[("alice", SECRET_A)]);
    let config = test_config();
    let server = spawn_bound_server(
        move || SecureServer::bind_with_config("127.0.0.1:0", identity, store, config),
        |server| {
            let first = server
                .accept()
                .map(|conn| conn.peer_identity().to_owned())
                .map_err(|error| error.to_string());

            // Hot-swap credentials for future accepts (no &mut needed).
            let mut rotated = AuthStore::new();
            rotated
                .insert("alice", SECRET_B)
                .expect("insert rotated secret");
            server.replace_auth(ServerAuth::psk(rotated));

            // Hot-update config; invalid configs must be rejected atomically.
            let mut updated = server.config();
            updated.io_timeout = Duration::from_millis(1500);
            let update_result = server.update_config(updated);
            let mut bad = server.config();
            bad.io_timeout = Duration::ZERO;
            let bad_result = server.update_config(bad);
            let after_bad = server.config();

            let second = server
                .accept()
                .map(|conn| conn.peer_identity().to_owned())
                .map_err(|error| error.to_string());
            let third = server
                .accept()
                .map(|conn| conn.peer_identity().to_owned())
                .map_err(|error| error.to_string());
            (
                first,
                update_result,
                bad_result,
                second,
                third,
                after_bad.io_timeout,
                after_bad.rate_limit,
            )
        },
    );
    let addr = server.addr;
    let connector = connector_for(&id);

    // 1. Original secret works before the swap.
    let old = AuthCredentials::new("alice", SECRET_A).unwrap();
    let client = connector
        .connect(addr, "localhost", &old, T)
        .expect("first connect");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    // 2. After replace_auth the old secret is rejected...
    let old_again = AuthCredentials::new("alice", SECRET_A).unwrap();
    let error = connector
        .connect(addr, "localhost", &old_again, T)
        .expect_err("old secret must be rejected after hot swap");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    // 3. ...and the rotated secret works on the same listener.
    let new = AuthCredentials::new("alice", SECRET_B).unwrap();
    let client = connector
        .connect(addr, "localhost", &new, T)
        .expect("rotated secret");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let (first, update_result, bad_result, second, third, io_timeout, rate_limit) = server.finish();
    assert_eq!(first, Ok("alice".to_owned()));
    assert!(
        update_result.is_ok(),
        "valid update failed: {update_result:?}"
    );
    assert!(
        matches!(bad_result, Err(SecureError::InvalidConfig(_))),
        "invalid update must be rejected: {bad_result:?}"
    );
    assert!(
        second.is_err(),
        "old secret must fail after replacement: {second:?}"
    );
    assert_eq!(third, Ok("alice".to_owned()));
    assert_eq!(io_timeout, Duration::from_millis(1500));
    assert_eq!(rate_limit, RateLimitConfig::default());
}
