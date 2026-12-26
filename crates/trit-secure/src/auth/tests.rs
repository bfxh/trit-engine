//! `tests` for `auth.rs`, split out in round 106: same tests,
//! same module path, the production file stays readable.

use super::*;
use crate::password::{PasswordHasherConfig, PasswordPolicy};
use crate::rate_limit::RateLimitConfig;
use std::net::Ipv4Addr;
use std::time::Duration;

const SECRET_A: [u8; AUTH_SECRET_LEN] = [0x11; AUTH_SECRET_LEN];
const SECRET_B: [u8; AUTH_SECRET_LEN] = [0x22; AUTH_SECRET_LEN];

struct MockStream {
    input: io::Cursor<Vec<u8>>,
    output: Vec<u8>,
}

impl MockStream {
    fn new(input: Vec<u8>) -> Self {
        Self {
            input: io::Cursor::new(input),
            output: Vec::new(),
        }
    }

    fn frames(&self) -> Vec<AuthFrame> {
        let mut cursor = io::Cursor::new(self.output.clone());
        let mut frames = Vec::new();
        while let Some(frame) =
            read_auth_frame(&mut cursor, MAX_AUTH_FRAME_BYTES).expect("output frame parses")
        {
            frames.push(frame);
        }
        frames
    }
}

impl Read for MockStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.input.read(buf)
    }
}

impl Write for MockStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.output.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode(frame: &AuthFrame) -> Vec<u8> {
    encode_auth_frame(frame).to_vec()
}

fn raw_frame(kind: u8, version: u8, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![kind, version];
    body.extend_from_slice(payload);
    let mut out = Vec::new();
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn hello_payload_with_key_id(
    method: u8,
    name: &[u8],
    nonce: &[u8; NONCE_LEN],
    key_id: PskKeyId,
) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.push(method);
    payload.push(name.len() as u8);
    payload.extend_from_slice(name);
    payload.extend_from_slice(nonce);
    payload.extend_from_slice(&key_id.0.to_le_bytes());
    payload
}

fn hello_payload(method: u8, name: &[u8], nonce: &[u8; NONCE_LEN]) -> Vec<u8> {
    hello_payload_with_key_id(method, name, nonce, PskKeyId::CURRENT)
}

fn nonce(seed: u8) -> [u8; NONCE_LEN] {
    [seed; NONCE_LEN]
}

fn test_peer() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

fn test_limiter() -> Mutex<RateLimiter> {
    Mutex::new(RateLimiter::new(RateLimitConfig::default()).expect("default rate limit config"))
}

fn test_limiter_high() -> Mutex<RateLimiter> {
    let config = RateLimitConfig {
        max_failures: 100_000,
        ..RateLimitConfig::default()
    };
    Mutex::new(RateLimiter::new(config).expect("high rate limit config"))
}

fn psk_auth(entries: &[(&str, [u8; AUTH_SECRET_LEN])]) -> ServerAuth {
    let mut store = AuthStore::new();
    for (name, secret) in entries {
        store.insert(name, *secret).expect("insert user");
    }
    ServerAuth::psk(store)
}

fn test_password_policy() -> PasswordPolicy {
    PasswordPolicy {
        min_bytes: 8,
        max_bytes: 128,
        hasher: PasswordHasherConfig::new(8, 1, 1),
    }
}

fn password_auth(entries: &[(&str, &str)]) -> ServerAuth {
    let mut store = PasswordStore::with_policy(test_password_policy()).expect("store");
    for (name, password) in entries {
        store.set_password(name, password).expect("set password");
    }
    ServerAuth::password(store)
}

fn run_server(
    stream: &mut MockStream,
    auth: &ServerAuth,
    limiter: &Mutex<RateLimiter>,
) -> Result<String, SecureError> {
    authenticate_server(stream, auth, MAX_AUTH_FRAME_BYTES, limiter, test_peer())
}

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
