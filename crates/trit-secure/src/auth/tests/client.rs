// Client handshake tests: configuration, hello / response, PSK and password flows.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn server_auth_configuration_selects_methods() {
    let psk_only = psk_auth(&[("alice", SECRET_A)]);
    assert!(psk_only.allows(AuthMethod::Psk));
    assert!(!psk_only.allows(AuthMethod::Password));
    assert!(psk_only.psk_store().is_some());
    assert!(psk_only.password_store().is_none());

    let password_only = password_auth(&[("alice", "correct horse")]);
    assert!(!password_only.allows(AuthMethod::Psk));
    assert!(password_only.allows(AuthMethod::Password));
    assert!(password_only.psk_store().is_none());
    assert!(password_only.password_store().is_some());

    let both = ServerAuth::psk_or_password(
        AuthStore::new(),
        PasswordStore::with_policy(test_password_policy()).unwrap(),
    );
    assert!(both.allows(AuthMethod::Psk));
    assert!(both.allows(AuthMethod::Password));
    assert!(both.psk_store().is_some());
    assert!(both.password_store().is_some());

    let from_psk: ServerAuth = AuthStore::new().into();
    assert!(from_psk.allows(AuthMethod::Psk));
    let from_password: ServerAuth = PasswordStore::with_policy(test_password_policy())
        .unwrap()
        .into();
    assert!(from_password.allows(AuthMethod::Password));

    // Debug of the server auth configuration never leaks stored data.
    let mut store = AuthStore::new();
    store.insert("alice", [0xAB; AUTH_SECRET_LEN]).unwrap();
    let text = format!("{:?}", ServerAuth::psk(store));
    assert!(text.contains("AuthStore"));
    assert!(!text.contains("alice"));
    assert!(!text.contains("abab"));
}

#[test]
fn client_sends_hello_and_response_for_a_challenge() {
    let creds = AuthCredentials::new("alice", SECRET_A).unwrap();
    let challenge_nonce = nonce(0x77);
    let resolved_id = PskKeyId(5);
    let mut input = encode(&AuthFrame::Challenge {
        key_id: resolved_id,
        server_nonce: challenge_nonce,
    });
    // No Accept follows, so the client must fail with UnexpectedEof after
    // it has already sent its proof.
    let mut stream = MockStream::new(input.clone());
    let err = authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).unwrap_err();
    assert!(matches!(err, SecureError::Auth(AuthError::UnexpectedEof)));
    let frames = stream.frames();
    assert_eq!(frames.len(), 2);
    let client_nonce = match &frames[0] {
        AuthFrame::Hello {
            method,
            name,
            client_nonce,
            key_id,
        } => {
            assert_eq!(*method, AuthMethod::Psk);
            assert_eq!(name, "alice");
            assert!(!is_zero_nonce(client_nonce));
            // Requests the current key (0) by default.
            assert_eq!(*key_id, PskKeyId::CURRENT);
            *client_nonce
        }
        other => panic!("expected Hello, got {other:?}"),
    };
    // A request of 0 accepts the server's non-zero resolved id and binds
    // that id into the MAC.
    let expected = client_mac(
        &SECRET_A,
        AuthMethod::Psk,
        resolved_id,
        "alice",
        &client_nonce,
        &challenge_nonce,
    )
    .unwrap();
    assert_eq!(frames[1], AuthFrame::Response { mac: expected });

    // With an AuthReject after the challenge the client returns AuthFailed.
    input.extend_from_slice(&encode(&AuthFrame::Reject));
    let mut stream = MockStream::new(input);
    let err = authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).unwrap_err();
    assert!(matches!(err, SecureError::AuthFailed));

    // A server echoing key id 0 for a current-key request is rejected.
    let bad_zero = encode(&AuthFrame::Challenge {
        key_id: PskKeyId::CURRENT,
        server_nonce: challenge_nonce,
    });
    let mut stream = MockStream::new(bad_zero);
    assert!(matches!(
        authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::AuthFailed)
    ));

    // An explicit key id request requires an exact echo.
    let pinned = AuthCredentials::new_with_key_id("alice", SECRET_A, PskKeyId(9)).unwrap();
    let challenge = encode(&AuthFrame::Challenge {
        key_id: PskKeyId(9),
        server_nonce: challenge_nonce,
    });
    let mut stream = MockStream::new(challenge);
    let err = authenticate_client_psk(&mut stream, &pinned, MAX_AUTH_FRAME_BYTES).unwrap_err();
    assert!(matches!(err, SecureError::Auth(AuthError::UnexpectedEof)));
    let frames = stream.frames();
    assert_eq!(frames.len(), 2);
    let client_nonce = match &frames[0] {
        AuthFrame::Hello { key_id, .. } => {
            assert_eq!(*key_id, PskKeyId(9));
            *key_id
        }
        other => panic!("expected Hello, got {other:?}"),
    };
    let _ = client_nonce;
    let expected = client_mac(
        &SECRET_A,
        AuthMethod::Psk,
        PskKeyId(9),
        "alice",
        match &frames[0] {
            AuthFrame::Hello { client_nonce, .. } => client_nonce,
            _ => unreachable!(),
        },
        &challenge_nonce,
    )
    .unwrap();
    assert_eq!(frames[1], AuthFrame::Response { mac: expected });

    // Echoing a different key id than requested fails before any response.
    let mismatch = encode(&AuthFrame::Challenge {
        key_id: PskKeyId(10),
        server_nonce: challenge_nonce,
    });
    let mut stream = MockStream::new(mismatch);
    assert!(matches!(
        authenticate_client_psk(&mut stream, &pinned, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::AuthFailed)
    ));
    assert_eq!(stream.frames().len(), 1);
}

#[test]
fn psk_client_rejects_bad_or_missing_server_confirmation() {
    let creds = AuthCredentials::new("alice", SECRET_A).unwrap();
    let challenge = encode(&AuthFrame::Challenge {
        key_id: PskKeyId(1),
        server_nonce: nonce(0x55),
    });
    // Wrong server MAC: the Accept tag cannot be verified.
    for bad_tag in [[0u8; 32], [0xAA; 32]] {
        let mut input = challenge.clone();
        input.extend_from_slice(&encode(&AuthFrame::Accept {
            server_mac: bad_tag,
        }));
        let mut stream = MockStream::new(input);
        let err = authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).unwrap_err();
        assert!(matches!(err, SecureError::AuthFailed));
    }
}

#[test]
fn client_rejects_unexpected_frames_and_handshake_eof() {
    let creds = AuthCredentials::new("alice", SECRET_A).unwrap();
    // EOF before Challenge.
    let mut stream = MockStream::new(Vec::new());
    assert!(matches!(
        authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::Auth(AuthError::UnexpectedEof))
    ));
    // Reject instead of Challenge (for example a method mismatch) maps to
    // the generic AuthFailed.
    let mut stream = MockStream::new(encode(&AuthFrame::Reject));
    assert!(matches!(
        authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::AuthFailed)
    ));
    // An Accept where a Challenge belongs.
    let mut stream = MockStream::new(encode(&AuthFrame::Accept {
        server_mac: [1u8; 32],
    }));
    assert!(matches!(
        authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "Challenge",
            found: "Accept"
        }))
    ));
    // A PasswordAccept where a Challenge belongs.
    let mut stream = MockStream::new(encode(&AuthFrame::PasswordAccept {
        server_nonce: nonce(1),
    }));
    assert!(matches!(
        authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "Challenge",
            found: "PasswordAccept"
        }))
    ));
    // A second AuthHello where a Challenge belongs.
    let mut stream = MockStream::new(encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: "alice".to_owned(),
        client_nonce: nonce(1),
        key_id: PskKeyId::CURRENT,
    }));
    assert!(matches!(
        authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "Challenge",
            found: "AuthHello"
        }))
    ));
    // A valid Challenge followed by a Response (wrong direction).
    let mut input = encode(&AuthFrame::Challenge {
        key_id: PskKeyId(1),
        server_nonce: nonce(0x12),
    });
    input.extend_from_slice(&encode(&AuthFrame::Response { mac: [2u8; 32] }));
    let mut stream = MockStream::new(input);
    assert!(matches!(
        authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "Accept or AuthReject",
            found: "Response"
        }))
    ));
    // A PasswordAccept after the PSK proof is not accepted as confirmation.
    let mut input = encode(&AuthFrame::Challenge {
        key_id: PskKeyId(1),
        server_nonce: nonce(0x13),
    });
    input.extend_from_slice(&encode(&AuthFrame::PasswordAccept {
        server_nonce: nonce(0x13),
    }));
    let mut stream = MockStream::new(input);
    assert!(matches!(
        authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "Accept or AuthReject",
            found: "PasswordAccept"
        }))
    ));

    // Old version 2 frames (no key id) are rejected with UnsupportedVersion.
    let v2_challenge = raw_frame(KIND_CHALLENGE, 2, &nonce(0x14));
    let mut stream = MockStream::new(v2_challenge);
    assert!(matches!(
        authenticate_client_psk(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::Auth(AuthError::UnsupportedVersion {
            found: 2
        }))
    ));
}

#[test]
fn password_client_sends_password_only_after_challenge_and_checks_echo() {
    let creds = PasswordCredentials::new("alice", "correct horse battery").unwrap();
    let challenge_nonce = nonce(0x66);
    let mut input = encode(&AuthFrame::Challenge {
        key_id: PskKeyId::CURRENT,
        server_nonce: challenge_nonce,
    });
    input.extend_from_slice(&encode(&AuthFrame::PasswordAccept {
        server_nonce: challenge_nonce,
    }));
    let mut stream = MockStream::new(input);
    let name = authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).unwrap();
    assert_eq!(name, "alice");
    let frames = stream.frames();
    assert_eq!(frames.len(), 2);
    match &frames[0] {
        AuthFrame::Hello {
            method,
            name,
            client_nonce,
            key_id,
        } => {
            assert_eq!(*method, AuthMethod::Password);
            assert_eq!(name, "alice");
            assert!(!is_zero_nonce(client_nonce));
            assert_eq!(*key_id, PskKeyId::CURRENT);
        }
        other => panic!("expected Hello, got {other:?}"),
    }
    assert_eq!(
        frames[1],
        AuthFrame::PasswordResponse {
            password: Zeroizing::new(b"correct horse battery".to_vec())
        }
    );

    // Before receiving a Challenge the client sends only Hello: nothing
    // is written if the stream ends before the Challenge.
    let mut stream = MockStream::new(Vec::new());
    let err = authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).unwrap_err();
    assert!(matches!(err, SecureError::Auth(AuthError::UnexpectedEof)));
    let frames = stream.frames();
    assert_eq!(frames.len(), 1);
    assert!(matches!(
        &frames[0],
        AuthFrame::Hello {
            method: AuthMethod::Password,
            ..
        }
    ));

    // Accept echoing a different nonce is rejected.
    let mut input = encode(&AuthFrame::Challenge {
        key_id: PskKeyId::CURRENT,
        server_nonce: challenge_nonce,
    });
    input.extend_from_slice(&encode(&AuthFrame::PasswordAccept {
        server_nonce: nonce(0x67),
    }));
    let mut stream = MockStream::new(input);
    assert!(matches!(
        authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::AuthFailed)
    ));

    // A password Challenge echoing a non-zero key id is a protocol error.
    let mut stream = MockStream::new(encode(&AuthFrame::Challenge {
        key_id: PskKeyId(4),
        server_nonce: challenge_nonce,
    }));
    assert!(matches!(
        authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::Auth(AuthError::MalformedFrame))
    ));

    // Reject instead of Challenge or after the password maps to AuthFailed.
    let mut stream = MockStream::new(encode(&AuthFrame::Reject));
    assert!(matches!(
        authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::AuthFailed)
    ));
    let mut input = encode(&AuthFrame::Challenge {
        key_id: PskKeyId::CURRENT,
        server_nonce: challenge_nonce,
    });
    input.extend_from_slice(&encode(&AuthFrame::Reject));
    let mut stream = MockStream::new(input);
    assert!(matches!(
        authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::AuthFailed)
    ));

    // A PSK Accept is not accepted as a password confirmation.
    let mut input = encode(&AuthFrame::Challenge {
        key_id: PskKeyId::CURRENT,
        server_nonce: challenge_nonce,
    });
    input.extend_from_slice(&encode(&AuthFrame::Accept {
        server_mac: [0x11; 32],
    }));
    let mut stream = MockStream::new(input);
    assert!(matches!(
        authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "PasswordAccept or AuthReject",
            found: "Accept"
        }))
    ));

    // A wrong frame where a Challenge belongs is a protocol error.
    let mut stream = MockStream::new(encode(&AuthFrame::Accept {
        server_mac: [0x22; 32],
    }));
    assert!(matches!(
        authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "Challenge",
            found: "Accept"
        }))
    ));
}
