// Server handshake flow tests: first frame, challenge / reject, oversized frames.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn server_rejects_non_hello_first_frames_and_eof() {
    let auth = psk_auth(&[("alice", SECRET_A)]);
    let limiter = test_limiter();

    let mut stream = MockStream::new(Vec::new());
    assert!(matches!(
        run_server(&mut stream, &auth, &limiter),
        Err(SecureError::Auth(AuthError::UnexpectedEof))
    ));

    // A client proof as the first frame is the wrong direction.
    let mut stream = MockStream::new(encode(&AuthFrame::Response { mac: [3u8; 32] }));
    assert!(matches!(
        run_server(&mut stream, &auth, &limiter),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "AuthHello",
            found: "Response"
        }))
    ));
    assert!(stream.frames().is_empty());

    // EOF after the Challenge: the server has already sent it.
    let hello = encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: "alice".to_owned(),
        client_nonce: nonce(0x21),
        key_id: PskKeyId::CURRENT,
    });
    let mut stream = MockStream::new(hello);
    assert!(matches!(
        run_server(&mut stream, &auth, &limiter),
        Err(SecureError::Auth(AuthError::UnexpectedEof))
    ));
    let frames = stream.frames();
    assert_eq!(frames.len(), 1);
    assert!(
        matches!(&frames[0], AuthFrame::Challenge { key_id, server_nonce } if key_id == &PskKeyId(1) && !is_zero_nonce(server_nonce))
    );
}

#[test]
fn server_sends_challenge_then_generic_reject_for_unknown_user_and_bad_mac() {
    let auth = psk_auth(&[("alice", SECRET_A)]);
    let limiter = test_limiter();

    let mut outputs = Vec::new();
    for name in ["alice", "mallory"] {
        let hello = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: name.to_owned(),
            client_nonce: nonce(0x42),
            key_id: PskKeyId::CURRENT,
        });
        let mut input = hello;
        input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0x99; 32] }));
        let mut stream = MockStream::new(input);
        let err = run_server(&mut stream, &auth, &limiter).unwrap_err();
        assert!(matches!(err, SecureError::AuthFailed), "user {name}");
        let frames = stream.frames();
        assert_eq!(frames.len(), 2, "user {name}");
        let (resolved_id, server_nonce) = match &frames[0] {
            AuthFrame::Challenge {
                key_id,
                server_nonce,
            } => {
                assert!(!is_zero_nonce(server_nonce));
                (*key_id, *server_nonce)
            }
            other => panic!("expected Challenge, got {other:?}"),
        };
        // Both the real current key and the unknown user resolve to the
        // same plausible id (no user enumeration through the echo).
        assert_eq!(resolved_id, PskKeyId(1));
        // The response cannot be valid for this fresh challenge.
        let forged = client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            resolved_id,
            name,
            &nonce(0x42),
            &server_nonce,
        )
        .unwrap();
        assert!(forged != [0x99; 32]);
        assert_eq!(frames[1], AuthFrame::Reject);
        outputs.push((frames[0].clone(), frames[1].clone()));
    }
    // Both failures use the same frame kinds (Challenge then a fixed
    // generic AuthReject); only the fresh nonce differs.
    assert!(matches!(outputs[0].1, AuthFrame::Reject));
    assert!(matches!(outputs[1].1, AuthFrame::Reject));

    // A wrong frame kind after the Challenge is rejected explicitly.
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: "alice".to_owned(),
        client_nonce: nonce(0x43),
        key_id: PskKeyId::CURRENT,
    });
    input.extend_from_slice(&encode(&AuthFrame::Accept {
        server_mac: [0x77; 32],
    }));
    let mut stream = MockStream::new(input);
    assert!(matches!(
        run_server(&mut stream, &auth, &limiter),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "Response",
            found: "Accept"
        }))
    ));

    // A PasswordResponse where the PSK proof belongs is rejected too.
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: "alice".to_owned(),
        client_nonce: nonce(0x44),
        key_id: PskKeyId::CURRENT,
    });
    input.extend_from_slice(&encode(&AuthFrame::PasswordResponse {
        password: Zeroizing::new(b"correct horse".to_vec()),
    }));
    let mut stream = MockStream::new(input);
    assert!(matches!(
        run_server(&mut stream, &auth, &limiter),
        Err(SecureError::Auth(AuthError::UnexpectedFrame {
            expected: "Response",
            found: "PasswordResponse"
        }))
    ));
}

#[test]
fn server_challenge_echoes_resolved_key_id_and_rejects_uniformly() {
    let mut store = AuthStore::new();
    store.insert("alice", SECRET_A).unwrap();
    let old_id = PskKeyId(1);
    let new_id = store.rotate_psk("alice", SECRET_B).unwrap();
    assert!(new_id > old_id);
    let auth = ServerAuth::psk(store);
    let limiter = test_limiter_high();

    // (requested key id, expected echoed resolved key id)
    let cases = [
        (PskKeyId::CURRENT, new_id),
        (old_id, old_id),
        (new_id, new_id),
        (PskKeyId(99), PskKeyId(99)),
    ];
    for (requested, expected_echo) in cases {
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "alice".to_owned(),
            client_nonce: nonce(0x21),
            key_id: requested,
        });
        input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0xAB; 32] }));
        let mut stream = MockStream::new(input);
        let err = run_server_with(&mut stream, &auth, &limiter).unwrap_err();
        assert!(
            matches!(err, SecureError::AuthFailed),
            "requested {requested}: {err:?}"
        );
        let frames = stream.frames();
        assert_eq!(frames.len(), 2, "requested {requested}");
        match &frames[0] {
            AuthFrame::Challenge {
                key_id,
                server_nonce,
            } => {
                assert_eq!(*key_id, expected_echo, "requested {requested}");
                assert!(!is_zero_nonce(server_nonce));
            }
            other => panic!("expected Challenge, got {other:?}"),
        }
        assert_eq!(frames[1], AuthFrame::Reject);
    }

    // Unknown users receive a plausible non-zero echo for a current-key
    // request and the requested id for an explicit request, then reject.
    for (requested, expected_echo) in [
        (PskKeyId::CURRENT, PskKeyId(1)),
        (PskKeyId(77), PskKeyId(77)),
    ] {
        let mut input = encode(&AuthFrame::Hello {
            method: AuthMethod::Psk,
            name: "mallory".to_owned(),
            client_nonce: nonce(0x22),
            key_id: requested,
        });
        input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0xCD; 32] }));
        let mut stream = MockStream::new(input);
        let err = run_server_with(&mut stream, &auth, &limiter).unwrap_err();
        assert!(matches!(err, SecureError::AuthFailed));
        let frames = stream.frames();
        assert_eq!(frames.len(), 2);
        assert!(matches!(
            &frames[0],
            AuthFrame::Challenge { key_id, .. } if *key_id == expected_echo
        ));
        assert_eq!(frames[1], AuthFrame::Reject);
    }

    // After retiring the old key its id still receives a Challenge echo
    // and a uniform AuthFailed (dummy HMAC), never a connection.
    let mut rotating = AuthStore::new();
    rotating.insert("alice", SECRET_A).unwrap();
    let first = PskKeyId(1);
    let second = rotating.rotate_psk("alice", SECRET_B).unwrap();
    assert!(matches!(rotating.retire_psk("alice", first), Ok(true)));
    let auth = ServerAuth::psk(rotating);
    let mut input = encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: "alice".to_owned(),
        client_nonce: nonce(0x23),
        key_id: first,
    });
    input.extend_from_slice(&encode(&AuthFrame::Response { mac: [0xEF; 32] }));
    let mut stream = MockStream::new(input);
    let err = run_server_with(&mut stream, &auth, &limiter).unwrap_err();
    assert!(matches!(err, SecureError::AuthFailed));
    let frames = stream.frames();
    assert_eq!(frames.len(), 2);
    assert!(matches!(
        &frames[0],
        AuthFrame::Challenge { key_id, .. } if *key_id == first
    ));
    assert_eq!(frames[1], AuthFrame::Reject);
    // The current key id is still the rotated one.
    assert_eq!(
        auth.psk_store()
            .unwrap()
            .resolve_key("alice", PskKeyId::CURRENT),
        Some((second, &SECRET_B))
    );
}

fn run_server_with(
    stream: &mut MockStream,
    auth: &ServerAuth,
    limiter: &Mutex<RateLimiter>,
) -> Result<String, SecureError> {
    authenticate_server(stream, auth, MAX_AUTH_FRAME_BYTES, limiter, test_peer())
}

#[test]
fn server_rejects_oversized_len_before_body() {
    let auth = psk_auth(&[("alice", SECRET_A)]);
    let limiter = test_limiter();
    let mut declared = Vec::new();
    declared.extend_from_slice(&700u16.to_le_bytes());
    let mut stream = MockStream::new(declared);
    assert!(matches!(
        run_server(&mut stream, &auth, &limiter),
        Err(SecureError::Auth(AuthError::FrameTooLarge { len: 702, .. }))
    ));
}
