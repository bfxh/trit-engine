//! Online rotation tests for `trit-secure`: multi-version PSK key ids with
//! grace/retire, hot password updates, TLS identity and mTLS client-root
//! rotation, protocol version 3 rejection of old frames, and connection
//! survival across rotations. Every test uses real loopback TCP, real rustls
//! TLS, bounded timeouts, and joined server threads.

mod common;

use std::io::{Read, Write};
use std::sync::Arc;
use std::thread;

use common::*;
use trit_link::{Hello, Message};
use trit_secure::{
    AuthCredentials, AuthStore, PasswordCredentials, PskKeyId, SecureConnector, SecureError,
    SecureServer, ServerAuth, ServerIdentity, AUTH_SECRET_LEN, MAX_PSK_KEYS_PER_USER,
};

type Outcome = Result<String, String>;
type CertifiedOutcome = Result<(String, Option<String>), String>;

const SECRET_C: [u8; AUTH_SECRET_LEN] = [0xC3; AUTH_SECRET_LEN];

fn psk(name: &str, secret: [u8; AUTH_SECRET_LEN], key_id: PskKeyId) -> AuthCredentials {
    AuthCredentials::new_with_key_id(name, secret, key_id).expect("valid PSK credentials")
}

fn accept_outcome(server: &SecureServer) -> Outcome {
    server
        .accept()
        .map(|conn| conn.peer_identity().to_owned())
        .map_err(|error| error.to_string())
}

fn accept_certified(server: &SecureServer) -> CertifiedOutcome {
    server
        .accept()
        .map(|conn| (conn.peer_identity().to_owned(), conn.peer_cert_sha256()))
        .map_err(|error| error.to_string())
}

fn assert_auth_failed(result: Result<trit_secure::SecureConnection, SecureError>, what: &str) {
    let error = result.expect_err(&format!("{what}: connection must fail"));
    assert!(
        matches!(error, SecureError::AuthFailed),
        "{what}: expected AuthFailed, got {error:?}"
    );
}

fn assert_failed_outcome(outcome: &Outcome, what: &str) {
    let message = outcome
        .as_ref()
        .expect_err(&format!("{what}: server must reject the connection"));
    assert!(
        message.contains("authentication failed"),
        "{what}: unexpected server error: {message}"
    );
}

fn raw_frame(kind: u8, version: u8, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![kind, version];
    body.extend_from_slice(payload);
    let mut out = Vec::new();
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn old_style_hello_payload(name: &[u8], nonce: &[u8; 32], key_id: Option<u32>) -> Vec<u8> {
    let mut payload = vec![1u8, name.len() as u8]; // method PSK
    payload.extend_from_slice(name);
    payload.extend_from_slice(nonce);
    if let Some(key_id) = key_id {
        payload.extend_from_slice(&key_id.to_le_bytes());
    }
    payload
}

#[test]
fn psk_store_rotation_rules_and_errors() {
    let mut store = AuthStore::new();
    assert_eq!(store.max_keys_per_user(), MAX_PSK_KEYS_PER_USER);
    assert_eq!(MAX_PSK_KEYS_PER_USER, 4);
    assert!(matches!(
        store.rotate_psk("alice", SECRET_B),
        Err(SecureError::UnknownUser)
    ));
    store.insert("alice", SECRET_A).expect("insert alice");
    let initial = store.psk_keys("alice");
    assert_eq!(initial.len(), 1);
    assert!(initial[0].current);
    assert_eq!(initial[0].id, PskKeyId(1));
    // AuthCredentials::new requests the current key (0); new_with_key_id pins.
    let default = AuthCredentials::new("alice", SECRET_A).expect("default credentials");
    assert_eq!(default.key_id(), PskKeyId::CURRENT);
    assert!(default.key_id().is_current());
    let pinned = AuthCredentials::new_with_key_id("alice", SECRET_A, PskKeyId(7))
        .expect("pinned credentials");
    assert_eq!(pinned.key_id(), PskKeyId(7));
    assert_eq!(format!("{}", PskKeyId(7)), "7");
    assert!(PskKeyId(7) > PskKeyId(6));
    let debug = format!("{pinned:?}");
    assert!(debug.contains("key_id: PskKeyId(7)"));
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains("a1a1"));
    let store_debug = format!("{store:?}");
    assert!(!store_debug.contains("alice"));
    assert!(!store_debug.contains("a1a1"));

    // Rotate repeatedly up to the per-user limit (default 4 keys).
    let mut ids = vec![initial[0].id];
    while ids.len() < MAX_PSK_KEYS_PER_USER {
        let secret = [ids.len() as u8 + 0x10; AUTH_SECRET_LEN];
        let id = store
            .rotate_psk("alice", secret)
            .expect("rotate within limit");
        assert!(id > *ids.last().expect("previous id"));
        ids.push(id);
    }
    let keys = store.psk_keys("alice");
    assert_eq!(keys.len(), MAX_PSK_KEYS_PER_USER);
    for (index, info) in keys.iter().enumerate() {
        assert_eq!(info.id, ids[index]);
        assert_eq!(info.current, index + 1 == MAX_PSK_KEYS_PER_USER);
    }
    assert_eq!(keys.iter().filter(|info| info.current).count(), 1);

    // Rotating beyond the limit fails explicitly and keeps every old key.
    let error = store
        .rotate_psk("alice", SECRET_B)
        .expect_err("limit exceeded");
    assert!(
        matches!(error, SecureError::PskKeyLimitExceeded { limit } if limit == MAX_PSK_KEYS_PER_USER),
        "unexpected error: {error:?}"
    );
    let text = error.to_string();
    assert!(!text.contains("a1a1") && !text.contains("b2b2"));
    let after_limit = store.psk_keys("alice");
    assert_eq!(after_limit, keys);

    // Cannot retire the current key or the reserved id 0.
    let current_id = keys
        .iter()
        .find(|info| info.current)
        .expect("current key")
        .id;
    assert!(matches!(
        store.retire_psk("alice", current_id),
        Err(SecureError::CannotRetireCurrentPskKey)
    ));
    assert!(matches!(
        store.retire_psk("alice", PskKeyId::CURRENT),
        Err(SecureError::CannotRetireCurrentPskKey)
    ));
    // Unknown key ids and unknown users are reported as Ok(false).
    assert!(matches!(
        store.retire_psk("alice", PskKeyId(999)),
        Ok(false)
    ));
    assert!(matches!(
        store.retire_psk("mallory", PskKeyId(1)),
        Ok(false)
    ));
    // Retiring a previous key removes it and frees room for a fresh rotation.
    let oldest = keys[0].id;
    assert!(matches!(store.retire_psk("alice", oldest), Ok(true)));
    assert!(matches!(store.retire_psk("alice", oldest), Ok(false)));
    assert!(!store.psk_keys("alice").iter().any(|info| info.id == oldest));
    let fresh = store
        .rotate_psk("alice", [0x77; AUTH_SECRET_LEN])
        .expect("rotation after retire");
    assert!(
        fresh > current_id,
        "new key ids must be strictly greater than every previous id"
    );

    // Removing the user removes every key; a new insert never reuses old ids.
    assert!(store.remove("alice"));
    assert!(store.psk_keys("alice").is_empty());
    assert!(matches!(
        store.rotate_psk("alice", SECRET_A),
        Err(SecureError::UnknownUser)
    ));
    store.insert("alice", SECRET_A).expect("re-insert alice");
    let reinserted = store.psk_keys("alice");
    assert_eq!(reinserted.len(), 1);
    assert!(reinserted[0].current);
    assert!(
        reinserted[0].id > fresh,
        "key ids must never be reused across user removal"
    );

    // Configurable smaller per-user limit.
    let mut small = AuthStore::with_capacity_and_max_keys(2, 2);
    small.insert("bob", SECRET_B).expect("insert bob");
    let second = small.rotate_psk("bob", SECRET_A).expect("second key");
    assert!(second > PskKeyId(1));
    assert!(matches!(
        small.rotate_psk("bob", SECRET_C),
        Err(SecureError::PskKeyLimitExceeded { limit: 2 })
    ));
}

#[test]
fn psk_hot_rotation_grace_retire_and_keepalive_over_tls() {
    let id = test_identity();
    let identity = identity_of(&id);
    let store = psk_store(&[("alice", SECRET_A)]);
    let server = spawn_bound_server(
        move || SecureServer::bind_with_config("127.0.0.1:0", identity, store, lenient_config()),
        |server| {
            // PSK-only server: password APIs fail explicitly without touching PSK.
            assert!(matches!(
                server.set_password("alice", "long enough password"),
                Err(SecureError::NoPasswordStore)
            ));
            assert!(matches!(
                server.remove_password("alice"),
                Err(SecureError::NoPasswordStore)
            ));

            let mut out: Vec<Outcome> = Vec::new();
            let mut first = server.accept().expect("accept first grace connection");
            out.push(Ok(first.peer_identity().to_owned()));

            let old_id = PskKeyId(1);
            let new_id = server.rotate_psk("alice", SECRET_B).expect("hot rotate");
            assert!(new_id > old_id);
            assert_eq!(new_id, PskKeyId(2));
            let keys_after_rotate = server.psk_keys("alice").expect("psk keys");
            assert_eq!(
                keys_after_rotate.len(),
                2,
                "old key must be kept as previous"
            );
            assert_eq!(keys_after_rotate[0].id, old_id);
            assert!(!keys_after_rotate[0].current);
            assert_eq!(keys_after_rotate[1].id, new_id);
            assert!(keys_after_rotate[1].current);
            // psk_keys on an unknown user is empty, not an error.
            assert!(server
                .psk_keys("mallory")
                .expect("unknown user keys")
                .is_empty());

            // Default credentials now select the new current secret: the old
            // secret with key id 0 must fail; the old key works only when its
            // explicit id is requested.
            out.push(accept_outcome(server));
            out.push(accept_outcome(server));
            out.push(accept_outcome(server));
            out.push(accept_outcome(server));
            out.push(accept_outcome(server));
            out.push(accept_outcome(server));

            // Retire guards and the retire itself.
            assert!(matches!(
                server.retire_psk("alice", new_id),
                Err(SecureError::CannotRetireCurrentPskKey)
            ));
            assert!(matches!(
                server.retire_psk("alice", PskKeyId::CURRENT),
                Err(SecureError::CannotRetireCurrentPskKey)
            ));
            assert!(matches!(
                server.retire_psk("alice", PskKeyId(500)),
                Ok(false)
            ));
            assert!(matches!(server.retire_psk("mallory", old_id), Ok(false)));
            assert!(matches!(server.retire_psk("alice", old_id), Ok(true)));
            assert!(matches!(server.retire_psk("alice", old_id), Ok(false)));
            let keys_after_retire = server.psk_keys("alice").expect("psk keys");
            assert_eq!(keys_after_retire.len(), 1);
            assert_eq!(keys_after_retire[0].id, new_id);
            assert!(keys_after_retire[0].current);

            // Retired key fails; current secret still works.
            out.push(accept_outcome(server));
            out.push(accept_outcome(server));
            out.push(accept_outcome(server));

            // The connection accepted before any rotation is still alive and
            // carries link messages in both directions.
            let message = first
                .recv_message()
                .expect("old connection recv after rotations")
                .expect("old connection message present");
            assert!(matches!(message, Message::Hello(_)));
            first
                .send_message(&Message::Hello(Hello {
                    name: "old-connection-reply".to_owned(),
                }))
                .expect("old connection send after rotations");
            drop(first);
            (out, new_id, keys_after_rotate, keys_after_retire)
        },
    );
    let addr = server.addr;
    let connector = connector_for(&id);
    let old_id = PskKeyId(1);
    let new_id = PskKeyId(2);
    assert!(new_id > old_id);

    // 1. Initial current key (requested id 0).
    let mut first_client = connector
        .connect(
            addr,
            "localhost",
            &psk("alice", SECRET_A, PskKeyId::CURRENT),
            T,
        )
        .expect("initial current key");
    assert_eq!(first_client.peer_identity(), "alice");

    // 2. Old secret with key id 0 now resolves the new current key and fails.
    assert_auth_failed(
        connector.connect(
            addr,
            "localhost",
            &psk("alice", SECRET_A, PskKeyId::CURRENT),
            T,
        ),
        "old secret with key id 0 after rotate",
    );

    // 3. Old credentials pinned to the old id still work during the grace period.
    let old_pinned = connector
        .connect(addr, "localhost", &psk("alice", SECRET_A, old_id), T)
        .expect("old pinned key during grace");
    assert_eq!(old_pinned.peer_identity(), "alice");
    drop(old_pinned);

    // 4. New credentials pinned to the new id work.
    let new_pinned = connector
        .connect(addr, "localhost", &psk("alice", SECRET_B, new_id), T)
        .expect("new pinned key");
    assert_eq!(new_pinned.peer_identity(), "alice");
    drop(new_pinned);

    // 5. New credentials with key id 0 resolve the new current key.
    let new_default = connector
        .connect(
            addr,
            "localhost",
            &psk("alice", SECRET_B, PskKeyId::CURRENT),
            T,
        )
        .expect("new current key");
    assert_eq!(new_default.peer_identity(), "alice");
    drop(new_default);

    // 6. Unknown key id for a known user fails uniformly.
    assert_auth_failed(
        connector.connect(addr, "localhost", &psk("alice", SECRET_A, PskKeyId(99)), T),
        "unknown key id",
    );

    // 7. Unknown user fails uniformly (even with a valid-looking secret).
    assert_auth_failed(
        connector.connect(
            addr,
            "localhost",
            &psk("mallory", SECRET_B, PskKeyId::CURRENT),
            T,
        ),
        "unknown user",
    );

    // 8. Retired old key fails even when explicitly requested.
    assert_auth_failed(
        connector.connect(addr, "localhost", &psk("alice", SECRET_A, old_id), T),
        "retired old key",
    );

    // 9. Old secret with key id 0 still fails after retire.
    assert_auth_failed(
        connector.connect(
            addr,
            "localhost",
            &psk("alice", SECRET_A, PskKeyId::CURRENT),
            T,
        ),
        "old secret after retire",
    );

    // 10. Current key still works after retire.
    let current = connector
        .connect(
            addr,
            "localhost",
            &psk("alice", SECRET_B, PskKeyId::CURRENT),
            T,
        )
        .expect("current key after retire");
    assert_eq!(current.peer_identity(), "alice");
    drop(current);

    // 11. The pre-rotation connection still works in both directions.
    first_client
        .send_message(&Message::Hello(Hello {
            name: "still-alive".to_owned(),
        }))
        .expect("send on pre-rotation connection");
    let reply = first_client
        .recv_message()
        .expect("recv reply on pre-rotation connection")
        .expect("reply present");
    match reply {
        Message::Hello(hello) => assert_eq!(hello.name, "old-connection-reply"),
        other => panic!("unexpected reply on old connection: {other:?}"),
    }
    drop(first_client);

    let (out, rotated_id, keys_after_rotate, keys_after_retire) = server.finish();
    assert_eq!(rotated_id, new_id);
    assert_eq!(keys_after_rotate.len(), 2);
    assert_eq!(keys_after_retire.len(), 1);
    assert_eq!(out.len(), 10);
    assert_eq!(out[0], Ok("alice".to_owned()));
    assert_failed_outcome(&out[1], "old secret with key id 0");
    assert_eq!(
        out[2],
        Ok("alice".to_owned()),
        "old pinned key during grace"
    );
    assert_eq!(out[3], Ok("alice".to_owned()), "new pinned key");
    assert_eq!(out[4], Ok("alice".to_owned()), "new current key");
    assert_failed_outcome(&out[5], "unknown key id");
    assert_failed_outcome(&out[6], "unknown user");
    assert_failed_outcome(&out[7], "retired old key");
    assert_failed_outcome(&out[8], "old secret after retire");
    assert_eq!(out[9], Ok("alice".to_owned()), "current key after retire");
}

#[test]
fn psk_or_password_rotation_and_retire_isolate_users_and_preserve_passwords() {
    let id = test_identity();
    let identity = identity_of(&id);
    let psk_store = psk_store(&[("alice", SECRET_A), ("carol", SECRET_C)]);
    let passwords = password_store(&[("bob", "bob old password")]);
    let auth = ServerAuth::psk_or_password(psk_store, passwords);
    let server = spawn_bound_server(
        move || SecureServer::bind_with_auth("127.0.0.1:0", identity, auth, lenient_config()),
        |server| {
            let mut out: Vec<Outcome> = Vec::new();

            // Password user works before PSK rotation.
            out.push(accept_outcome(server));

            // Insert order: alice id 1, carol id 2; rotating alice gets id 3.
            let old_id = PskKeyId(1);
            let carol_id = PskKeyId(2);
            let alice_new = server.rotate_psk("alice", SECRET_B).expect("rotate alice");
            assert_eq!(alice_new, PskKeyId(3));
            let alice_keys = server.psk_keys("alice").expect("alice keys");
            assert_eq!(alice_keys.len(), 2);
            assert_eq!(alice_keys[0].id, old_id);
            assert!(!alice_keys[0].current);
            assert_eq!(alice_keys[1].id, alice_new);
            assert!(alice_keys[1].current);
            // Other users are untouched.
            let carol_keys = server.psk_keys("carol").expect("carol keys");
            assert_eq!(carol_keys.len(), 1);
            assert_eq!(carol_keys[0].id, carol_id);
            assert!(carol_keys[0].current);

            out.push(accept_outcome(server)); // alice old pinned
            out.push(accept_outcome(server)); // alice new pinned
            out.push(accept_outcome(server)); // alice new current
            out.push(accept_outcome(server)); // carol current

            assert!(matches!(server.retire_psk("alice", old_id), Ok(true)));
            out.push(accept_outcome(server)); // alice old pinned -> fail
            out.push(accept_outcome(server)); // alice new current -> ok
            out.push(accept_outcome(server)); // bob password -> ok

            // Retiring a current key (alice or carol) is rejected.
            assert!(matches!(
                server.retire_psk("alice", alice_new),
                Err(SecureError::CannotRetireCurrentPskKey)
            ));
            assert!(matches!(
                server.retire_psk("carol", carol_id),
                Err(SecureError::CannotRetireCurrentPskKey)
            ));
            // The active auth configuration is still PskOrPassword: both
            // stores remain available for further updates.
            assert_eq!(server.psk_keys("alice").expect("alice keys").len(), 1);
            assert!(matches!(server.remove_password("nobody"), Ok(false)));
            (out, alice_new)
        },
    );
    let addr = server.addr;
    let connector = connector_for(&id);
    let old_id = PskKeyId(1);
    let alice_new = PskKeyId(3);

    // 1. Password bob still works.
    let bob_old = PasswordCredentials::new("bob", "bob old password").expect("bob creds");
    let client = connector
        .connect_password(addr, "localhost", &bob_old, T)
        .expect("bob password before rotation");
    assert_eq!(client.peer_identity(), "bob");
    drop(client);

    // 2. Alice old pinned key works during grace.
    let client = connector
        .connect(addr, "localhost", &psk("alice", SECRET_A, old_id), T)
        .expect("alice old pinned");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);
    // 3. Alice new pinned key works.
    let client = connector
        .connect(addr, "localhost", &psk("alice", SECRET_B, alice_new), T)
        .expect("alice new pinned");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);
    // 4. Alice new current key works.
    let client = connector
        .connect(
            addr,
            "localhost",
            &psk("alice", SECRET_B, PskKeyId::CURRENT),
            T,
        )
        .expect("alice new current");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);
    // 5. Carol is unaffected by Alice's rotation.
    let client = connector
        .connect(
            addr,
            "localhost",
            &psk("carol", SECRET_C, PskKeyId::CURRENT),
            T,
        )
        .expect("carol current");
    assert_eq!(client.peer_identity(), "carol");
    drop(client);
    // 6. Alice old pinned key fails after retire.
    assert_auth_failed(
        connector.connect(addr, "localhost", &psk("alice", SECRET_A, old_id), T),
        "alice retired key",
    );
    // 7. Alice new current key still works.
    let client = connector
        .connect(
            addr,
            "localhost",
            &psk("alice", SECRET_B, PskKeyId::CURRENT),
            T,
        )
        .expect("alice new current after retire");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);
    // 8. Bob's password still works after PSK rotation/retirement.
    let client = connector
        .connect_password(addr, "localhost", &bob_old, T)
        .expect("bob password after PSK rotation");
    assert_eq!(client.peer_identity(), "bob");
    drop(client);

    let (out, rot_id) = server.finish();
    assert_eq!(rot_id, alice_new);
    assert_eq!(out.len(), 8);
    assert_eq!(out[0], Ok("bob".to_owned()));
    assert_eq!(out[1], Ok("alice".to_owned()));
    assert_eq!(out[2], Ok("alice".to_owned()));
    assert_eq!(out[3], Ok("alice".to_owned()));
    assert_eq!(out[4], Ok("carol".to_owned()));
    assert_failed_outcome(&out[5], "alice retired key");
    assert_eq!(out[6], Ok("alice".to_owned()));
    assert_eq!(out[7], Ok("bob".to_owned()));
}

#[test]
fn password_hot_update_removal_and_mode_errors() {
    let id = test_identity();
    let identity = identity_of(&id);
    let store = password_store(&[("alice", "alice old password"), ("bob", "bob password")]);
    let server = spawn_bound_server(
        move || {
            SecureServer::bind_password_with_config(
                "127.0.0.1:0",
                identity,
                store,
                lenient_config(),
            )
        },
        |server| {
            let mut out: Vec<Outcome> = Vec::new();
            let mut first = server.accept().expect("accept first password client");
            out.push(Ok(first.peer_identity().to_owned()));

            // Hot update: old password stops working, new one works.
            assert!(server.set_password("alice", "alice new password").is_ok());
            out.push(accept_outcome(server)); // old -> fail
            out.push(accept_outcome(server)); // new -> ok

            // Invalid updates are explicit errors and leave the current
            // password intact.
            assert!(matches!(
                server.set_password("bad name", "long enough password"),
                Err(SecureError::InvalidUsername)
            ));
            assert!(matches!(
                server.set_password("alice", "short"),
                Err(SecureError::InvalidPassword)
            ));
            assert!(matches!(
                server.set_password("alice", &"x".repeat(129)),
                Err(SecureError::InvalidPassword)
            ));
            out.push(accept_outcome(server)); // still new -> ok

            // Remove password: the user fails afterwards; removing again or
            // an unknown user returns Ok(false).
            assert!(matches!(server.remove_password("alice"), Ok(true)));
            assert!(matches!(server.remove_password("alice"), Ok(false)));
            assert!(matches!(server.remove_password("nobody"), Ok(false)));
            out.push(accept_outcome(server)); // removed -> fail

            // Re-adding works and existing PSK APIs are explicit errors in
            // password-only mode.
            assert!(matches!(
                server.set_password("alice", "alice third password"),
                Ok(())
            ));
            out.push(accept_outcome(server)); // third -> ok
            assert!(matches!(
                server.rotate_psk("alice", SECRET_A),
                Err(SecureError::NoPskStore)
            ));
            assert!(matches!(
                server.retire_psk("alice", PskKeyId(1)),
                Err(SecureError::NoPskStore)
            ));
            assert!(matches!(
                server.psk_keys("alice"),
                Err(SecureError::NoPskStore)
            ));
            // Other users are untouched by alice's updates.
            out.push(accept_outcome(server)); // bob -> ok

            // The connection established before all password changes is still
            // usable in both directions.
            let message = first
                .recv_message()
                .expect("old password connection recv")
                .expect("message present");
            assert!(matches!(message, Message::Hello(_)));
            first
                .send_message(&Message::Hello(Hello {
                    name: "password-rotation-reply".to_owned(),
                }))
                .expect("old password connection send");
            drop(first);
            out
        },
    );
    let addr = server.addr;
    let connector = connector_for(&id);

    let old = PasswordCredentials::new("alice", "alice old password").expect("old creds");
    let new = PasswordCredentials::new("alice", "alice new password").expect("new creds");
    let third = PasswordCredentials::new("alice", "alice third password").expect("third creds");
    let bob = PasswordCredentials::new("bob", "bob password").expect("bob creds");

    // 1. Initial password works; keep this connection open across rotations.
    let mut first_client = connector
        .connect_password(addr, "localhost", &old, T)
        .expect("initial password");
    assert_eq!(first_client.peer_identity(), "alice");

    // 2. Old password rejected immediately after set_password.
    let error = connector
        .connect_password(addr, "localhost", &old, T)
        .expect_err("old password must fail after set_password");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    // 3. New password works.
    let client = connector
        .connect_password(addr, "localhost", &new, T)
        .expect("new password");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    // 4. Still valid after rejected invalid updates.
    let client = connector
        .connect_password(addr, "localhost", &new, T)
        .expect("new password after invalid update attempts");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    // 5. Removed password fails.
    let error = connector
        .connect_password(addr, "localhost", &new, T)
        .expect_err("removed password must fail");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");

    // 6. Re-added password works.
    let client = connector
        .connect_password(addr, "localhost", &third, T)
        .expect("re-added password");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    // 7. Bob's password is unaffected.
    let client = connector
        .connect_password(addr, "localhost", &bob, T)
        .expect("bob password unaffected");
    assert_eq!(client.peer_identity(), "bob");
    drop(client);

    // 8. First connection still carries messages after all changes.
    first_client
        .send_message(&Message::Hello(Hello {
            name: "password-connection".to_owned(),
        }))
        .expect("send on pre-update password connection");
    let reply = first_client
        .recv_message()
        .expect("recv on pre-update password connection")
        .expect("reply present");
    match reply {
        Message::Hello(hello) => assert_eq!(hello.name, "password-rotation-reply"),
        other => panic!("unexpected reply: {other:?}"),
    }
    drop(first_client);

    let out = server.finish();
    assert_eq!(out.len(), 7);
    assert_eq!(out[0], Ok("alice".to_owned()));
    assert_failed_outcome(&out[1], "old password");
    assert_eq!(out[2], Ok("alice".to_owned()));
    assert_eq!(out[3], Ok("alice".to_owned()));
    assert_failed_outcome(&out[4], "removed password");
    assert_eq!(out[5], Ok("alice".to_owned()));
    assert_eq!(out[6], Ok("bob".to_owned()));
}

#[test]
fn psk_or_password_password_hot_update_preserves_psk() {
    let id = test_identity();
    let identity = identity_of(&id);
    let psk_store = psk_store(&[("alice", SECRET_A)]);
    let passwords = password_store(&[("bob", "bob password one")]);
    let auth = ServerAuth::psk_or_password(psk_store, passwords);
    let server = spawn_bound_server(
        move || SecureServer::bind_with_auth("127.0.0.1:0", identity, auth, lenient_config()),
        |server| {
            let mut out: Vec<Outcome> = Vec::new();
            out.push(accept_outcome(server)); // psk alice
            assert!(server.set_password("bob", "bob password two").is_ok());
            out.push(accept_outcome(server)); // bob old -> fail
            out.push(accept_outcome(server)); // bob new -> ok
            out.push(accept_outcome(server)); // psk alice -> ok
            assert!(matches!(server.remove_password("bob"), Ok(true)));
            out.push(accept_outcome(server)); // bob removed -> fail
            out.push(accept_outcome(server)); // psk alice -> ok
                                              // Rotating PSK leaves the password store intact for later updates.
            let rotated = server.rotate_psk("alice", SECRET_B).expect("rotate psk");
            assert!(rotated > PskKeyId(1));
            assert!(server.set_password("bob", "bob password three").is_ok());
            out.push(accept_outcome(server)); // psk alice old pinned -> ok
            out.push(accept_outcome(server)); // bob third -> ok
            assert_eq!(server.psk_keys("alice").expect("psk keys").len(), 2);
            out
        },
    );
    let addr = server.addr;
    let connector = connector_for(&id);
    let alice = psk("alice", SECRET_A, PskKeyId::CURRENT);
    let alice_old = psk("alice", SECRET_A, PskKeyId(1));

    let client = connector
        .connect(addr, "localhost", &alice, T)
        .expect("psk alice");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let bob_one = PasswordCredentials::new("bob", "bob password one").expect("bob one");
    let bob_two = PasswordCredentials::new("bob", "bob password two").expect("bob two");
    let bob_three = PasswordCredentials::new("bob", "bob password three").expect("bob three");

    let error = connector
        .connect_password(addr, "localhost", &bob_one, T)
        .expect_err("old bob password fails");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");
    let client = connector
        .connect_password(addr, "localhost", &bob_two, T)
        .expect("new bob password");
    assert_eq!(client.peer_identity(), "bob");
    drop(client);
    let client = connector
        .connect(addr, "localhost", &alice, T)
        .expect("psk alice");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let error = connector
        .connect_password(addr, "localhost", &bob_two, T)
        .expect_err("removed bob password fails");
    assert!(matches!(error, SecureError::AuthFailed), "got {error:?}");
    let client = connector
        .connect(addr, "localhost", &alice, T)
        .expect("psk alice");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let client = connector
        .connect(addr, "localhost", &alice_old, T)
        .expect("alice old key during grace after password updates");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);
    let client = connector
        .connect_password(addr, "localhost", &bob_three, T)
        .expect("re-added bob password after PSK rotation");
    assert_eq!(client.peer_identity(), "bob");
    drop(client);

    let out = server.finish();
    assert_eq!(out.len(), 8);
    assert_eq!(out[0], Ok("alice".to_owned()));
    assert_failed_outcome(&out[1], "bob old password");
    assert_eq!(out[2], Ok("bob".to_owned()));
    assert_eq!(out[3], Ok("alice".to_owned()));
    assert_failed_outcome(&out[4], "bob removed password");
    assert_eq!(out[5], Ok("alice".to_owned()));
    assert_eq!(out[6], Ok("alice".to_owned()));
    assert_eq!(out[7], Ok("bob".to_owned()));
}

#[test]
fn concurrent_accept_and_rotation_do_not_panic() {
    let id = test_identity();
    let psk_store = psk_store(&[("alice", SECRET_A), ("carol", SECRET_C)]);
    let passwords = password_store(&[("bob", "bob old password")]);
    let auth = ServerAuth::psk_or_password(psk_store, passwords);
    let server = Arc::new(
        SecureServer::bind_with_auth("127.0.0.1:0", identity_of(&id), auth, lenient_config())
            .expect("bind server"),
    );
    let addr = server.local_addr().expect("local addr");

    let accept_server = Arc::clone(&server);
    let accept_thread = thread::spawn(move || -> Vec<Outcome> {
        (0..9).map(|_| accept_outcome(&accept_server)).collect()
    });

    let rotate_server = Arc::clone(&server);
    let rotation_thread = thread::spawn(move || -> (PskKeyId, [u8; AUTH_SECRET_LEN]) {
        let mut current_id = PskKeyId(1); // alice's initial key id
        let mut current_secret = [0u8; AUTH_SECRET_LEN];
        for i in 1..=24u8 {
            let new_secret = [i.wrapping_mul(7).wrapping_add(3); AUTH_SECRET_LEN];
            let new_id = rotate_server
                .rotate_psk("alice", new_secret)
                .expect("rotate psk concurrently");
            assert!(new_id > current_id, "key ids must increase monotonically");
            let retired = rotate_server
                .retire_psk("alice", current_id)
                .expect("retire previous key");
            assert!(retired, "previous current key must be retireable");
            current_id = new_id;
            current_secret = new_secret;
            rotate_server
                .set_password("bob", &format!("bob password {i:02}"))
                .expect("set password concurrently");
            let keys = rotate_server.psk_keys("alice").expect("psk keys");
            assert_eq!(keys.len(), 1);
            assert!(keys[0].current);
            assert_eq!(keys[0].id, current_id);
        }
        (current_id, current_secret)
    });

    let carol_connector = connector_for(&id);
    let carol = AuthCredentials::new("carol", SECRET_C).expect("carol creds");
    let mut client_results: Vec<Result<String, SecureError>> = Vec::new();
    for _ in 0..8 {
        client_results.push(
            carol_connector
                .connect(addr, "localhost", &carol, T)
                .map(|conn| conn.peer_identity().to_owned()),
        );
        // Drop any returned connection immediately.
    }

    let (final_id, final_secret) = rotation_thread.join().expect("rotation thread panicked");
    let alice = psk("alice", final_secret, final_id);
    client_results.push(
        carol_connector
            .connect(addr, "localhost", &alice, T)
            .map(|conn| conn.peer_identity().to_owned()),
    );

    let accepted = accept_thread.join().expect("accept thread panicked");
    assert_eq!(client_results.len(), 9);
    assert_eq!(accepted.len(), 9);
    for index in 0..8 {
        assert_eq!(
            client_results[index].as_ref().ok().map(String::as_str),
            Some("carol"),
            "carol client {index} must succeed during rotations: {:?}",
            client_results[index]
        );
        assert_eq!(accepted[index].as_deref(), Ok("carol"));
    }
    assert_eq!(
        client_results[8].as_ref().ok().map(String::as_str),
        Some("alice"),
        "final rotated alice key must work: {:?}",
        client_results[8]
    );
    assert_eq!(accepted[8].as_deref(), Ok("alice"));
    let keys = server.psk_keys("alice").expect("final psk keys");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].id, final_id);
    assert!(keys[0].current);
}

#[test]
fn tls_identity_rotation_keeps_old_connection_and_rejects_bad_material() {
    let ca = TestCa::new("tls rotation server CA");
    let ca_pem = ca.cert_pem();
    let old_id = ca.issue_server();
    let new_id = ca.issue_server();
    let old_hash = cert_sha256_hex(&old_id.cert_pem);
    let new_hash = cert_sha256_hex(&new_id.cert_pem);
    assert_ne!(old_hash, new_hash);

    // ServerIdentity is Clone and keeps Debug redacted.
    let original_identity = identity_of(&old_id);
    let cloned_identity = original_identity.clone();
    assert_eq!(cloned_identity.certificate_count(), 1);
    let identity_debug = format!("{cloned_identity:?}");
    assert!(identity_debug.contains("<redacted>"));
    assert!(!identity_debug.contains("PRIVATE KEY"));
    let key_body = old_id
        .key_pem
        .lines()
        .find(|line| !line.starts_with("-----"))
        .expect("key body line")
        .to_owned();
    assert!(!identity_debug.contains(key_body.as_str()));

    let mismatched = ServerIdentity::from_pem(&new_id.cert_pem, &old_id.key_pem)
        .expect("structural PEM parses even when key mismatches");
    let junk_cert = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    let junk_identity =
        ServerIdentity::from_pem(junk_cert, &old_id.key_pem).expect("structural junk parses");
    let server_ca_for_roots = ca_pem.clone();
    let store = psk_store(&[("alice", SECRET_A)]);
    let server = spawn_bound_server(
        move || {
            SecureServer::bind_with_config(
                "127.0.0.1:0",
                identity_of(&old_id),
                store,
                lenient_config(),
            )
        },
        move |server| {
            let mut first = server.accept().expect("accept initial certificate");
            let mut out: Vec<Outcome> = Vec::new();

            // Client-root rotation is rejected on a non-mTLS listener.
            let client_roots_on_plain = server.rotate_client_roots(&server_ca_for_roots);

            let rotate_ok = server.rotate_tls_identity(identity_of(&new_id));
            // Bad identities fail and must leave the new config completely intact.
            let mismatched_res = server.rotate_tls_identity(mismatched);
            let junk_res = server.rotate_tls_identity(junk_identity);

            let debug = format!("{server:?}");
            assert!(!debug.contains("PRIVATE KEY"));
            assert!(!debug.contains(key_body.as_str()));

            out.push(accept_outcome(server)); // must see the new certificate
            out.push(accept_outcome(server)); // still the new certificate

            // Existing connection from before the rotation keeps working.
            let message = first
                .recv_message()
                .expect("old TLS connection recv after rotation")
                .expect("message present");
            assert!(matches!(message, Message::Hello(_)));
            first
                .send_message(&Message::Hello(Hello {
                    name: "tls-rotation-reply".to_owned(),
                }))
                .expect("old TLS connection send after rotation");
            drop(first);
            (
                out,
                rotate_ok,
                mismatched_res,
                junk_res,
                client_roots_on_plain,
            )
        },
    );
    let addr = server.addr;
    let connector = SecureConnector::new(&ca_pem).expect("connector trusting CA");
    let creds = AuthCredentials::new("alice", SECRET_A).expect("creds");

    // 1. Initial connection uses the old certificate; keep it open.
    let mut first_client = connector
        .connect(addr, "localhost", &creds, T)
        .expect("connect with old certificate");
    assert_eq!(
        first_client.peer_cert_sha256(),
        Some(old_hash),
        "initial peer certificate must be the old one"
    );
    assert_eq!(first_client.peer_identity(), "alice");

    // 2. New connections see the rotated certificate.
    let second = connector
        .connect(addr, "localhost", &creds, T)
        .expect("connect after TLS identity rotation");
    assert_eq!(second.peer_cert_sha256(), Some(new_hash.clone()));
    assert_eq!(second.peer_identity(), "alice");
    drop(second);

    // 3. Bad rotation attempts did not disturb the serving certificate.
    let third = connector
        .connect(addr, "localhost", &creds, T)
        .expect("connect after rejected bad rotations");
    assert_eq!(third.peer_cert_sha256(), Some(new_hash.clone()));
    assert_eq!(third.peer_identity(), "alice");
    drop(third);

    // 4. Old connection still carries messages both ways after rotation.
    first_client
        .send_message(&Message::Hello(Hello {
            name: "old-tls-connection".to_owned(),
        }))
        .expect("send on pre-rotation TLS connection");
    let reply = first_client
        .recv_message()
        .expect("recv on pre-rotation TLS connection")
        .expect("reply present");
    match reply {
        Message::Hello(hello) => assert_eq!(hello.name, "tls-rotation-reply"),
        other => panic!("unexpected reply: {other:?}"),
    }
    drop(first_client);

    let (out, rotate_ok, mismatched_res, junk_res, client_roots_on_plain) = server.finish();
    assert!(rotate_ok.is_ok(), "valid rotation failed: {rotate_ok:?}");
    assert!(
        matches!(mismatched_res, Err(SecureError::TlsMaterial(_))),
        "mismatched key must fail: {mismatched_res:?}"
    );
    assert!(
        matches!(junk_res, Err(SecureError::TlsMaterial(_))),
        "junk certificate must fail: {junk_res:?}"
    );
    assert!(
        matches!(client_roots_on_plain, Err(SecureError::NotMtlsServer)),
        "plain listener must reject client-root rotation: {client_roots_on_plain:?}"
    );
    assert_eq!(out.len(), 2);
    assert_eq!(out[0], Ok("alice".to_owned()));
    assert_eq!(out[1], Ok("alice".to_owned()));
}

#[test]
fn mtls_rotation_preserves_client_verification_and_rotates_roots() {
    let server_ca = TestCa::new("mtls rotation server CA");
    let server_ca_pem = server_ca.cert_pem();
    let server_old = server_ca.issue_server();
    let server_new = server_ca.issue_server();
    let old_server_hash = cert_sha256_hex(&server_old.cert_pem);
    let new_server_hash = cert_sha256_hex(&server_new.cert_pem);

    let client_ca_old = TestCa::new("mtls client CA old");
    let client_ca_new = TestCa::new("mtls client CA new");
    let old_ca_pem = client_ca_old.cert_pem();
    let new_ca_pem = client_ca_new.cert_pem();
    let old_client = client_ca_old.issue_client("client-old");
    let new_client = client_ca_new.issue_client("client-new");
    let wrong_client = TestCa::new("mtls untrusted CA").issue_client("client-wrong");
    let old_client_hash = cert_sha256_hex(&old_client.cert_pem);
    let new_client_hash = cert_sha256_hex(&new_client.cert_pem);
    let bind_ca = old_ca_pem.clone();
    let store = psk_store(&[("alice", SECRET_A)]);
    let server = spawn_bound_server(
        move || {
            SecureServer::bind_mtls_with_config(
                "127.0.0.1:0",
                identity_of(&server_old),
                store,
                &bind_ca,
                lenient_config(),
            )
        },
        move |server| {
            let mut first = server.accept().expect("accept initial mTLS client");
            let first_cert = first.peer_cert_sha256();
            let mut out: Vec<CertifiedOutcome> = Vec::new();

            // Rotate the server identity: mandatory client verification and
            // the old client roots must be preserved.
            let rotate_identity = server.rotate_tls_identity(identity_of(&server_new));
            out.push(accept_certified(server)); // no client certificate -> TLS reject
            out.push(accept_certified(server)); // wrong CA -> TLS reject
            out.push(accept_certified(server)); // old CA client -> accepted

            // Rotate client roots; server identity must be preserved.
            let rotate_roots = server.rotate_client_roots(&new_ca_pem);
            out.push(accept_certified(server)); // old CA client -> TLS reject
            out.push(accept_certified(server)); // new CA client -> accepted
            let bad_empty = server.rotate_client_roots("");
            let bad_pem = server.rotate_client_roots("not pem at all");
            let bad_der = server.rotate_client_roots(
                "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
            );
            out.push(accept_certified(server)); // new CA client still accepted
            out.push(accept_certified(server)); // old CA client still rejected

            let debug = format!("{server:?}");
            assert!(!debug.contains("PRIVATE KEY"));
            assert!(debug.contains("client_certificates: true"));

            // The connection established before any rotation still works.
            let message = first
                .recv_message()
                .expect("old mTLS connection recv")
                .expect("message present");
            assert!(matches!(message, Message::Hello(_)));
            first
                .send_message(&Message::Hello(Hello {
                    name: "mtls-rotation-reply".to_owned(),
                }))
                .expect("old mTLS connection send");
            drop(first);
            (
                out,
                first_cert,
                rotate_identity,
                rotate_roots,
                bad_empty,
                bad_pem,
                bad_der,
            )
        },
    );
    let addr = server.addr;

    let old_connector = SecureConnector::with_client_identity(
        &server_ca_pem,
        &old_client.cert_pem,
        &old_client.key_pem,
    )
    .expect("old CA client connector");
    let new_connector = SecureConnector::with_client_identity(
        &server_ca_pem,
        &new_client.cert_pem,
        &new_client.key_pem,
    )
    .expect("new CA client connector");
    let wrong_connector = SecureConnector::with_client_identity(
        &server_ca_pem,
        &wrong_client.cert_pem,
        &wrong_client.key_pem,
    )
    .expect("wrong CA client connector");
    let plain_connector = SecureConnector::new(&server_ca_pem).expect("plain connector");
    let creds = AuthCredentials::new("alice", SECRET_A).expect("creds");

    // 1. Initial mTLS connection with the old client cert and old server cert.
    let mut first_client = old_connector
        .connect(addr, "localhost", &creds, T)
        .expect("initial mTLS connect");
    assert_eq!(
        first_client.peer_cert_sha256(),
        Some(old_server_hash.clone())
    );
    assert_eq!(first_client.peer_identity(), "alice");

    // 2. After server identity rotation, mTLS is still mandatory.
    let error = plain_connector
        .connect(addr, "localhost", &creds, T)
        .expect_err("missing client certificate must still fail after rotation");
    assert!(
        !matches!(error, SecureError::AuthFailed),
        "missing client certificate must fail at TLS, got {error:?}"
    );
    let error = wrong_connector
        .connect(addr, "localhost", &creds, T)
        .expect_err("untrusted client CA must still fail after rotation");
    assert!(
        !matches!(error, SecureError::AuthFailed),
        "wrong client CA must fail at TLS, got {error:?}"
    );
    // 3. Old client certificate still accepted (roots preserved), new server cert.
    let client = old_connector
        .connect(addr, "localhost", &creds, T)
        .expect("old CA client after identity rotation");
    assert_eq!(client.peer_cert_sha256(), Some(new_server_hash.clone()));
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    // 4. After client-root rotation the old CA client is rejected.
    let error = old_connector
        .connect(addr, "localhost", &creds, T)
        .expect_err("old client CA must be rejected after root rotation");
    assert!(
        !matches!(error, SecureError::AuthFailed),
        "old client CA must fail at TLS, got {error:?}"
    );
    // 5. New CA client succeeds and the server identity is unchanged.
    let client = new_connector
        .connect(addr, "localhost", &creds, T)
        .expect("new CA client after root rotation");
    assert_eq!(client.peer_cert_sha256(), Some(new_server_hash.clone()));
    assert_eq!(client.peer_identity(), "alice");
    drop(client);
    // 6. Bad root rotations left the new roots active and server identity intact.
    let client = new_connector
        .connect(addr, "localhost", &creds, T)
        .expect("new CA client after rejected root updates");
    assert_eq!(client.peer_cert_sha256(), Some(new_server_hash.clone()));
    assert_eq!(client.peer_identity(), "alice");
    drop(client);
    let error = old_connector
        .connect(addr, "localhost", &creds, T)
        .expect_err("old client CA must remain rejected after failed root updates");
    assert!(
        !matches!(error, SecureError::AuthFailed),
        "old client CA must fail at TLS, got {error:?}"
    );

    // 7. Old connection established before rotations still works.
    first_client
        .send_message(&Message::Hello(Hello {
            name: "old-mtls-connection".to_owned(),
        }))
        .expect("send on pre-rotation mTLS connection");
    let reply = first_client
        .recv_message()
        .expect("recv on pre-rotation mTLS connection")
        .expect("reply present");
    match reply {
        Message::Hello(hello) => assert_eq!(hello.name, "mtls-rotation-reply"),
        other => panic!("unexpected reply: {other:?}"),
    }
    drop(first_client);

    let (out, first_cert, rotate_identity, rotate_roots, bad_empty, bad_pem, bad_der) =
        server.finish();
    assert_eq!(first_cert.as_deref(), Some(old_client_hash.as_str()));
    assert!(
        rotate_identity.is_ok(),
        "identity rotation on mTLS failed: {rotate_identity:?}"
    );
    assert!(
        rotate_roots.is_ok(),
        "client root rotation failed: {rotate_roots:?}"
    );
    assert!(matches!(bad_empty, Err(SecureError::TlsMaterial(_))));
    assert!(matches!(bad_pem, Err(SecureError::TlsMaterial(_))));
    assert!(matches!(bad_der, Err(SecureError::TlsMaterial(_))));
    assert_eq!(out.len(), 7);
    // Rejections at indices 0, 1, 3, 6 happen at the TLS layer, never auth.
    for index in [0usize, 1, 3, 6] {
        let message = out[index]
            .as_ref()
            .expect_err("rejected client certificate must not yield a connection");
        assert!(
            !message.contains("authentication failed"),
            "rejection must happen at TLS, not authentication: {message}"
        );
    }
    assert_eq!(
        out[2],
        Ok(("alice".to_owned(), Some(old_client_hash.clone())))
    );
    assert_eq!(
        out[4],
        Ok(("alice".to_owned(), Some(new_client_hash.clone())))
    );
    // Index 5 is the new-CA client after rejected root updates.
    assert_eq!(
        out[5],
        Ok(("alice".to_owned(), Some(new_client_hash.clone())))
    );
}

#[test]
fn old_protocol_versions_and_frame_shapes_are_rejected() {
    let id = test_identity();
    let identity = identity_of(&id);
    let store = psk_store(&[("alice", SECRET_A)]);
    let server = spawn_bound_server(
        move || SecureServer::bind_with_config("127.0.0.1:0", identity, store, lenient_config()),
        |server| {
            let mut out: Vec<Outcome> = Vec::new();
            for _ in 0..3 {
                out.push(accept_outcome(server));
            }
            out.push(accept_outcome(server));
            out
        },
    );
    let addr = server.addr;

    // 1. A version 2 AuthHello frame (no key id) is rejected by version.
    let v2_hello = raw_frame(1, 2, &old_style_hello_payload(b"alice", &[7u8; 32], None));
    {
        let mut raw = raw_tls_client(addr, &id.cert_pem);
        raw.write_all(&v2_hello).expect("write v2 hello");
        raw.flush().expect("flush v2 hello");
        let mut scratch = [0u8; 16];
        let _ = raw.read(&mut scratch);
    }

    // 2. A version 3 AuthHello with the old body shape (missing key id) is
    //    rejected as truncated.
    let v3_old_shape = raw_frame(1, 3, &old_style_hello_payload(b"alice", &[8u8; 32], None));
    {
        let mut raw = raw_tls_client(addr, &id.cert_pem);
        raw.write_all(&v3_old_shape).expect("write old-shape hello");
        raw.flush().expect("flush old-shape hello");
        let mut scratch = [0u8; 16];
        let _ = raw.read(&mut scratch);
    }

    // 3. A version 3 password Hello with a non-zero key id is malformed.
    let mut bad_password_hello = vec![2u8, 5]; // method password, name length 5
    bad_password_hello.extend_from_slice(b"alice");
    bad_password_hello.extend_from_slice(&[9u8; 32]);
    bad_password_hello.extend_from_slice(&5u32.to_le_bytes());
    let frame = raw_frame(1, 3, &bad_password_hello);
    {
        let mut raw = raw_tls_client(addr, &id.cert_pem);
        raw.write_all(&frame).expect("write bad password hello");
        raw.flush().expect("flush bad password hello");
        let mut scratch = [0u8; 16];
        let _ = raw.read(&mut scratch);
    }

    // 4. A protocol-v3 client still authenticates on the same listener.
    let connector = connector_for(&id);
    let creds = AuthCredentials::new("alice", SECRET_A).expect("creds");
    let client = connector
        .connect(addr, "localhost", &creds, T)
        .expect("v3 client after old-frame attacks");
    assert_eq!(client.peer_identity(), "alice");
    drop(client);

    let out = server.finish();
    assert_eq!(out.len(), 4);
    let first = out[0].as_ref().expect_err("v2 frame must fail");
    assert!(
        first.contains("unsupported authentication version 2"),
        "unexpected v2 error: {first}"
    );
    let second = out[1].as_ref().expect_err("old-shape v3 hello must fail");
    assert!(
        second.contains("truncated authentication frame"),
        "unexpected truncation error: {second}"
    );
    let third = out[2]
        .as_ref()
        .expect_err("non-zero key id password hello must fail");
    assert!(
        third.contains("malformed authentication frame"),
        "unexpected malformed error: {third}"
    );
    assert_eq!(out[3], Ok("alice".to_owned()));

    // Client side: raw version 2 frames never decode either (covered by unit
    // tests too; here we confirm the raw frame shape differs from version 3).
    assert_ne!(v2_hello, v3_old_shape);
}
