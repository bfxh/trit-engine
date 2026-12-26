// Hello method / password field and username rejection tests.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn hello_method_and_password_fields_are_strict() {
    // Unknown method bytes are rejected at decode time.
    for method in [0u8, 3, 200, 255] {
        assert!(
            matches!(
                decode_auth_frame(
                    &raw_frame(
                        KIND_HELLO,
                        AUTH_VERSION,
                        &hello_payload(method, b"alice", &nonce(1))
                    ),
                    MAX_AUTH_FRAME_BYTES
                ),
                Err(AuthError::UnknownMethod { method: found }) if found == method
            ),
            "method {method} must be rejected"
        );
    }
    for (method, expected) in [
        (METHOD_PSK, AuthMethod::Psk),
        (METHOD_PASSWORD, AuthMethod::Password),
    ] {
        let frame = decode_auth_frame(
            &raw_frame(
                KIND_HELLO,
                AUTH_VERSION,
                &hello_payload(method, b"alice", &nonce(1)),
            ),
            MAX_AUTH_FRAME_BYTES,
        )
        .expect("valid hello");
        assert!(matches!(
            frame,
            AuthFrame::Hello { method: decoded, .. } if decoded == expected
        ));
    }

    // PSK hellos may request any key id; the decoded value is preserved.
    let frame = decode_auth_frame(
        &raw_frame(
            KIND_HELLO,
            AUTH_VERSION,
            &hello_payload_with_key_id(METHOD_PSK, b"alice", &nonce(1), PskKeyId(9)),
        ),
        MAX_AUTH_FRAME_BYTES,
    )
    .expect("valid PSK hello with key id");
    assert!(matches!(
        frame,
        AuthFrame::Hello { method: AuthMethod::Psk, key_id, .. } if key_id == PskKeyId(9)
    ));
    // Password hellos must carry the reserved key id 0.
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(
                KIND_HELLO,
                AUTH_VERSION,
                &hello_payload_with_key_id(METHOD_PASSWORD, b"alice", &nonce(1), PskKeyId(9))
            ),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::MalformedFrame)
    ));

    // PasswordResponse: empty / oversized / non-UTF-8 are rejected.
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, &[]),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::Truncated)
    ));
    let too_long = vec![b'a'; MAX_PASSWORD_BYTES + 1];
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, &too_long),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::InvalidPassword)
    ));
    let max_ok = vec![b'a'; MAX_PASSWORD_BYTES];
    assert!(decode_auth_frame(
        &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, &max_ok),
        MAX_AUTH_FRAME_BYTES
    )
    .is_ok());
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, &[0xFF, 0xFE]),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::InvalidPassword)
    ));
    // UTF-8 with spaces and multi-byte characters is accepted.
    let unicode = "p\u{e4}ss w\u{f6}rd".as_bytes();
    assert!(decode_auth_frame(
        &raw_frame(KIND_PASSWORD_RESPONSE, AUTH_VERSION, unicode),
        MAX_AUTH_FRAME_BYTES
    )
    .is_ok());

    // PasswordAccept: status must be 1 and the nonce non-zero.
    let mut payload = vec![2u8];
    payload.extend_from_slice(&nonce(3));
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_PASSWORD_ACCEPT, AUTH_VERSION, &payload),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::MalformedFrame)
    ));
    let mut payload = vec![PASSWORD_ACCEPT_OK];
    payload.extend_from_slice(&[0u8; 32]);
    assert!(matches!(
        decode_auth_frame(
            &raw_frame(KIND_PASSWORD_ACCEPT, AUTH_VERSION, &payload),
            MAX_AUTH_FRAME_BYTES
        ),
        Err(AuthError::InvalidNonce)
    ));
}

#[test]
fn invalid_usernames_in_hello_are_rejected() {
    let bad: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"bad name".to_vec(),
        b"bad\nname".to_vec(),
        b"tab\tname".to_vec(),
        b"nul\0name".to_vec(),
        "caf\u{e9}".as_bytes().to_vec(),
        b"\xff\xfe".to_vec(),
        vec![b'a'; MAX_USERNAME_LEN + 1],
    ];
    for name in bad {
        let payload = hello_payload(METHOD_PSK, &name, &nonce(1));
        let frame = raw_frame(KIND_HELLO, AUTH_VERSION, &payload);
        assert!(
            matches!(
                decode_auth_frame(&frame, MAX_AUTH_FRAME_BYTES),
                Err(AuthError::InvalidName)
            ),
            "name {name:?} must be rejected"
        );
    }
    let long = "a".repeat(MAX_USERNAME_LEN);
    for method in [METHOD_PSK, METHOD_PASSWORD] {
        let hello = encode(&AuthFrame::Hello {
            method: if method == METHOD_PSK {
                AuthMethod::Psk
            } else {
                AuthMethod::Password
            },
            name: long.clone(),
            client_nonce: nonce(1),
            key_id: PskKeyId::CURRENT,
        });
        assert!(decode_auth_frame(&hello, MAX_AUTH_FRAME_BYTES).is_ok());
    }
}
