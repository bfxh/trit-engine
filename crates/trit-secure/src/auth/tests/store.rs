// Username validation, auth store bounds / rotation / capacity tests and redaction.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn username_validation_boundaries() {
    assert!(validate_username("a").is_ok());
    assert!(validate_username("A").is_ok());
    assert!(validate_username("0").is_ok());
    assert!(validate_username("aZ09_.-").is_ok());
    assert!(validate_username(&"x".repeat(64)).is_ok());
    for bad in [
        "",
        " ",
        "a b",
        "a/b",
        "a@b",
        "a:b",
        "caf\u{e9}",
        "\u{7f}",
        "\u{1}",
        "\n",
        "x".repeat(65).as_str(),
    ] {
        assert!(
            matches!(validate_username(bad), Err(SecureError::InvalidUsername)),
            "{bad:?} must be rejected"
        );
    }
}

#[test]
fn auth_store_bounds_duplicates_and_removals() {
    let mut store = AuthStore::new();
    assert!(store.is_empty());
    assert_eq!(store.len(), 0);
    assert_eq!(store.capacity(), DEFAULT_MAX_USERS);
    assert_eq!(store.max_keys_per_user(), MAX_PSK_KEYS_PER_USER);
    assert_eq!(MAX_PSK_KEYS_PER_USER, 4);
    store.insert("alice", SECRET_A).unwrap();
    assert_eq!(store.len(), 1);
    assert!(!store.is_empty());
    // Initial key gets id 1 and is current.
    assert_eq!(
        store.resolve_key("alice", PskKeyId::CURRENT),
        Some((PskKeyId(1), &SECRET_A))
    );
    assert_eq!(
        store.psk_keys("alice"),
        vec![PskKeyInfo {
            id: PskKeyId(1),
            current: true
        }]
    );
    assert!(matches!(
        store.insert("alice", SECRET_B),
        Err(SecureError::DuplicateUser)
    ));
    // Duplicate insert must not replace the stored secret.
    assert_eq!(
        store.resolve_key("alice", PskKeyId::CURRENT),
        Some((PskKeyId(1), &SECRET_A))
    );
    store.insert("bob", SECRET_B).unwrap();
    assert_eq!(store.len(), 2);
    assert_eq!(
        store.resolve_key("bob", PskKeyId::CURRENT),
        Some((PskKeyId(2), &SECRET_B))
    );
}

#[test]
fn auth_store_psk_rotation_grace_retire_and_limits() {
    let mut store = AuthStore::with_capacity_and_max_keys(4, 3);
    assert_eq!(store.max_keys_per_user(), 3);
    assert!(matches!(
        store.rotate_psk("alice", SECRET_B),
        Err(SecureError::UnknownUser)
    ));
    assert!(matches!(
        store.rotate_psk("bad name", SECRET_B),
        Err(SecureError::InvalidUsername)
    ));
    assert!(store.psk_keys("alice").is_empty());

    store.insert("alice", SECRET_A).unwrap();
    let id1 = PskKeyId(1);
    // rotate adds a new key id > old id and makes it current; old stays.
    let id2 = store.rotate_psk("alice", SECRET_B).unwrap();
    assert!(id2 > id1);
    assert_eq!(id2, PskKeyId(2));
    assert_eq!(
        store.psk_keys("alice"),
        vec![
            PskKeyInfo {
                id: id1,
                current: false
            },
            PskKeyInfo {
                id: id2,
                current: true
            }
        ]
    );
    // Key 0 selects current; explicit ids select exact keys.
    assert_eq!(
        store.resolve_key("alice", PskKeyId::CURRENT),
        Some((id2, &SECRET_B))
    );
    assert_eq!(store.resolve_key("alice", id1), Some((id1, &SECRET_A)));
    assert_eq!(store.resolve_key("alice", id2), Some((id2, &SECRET_B)));
    assert_eq!(store.resolve_key("alice", PskKeyId(99)), None);
    assert_eq!(store.resolve_key("mallory", PskKeyId::CURRENT), None);

    // Retire the previous key.
    assert!(matches!(store.retire_psk("alice", id1), Ok(true)));
    assert!(matches!(store.retire_psk("alice", id1), Ok(false)));
    assert!(matches!(store.retire_psk("mallory", id1), Ok(false)));
    assert_eq!(store.resolve_key("alice", id1), None);
    // Removing the current key or the reserved id 0 is an explicit error.
    assert!(matches!(
        store.retire_psk("alice", id2),
        Err(SecureError::CannotRetireCurrentPskKey)
    ));
    assert!(matches!(
        store.retire_psk("alice", PskKeyId::CURRENT),
        Err(SecureError::CannotRetireCurrentPskKey)
    ));
    assert_eq!(
        store.resolve_key("alice", PskKeyId::CURRENT),
        Some((id2, &SECRET_B))
    );

    // Fill to the per-user limit; the next rotation fails explicitly and
    // leaves every existing key (and the current key) untouched.
    let id3 = store.rotate_psk("alice", [0x33; AUTH_SECRET_LEN]).unwrap();
    assert_eq!(id3, PskKeyId(3));
    let id4 = store.rotate_psk("alice", [0x44; AUTH_SECRET_LEN]).unwrap();
    assert_eq!(id4, PskKeyId(4));
    assert!(matches!(
        store.rotate_psk("alice", [0x66; AUTH_SECRET_LEN]),
        Err(SecureError::PskKeyLimitExceeded { limit: 3 })
    ));
    assert_eq!(
        store.psk_keys("alice"),
        vec![
            PskKeyInfo {
                id: id2,
                current: false
            },
            PskKeyInfo {
                id: id3,
                current: false
            },
            PskKeyInfo {
                id: id4,
                current: true
            },
        ]
    );
    assert_eq!(store.resolve_key("alice", id2), Some((id2, &SECRET_B)));
    assert_eq!(
        store.resolve_key("alice", id3),
        Some((id3, &[0x33; AUTH_SECRET_LEN]))
    );
    assert_eq!(
        store.resolve_key("alice", PskKeyId::CURRENT),
        Some((id4, &[0x44; AUTH_SECRET_LEN]))
    );
    // Retiring a previous key frees room for another rotation.
    assert!(matches!(store.retire_psk("alice", id2), Ok(true)));
    let id5 = store.rotate_psk("alice", [0x55; AUTH_SECRET_LEN]).unwrap();
    assert!(id5 > id4);
    assert_eq!(
        store.resolve_key("alice", PskKeyId::CURRENT),
        Some((id5, &[0x55; AUTH_SECRET_LEN]))
    );

    // Removing the user removes every key; key ids are never reused.
    assert!(store.remove("alice"));
    assert!(store.psk_keys("alice").is_empty());
    assert_eq!(store.resolve_key("alice", PskKeyId::CURRENT), None);
    assert_eq!(store.resolve_key("alice", id5), None);
    assert!(matches!(
        store.rotate_psk("alice", SECRET_A),
        Err(SecureError::UnknownUser)
    ));
    store.insert("alice", SECRET_A).unwrap();
    let fresh = store.psk_keys("alice");
    assert_eq!(fresh.len(), 1);
    assert!(fresh[0].current);
    assert!(fresh[0].id > id5, "key ids must never be reused");
    // The old key id is not resurrected by the fresh insert.
    assert_eq!(store.resolve_key("alice", id5), None);
    assert_eq!(
        store.resolve_key("alice", PskKeyId::CURRENT),
        Some((fresh[0].id, &SECRET_A))
    );

    // A zero per-user limit is clamped to one (a user always has a current
    // key) and rotation beyond it fails explicitly.
    let mut single = AuthStore::with_capacity_and_max_keys(1, 0);
    assert_eq!(single.max_keys_per_user(), 1);
    single.insert("bob", SECRET_B).unwrap();
    assert!(matches!(
        single.rotate_psk("bob", SECRET_A),
        Err(SecureError::PskKeyLimitExceeded { limit: 1 })
    ));
    assert_eq!(single.psk_keys("bob").len(), 1);
}

#[test]
fn auth_store_key_id_overflow_is_explicit() {
    // Force the store-wide counter to the last allocatable value; the
    // next allocation must fail explicitly instead of wrapping to 0/reuse.
    let mut store = AuthStore::new();
    store.insert("alice", SECRET_A).unwrap();
    store.next_id = u32::MAX;
    assert!(matches!(
        store.rotate_psk("alice", SECRET_B),
        Err(SecureError::PskKeyIdExhausted)
    ));
    // Failed rotation left the keys unchanged, and a fresh user insertion
    // also reports exhaustion without mutating the store.
    assert_eq!(store.psk_keys("alice").len(), 1);
    assert!(matches!(
        store.insert("bob", SECRET_B),
        Err(SecureError::PskKeyIdExhausted)
    ));
    assert_eq!(store.len(), 1);
}

#[test]
fn auth_store_capacity_and_removal() {
    let mut store = AuthStore::with_capacity(2);
    store.insert("alice", SECRET_A).unwrap();
    store.insert("bob", SECRET_B).unwrap();
    assert!(matches!(
        store.insert("carol", SECRET_A),
        Err(SecureError::AuthStoreFull { limit: 2 })
    ));
    // A duplicate at capacity is still reported as a duplicate.
    assert!(matches!(
        store.insert("bob", SECRET_A),
        Err(SecureError::DuplicateUser)
    ));
    assert!(store.remove("alice"));
    assert!(!store.remove("alice"));
    assert_eq!(store.len(), 1);
    store.insert("carol", SECRET_A).unwrap();
    assert_eq!(store.len(), 2);
    assert!(matches!(
        store.insert("bad name", SECRET_A),
        Err(SecureError::InvalidUsername)
    ));
    let mut zero = AuthStore::with_capacity(0);
    assert!(matches!(
        zero.insert("alice", SECRET_A),
        Err(SecureError::AuthStoreFull { limit: 0 })
    ));
    assert_eq!(AuthStore::default().capacity(), DEFAULT_MAX_USERS);
}

#[test]
fn debug_output_redacts_secrets() {
    let creds = AuthCredentials::new("alice", [0xAB; AUTH_SECRET_LEN]).unwrap();
    assert_eq!(creds.username(), "alice");
    let text = format!("{creds:?}");
    assert!(text.contains("alice"));
    assert!(text.contains("<redacted>"));
    assert!(!text.contains("abab"));
    assert!(!text.contains("171"));

    let mut store = AuthStore::new();
    store.insert("alice", [0xAB; AUTH_SECRET_LEN]).unwrap();
    let text = format!("{store:?}");
    assert!(!text.contains("abab"));
    assert!(!text.contains("171"));
    assert!(!text.contains("alice"));
}

#[test]
fn credentials_validate_username() {
    let default = AuthCredentials::new("alice", SECRET_A).unwrap();
    assert_eq!(default.key_id(), PskKeyId::CURRENT);
    assert_eq!(default.key_id(), PskKeyId(0));
    let pinned = AuthCredentials::new_with_key_id("alice", SECRET_A, PskKeyId(7)).unwrap();
    assert_eq!(pinned.key_id(), PskKeyId(7));
    assert!(PskKeyId(7) > PskKeyId(6));
    assert_eq!(format!("{}", PskKeyId(7)), "7");
    let debug = format!("{pinned:?}");
    assert!(debug.contains("key_id: PskKeyId(7)"));
    assert!(!debug.contains("a1a1"));
    for bad in [
        "",
        "bad name",
        "bad\nname",
        "caf\u{e9}",
        "x".repeat(65).as_str(),
    ] {
        assert!(matches!(
            AuthCredentials::new(bad, SECRET_A),
            Err(SecureError::InvalidUsername)
        ));
        assert!(matches!(
            AuthCredentials::new_with_key_id(bad, SECRET_A, PskKeyId(3)),
            Err(SecureError::InvalidUsername)
        ));
    }
}
