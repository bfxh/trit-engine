// Malformed password frame and minimum frame cap tests.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn malformed_password_frames_do_not_panic_server_or_client() {
    // Truncated Hello / PasswordResponse / garbage after the prefix.
    let auth = password_auth(&[("alice", "correct horse battery")]);
    let limiter = test_limiter();
    let garbage: Vec<Vec<u8>> = vec![
        vec![0x00],
        vec![0xFF, 0xFF, 0x01, 0x02, 0x01, 0x01],
        vec![0x02, 0x00, KIND_HELLO, 0x01],
        raw_frame(KIND_HELLO, AUTH_VERSION, &[METHOD_PASSWORD]),
        raw_frame(
            KIND_HELLO,
            AUTH_VERSION,
            &hello_payload(9, b"alice", &nonce(1)),
        ),
        // Declared body longer than the cap.
        vec![0xF0, 0xFF, KIND_HELLO, AUTH_VERSION],
        // Hello followed by a truncated PasswordResponse.
        {
            let mut v = encode(&AuthFrame::Hello {
                method: AuthMethod::Password,
                name: "alice".to_owned(),
                client_nonce: nonce(1),
                key_id: PskKeyId::CURRENT,
            });
            v.extend_from_slice(&[0x10, 0x00, KIND_PASSWORD_RESPONSE, AUTH_VERSION, b'x']);
            v
        },
        // Hello followed by an oversized password field.
        {
            let mut v = encode(&AuthFrame::Hello {
                method: AuthMethod::Password,
                name: "alice".to_owned(),
                client_nonce: nonce(1),
                key_id: PskKeyId::CURRENT,
            });
            v.extend_from_slice(&raw_frame(
                KIND_PASSWORD_RESPONSE,
                AUTH_VERSION,
                &[b'x'; MAX_PASSWORD_BYTES + 1],
            ));
            v
        },
    ];
    for input in garbage {
        let mut stream = MockStream::new(input);
        let result = run_server(&mut stream, &auth, &limiter);
        assert!(result.is_err(), "malformed input must never authenticate");
    }

    // A PasswordAccept with a wrong status or truncated body never yields
    // a connection for the client.
    let creds = PasswordCredentials::new("alice", "correct horse battery").unwrap();
    let bad_accepts: Vec<Vec<u8>> = vec![
        raw_frame(KIND_PASSWORD_ACCEPT, AUTH_VERSION, &[1, 2, 3]),
        {
            let mut payload = vec![2u8];
            payload.extend_from_slice(&nonce(1));
            raw_frame(KIND_PASSWORD_ACCEPT, AUTH_VERSION, &payload)
        },
        vec![0xFF, 0xFF, KIND_PASSWORD_ACCEPT, AUTH_VERSION],
    ];
    for bad in bad_accepts {
        let mut input = encode(&AuthFrame::Challenge {
            key_id: PskKeyId::CURRENT,
            server_nonce: nonce(1),
        });
        input.extend_from_slice(&bad);
        let mut stream = MockStream::new(input);
        assert!(authenticate_client_password(&mut stream, &creds, MAX_AUTH_FRAME_BYTES).is_err());
    }
}

#[test]
fn minimum_frame_cap_fits_psk_hello_and_password_frames() {
    // A 64-byte username PSK Hello exactly fills MIN_AUTH_FRAME_BYTES.
    let name = "u".repeat(MAX_USERNAME_LEN);
    let hello = encode(&AuthFrame::Hello {
        method: AuthMethod::Psk,
        name: name.clone(),
        client_nonce: nonce(1),
        key_id: PskKeyId::CURRENT,
    });
    assert_eq!(hello.len(), MIN_AUTH_FRAME_BYTES);
    // Password frames fit in the default 512-byte cap.
    let max_password = encode(&AuthFrame::PasswordResponse {
        password: Zeroizing::new(vec![b'p'; MAX_PASSWORD_BYTES]),
    });
    assert!(max_password.len() <= MAX_AUTH_FRAME_BYTES);
    assert_eq!(max_password.len(), 2 + 2 + MAX_PASSWORD_BYTES);
    let accept = encode(&AuthFrame::PasswordAccept {
        server_nonce: nonce(2),
    });
    assert_eq!(accept.len(), 2 + 2 + 1 + NONCE_LEN);
    let challenge = encode(&AuthFrame::Challenge {
        key_id: PskKeyId(1),
        server_nonce: nonce(3),
    });
    assert_eq!(challenge.len(), 2 + 2 + KEY_ID_LEN + NONCE_LEN);
}
