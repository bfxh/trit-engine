mod common;

use common::{guid, importer_id};
use trit_cook::{
    compress_bundle_bytes, decompress_bundle_bytes, AssetGuid, ContentHash, CookBundle, CookEntry,
    CookError, CookManifest, CookedArtifact, COMPRESSED_BUNDLE_HEADER_BYTES,
    COMPRESSED_BUNDLE_MAGIC, COMPRESSED_BUNDLE_VERSION, MAX_BUNDLE_BYTES,
    MAX_COMPRESSED_BUNDLE_BYTES,
};

fn artifact(label: &str, bytes: &[u8]) -> CookedArtifact {
    CookedArtifact {
        label: label.to_string(),
        hash: ContentHash::of(bytes),
        bytes: bytes.len() as u64,
    }
}

fn entry(guid_byte: u8, deps: &[u8], artifacts: Vec<CookedArtifact>) -> CookEntry {
    let mut dependencies: Vec<AssetGuid> = deps.iter().map(|&d| guid(d)).collect();
    dependencies.sort_unstable();
    dependencies.dedup();
    let mut artifacts = artifacts;
    artifacts.sort_by(|left, right| left.label.cmp(&right.label));
    CookEntry {
        guid: guid(guid_byte),
        source_hash: ContentHash::of(&[guid_byte]),
        importer: importer_id("echo"),
        importer_version: 1,
        settings_digest: ContentHash::of(b"settings"),
        cache_key: ContentHash::of(&[guid_byte, 99]),
        dependencies,
        artifacts,
    }
}

fn sample_manifest(count: u8) -> CookManifest {
    let mut manifest = CookManifest::new();
    manifest
        .insert(entry(1, &[], vec![artifact("a", b"one")]))
        .unwrap();
    for byte in 2..=count {
        manifest
            .insert(entry(
                byte,
                &[byte - 1],
                vec![
                    artifact("a", b"shared repeated artifact payload"),
                    artifact("b", format!("unique-{byte}").as_bytes()),
                ],
            ))
            .unwrap();
    }
    manifest
}

fn sample_bundle() -> CookBundle {
    sample_manifest(4)
        .bundle(&[guid(4), guid(2)])
        .expect("bundle")
}

fn small_bundle() -> CookBundle {
    let mut manifest = CookManifest::new();
    manifest
        .insert(entry(7, &[], vec![artifact("a", b"hello")]))
        .unwrap();
    manifest.bundle(&[guid(7)]).expect("bundle")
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

fn unhex(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    assert!(bytes.len().is_multiple_of(2), "hex length");
    let nibble = |b: u8| -> u8 {
        match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            other => panic!("bad hex digit {other}"),
        }
    };
    (0..bytes.len() / 2)
        .map(|i| (nibble(bytes[i * 2]) << 4) | nibble(bytes[i * 2 + 1]))
        .collect()
}

fn container(uncompressed_len: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&COMPRESSED_BUNDLE_MAGIC);
    out.extend_from_slice(&COMPRESSED_BUNDLE_VERSION.to_le_bytes());
    out.extend_from_slice(&uncompressed_len.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn compressed_roundtrip_is_deterministic_and_smaller_for_repetitive_bundle() {
    let bundle = sample_bundle();
    let text = bundle.to_text();
    let first = bundle.to_compressed_bytes().expect("compress");
    let second = bundle.to_compressed_bytes().expect("compress again");
    assert_eq!(first, second, "compression must be deterministic");
    assert_eq!(
        first,
        compress_bundle_bytes(text.as_bytes()).expect("compress text")
    );
    assert_eq!(&first[..8], &COMPRESSED_BUNDLE_MAGIC);
    assert_eq!(
        u32::from_le_bytes([first[8], first[9], first[10], first[11]]),
        COMPRESSED_BUNDLE_VERSION
    );
    let declared_uncompressed = u64::from_le_bytes(first[12..20].try_into().unwrap());
    let declared_payload = u64::from_le_bytes(first[20..28].try_into().unwrap());
    assert_eq!(declared_uncompressed as usize, text.len());
    assert_eq!(
        declared_payload as usize,
        first.len() - COMPRESSED_BUNDLE_HEADER_BYTES
    );

    let restored = CookBundle::from_compressed_bytes(&first).expect("decompress");
    assert_eq!(restored, bundle);
    assert_eq!(restored.to_text(), text);
    assert_eq!(restored.entries(), bundle.entries());
    assert_eq!(restored.artifacts(), bundle.artifacts());
    assert_eq!(restored.total_bytes(), bundle.total_bytes());

    // A larger bundle with many similar entries compresses well below its text.
    let repetitive = sample_manifest(24).bundle(&[guid(24)]).expect("bundle");
    let repetitive_text = repetitive.to_text();
    let compressed = repetitive.to_compressed_bytes().expect("compress");
    assert!(
        compressed.len() < repetitive_text.len(),
        "compressed {} bytes should be smaller than text {} bytes",
        compressed.len(),
        repetitive_text.len()
    );
    assert_eq!(
        CookBundle::from_compressed_bytes(&compressed).expect("roundtrip"),
        repetitive
    );
}

#[test]
fn small_bundle_compresses_below_text_size_and_matches_fixed_vector() {
    let bundle = small_bundle();
    let text = bundle.to_text();
    let compressed = bundle.to_compressed_bytes().expect("compress");
    assert!(
        compressed.len() < text.len(),
        "compressed {} bytes should be smaller than text {} bytes",
        compressed.len(),
        text.len()
    );
    assert_eq!(
        CookBundle::from_compressed_bytes(&compressed).expect("roundtrip"),
        bundle
    );
    // Fixed golden vector: pins the deterministic container bytes for this
    // exact bundle so a codec or format change cannot go unnoticed.
    let golden = concat!(
        "5452495443425a31010000002701000000000000e10000000000000000747269742d636f6f",
        "006b2d62756e646c650020310a61737365741820303701f001902064320032386362363930",
        "640031613863616637380039313262373034650034613130636520652063686f20310600",
        "343900376561326338363500396261663632623002662600343235323531003730203038",
        "3830390034353363636162310062653935616130372033333035356100346400660a61",
        "7274696661066393f093e061206533650031656664353432381033643934680038313300",
        "31346235393964330031623320350a626c0c6f6227f027f0746f7461026c0700656e64",
        "0a"
    );
    assert_eq!(hex(&compressed), golden);
    assert_eq!(unhex(golden), compressed);
}

#[test]
fn empty_container_is_fixed_and_single_byte_and_incompressible_roundtrip() {
    // Empty input produces a header-only container (payload length zero).
    let empty = compress_bundle_bytes(b"").expect("compress empty");
    assert_eq!(empty.len(), COMPRESSED_BUNDLE_HEADER_BYTES);
    let mut expected = Vec::new();
    expected.extend_from_slice(b"TRITCBZ1");
    expected.extend_from_slice(&[1, 0, 0, 0]);
    expected.extend_from_slice(&[0u8; 16]);
    assert_eq!(empty, expected);
    assert_eq!(decompress_bundle_bytes(&empty).expect("decompress"), b"");

    // Single byte -> one literal token in one flag byte.
    let single = compress_bundle_bytes(b"x").expect("compress single");
    assert_eq!(&single[28..], &[0x00, b'x']);
    assert_eq!(decompress_bundle_bytes(&single).expect("decompress"), b"x");

    // A one-byte container whose flag byte claims a trailing token is rejected.
    let bad = container(1, &[0x80, b'x']);
    assert!(matches!(
        decompress_bundle_bytes(&bad),
        Err(CookError::InvalidBundle { line: 0, .. })
    ));

    // Deterministic pseudo-random (incompressible) bytes still roundtrip.
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut random = Vec::with_capacity(4096);
    for _ in 0..4096 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        random.push((state >> 24) as u8);
    }
    let compressed = compress_bundle_bytes(&random).expect("compress random");
    assert!(
        compressed.len() > random.len(),
        "random data grows slightly"
    );
    assert!(compressed.len() <= random.len() + random.len().div_ceil(8) + 28);
    assert_eq!(
        decompress_bundle_bytes(&compressed).expect("decompress random"),
        random
    );

    // Highly compressible data shrinks dramatically.
    let repeated = vec![b'a'; 10_000];
    let compressed = compress_bundle_bytes(&repeated).expect("compress repeated");
    assert!(
        compressed.len() < repeated.len() / 4,
        "got {} bytes",
        compressed.len()
    );
    assert_eq!(
        decompress_bundle_bytes(&compressed).expect("decompress repeated"),
        repeated
    );

    // A medium all-zero payload roundtrips through the limit-checked path.
    let zeros = vec![0u8; 1024 * 1024];
    let compressed = compress_bundle_bytes(&zeros).expect("compress zeros");
    assert!(
        compressed.len() < zeros.len() / 4,
        "got {} bytes",
        compressed.len()
    );
    assert_eq!(
        decompress_bundle_bytes(&compressed).expect("decompress zeros"),
        zeros
    );
}

#[test]
fn decompress_rejects_bad_magic_version_truncation_and_trailing() {
    let compressed = small_bundle().to_compressed_bytes().expect("compress");

    // Bad magic.
    let mut bad_magic = compressed.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        decompress_bundle_bytes(&bad_magic),
        Err(CookError::InvalidBundle { line: 0, .. })
    ));

    // Unsupported version.
    let mut bad_version = compressed.clone();
    bad_version[8..12].copy_from_slice(&2u32.to_le_bytes());
    assert!(matches!(
        decompress_bundle_bytes(&bad_version),
        Err(CookError::InvalidBundle { line: 0, .. })
    ));

    // Truncated header at every length below the header size.
    for length in 0..COMPRESSED_BUNDLE_HEADER_BYTES {
        assert!(
            matches!(
                decompress_bundle_bytes(&compressed[..length]),
                Err(CookError::InvalidBundle { line: 0, .. })
            ),
            "truncated header of {length} bytes must be rejected"
        );
    }

    // Truncated payload by one byte.
    assert!(matches!(
        decompress_bundle_bytes(&compressed[..compressed.len() - 1]),
        Err(CookError::InvalidBundle { line: 0, .. })
    ));

    // Trailing bytes after a complete container.
    let mut trailing = compressed.clone();
    trailing.push(0);
    assert!(matches!(
        decompress_bundle_bytes(&trailing),
        Err(CookError::InvalidBundle { line: 0, .. })
    ));

    // Declared compressed length smaller than the actual payload.
    let mut shorter = compressed.clone();
    let payload_len = u64::from_le_bytes(shorter[20..28].try_into().unwrap());
    shorter[20..28].copy_from_slice(&(payload_len - 1).to_le_bytes());
    assert!(matches!(
        decompress_bundle_bytes(&shorter),
        Err(CookError::InvalidBundle { line: 0, .. })
    ));

    // Declared compressed length larger than the available bytes.
    let mut longer = compressed.clone();
    longer[20..28].copy_from_slice(&(payload_len + 1).to_le_bytes());
    assert!(matches!(
        decompress_bundle_bytes(&longer),
        Err(CookError::InvalidBundle { line: 0, .. })
    ));
}

#[test]
fn decompress_rejects_overlong_declarations_and_size_limit_violations() {
    // Declared uncompressed length above MAX_BUNDLE_BYTES.
    let overlong = container(MAX_BUNDLE_BYTES as u64 + 1, &[]);
    assert_eq!(
        decompress_bundle_bytes(&overlong),
        Err(CookError::BundleTooLarge {
            limit: MAX_BUNDLE_BYTES
        })
    );
    // Even a huge u64 declaration is rejected without allocating.
    let huge = container(u64::MAX, &[]);
    assert_eq!(
        decompress_bundle_bytes(&huge),
        Err(CookError::BundleTooLarge {
            limit: MAX_BUNDLE_BYTES
        })
    );

    // Input larger than MAX_COMPRESSED_BUNDLE_BYTES is rejected up front.
    let oversized = vec![0u8; MAX_COMPRESSED_BUNDLE_BYTES + 1];
    assert_eq!(
        decompress_bundle_bytes(&oversized),
        Err(CookError::BundleTooLarge {
            limit: MAX_COMPRESSED_BUNDLE_BYTES
        })
    );

    // compress_bundle_bytes enforces MAX_BUNDLE_BYTES on its input.
    let too_big = vec![0u8; MAX_BUNDLE_BYTES + 1];
    assert_eq!(
        compress_bundle_bytes(&too_big),
        Err(CookError::BundleTooLarge {
            limit: MAX_BUNDLE_BYTES
        })
    );

    // Declared payload length that overflows the header arithmetic is rejected.
    let mut overflow = container(0, &[]);
    overflow[20..28].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(matches!(
        decompress_bundle_bytes(&overflow),
        Err(CookError::InvalidBundle { line: 0, .. })
    ));
}

#[test]
fn decompress_rejects_malformed_payloads_without_panicking() {
    let invalid = |payload: &[u8], declared: u64| -> bool {
        matches!(
            decompress_bundle_bytes(&container(declared, payload)),
            Err(CookError::InvalidBundle { line: 0, .. })
        )
    };

    // Match distance before the start of the output (empty output).
    assert!(invalid(&[0x01, 0x00, 0x00], 3));
    // Match token truncated after its flag byte.
    assert!(invalid(&[0x01], 3));
    assert!(invalid(&[0x01, 0x00], 3));
    // Literal token missing its byte.
    assert!(invalid(&[0x00], 1));
    // Output ends before the declared length.
    assert!(invalid(&[0x00, b'a'], 3));
    // Output would exceed the declared length: a literal followed by a match
    // of 3 bytes (token 0x0000 = length 3, distance 1) declared as only 2 bytes.
    assert!(invalid(&[0x02, b'a', 0x00, 0x00], 2));
    // Output would exceed the declared length: extra literal token.
    assert!(invalid(&[0x00, b'a', b'b'], 1));
    // Extra flag byte after the output is already complete.
    assert!(invalid(&[0x00, b'a', 0x00], 1));
    // Set padding bit in the flag byte after a complete literal token.
    assert!(invalid(&[0x80, b'a'], 1));
    // Valid overlapping match: literal 'a' followed by a length-4 distance-1
    // match (token 0x1000) expands to five 'a' bytes.
    let repeated = [0x02, b'a', 0x00, 0x10];
    assert_eq!(
        decompress_bundle_bytes(&container(5, &repeated)).expect("overlap match"),
        b"aaaaa"
    );
    // Overlapping match that would overrun the declared length is rejected.
    assert!(invalid(&repeated, 4));
}

#[test]
fn from_compressed_bytes_validates_decompressed_bundle_text() {
    // Container is well formed, payload is not a bundle.
    let garbage = compress_bundle_bytes(b"not a bundle\n").expect("compress");
    assert!(matches!(
        CookBundle::from_compressed_bytes(&garbage),
        Err(CookError::InvalidBundle { line: 1, .. })
    ));

    // Empty text.
    let empty = compress_bundle_bytes(b"").expect("compress");
    assert!(matches!(
        CookBundle::from_compressed_bytes(&empty),
        Err(CookError::InvalidBundle { line: 1, .. })
    ));

    // Non-UTF-8 text.
    let non_utf8 = compress_bundle_bytes(&[0xff, 0xfe, 0xfd]).expect("compress");
    assert!(matches!(
        CookBundle::from_compressed_bytes(&non_utf8),
        Err(CookError::InvalidBundle { line: 0, .. })
    ));

    // Bundle text with trailing content after `end` is rejected after inflating.
    let text = format!("{}trailing\n", small_bundle().to_text());
    let trailing_text = compress_bundle_bytes(text.as_bytes()).expect("compress");
    assert!(matches!(
        CookBundle::from_compressed_bytes(&trailing_text),
        Err(CookError::InvalidBundle { line, .. }) if line > 0
    ));

    // A tampered container is rejected before any bundle parsing.
    let mut bad = small_bundle().to_compressed_bytes().expect("compress");
    let last = bad.len() - 1;
    bad[last] ^= 0xff;
    assert!(matches!(
        CookBundle::from_compressed_bytes(&bad),
        Err(CookError::InvalidBundle { line: 0, .. })
    ));
}

#[test]
fn compressed_empty_bundle_roundtrips() {
    let empty = CookManifest::new().bundle(&[]).expect("empty bundle");
    assert!(empty.is_empty());
    let compressed = empty.to_compressed_bytes().expect("compress");
    let restored = CookBundle::from_compressed_bytes(&compressed).expect("decompress");
    assert_eq!(restored, empty);
    assert!(restored.is_empty());
    assert_eq!(restored.artifacts(), &[]);
    assert_eq!(restored.total_bytes(), 0);
}
