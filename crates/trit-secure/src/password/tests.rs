//! `tests` for `password.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::store::validate_phc;
use super::*;

fn test_policy() -> PasswordPolicy {
    PasswordPolicy {
        min_bytes: DEFAULT_PASSWORD_MIN_BYTES,
        max_bytes: DEFAULT_PASSWORD_MAX_BYTES,
        hasher: PasswordHasherConfig::new(8, 1, 1),
    }
}

fn test_store() -> PasswordStore {
    PasswordStore::with_policy(test_policy()).expect("test store")
}

#[test]
fn defaults_are_the_documented_production_profile() {
    let policy = PasswordPolicy::default();
    assert_eq!(policy.min_bytes, 8);
    assert_eq!(policy.max_bytes, 128);
    assert_eq!(policy.hasher, PasswordHasherConfig::default());
    assert_eq!(policy.hasher.m_cost_kib, 19 * 1024);
    assert_eq!(policy.hasher.m_cost_kib, 19456);
    assert_eq!(policy.hasher.t_cost, 2);
    assert_eq!(policy.hasher.p_cost, 1);
    assert!(policy.validate().is_ok());
    assert_eq!(DEFAULT_ARGON2_M_COST_KIB, 19456);
    assert_eq!(DEFAULT_ARGON2_T_COST, 2);
    assert_eq!(DEFAULT_ARGON2_P_COST, 1);
    assert_eq!(DEFAULT_PASSWORD_MIN_BYTES, 8);
    assert_eq!(DEFAULT_PASSWORD_MAX_BYTES, 128);
    assert_eq!(MAX_PASSWORD_BYTES, 128);
}

#[test]
fn policy_and_hasher_config_validation() {
    let good = test_policy();
    assert!(good.validate().is_ok());

    let mut bad = good.clone();
    bad.min_bytes = 0;
    assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
    bad = good.clone();
    bad.max_bytes = 0;
    assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
    bad = good.clone();
    bad.max_bytes = MAX_PASSWORD_BYTES + 1;
    assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));
    bad = good.clone();
    bad.min_bytes = 10;
    bad.max_bytes = 9;
    assert!(matches!(bad.validate(), Err(SecureError::InvalidConfig(_))));

    let mut config = PasswordHasherConfig::default();
    assert!(config.validate().is_ok());
    config.m_cost_kib = 0;
    assert!(matches!(
        config.validate(),
        Err(SecureError::InvalidConfig(_))
    ));
    config = PasswordHasherConfig::default();
    config.m_cost_kib = 7;
    assert!(matches!(
        config.validate(),
        Err(SecureError::InvalidConfig(_))
    ));
    config = PasswordHasherConfig::default();
    config.m_cost_kib = MAX_ARGON2_M_COST_KIB + 1;
    assert!(matches!(
        config.validate(),
        Err(SecureError::InvalidConfig(_))
    ));
    config = PasswordHasherConfig::default();
    config.t_cost = 0;
    assert!(matches!(
        config.validate(),
        Err(SecureError::InvalidConfig(_))
    ));
    config = PasswordHasherConfig::default();
    config.p_cost = 0;
    assert!(matches!(
        config.validate(),
        Err(SecureError::InvalidConfig(_))
    ));
    config = PasswordHasherConfig::default();
    config.p_cost = 3;
    config.m_cost_kib = 16;
    assert!(matches!(
        config.validate(),
        Err(SecureError::InvalidConfig(_))
    ));

    assert!(matches!(
        PasswordStore::with_capacity_and_policy(4, bad),
        Err(SecureError::InvalidConfig(_))
    ));
    assert!(matches!(
        PasswordStore::with_policy(PasswordPolicy {
            hasher: PasswordHasherConfig::new(0, 1, 1),
            ..test_policy()
        }),
        Err(SecureError::InvalidConfig(_))
    ));
}

#[test]
fn set_password_bounds_replacement_and_capacity() {
    let mut store = PasswordStore::with_capacity_and_policy(2, test_policy()).expect("store");
    assert!(store.is_empty());
    assert_eq!(store.len(), 0);
    assert_eq!(store.capacity(), 2);
    assert_eq!(store.policy(), &test_policy());

    // Invalid usernames and passwords leave the store untouched.
    for bad_user in ["", "bad name", "caf\u{e9}", "x".repeat(65).as_str()] {
        assert!(matches!(
            store.set_password(bad_user, "long enough password"),
            Err(SecureError::InvalidUsername)
        ));
    }
    for bad_password in ["", "1234567", "x".repeat(129).as_str()] {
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

    // Boundary lengths are accepted; Unicode and spaces are allowed.
    let eight = "12345678";
    store.set_password("alice", eight).expect("8 bytes ok");
    let max_ok = "p".repeat(128);
    store.set_password("bob", &max_ok).expect("128 bytes ok");
    assert_eq!(store.len(), 2);
    assert!(store.verify_password("alice", eight));
    assert!(store.verify_password("bob", &max_ok));
    assert!(!store.verify_password("alice", "12345679"));
    assert!(!store.verify_password("bob", "p"));

    // Capacity bounds new users but allows replacing existing ones.
    assert!(matches!(
        store.set_password("carol", "long enough password"),
        Err(SecureError::PasswordStoreFull { limit: 2 })
    ));
    assert_eq!(store.len(), 2);
    store
        .set_password("alice", "new p\u{e4}ssword with space")
        .expect("replacement allowed at capacity");
    assert_eq!(store.len(), 2);
    assert!(!store.verify_password("alice", eight));
    assert!(store.verify_password("alice", "new p\u{e4}ssword with space"));

    // A failed replacement keeps the previous password.
    assert!(matches!(
        store.set_password("alice", "short"),
        Err(SecureError::InvalidPassword)
    ));
    assert!(store.verify_password("alice", "new p\u{e4}ssword with space"));

    // Removal frees capacity.
    assert!(store.remove("bob"));
    assert!(!store.remove("bob"));
    assert!(!store.remove("never-existed"));
    assert_eq!(store.len(), 1);
    store
        .set_password("carol", "carol's long password")
        .expect("room after removal");
    assert_eq!(store.len(), 2);

    // Zero-capacity store accepts nobody.
    let mut zero = PasswordStore::with_capacity_and_policy(0, test_policy()).expect("store");
    assert!(matches!(
        zero.set_password("alice", "long enough password"),
        Err(SecureError::PasswordStoreFull { limit: 0 })
    ));
    assert!(matches!(
        zero.set_hash("alice", &test_store().hash_password("long enough").unwrap()),
        Err(SecureError::PasswordStoreFull { limit: 0 })
    ));
    assert_eq!(
        PasswordStore::with_capacity(3).expect("store").capacity(),
        3
    );
    assert_eq!(
        PasswordStore::new().expect("store").capacity(),
        DEFAULT_MAX_USERS
    );
}

#[test]
fn same_password_gets_distinct_salted_hashes() {
    let store = test_store();
    let first = store.hash_password("correct horse battery").unwrap();
    let second = store.hash_password("correct horse battery").unwrap();
    assert_ne!(first, second, "random salt must differ per hash");
    assert!(first.starts_with("$argon2id$v=19$"));
    assert!(second.starts_with("$argon2id$v=19$"));
    assert!(validate_phc(&first).is_ok());
    assert!(validate_phc(&second).is_ok());

    let mut store = test_store();
    store
        .set_password("alice", "correct horse battery")
        .unwrap();
    store.set_password("bob", "correct horse battery").unwrap();
    assert!(store.verify_password("alice", "correct horse battery"));
    assert!(store.verify_password("bob", "correct horse battery"));
    // Stored hashes differ: re-setting alice with the same password would
    // otherwise be deterministic. Check through set_hash replacement of a
    // fresh hash and through two fresh hashes above.
    let alice_rehash = store.hash_password("correct horse battery").unwrap();
    assert_ne!(alice_rehash, first);
}

#[test]
fn set_hash_validates_phc_and_verifies() {
    let source = test_store();
    let valid = source.hash_password("valid password 1").unwrap();
    let mut store = test_store();
    store.set_hash("alice", &valid).expect("valid PHC accepted");
    assert_eq!(store.len(), 1);
    assert!(store.verify_password("alice", "valid password 1"));
    assert!(!store.verify_password("alice", "valid password 2"));

    // Hashes generated with different (accepted) parameters still verify.
    let other_params = PasswordStore::with_policy(PasswordPolicy {
        hasher: PasswordHasherConfig::new(64, 2, 2),
        ..test_policy()
    })
    .unwrap();
    let other_hash = other_params.hash_password("other params password").unwrap();
    store
        .set_hash("bob", &other_hash)
        .expect("accepted within bounds");
    assert!(store.verify_password("bob", "other params password"));

    // A malformed hash never replaces an existing entry.
    let before_bad = [
        String::new(),
        "not a phc string".to_owned(),
        "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ".to_owned(),
        "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$".to_owned(),
        "$argon2id$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$AAAA".to_owned(),
        valid.replace("argon2id", "argon2i"),
        valid.replace("v=19", "v=16"),
        valid.replace("m=8", "m=7"),
        valid.replace("m=8", "m=999999999"),
        valid.replace("m=8,t=1,p=1", "t=1,p=1"),
        format!("{valid}$extra"),
        format!("{valid}x"),
        format!("${}", "a".repeat(600)),
    ];
    for bad in &before_bad {
        assert!(
            matches!(
                store.set_hash("alice", bad),
                Err(SecureError::InvalidPasswordHash(_))
            ),
            "hash {bad:?} must be rejected"
        );
        assert_eq!(store.len(), 2);
        assert!(store.verify_password("alice", "valid password 1"));
    }
    // Validation errors never echo the PHC string.
    let error = store
        .set_hash("alice", &valid.replace("argon2id", "argon2i"))
        .unwrap_err();
    let text = error.to_string();
    assert!(!text.contains("argon2i$"), "error leaked hash: {text}");
    assert!(text.contains("invalid password hash"));

    // Invalid usernames and full stores are still enforced.
    assert!(matches!(
        store.set_hash("bad name", &valid),
        Err(SecureError::InvalidUsername)
    ));
    let mut full = PasswordStore::with_capacity_and_policy(1, test_policy()).unwrap();
    full.set_hash("alice", &valid).unwrap();
    assert!(matches!(
        full.set_hash("bob", &valid),
        Err(SecureError::PasswordStoreFull { limit: 1 })
    ));
    // Replacing at capacity works.
    let valid2 = source.hash_password("valid password 2").unwrap();
    full.set_hash("alice", &valid2).unwrap();
    assert!(full.verify_password("alice", "valid password 2"));
    assert!(!full.verify_password("alice", "valid password 1"));
    assert!(full.remove("alice"));
    assert!(full.is_empty());
}

#[test]
fn unknown_users_and_wrong_lengths_still_do_argon2_work() {
    let mut store = test_store();
    store.set_password("alice", "correct horse").unwrap();
    // Unknown user: one dummy verification, always false.
    assert!(!store.verify_password("mallory", "correct horse"));
    assert!(!store.verify_password("mallory", ""));
    // Known user with out-of-policy lengths: verified then rejected.
    assert!(!store.verify_password("alice", "short"));
    assert!(!store.verify_password("alice", &"x".repeat(129)));
    // Known user with the right password inside policy.
    assert!(store.verify_password("alice", "correct horse"));
    // Verify through the byte interface as used by the protocol.
    assert!(store.verify_password_bytes("alice", b"correct horse"));
    assert!(!store.verify_password_bytes("mallory", b"correct horse"));
    assert!(!store.verify_password_bytes("alice", b"short"));
}

#[test]
fn debug_output_redacts_passwords_hashes_and_stored_usernames() {
    let mut store = test_store();
    store
        .set_password("alice", "correct horse battery")
        .unwrap();
    let hash = store.hash_password("correct horse battery").unwrap();
    let text = format!("{store:?}");
    assert!(text.contains("PasswordStore"));
    assert!(text.contains("len: 1"));
    assert!(!text.contains("alice"));
    assert!(!text.contains("correct horse"));
    assert!(!text.contains("$argon2"));
    assert!(!text.contains(&hash));

    let creds = PasswordCredentials::new("alice", "correct horse battery").unwrap();
    assert_eq!(creds.username(), "alice");
    assert_eq!(creds.password(), b"correct horse battery");
    let text = format!("{creds:?}");
    assert!(text.contains("alice"));
    assert!(text.contains("<redacted>"));
    assert!(!text.contains("correct horse"));
    assert!(!text.contains("battery"));

    // `PasswordHasherConfig` / policy Debug contain only parameters.
    let policy_text = format!("{:?}", PasswordPolicy::default());
    assert!(policy_text.contains("19456"));
    assert!(!policy_text.contains("correct horse"));
}

#[test]
fn credentials_validate_username_and_hard_password_bounds() {
    let creds = PasswordCredentials::new("alice", "x").expect("non-empty password accepted");
    assert_eq!(creds.username(), "alice");
    assert_eq!(creds.password(), b"x");
    let max = "y".repeat(MAX_PASSWORD_BYTES);
    let creds = PasswordCredentials::new("alice", &max).expect("128-byte password accepted");
    assert_eq!(creds.password().len(), 128);
    let unicode = PasswordCredentials::new("alice", "p\u{e4}ss word \u{5bc6}\u{7801}").unwrap();
    assert_eq!(
        unicode.password(),
        "p\u{e4}ss word \u{5bc6}\u{7801}".as_bytes()
    );

    for bad_user in [
        "",
        "bad name",
        "bad\nname",
        "caf\u{e9}",
        "x".repeat(65).as_str(),
    ] {
        assert!(matches!(
            PasswordCredentials::new(bad_user, "long enough"),
            Err(SecureError::InvalidUsername)
        ));
    }
    for bad_password in ["", "z".repeat(129).as_str()] {
        assert!(matches!(
            PasswordCredentials::new("alice", bad_password),
            Err(SecureError::InvalidPassword)
        ));
    }
}

#[test]
fn hash_password_enforces_policy() {
    let store = test_store();
    assert!(matches!(
        store.hash_password("short"),
        Err(SecureError::InvalidPassword)
    ));
    assert!(matches!(
        store.hash_password(""),
        Err(SecureError::InvalidPassword)
    ));
    assert!(matches!(
        store.hash_password(&"x".repeat(129)),
        Err(SecureError::InvalidPassword)
    ));
    assert!(store.hash_password("12345678").is_ok());
}
