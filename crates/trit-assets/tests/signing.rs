mod common;

use trit_assets::signing::{
    sign_bundle, sign_bundle_bytes, sign_bundle_bytes_with_key_id, validate_signing_key,
    verify_signed_bundle, verify_signed_cook_bundle, SignedBundle, SigningError,
    BUNDLE_SIGNATURE_ALGORITHM, MAX_SIGNED_BUNDLE_BYTES, MAX_SIGNED_PAYLOAD_BYTES,
    MAX_SIGNING_KEY_BYTES, MIN_SIGNING_KEY_BYTES, SIGNED_BUNDLE_MAGIC,
};
use trit_cook::{CookBundle, CookCache, CookError};

const KEY: &[u8] = b"0123456789abcdef";
const OTHER_KEY: &[u8] = b"fedcba9876543210";

fn sample_bundle(label: &str) -> CookBundle {
    let temp = common::TempDir::new(label);
    let cache = CookCache::open(temp.join("cache")).expect("open cache");
    let a = common::guid(0x51);
    let b = common::guid(0x52);
    let entry_a = common::make_entry(&cache, a, vec![b], &[("text", b"alpha")]);
    let entry_b = common::make_entry(&cache, b, Vec::new(), &[("text", b"beta")]);
    let manifest = common::manifest_with(vec![entry_a, entry_b]);
    manifest.bundle(&[a]).expect("bundle")
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn header_with(key_id_line: &str, mac: &str, payload_len: usize, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(format!("{SIGNED_BUNDLE_MAGIC}\n").as_bytes());
    if !key_id_line.is_empty() {
        out.extend_from_slice(key_id_line.as_bytes());
        out.push(b'\n');
    }
    out.extend_from_slice(
        format!("algorithm {BUNDLE_SIGNATURE_ALGORITHM}\nmac {mac}\npayload_len {payload_len}\n")
            .as_bytes(),
    );
    out.extend_from_slice(payload);
    out
}

#[test]
fn sign_and_verify_roundtrip_without_key_id() {
    let payload = b"hello signed bundle payload \x00\xff unicode \xe2\x9c\x93";
    let signed = sign_bundle_bytes(KEY, payload).expect("sign");
    assert_eq!(signed.key_id(), None);
    assert_eq!(signed.algorithm(), "hmac-sha256");
    assert_eq!(signed.mac().len(), 32);
    assert_eq!(signed.payload(), payload);
    assert_eq!(signed.payload_len(), payload.len());
    assert!(!signed.is_empty());

    let bytes = signed.to_bytes();
    let text = std::str::from_utf8(&bytes[..bytes.len() - payload.len()]).expect("header utf8");
    assert!(text.starts_with("TRITCB-SIGNED 1\nalgorithm hmac-sha256\nmac "));
    assert!(text.ends_with(&format!("payload_len {}\n", payload.len())));
    assert!(!text.contains("key_id"));
    assert!(bytes.ends_with(payload));

    let parsed = SignedBundle::from_bytes(&bytes).expect("parse");
    assert_eq!(parsed, signed);
    parsed.verify_mac(KEY).expect("verify parsed mac");

    let verified = verify_signed_bundle(&bytes, KEY, None).expect("verify");
    assert_eq!(verified, payload);
    assert_eq!(signed.clone().into_payload(), payload);
    assert_eq!(signed.mac_hex(), hex(signed.mac()));

    // No key id in the container never matches a required key id.
    assert_eq!(
        verify_signed_bundle(&bytes, KEY, Some("prod")),
        Err(SigningError::KeyIdMismatch {
            expected: "prod".to_string(),
            actual: None,
        })
    );
}

#[test]
fn sign_and_verify_with_key_id_is_deterministic() {
    let payload = b"deterministic payload".to_vec();
    let first = sign_bundle_bytes_with_key_id(KEY, Some("prod-2026.key_a"), &payload)
        .expect("sign with key id");
    let second =
        sign_bundle_bytes_with_key_id(KEY, Some("prod-2026.key_a"), &payload).expect("sign again");
    assert_eq!(first, second);
    assert_eq!(first.to_bytes(), second.to_bytes());
    assert_eq!(first.key_id(), Some("prod-2026.key_a"));
    let bytes = first.to_bytes();
    let header = std::str::from_utf8(&bytes[..bytes.len() - payload.len()]).expect("utf8");
    assert!(header.starts_with("TRITCB-SIGNED 1\nkey_id prod-2026.key_a\nalgorithm hmac-sha256\n"));
    assert_eq!(
        verify_signed_bundle(&bytes, KEY, Some("prod-2026.key_a")).expect("verify"),
        payload
    );
    // An omitted expected key id accepts any recorded key id.
    assert_eq!(
        verify_signed_bundle(&bytes, KEY, None).expect("verify"),
        payload
    );
    assert_eq!(
        verify_signed_bundle(&bytes, KEY, Some("prod-2026.key_b")),
        Err(SigningError::KeyIdMismatch {
            expected: "prod-2026.key_b".to_string(),
            actual: Some("prod-2026.key_a".to_string()),
        })
    );

    // Empty payload is allowed; the canonical container ends with the
    // payload_len line.
    let empty = sign_bundle_bytes_with_key_id(KEY, None, b"").expect("sign empty");
    assert!(empty.is_empty());
    assert_eq!(empty.payload_len(), 0);
    let empty_bytes = empty.to_bytes();
    assert!(empty_bytes.ends_with(b"payload_len 0\n"));
    assert_eq!(
        verify_signed_bundle(&empty_bytes, KEY, None).expect("verify empty"),
        b""
    );
    assert_eq!(
        SignedBundle::from_bytes(&empty_bytes).expect("parse empty"),
        empty
    );
}

#[test]
fn known_hmac_sha256_vector_matches_standard_construction() {
    // Reference tag computed independently with OpenSSL/Node HMAC-SHA256 over
    // the documented authenticated message:
    // "TRITCB-SIGNED 1\nalgorithm hmac-sha256\npayload_len 5\nhello".
    let signed = sign_bundle_bytes(KEY, b"hello").expect("sign");
    assert_eq!(
        signed.mac_hex(),
        "8a00bc6bb5a22e8561bd6c434476a830fbc738e79624e15e411c9d5cefa8f23a"
    );
    let bytes = signed.to_bytes();
    assert!(std::str::from_utf8(&bytes)
        .expect("utf8")
        .contains("mac 8a00bc6bb5a22e8561bd6c434476a830fbc738e79624e15e411c9d5cefa8f23a\n"));
    assert_eq!(
        verify_signed_bundle(&bytes, KEY, None).expect("verify"),
        b"hello"
    );
}

#[test]
fn tampering_payload_mac_key_id_or_algorithm_is_rejected() {
    let signed =
        sign_bundle_bytes_with_key_id(KEY, Some("key-one"), b"original payload").expect("sign");
    let bytes = signed.to_bytes();

    // Flip one payload byte.
    let mut tampered_payload = bytes.clone();
    let last = tampered_payload.len() - 1;
    tampered_payload[last] ^= 0x01;
    assert_eq!(
        verify_signed_bundle(&tampered_payload, KEY, None),
        Err(SigningError::MacMismatch)
    );

    // Flip one hex digit of the MAC (still valid lowercase hex).
    let mut tampered_mac = bytes.clone();
    let text = std::str::from_utf8(&bytes).expect("utf8");
    let mac_pos = text.find("\nmac ").expect("mac line") + 5;
    let original_digit = bytes[mac_pos];
    let replacement = if original_digit == b'0' { b'1' } else { b'0' };
    tampered_mac[mac_pos] = replacement;
    assert_eq!(
        verify_signed_bundle(&tampered_mac, KEY, None),
        Err(SigningError::MacMismatch)
    );

    // Rename the key id (same length, valid token): the header is
    // authenticated, so the MAC no longer matches.
    let mut tampered_key_id = bytes.clone();
    let key_pos = text.find("key-one").expect("key id") + 4;
    tampered_key_id[key_pos] = if bytes[key_pos] == b'o' { b'p' } else { b'o' };
    assert_eq!(
        verify_signed_bundle(&tampered_key_id, KEY, None),
        Err(SigningError::MacMismatch)
    );

    // Wrong key.
    assert_eq!(
        verify_signed_bundle(&bytes, OTHER_KEY, None),
        Err(SigningError::MacMismatch)
    );

    // Unsupported algorithm line (header parse error, not a MAC mismatch).
    let bytes_text = String::from_utf8(bytes.clone()).expect("utf8");
    let bad_algo = bytes_text.replace("algorithm hmac-sha256", "algorithm hmac-sha512");
    assert_eq!(
        verify_signed_bundle(bad_algo.as_bytes(), KEY, None),
        Err(SigningError::UnsupportedAlgorithm(
            "hmac-sha512".to_string()
        ))
    );

    // Bad magic / version line.
    let bad_magic = bytes_text.replace("TRITCB-SIGNED 1", "TRITCB-SIGNED 2");
    assert!(matches!(
        verify_signed_bundle(bad_magic.as_bytes(), KEY, None),
        Err(SigningError::InvalidFormat(_))
    ));

    // Structural parse alone does not authenticate: a tampered payload still
    // parses, and only verify_mac catches it.
    let parsed = SignedBundle::from_bytes(&tampered_payload).expect("structure still valid");
    assert_eq!(parsed.verify_mac(KEY), Err(SigningError::MacMismatch));
}

#[test]
fn key_length_limits_are_enforced() {
    assert_eq!(
        validate_signing_key(b""),
        Err(SigningError::InvalidKey {
            length: 0,
            min: MIN_SIGNING_KEY_BYTES,
            max: MAX_SIGNING_KEY_BYTES,
        })
    );
    assert!(validate_signing_key(&[b'k'; MIN_SIGNING_KEY_BYTES - 1]).is_err());
    assert!(validate_signing_key(&[b'k'; MIN_SIGNING_KEY_BYTES]).is_ok());
    assert!(validate_signing_key(&[b'k'; MAX_SIGNING_KEY_BYTES]).is_ok());
    assert!(validate_signing_key(&[b'k'; MAX_SIGNING_KEY_BYTES + 1]).is_err());

    let short_key = vec![b'k'; 8];
    assert!(matches!(
        sign_bundle_bytes(&short_key, b"data"),
        Err(SigningError::InvalidKey { length: 8, .. })
    ));
    assert!(matches!(
        verify_signed_bundle(&[], &[], None),
        Err(SigningError::InvalidKey { length: 0, .. })
    ));
    let long_key = vec![b'k'; MAX_SIGNING_KEY_BYTES + 1];
    assert!(matches!(
        sign_bundle_bytes(&long_key, b"data"),
        Err(SigningError::InvalidKey { .. })
    ));

    // Boundary keys sign and verify.
    for size in [MIN_SIGNING_KEY_BYTES, 17, 64, MAX_SIGNING_KEY_BYTES] {
        let key = vec![b'k'; size];
        let signed = sign_bundle_bytes(&key, b"boundary").expect("sign boundary");
        let bytes = signed.to_bytes();
        assert_eq!(
            verify_signed_bundle(&bytes, &key, None).expect("verify boundary"),
            b"boundary"
        );
    }
}

#[test]
fn key_id_token_rules_are_enforced() {
    let long_valid = "a".repeat(64);
    let too_long = "a".repeat(65);
    for valid in ["a", "0", "a.b_c-d", long_valid.as_str()] {
        let signed = sign_bundle_bytes_with_key_id(KEY, Some(valid), b"x").expect("valid key id");
        assert_eq!(signed.key_id(), Some(valid));
    }
    for invalid in [
        "",
        "Upper",
        "bad space",
        "bad/slash",
        "bad:colon",
        "caf\u{e9}",
        too_long.as_str(),
    ] {
        assert_eq!(
            sign_bundle_bytes_with_key_id(KEY, Some(invalid), b"x"),
            Err(SigningError::InvalidKeyId {
                key_id: invalid.to_string()
            }),
            "key id {invalid:?} must be rejected"
        );
        assert_eq!(
            verify_signed_bundle(&[], KEY, Some(invalid)),
            Err(SigningError::InvalidKeyId {
                key_id: invalid.to_string()
            }),
            "expected key id {invalid:?} must be rejected"
        );
    }

    // A container carrying an invalid key id line is rejected at parse time,
    // even if its MAC would otherwise be valid.
    let signed = sign_bundle_bytes(KEY, b"x").expect("sign");
    let good_mac = signed.mac_hex();
    let too_long_line = format!("key_id {too_long}");
    for bad_line in [
        "key_id ",
        "key_id Upper",
        "key_id bad id",
        "key_id caf\u{e9}",
        too_long_line.as_str(),
    ] {
        let raw = header_with(bad_line, &good_mac, 1, b"x");
        assert!(
            matches!(
                SignedBundle::from_bytes(&raw),
                Err(SigningError::InvalidKeyId { .. })
            ),
            "line {bad_line:?} must be rejected"
        );
    }
    // Absent key id line is fine.
    let raw = header_with("", &good_mac, 1, b"x");
    assert!(SignedBundle::from_bytes(&raw).is_ok());
}

#[test]
fn malformed_containers_are_rejected() {
    let signed = sign_bundle_bytes_with_key_id(KEY, Some("kid"), b"payload data").expect("sign");
    let bytes = signed.to_bytes();

    // Truncation at every point before the header is complete.
    let payload_start = bytes.len() - signed.payload().len();
    for cut in 0..payload_start {
        assert!(
            matches!(
                SignedBundle::from_bytes(&bytes[..cut]),
                Err(SigningError::InvalidFormat(_)) | Err(SigningError::UnsupportedAlgorithm(_))
            ),
            "truncated header ({cut} bytes) must be rejected"
        );
    }
    // Truncated payload.
    for cut in payload_start..bytes.len() {
        assert!(
            matches!(
                SignedBundle::from_bytes(&bytes[..cut]),
                Err(SigningError::InvalidFormat(_))
            ),
            "truncated payload ({cut} bytes) must be rejected"
        );
    }
    // Trailing bytes after the payload.
    let mut trailing = bytes.clone();
    trailing.push(b'!');
    assert!(matches!(
        SignedBundle::from_bytes(&trailing),
        Err(SigningError::InvalidFormat(_))
    ));

    let mac = signed.mac_hex();
    // Non-canonical payload_len values.
    for len_text in ["04", "+4", "4 ", "-4", "0x4", "4.0", ""] {
        let mut raw = Vec::new();
        raw.extend_from_slice(
            format!("TRITCB-SIGNED 1\nkey_id kid\nalgorithm hmac-sha256\nmac {mac}\npayload_len {len_text}\n").as_bytes(),
        );
        raw.extend_from_slice(signed.payload());
        assert!(
            matches!(
                SignedBundle::from_bytes(&raw),
                Err(SigningError::InvalidFormat(_))
            ),
            "payload_len {len_text:?} must be rejected"
        );
    }
    // Declared payload length mismatch (shorter => trailing, longer => truncated).
    let shorter = header_with("key_id kid", &mac, 3, signed.payload());
    assert!(matches!(
        SignedBundle::from_bytes(&shorter),
        Err(SigningError::InvalidFormat(_))
    ));
    let longer = header_with("key_id kid", &mac, 100, signed.payload());
    assert!(matches!(
        SignedBundle::from_bytes(&longer),
        Err(SigningError::InvalidFormat(_))
    ));
    // MAC encoding errors.
    for bad_mac in [
        "abc".to_string(),
        mac[..63].to_string(),
        format!("{mac}0"),
        mac.to_uppercase(),
        "z".repeat(64),
    ] {
        let raw = header_with(
            "key_id kid",
            &bad_mac,
            signed.payload().len(),
            signed.payload(),
        );
        assert!(
            matches!(
                SignedBundle::from_bytes(&raw),
                Err(SigningError::InvalidFormat(_))
            ),
            "mac {bad_mac:?} must be rejected"
        );
    }
    // CRLF header, non-UTF-8 header, wrong field order, unknown field.
    let crlf = String::from_utf8(bytes.clone())
        .expect("utf8")
        .replace('\n', "\r\n");
    assert!(matches!(
        SignedBundle::from_bytes(crlf.as_bytes()),
        Err(SigningError::InvalidFormat(_))
    ));
    let mut non_utf8 = bytes.clone();
    non_utf8[0] = 0xff;
    assert!(matches!(
        SignedBundle::from_bytes(&non_utf8),
        Err(SigningError::InvalidFormat(_))
    ));
    let swapped = format!(
        "TRITCB-SIGNED 1\nalgorithm hmac-sha256\nkey_id kid\nmac {mac}\npayload_len {}\n",
        signed.payload().len()
    );
    let mut swapped = swapped.into_bytes();
    swapped.extend_from_slice(signed.payload());
    assert!(matches!(
        SignedBundle::from_bytes(&swapped),
        Err(SigningError::InvalidFormat(_))
    ));
    let unknown = format!(
        "TRITCB-SIGNED 1\nkey_id kid\nnonce 1\nalgorithm hmac-sha256\nmac {mac}\npayload_len {}\n",
        signed.payload().len()
    );
    let mut unknown = unknown.into_bytes();
    unknown.extend_from_slice(signed.payload());
    assert!(matches!(
        SignedBundle::from_bytes(&unknown),
        Err(SigningError::InvalidFormat(_))
    ));

    // Declared payload larger than MAX_SIGNED_PAYLOAD_BYTES is a size error.
    let overlong = header_with("key_id kid", &mac, MAX_SIGNED_PAYLOAD_BYTES + 1, &[]);
    assert_eq!(
        SignedBundle::from_bytes(&overlong),
        Err(SigningError::TooLarge {
            limit: MAX_SIGNED_PAYLOAD_BYTES
        })
    );
    // Whole input larger than MAX_SIGNED_BUNDLE_BYTES is rejected up front.
    let oversized = vec![0u8; MAX_SIGNED_BUNDLE_BYTES + 1];
    assert_eq!(
        SignedBundle::from_bytes(&oversized),
        Err(SigningError::TooLarge {
            limit: MAX_SIGNED_BUNDLE_BYTES
        })
    );
}

#[test]
fn sign_bundle_and_verify_signed_cook_bundle_roundtrip() {
    let bundle = sample_bundle("sign-bundle");
    let signed = sign_bundle(&bundle, KEY, Some("bundle.key")).expect("sign bundle");
    assert_eq!(signed.key_id(), Some("bundle.key"));
    let compressed = bundle.to_compressed_bytes().expect("compress");
    assert_eq!(signed.payload(), compressed.as_slice());
    let bytes = signed.to_bytes();

    let payload = verify_signed_bundle(&bytes, KEY, Some("bundle.key")).expect("verify");
    assert_eq!(payload, compressed);
    let parsed = CookBundle::from_compressed_bytes(&payload).expect("decompress bundle");
    assert_eq!(parsed, bundle);

    let parsed = verify_signed_cook_bundle(&bytes, KEY, Some("bundle.key")).expect("verify bundle");
    assert_eq!(parsed, bundle);

    assert_eq!(
        verify_signed_bundle(&bytes, OTHER_KEY, Some("bundle.key")),
        Err(SigningError::MacMismatch)
    );
    assert_eq!(
        verify_signed_bundle(&bytes, KEY, Some("other.key")),
        Err(SigningError::KeyIdMismatch {
            expected: "other.key".to_string(),
            actual: Some("bundle.key".to_string()),
        })
    );
    assert!(matches!(
        sign_bundle(&bundle, b"short", None),
        Err(SigningError::InvalidKey { .. })
    ));

    // A validly signed payload that is not a compressed bundle fails at the
    // bundle decoding step, not at the MAC check.
    let junk = sign_bundle_bytes(KEY, b"not a TRITCBZ1 container").expect("sign junk");
    let junk_bytes = junk.to_bytes();
    assert_eq!(
        verify_signed_bundle(&junk_bytes, KEY, None).expect("mac ok"),
        b"not a TRITCBZ1 container"
    );
    assert!(matches!(
        verify_signed_cook_bundle(&junk_bytes, KEY, None),
        Err(SigningError::Cook(CookError::InvalidBundle { line: 0, .. }))
    ));
    assert!(
        std::error::Error::source(&SigningError::Cook(CookError::InvalidBundle {
            line: 0,
            message: "x".to_string(),
        }))
        .is_some()
    );
}
