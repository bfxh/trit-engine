// Auth frame round-trip, EOF, truncation, trailing bytes and oversize tests.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn valid_frames_roundtrip() {
    let hello = AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: "alice-1._x".to_owned(),
        client_nonce: nonce(7),
        key_id: PskKeyId(42),
    };
    let hello_password = AuthFrame::Hello {
        method: AuthMethod::Password,
        name: "bob".to_owned(),
        client_nonce: nonce(8),
        key_id: PskKeyId::CURRENT,
    };
    let challenge = AuthFrame::Challenge {
        key_id: PskKeyId(42),
        server_nonce: nonce(9),
    };
    let response = AuthFrame::Response { mac: [0x33; 32] };
    let accept = AuthFrame::Accept {
        server_mac: [0x44; 32],
    };
    let reject = AuthFrame::Reject;
    let password_response = AuthFrame::PasswordResponse {
        password: Zeroizing::new(b"correct horse battery".to_vec()),
    };
    let password_accept = AuthFrame::PasswordAccept {
        server_nonce: nonce(10),
    };
    for frame in [
        &hello,
        &hello_password,
        &challenge,
        &response,
        &accept,
        &reject,
        &password_response,
        &password_accept,
    ] {
        let bytes = encode(frame);
        assert!(bytes.len() <= MAX_AUTH_FRAME_BYTES);
        assert_eq!(
            decode_auth_frame(&bytes, MAX_AUTH_FRAME_BYTES).unwrap(),
            *frame
        );
        let mut cursor = io::Cursor::new(bytes);
        assert_eq!(
            read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES).unwrap(),
            Some(frame.clone())
        );
        assert_eq!(
            read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES).unwrap(),
            None
        );
    }
    let mut sink = Vec::new();
    write_auth_frame(&mut sink, &hello).unwrap();
    assert_eq!(sink, encode(&hello));

    // The Hello/Challenge Debug output prints the key id but no secrets.
    let debug = format!("{hello:?}");
    assert!(debug.contains("key_id: PskKeyId(42)"));
    assert!(!debug.contains("a1a1"));

    // Password frames never print the password.
    let debug = format!("{password_response:?}");
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains("correct horse"));
    assert!(!debug.contains("battery"));
}

#[test]
fn empty_stream_is_clean_eof_only_at_boundary() {
    let mut cursor = io::Cursor::new(Vec::new());
    assert_eq!(
        read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES).unwrap(),
        None
    );
}

#[test]
fn truncated_frames_are_rejected() {
    let hello = encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: "alice".to_owned(),
        client_nonce: nonce(1),
        key_id: PskKeyId(7),
    });
    assert!(matches!(
        decode_auth_frame(&[], MAX_AUTH_FRAME_BYTES),
        Err(AuthError::Truncated)
    ));
    assert!(matches!(
        decode_auth_frame(&hello[..1], MAX_AUTH_FRAME_BYTES),
        Err(AuthError::Truncated)
    ));
    for cut in 2..hello.len() {
        assert!(
            matches!(
                decode_auth_frame(&hello[..cut], MAX_AUTH_FRAME_BYTES),
                Err(AuthError::Truncated)
            ),
            "cut at {cut}"
        );
        let mut cursor = io::Cursor::new(hello[..cut].to_vec());
        let result = read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES);
        assert!(
            matches!(result, Err(AuthError::Truncated)),
            "read cut at {cut}"
        );
    }
    // A body shorter than the fixed header.
    let mut short = Vec::new();
    short.extend_from_slice(&1u16.to_le_bytes());
    short.push(KIND_CHALLENGE);
    assert!(matches!(
        decode_auth_frame(&short, MAX_AUTH_FRAME_BYTES),
        Err(AuthError::Truncated)
    ));
    // Empty nonce is not accepted as a Challenge.
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_CHALLENGE, AUTH_VERSION, &[]),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::Truncated)
    ));
    // A Challenge needs the 4-byte key id plus the 32-byte nonce; a bare
    // nonce (the old version 2 body shape) is truncated.
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_CHALLENGE, AUTH_VERSION, &nonce(3)),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::Truncated)
    ));
    // An AuthHello without the 4-byte key id is truncated as well.
    let mut old_hello = Vec::new();
    old_hello.push(METHOD_PSK);
    old_hello.push(5);
    old_hello.extend_from_slice(b"alice");
    old_hello.extend_from_slice(&nonce(1));
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_HELLO, AUTH_VERSION, &old_hello),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::Truncated)
    ));
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_RESPONSE, AUTH_VERSION, &[0u8; 31]),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::Truncated)
    ));
    // Hello needs the method byte and the name-length byte.
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_HELLO, AUTH_VERSION, &[METHOD_PSK]),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::Truncated)
    ));
    // Password frames with missing fields are truncated.
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, &[]),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::Truncated)
    ));
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(
                KIND_PASSWORD_ACCEPT,
                AUTH_VERSION,
                &[PASSWORD_ACCEPT_OK; 32]
            ),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::Truncated)
    ));
}

#[test]
fn trailing_bytes_are_rejected() {
    let challenge = encode(&AuthFrame::Challenge {
        key_id: PskKeyId(1),
        server_nonce: nonce(5),
    });
    let mut extended = challenge.clone();
    extended.push(0xAA);
    assert!(matches!(
        decode_auth_frame(&extended, MAX_AUTH_FRAME_BYTES),
        Err(AuthError::TrailingBytes { extra: 1 })
    ));
    // Trailing bytes inside the payload (covered by the length prefix).
    let mut payload = 1u32.to_le_bytes().to_vec();
    payload.extend_from_slice(&nonce(5));
    payload.push(0xBB);
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_CHALLENGE, AUTH_VERSION, &payload),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::TrailingBytes { extra: 1 })
    ));
    // Trailing bytes inside a Hello payload after the key id.
    let mut hello_payload_bytes = hello_payload(METHOD_PSK, b"alice", &nonce(3));
    hello_payload_bytes.push(0xCC);
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_HELLO, AUTH_VERSION, &hello_payload_bytes),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::TrailingBytes { extra: 1 })
    ));
    let mut accept_payload = vec![0x55u8; 33];
    accept_payload[32] = 0x01;
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_ACCEPT, AUTH_VERSION, &accept_payload),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::TrailingBytes { extra: 1 })
    ));
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_REJECT, AUTH_VERSION, &[1, 0]),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::TrailingBytes { extra: 1 })
    ));
    // Trailing bytes after a PasswordAccept payload.
    let mut accept = vec![PASSWORD_ACCEPT_OK];
    accept.extend_from_slice(&nonce(4));
    accept.push(0xDD);
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_PASSWORD_ACCEPT, AUTH_VERSION, &accept),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::TrailingBytes { extra: 1 })
    ));
    // Bytes after the declared frame boundary are rejected even for a
    // PasswordResponse.
    let mut password_frame = encode(&AuthFrame::PasswordResponse {
        password: Zeroizing::new(b"long enough".to_vec()),
    });
    password_frame.push(0xEE);
    assert!(matches!(
        decode_auth_frame(&password_frame, MAX_AUTH_FRAME_BYTES),
        Err(AuthError::TrailingBytes { extra: 1 })
    ));
}

#[test]
fn oversized_frames_are_rejected_before_reading_the_body() {
    // Declares 600 body bytes (602 total) with no body present at all.
    let mut declared = Vec::new();
    declared.extend_from_slice(&600u16.to_le_bytes());
    assert!(matches!(
        decode_auth_frame(&declared, MAX_AUTH_FRAME_BYTES),
        Err(AuthError::FrameTooLarge {
            len: 602,
            limit: 512
        })
    ));
    let mut cursor = io::Cursor::new(declared);
    assert!(matches!(
        read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES),
        Err(AuthError::FrameTooLarge {
            len: 602,
            limit: 512
        })
    ));

    // Exactly at the configured cap: a 64-byte name Hello is 106 bytes
    // (2 prefix + 2 kind/version + 1 method + 1 name_len + 64 + 32 + 4).
    let long_name = "a".repeat(MAX_USERNAME_LEN);
    let hello = encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: long_name.clone(),
        client_nonce: nonce(2),
        key_id: PskKeyId::CURRENT,
    });
    assert_eq!(hello.len(), MIN_AUTH_FRAME_BYTES);
    assert_eq!(MIN_AUTH_FRAME_BYTES, 106);
    assert!(decode_auth_frame(&hello, MIN_AUTH_FRAME_BYTES).is_ok());
    assert!(matches!(
        decode_auth_frame(&hello, MIN_AUTH_FRAME_BYTES - 1),
        Err(AuthError::FrameTooLarge { len, limit })
            if len == MIN_AUTH_FRAME_BYTES && limit == MIN_AUTH_FRAME_BYTES - 1
    ));
    // A 65-byte name no longer fits the minimum cap.
    let too_long_name = "a".repeat(MAX_USERNAME_LEN + 1);
    let hello = encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: too_long_name,
        client_nonce: nonce(2),
        key_id: PskKeyId::CURRENT,
    });
    assert_eq!(hello.len(), MIN_AUTH_FRAME_BYTES + 1);
    assert!(matches!(
        decode_auth_frame(&hello, MIN_AUTH_FRAME_BYTES),
        Err(AuthError::FrameTooLarge { len, limit })
            if len == MIN_AUTH_FRAME_BYTES + 1 && limit == MIN_AUTH_FRAME_BYTES
    ));
}

#[test]
fn versions_kinds_and_fixed_fields_are_strict() {
    // Version 1 (the pre-method protocol), version 2 (the pre-key-id
    // protocol), and any other version are rejected for every frame kind.
    for kind in [
        KIND_HELLO,
        KIND_CHALLENGE,
        KIND_RESPONSE,
        KIND_ACCEPT,
        KIND_REJECT,
        KIND_PASSWORD_RESPONSE,
        KIND_PASSWORD_ACCEPT,
    ] {
        for old in [1u8, 2] {
            assert!(matches!(
                decode_auth_frame(&raw_frame(kind, old, &nonce(1)), MAX_AUTH_FRAME_BYTES),
                Err(AuthError::UnsupportedVersion { found }) if found == old
            ));
        }
    }
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_CHALLENGE, 4, &nonce(1)),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::UnsupportedVersion { found: 4 })
    ));
    assert!(matches!(
        decode_auth_frame(&raw_frame(99, AUTH_VERSION, &[]), MAX_AUTH_FRAME_BYTES),
        Err(AuthError::InvalidKind { kind: 99 })
    ));
    // Challenge with a zero nonce is rejected even with a valid key id.
    let mut zero_challenge = 1u32.to_le_bytes().to_vec();
    zero_challenge.extend_from_slice(&[0u8; 32]);
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_CHALLENGE, AUTH_VERSION, &zero_challenge),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::InvalidNonce)
    ));
    let mut zero_hello = hello_payload(METHOD_PSK, b"alice", &[0u8; 32]);
    zero_hello[1] = 5;
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_HELLO, AUTH_VERSION, &zero_hello),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::InvalidNonce)
    ));
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_REJECT, AUTH_VERSION, &[2]),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::MalformedFrame)
    ));
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_REJECT, AUTH_VERSION, &[]),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::Truncated)
    ));
    // A client/server frame with the wrong direction kind decodes fine but
    // is rejected by the state machine (see handshake tests below).
    assert!(decode_auth_frame(
        &raw_frame(
            KIND_HELLO,
            AUTH_VERSION,
            &hello_payload(METHOD_PSK, b"a", &nonce(4))
        ),
        MAX_AUTH_FRAME_BYTES
    )
    .is_ok());
}
