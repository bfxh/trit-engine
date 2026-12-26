// Server password and rate-limit tests.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn password_server_accepts_correct_password_and_rejects_others_uniformly() {
    let auth = password_auth(&[("alice", "correct horse battery")]);
    let limiter = test_limiter();

    // Success: Challenge, then PasswordAccept echoing the challenge nonce.
    let client_nonce = nonce(0x42);
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Password,
        name: "alice".to_owned(),
        client_nonce,
        key_id: PskKeyId::CURRENT,
    });
    input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
        password: Zeroizing::new(b"correct horse battery".to_vec()),
    }));
    let mut stream = MockStream::new(input);
    let name = run_server(&mut stream, &auth, &limiter).expect("valid password");
    assert_eq!(name, "alice");
    let frames = stream.frames();
    assert_eq!(frames.len(), 2);
    let server_nonce = match &frames[0] {
        AuthFrame::Challenge {
            key_id,
            server_nonce,
        } => {
            assert_eq!(*key_id, PskKeyId::CURRENT);
            assert!(!is_zero_nonce(server_nonce));
            *server_nonce
        }
        other => panic!("expected Challenge, got {other:?}"),
    };
    assert_eq!(frames[1], AuthFrame::PasswordAccept { server_nonce });

    // Wrong password, unknown user, and short password (policy min 8) all
    // yield Challenge + generic Reject and AuthFailed.
    let cases: [(&str, &str); 3] = [
        ("alice", "wrong horse battery"),
        ("mallory", "correct horse battery"),
        ("alice", "short"),
    ];
    for (user, password) in cases {
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Password,
            name: user.to_owned(),
            client_nonce: nonce(0x43),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(password.as_bytes().to_vec()),
        }));
        let mut stream = MockStream::new(input);
        let err = run_server(&mut stream, &auth, &limiter).unwrap_err();
        assert!(
            matches!(err, SecureError::AuthFailed),
            "case {user}/{password}"
        );
        let frames = stream.frames();
        assert_eq!(frames.len(), 2);
        assert!(matches!(frames[0], AuthFrame::Challenge { .. }));
        assert_eq!(frames[1], AuthFrame::Reject);
    }

    // A PSK Response where the password belongs is a protocol error.
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Password,
        name: "alice".to_owned(),
        client_nonce: nonce(0x44),
        key_id: PskKeyId::CURRENT,
    });
    input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0x55; 32] }));
    let mut stream = MockStream::new(input);
    assert!(matches!(
        run_server(&mut stream, &auth, &limiter),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "PasswordResponse",
            found: "Response"
        }))
    ));
}

#[test]
fn method_mismatch_is_rejected_before_challenge() {
    let limiter = test_limiter();

    // PSK-only server receives a password Hello.
    let psk_only = psk_auth(&[("alice", SECRET_A)]);
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Password,
        name: "alice".to_owned(),
        client_nonce: nonce(0x51),
        key_id: PskKeyId::CURRENT,
    });
    input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
        password: Zeroizing::new(b"correct horse".to_vec()),
    }));
    let mut stream = MockStream::new(input);
    let err = run_server(&mut stream, &psk_only, &limiter).unwrap_err();
    assert!(matches!(
        err,
        SecureError::Auth(AuthError::MethodMismatch {
            expected: "Psk",
            requested: "Password"
        })
    ));
    let frames = stream.frames();
    assert_eq!(frames, vec![AuthFrame::Reject]);

    // Password-only server receives a PSK Hello.
    let password_only = password_auth(&[("alice", "correct horse")]);
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: "alice".to_owned(),
        client_nonce: nonce(0x52),
        key_id: PskKeyId::CURRENT,
    });
    input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0x11; 32] }));
    let mut stream = MockStream::new(input);
    let err = run_server(&mut stream, &password_only, &limiter).unwrap_err();
    assert!(matches!(
        err,
        SecureError::Auth(AuthError::MethodMismatch {
            expected: "Password",
            requested: "Psk"
        })
    ));
    let frames = stream.frames();
    assert_eq!(frames, vec![AuthFrame::Reject]);

    // PskOrPassword dispatches to the selected store.
    let both = ServerAuth::psk_or_password(
        {
            let mut store = AuthStore::new();
            store.insert("alice", SECRET_A).unwrap();
            store
        },
        {
            let mut store = PasswordStore::with_policy(test_password_policy()).unwrap();
            store.set_password("bob", "correct horse battery").unwrap();
            store
        },
    );
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Password,
        name: "bob".to_owned(),
        client_nonce: nonce(0x53),
        key_id: PskKeyId::CURRENT,
    });
    input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
        password: Zeroizing::new(b"correct horse battery".to_vec()),
    }));
    let mut stream = MockStream::new(input);
    assert_eq!(run_server(&mut stream, &both, &limiter).unwrap(), "bob");

    // A password Hello naming a PSK-only user cannot fall back to PSK.
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Password,
        name: "alice".to_owned(),
        client_nonce: nonce(0x54),
        key_id: PskKeyId::CURRENT,
    });
    input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
        password: Zeroizing::new(b"whatever password".to_vec()),
    }));
    let mut stream = MockStream::new(input);
    assert!(matches!(
        run_server(&mut stream, &both, &limiter),
        Err(SecureError::AuthFailed)
    ));
}

#[test]
fn rate_limit_is_checked_after_hello_before_challenge_and_verification() {
    let config = RateLimitConfig {
        max_failures: 1,
        base_backoff: Duration::from_secs(5),
        max_backoff: Duration::from_secs(10),
        ..RateLimitConfig::default()
    };
    let mut limiter = RateLimiter::new(config).expect("config");
    let now = Instant::now();
    limiter.record_failure(test_peer(), Some("alice"), now);
    let limiter = Mutex::new(limiter);

    // Even the correct password is rejected: the limiter check happens
    // before Challenge and before Argon2id verification, and the server
    // emits only the generic Reject.
    let auth = password_auth(&[("alice", "correct horse battery")]);
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Password,
        name: "alice".to_owned(),
        client_nonce: nonce(0x61),
        key_id: PskKeyId::CURRENT,
    });
    input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
        password: Zeroizing::new(b"correct horse battery".to_vec()),
    }));
    let mut stream = MockStream::new(input);
    let err = run_server(&mut stream, &auth, &limiter).unwrap_err();
    assert!(
        matches!(err, SecureError::RateLimited { retry_after } if retry_after > Duration::ZERO && retry_after <= Duration::from_secs(5)),
        "got {err:?}"
    );
    let frames = stream.frames();
    assert_eq!(frames, vec![AuthFrame::Reject], "no Challenge may be sent");
    // The limiter was not extended or cleared by the rejected attempt.
    let after = lock_limiter(&limiter)
        .check(test_peer(), Some("alice"), now)
        .unwrap_err();
    assert_eq!(after.retry_after, Duration::from_secs(5));

    // A PSK server locked for the username behaves the same way.
    let psk = psk_auth(&[("alice", SECRET_A)]);
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: "alice".to_owned(),
        client_nonce: nonce(0x62),
        key_id: PskKeyId::CURRENT,
    });
    input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0x11; 32] }));
    let mut stream = MockStream::new(input);
    let err = run_server(&mut stream, &psk, &limiter).unwrap_err();
    assert!(matches!(err, SecureError::RateLimited { .. }));
    assert_eq!(stream.frames(), vec![AuthFrame::Reject]);
}

#[test]
fn server_records_failures_and_success_in_the_rate_limiter() {
    let config = RateLimitConfig {
        max_failures: 2,
        window: Duration::from_secs(60),
        base_backoff: Duration::from_secs(60),
        max_backoff: Duration::from_secs(120),
        max_entries: 16,
    };
    let limiter = Mutex::new(RateLimiter::new(config).expect("config"));
    let auth = password_auth(&[("alice", "correct horse battery")]);

    // Two failures (wrong password twice) reach max_failures=2 and lock
    // both the peer IP bucket and the alice username bucket.
    for (user, password) in [
        ("alice", "wrong horse battery"),
        ("alice", "wrong horse battery"),
    ] {
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Password,
            name: user.to_owned(),
            client_nonce: nonce(0x71),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(password.as_bytes().to_vec()),
        }));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            run_server(&mut stream, &auth, &limiter),
            Err(SecureError::AuthFailed)
        ));
    }
    let other_peer = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
    let check = |peer: IpAddr, username: Option<&str>| {
        lock_limiter(&limiter)
            .check(peer, username, Instant::now())
            .map_err(|limited| limited.retry_after)
    };
    assert!(check(test_peer(), None).is_err());
    assert!(check(test_peer(), Some("alice")).is_err());
    // The username bucket is global across peers; other users are not
    // affected.
    assert!(check(other_peer, Some("alice")).is_err());
    assert!(check(other_peer, Some("mallory")).is_ok());

    // A fresh limiter: success clears the failure counters.
    let limiter = Mutex::new(
        RateLimiter::new(RateLimitConfig {
            max_failures: 2,
            window: Duration::from_secs(60),
            base_backoff: Duration::from_secs(60),
            max_backoff: Duration::from_secs(120),
            max_entries: 16,
        })
        .expect("config"),
    );
    let fail = |limiter: &Mutex<RateLimiter>| {
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Password,
            name: "alice".to_owned(),
            client_nonce: nonce(0x72),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"wrong horse battery".to_vec()),
        }));
        let mut stream = MockStream::new(input);
        assert!(matches!(
            run_server(&mut stream, &auth, limiter),
            Err(SecureError::AuthFailed)
        ));
    };
    let succeed = |limiter: &Mutex<RateLimiter>| {
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Password,
            name: "alice".to_owned(),
            client_nonce: nonce(0x73),
            key_id: PskKeyId::CURRENT,
        });
        input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"correct horse battery".to_vec()),
        }));
        let mut stream = MockStream::new(input);
        assert_eq!(run_server(&mut stream, &auth, limiter).unwrap(), "alice");
    };
    fail(&limiter);
    succeed(&limiter); // clears the IP and alice buckets
    fail(&limiter);
    succeed(&limiter);
    fail(&limiter);
    succeed(&limiter);
    assert!(lock_limiter(&limiter).is_empty());
}
