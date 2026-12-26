// MAC context separation and exact-tag verification tests.
//
// Included by `tests.rs`; kept in the same module so test names do not change.

#[test]
fn mac_context_is_exact_and_domain_separated() {
    let client_nonce = nonce(0x0A);
    let server_nonce = nonce(0x0B);
    let name = "alice";
    let key_id = PskKeyId(7);
    let mut expected_mac = HmacSha256::new_from_slice(&SECRET_A).unwrap();
    expected_mac.update(b"TRIT-AUTH-V3");
    expected_mac.update(&[METHOD_PSK]);
    expected_mac.update(&key_id.0.to_le_bytes());
    expected_mac.update(&(name.len() as u16).to_le_bytes());
    expected_mac.update(name.as_bytes());
    expected_mac.update(&client_nonce);
    expected_mac.update(&server_nonce);
    let expected_bytes = expected_mac.finalize().into_bytes();
    let mut expected = [0u8; 32];
    expected.copy_from_slice(&expected_bytes);
    assert_eq!(
        client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            name,
            &client_nonce,
            &server_nonce
        )
        .unwrap(),
        expected
    );

    let mut expected_server = HmacSha256::new_from_slice(&SECRET_A).unwrap();
    expected_server.update(b"TRIT-AUTH-ACCEPT-V3");
    expected_server.update(&[METHOD_PSK]);
    expected_server.update(&key_id.0.to_le_bytes());
    expected_server.update(&(name.len() as u16).to_le_bytes());
    expected_server.update(name.as_bytes());
    expected_server.update(&client_nonce);
    expected_server.update(&server_nonce);
    let expected_server_bytes = expected_server.finalize().into_bytes();
    let mut expected_server = [0u8; 32];
    expected_server.copy_from_slice(&expected_server_bytes);
    assert_eq!(
        server_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            name,
            &client_nonce,
            &server_nonce
        )
        .unwrap(),
        expected_server
    );

    assert_ne!(expected, expected_server);
    assert_eq!(CLIENT_MAC_DOMAIN, b"TRIT-AUTH-V3");
    assert_eq!(SERVER_MAC_DOMAIN, b"TRIT-AUTH-ACCEPT-V3");

    // Every bound field changes the MAC: key id, method, name, and nonces.
    for (other_key, other_method, other_name) in [
        (PskKeyId(8), AuthMethod::Psk, "alice"),
        (PskKeyId(0), AuthMethod::Psk, "alice"),
        (key_id, AuthMethod::Password, "alice"),
        (key_id, AuthMethod::Psk, "alica"),
    ] {
        let other = client_mac(
            &SECRET_A,
            other_method,
            other_key,
            other_name,
            &client_nonce,
            &server_nonce,
        )
        .unwrap();
        assert_ne!(other, expected);
    }
    assert_ne!(
        client_mac(
            &SECRET_A,
            AuthMethod::Psk,
            key_id,
            name,
            &nonce(0x0C),
            &server_nonce
        )
        .unwrap(),
        expected
    );
}

#[test]
fn mac_verification_accepts_only_the_exact_tag() {
    let client_nonce = nonce(0x31);
    let server_nonce = nonce(0x32);
    let key_id = PskKeyId(3);
    let tag = client_mac(
        &SECRET_A,
        AuthMethod::Psk,
        key_id,
        "alice",
        &client_nonce,
        &server_nonce,
    )
    .unwrap();
    assert!(verify_client_mac(
        &SECRET_A,
        AuthMethod::Psk,
        key_id,
        "alice",
        &client_nonce,
        &server_nonce,
        &tag
    )
    .unwrap());
    assert!(!verify_client_mac(
        &SECRET_B,
        AuthMethod::Psk,
        key_id,
        "alice",
        &client_nonce,
        &server_nonce,
        &tag
    )
    .unwrap());
    // A different key id or method cannot verify the same tag.
    assert!(!verify_client_mac(
        &SECRET_A,
        AuthMethod::Psk,
        PskKeyId(4),
        "alice",
        &client_nonce,
        &server_nonce,
        &tag
    )
    .unwrap());
    assert!(!verify_client_mac(
        &SECRET_A,
        AuthMethod::Password,
        key_id,
        "alice",
        &client_nonce,
        &server_nonce,
        &tag
    )
    .unwrap());
    let mut flipped = tag;
    flipped[31] ^= 0x01;
    assert!(!verify_client_mac(
        &SECRET_A,
        AuthMethod::Psk,
        key_id,
        "alice",
        &client_nonce,
        &server_nonce,
        &flipped
    )
    .unwrap());
    assert!(!verify_client_mac(
        &SECRET_A,
        AuthMethod::Psk,
        key_id,
        "alica",
        &client_nonce,
        &server_nonce,
        &tag
    )
    .unwrap());
    assert!(!verify_client_mac(
        &SECRET_A,
        AuthMethod::Psk,
        key_id,
        "alice",
        &nonce(0x33),
        &server_nonce,
        &tag
    )
    .unwrap());
    assert!(!verify_client_mac(
        &SECRET_A,
        AuthMethod::Psk,
        key_id,
        "alice",
        &client_nonce,
        &nonce(0x33),
        &tag
    )
    .unwrap());

    let server_tag = server_mac(
        &SECRET_A,
        AuthMethod::Psk,
        key_id,
        "alice",
        &client_nonce,
        &server_nonce,
    )
    .unwrap();
    assert!(verify_server_mac(
        &SECRET_A,
        AuthMethod::Psk,
        key_id,
        "alice",
        &client_nonce,
        &server_nonce,
        &server_tag
    )
    .unwrap());
    assert!(!verify_server_mac(
        &SECRET_A,
        AuthMethod::Psk,
        key_id,
        "alice",
        &client_nonce,
        &server_nonce,
        &tag
    )
    .unwrap());
    assert!(!verify_server_mac(
        &SECRET_A,
        AuthMethod::Psk,
        PskKeyId(4),
        "alice",
        &client_nonce,
        &server_nonce,
        &server_tag
    )
    .unwrap());
    let mut bad_server = server_tag;
    bad_server[0] ^= 0x80;
    assert!(!verify_server_mac(
        &SECRET_A,
        AuthMethod::Psk,
        key_id,
        "alice",
        &client_nonce,
        &server_nonce,
        &bad_server
    )
    .unwrap());
    assert!(!verify_server_mac(
        &SECRET_B,
        AuthMethod::Psk,
        key_id,
        "alice",
        &client_nonce,
        &server_nonce,
        &server_tag
    )
    .unwrap());
}
