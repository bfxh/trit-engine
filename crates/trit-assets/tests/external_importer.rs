mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use trit_assets::cli::{run, CliError, CliOutcome};
use trit_assets::external::{
    decode_import_request, decode_import_response, encode_import_request, encode_import_response,
    register_external_importers, ExternalImportRequest, ExternalImportResponse, ExternalImporter,
    ExternalImporterError, EXTERNAL_IMPORTER_MAGIC, EXTERNAL_IMPORTER_VERSION,
    MAX_EXTERNAL_ERROR_MESSAGE_BYTES, MAX_EXTERNAL_REQUEST_BYTES, MAX_EXTERNAL_RESPONSE_BYTES,
};
use trit_assets::{builtin_registry, ProjectAsset, ProjectConfig};
use trit_cook::{
    validate_import_output, Artifact, AssetGuid, CookError, ImportInput, ImportOutput, Importer,
    ImporterId, MAX_ARTIFACTS_PER_ASSET, MAX_ASSET_PATH_BYTES, MAX_SETTINGS,
    MAX_SETTINGS_KEY_BYTES, MAX_SETTING_VALUE_BYTES, MAX_SOURCE_BYTES,
};

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_string()).collect()
}

fn mock_program() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_trit-importer-mock"))
}

fn sample_request() -> ExternalImportRequest {
    let mut settings = BTreeMap::new();
    settings.insert("alpha".to_string(), "one".to_string());
    settings.insert("zeta".to_string(), "two words caf\u{e9}".to_string());
    ExternalImportRequest {
        guid: common::guid(0x77),
        importer: "mock.echo".to_string(),
        path: "textures/h\u{e9}ro.png".to_string(),
        settings,
        source: (0u8..=255).collect(),
    }
}

fn raw_request(
    guid: AssetGuid,
    importer: &[u8],
    path: &[u8],
    settings: &[(&[u8], &[u8])],
    source: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(EXTERNAL_IMPORTER_MAGIC);
    out.extend_from_slice(&EXTERNAL_IMPORTER_VERSION.to_le_bytes());
    out.extend_from_slice(guid.as_bytes());
    out.extend_from_slice(&(importer.len() as u16).to_le_bytes());
    out.extend_from_slice(importer);
    out.extend_from_slice(&(path.len() as u32).to_le_bytes());
    out.extend_from_slice(path);
    out.extend_from_slice(&(settings.len() as u32).to_le_bytes());
    for (key, value) in settings {
        out.extend_from_slice(&(key.len() as u16).to_le_bytes());
        out.extend_from_slice(key);
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(value);
    }
    out.extend_from_slice(&(source.len() as u64).to_le_bytes());
    out.extend_from_slice(source);
    out
}

fn raw_ok(artifacts: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(EXTERNAL_IMPORTER_MAGIC);
    out.extend_from_slice(&EXTERNAL_IMPORTER_VERSION.to_le_bytes());
    out.push(0);
    out.extend_from_slice(&(artifacts.len() as u32).to_le_bytes());
    for (label, bytes) in artifacts {
        out.extend_from_slice(&(label.len() as u16).to_le_bytes());
        out.extend_from_slice(label);
        out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(bytes);
    }
    out
}

fn raw_error(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(EXTERNAL_IMPORTER_MAGIC);
    out.extend_from_slice(&EXTERNAL_IMPORTER_VERSION.to_le_bytes());
    out.push(1);
    out.extend_from_slice(&(message.len() as u32).to_le_bytes());
    out.extend_from_slice(message);
    out
}

fn expect_usage(result: Result<CliOutcome, CliError>) -> String {
    match result {
        Err(error @ CliError::Usage(_)) => {
            assert_eq!(error.exit_code(), 2);
            error.to_string()
        }
        other => panic!("expected usage error, got {other:?}"),
    }
}

fn expect_operation(result: Result<CliOutcome, CliError>) -> String {
    match result {
        Err(error @ CliError::Operation(_)) => {
            assert_eq!(error.exit_code(), 1);
            error.to_string()
        }
        other => panic!("expected operation error, got {other:?}"),
    }
}

#[test]
fn request_codec_roundtrip_and_wire_layout() {
    // Exact little-endian layout for a minimal request.
    let guid = AssetGuid::from_bytes([7; 16]);
    let tiny = ExternalImportRequest {
        guid,
        importer: "mock.echo".to_string(),
        path: "a.txt".to_string(),
        settings: BTreeMap::new(),
        source: b"hi".to_vec(),
    };
    let mut expected = Vec::new();
    expected.extend_from_slice(b"TRITIMP1\0");
    expected.extend_from_slice(&[1, 0, 0, 0]);
    expected.extend_from_slice(&[7u8; 16]);
    expected.extend_from_slice(&[9, 0]);
    expected.extend_from_slice(b"mock.echo");
    expected.extend_from_slice(&[5, 0, 0, 0]);
    expected.extend_from_slice(b"a.txt");
    expected.extend_from_slice(&[0, 0, 0, 0]);
    expected.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 0]);
    expected.extend_from_slice(b"hi");
    let encoded = encode_import_request(&tiny).expect("encode tiny");
    assert_eq!(encoded, expected);
    assert_eq!(decode_import_request(&encoded).expect("decode tiny"), tiny);

    // Full roundtrip with settings, unicode and arbitrary bytes.
    let request = sample_request();
    let encoded = encode_import_request(&request).expect("encode");
    assert_eq!(
        encoded,
        encode_import_request(&request).expect("encode again")
    );
    let decoded = decode_import_request(&encoded).expect("decode");
    assert_eq!(decoded, request);

    // Settings map order is canonical (ascending key) on encode, and the
    // decoder accepts any order while producing the sorted map.
    let reversed = raw_request(
        guid,
        b"mock.echo",
        b"a.txt",
        &[(b"zeta", b"2"), (b"alpha", b"1")],
        b"src",
    );
    let decoded = decode_import_request(&reversed).expect("decode reversed settings");
    let keys: Vec<&str> = decoded.settings.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["alpha", "zeta"]);
    assert_eq!(decoded.settings["alpha"], "1");
    assert_eq!(decoded.settings["zeta"], "2");
    // Re-encoding canonicalizes the order.
    let canonical = encode_import_request(&decoded).expect("re-encode");
    assert_eq!(
        canonical,
        raw_request(
            guid,
            b"mock.echo",
            b"a.txt",
            &[(b"alpha", b"1"), (b"zeta", b"2")],
            b"src"
        )
    );

    // Encoder validates names, paths, settings and source size.
    let mut bad = sample_request();
    bad.importer = "Bad".to_string();
    assert_eq!(
        encode_import_request(&bad),
        Err(ExternalImporterError::InvalidImporterName(
            "Bad".to_string()
        ))
    );
    let mut bad = sample_request();
    bad.importer = String::new();
    assert_eq!(
        encode_import_request(&bad),
        Err(ExternalImporterError::InvalidImporterName(String::new()))
    );
    let mut bad = sample_request();
    bad.path = "../escape".to_string();
    assert!(matches!(
        encode_import_request(&bad),
        Err(ExternalImporterError::InvalidField { what: "path", .. })
    ));
    let mut bad = sample_request();
    bad.settings.insert("bad key".to_string(), "v".to_string());
    assert!(matches!(
        encode_import_request(&bad),
        Err(ExternalImporterError::InvalidField {
            what: "settings key",
            ..
        })
    ));
    let mut bad = sample_request();
    bad.settings
        .insert("k".to_string(), "bad\nvalue".to_string());
    assert!(matches!(
        encode_import_request(&bad),
        Err(ExternalImporterError::InvalidField {
            what: "settings value",
            ..
        })
    ));
    let mut bad = sample_request();
    bad.source = vec![0u8; MAX_SOURCE_BYTES + 1];
    assert!(matches!(
        encode_import_request(&bad),
        Err(ExternalImporterError::TooLarge {
            what: "source",
            limit: MAX_SOURCE_BYTES,
            ..
        })
    ));
}

#[test]
fn response_codec_roundtrip_ok_empty_and_error() {
    // Exact wire layout for one artifact.
    let ok = ExternalImportResponse::Ok {
        artifacts: vec![Artifact {
            label: "data".to_string(),
            bytes: b"xyz".to_vec(),
        }],
    };
    let mut expected = Vec::new();
    expected.extend_from_slice(b"TRITIMP1\0");
    expected.extend_from_slice(&[1, 0, 0, 0]);
    expected.push(0);
    expected.extend_from_slice(&[1, 0, 0, 0]);
    expected.extend_from_slice(&[4, 0]);
    expected.extend_from_slice(b"data");
    expected.extend_from_slice(&[3, 0, 0, 0, 0, 0, 0, 0]);
    expected.extend_from_slice(b"xyz");
    let encoded = encode_import_response(&ok).expect("encode ok");
    assert_eq!(encoded, expected);
    assert_eq!(decode_import_response(&encoded).expect("decode ok"), ok);

    // Empty artifacts are valid.
    let empty = ExternalImportResponse::Ok {
        artifacts: Vec::new(),
    };
    let encoded = encode_import_response(&empty).expect("encode empty");
    assert_eq!(
        decode_import_response(&encoded).expect("decode empty"),
        empty
    );

    // Several artifacts with binary payload and unicode labels/bytes.
    let multi = ExternalImportResponse::Ok {
        artifacts: vec![
            Artifact {
                label: "asset_id".to_string(),
                bytes: b"42\n".to_vec(),
            },
            Artifact {
                label: "data".to_string(),
                bytes: vec![0, 255, 10, 13, 0],
            },
            Artifact {
                label: "\u{6a21}\u{578b}".to_string(),
                bytes: Vec::new(),
            },
        ],
    };
    let encoded = encode_import_response(&multi).expect("encode multi");
    assert_eq!(
        encoded,
        encode_import_response(&multi).expect("encode multi again")
    );
    assert_eq!(
        decode_import_response(&encoded).expect("decode multi"),
        multi
    );

    // Error responses roundtrip including unicode messages.
    let error = ExternalImportResponse::Error {
        message: "bad input \u{2717}".to_string(),
    };
    let encoded = encode_import_response(&error).expect("encode error");
    assert_eq!(
        decode_import_response(&encoded).expect("decode error"),
        error
    );
    assert_eq!(encode_import_response(&error).expect("again"), encoded);

    // Encoder enforces the documented limits.
    let huge_label = ExternalImportResponse::Ok {
        artifacts: vec![Artifact {
            label: "a".repeat(70_000),
            bytes: Vec::new(),
        }],
    };
    assert!(matches!(
        encode_import_response(&huge_label),
        Err(ExternalImporterError::TooLarge {
            what: "artifact label",
            ..
        })
    ));
    let huge_error = ExternalImportResponse::Error {
        message: "x".repeat(MAX_EXTERNAL_ERROR_MESSAGE_BYTES + 1),
    };
    assert!(matches!(
        encode_import_response(&huge_error),
        Err(ExternalImporterError::TooLarge {
            what: "error message",
            limit: MAX_EXTERNAL_ERROR_MESSAGE_BYTES,
            ..
        })
    ));
    let huge_response = ExternalImportResponse::Ok {
        artifacts: vec![Artifact {
            label: "data".to_string(),
            bytes: vec![0u8; MAX_EXTERNAL_RESPONSE_BYTES],
        }],
    };
    assert!(matches!(
        encode_import_response(&huge_response),
        Err(ExternalImporterError::TooLarge {
            what: "response",
            limit: MAX_EXTERNAL_RESPONSE_BYTES,
            ..
        })
    ));
}

#[test]
fn request_decoder_rejects_malformed_input() {
    let guid = common::guid(0x11);
    let valid = raw_request(guid, b"mock.echo", b"a.txt", &[(b"k", b"v")], b"src");

    // Bad magic / version.
    let mut bad = valid.clone();
    bad[0] = b'X';
    assert_eq!(
        decode_import_request(&bad),
        Err(ExternalImporterError::BadMagic)
    );
    let mut bad = valid.clone();
    let version_at = EXTERNAL_IMPORTER_MAGIC.len();
    bad[version_at..version_at + 4].copy_from_slice(&2u32.to_le_bytes());
    assert_eq!(
        decode_import_request(&bad),
        Err(ExternalImporterError::UnsupportedVersion(2))
    );
    // Every proper prefix is truncated (magic prefix -> truncated magic).
    for cut in 0..valid.len() {
        assert!(
            matches!(
                decode_import_request(&valid[..cut]),
                Err(ExternalImporterError::Truncated { .. })
            ),
            "prefix of {cut} bytes must be rejected as truncated"
        );
    }
    // Trailing bytes.
    let mut trailing = valid.clone();
    trailing.push(0);
    assert_eq!(
        decode_import_request(&trailing),
        Err(ExternalImporterError::TrailingBytes { remaining: 1 })
    );

    // Invalid importer name, invalid UTF-8 in importer and path.
    assert_eq!(
        decode_import_request(&raw_request(guid, b"Bad", b"a.txt", &[], b"")),
        Err(ExternalImporterError::InvalidImporterName(
            "Bad".to_string()
        ))
    );
    assert_eq!(
        decode_import_request(&raw_request(guid, b"mock.echo", b"a.txt", &[], b"")),
        Ok(ExternalImportRequest {
            guid,
            importer: "mock.echo".to_string(),
            path: "a.txt".to_string(),
            settings: BTreeMap::new(),
            source: Vec::new(),
        })
    );
    assert_eq!(
        decode_import_request(&raw_request(guid, b"mock.echo", &[0xff], &[], b"")),
        Err(ExternalImporterError::InvalidUtf8 { what: "path" })
    );
    assert_eq!(
        decode_import_request(&raw_request(guid, &[0xff], b"a.txt", &[], b"")),
        Err(ExternalImporterError::InvalidUtf8 {
            what: "importer name"
        })
    );
    assert!(matches!(
        decode_import_request(&raw_request(guid, b"mock.echo", b"../x", &[], b"")),
        Err(ExternalImporterError::InvalidField { what: "path", .. })
    ));

    // Oversized path length is rejected from the length prefix alone.
    let long_path = vec![b'a'; MAX_ASSET_PATH_BYTES + 1];
    assert!(matches!(
        decode_import_request(&raw_request(guid, b"mock.echo", &long_path, &[], b"")),
        Err(ExternalImporterError::TooLarge {
            what: "path",
            limit: MAX_ASSET_PATH_BYTES,
            ..
        })
    ));

    // Settings count, key and value limits, key syntax and duplicates.
    let too_many: Vec<(&[u8], &[u8])> =
        (0..=MAX_SETTINGS).map(|_| (&b"k"[..], &b"v"[..])).collect();
    assert!(matches!(
        decode_import_request(&raw_request(guid, b"mock.echo", b"a.txt", &too_many, b"")),
        Err(ExternalImporterError::TooLarge {
            what: "settings count",
            limit: MAX_SETTINGS,
            ..
        })
    ));
    let long_key = vec![b'k'; MAX_SETTINGS_KEY_BYTES + 1];
    assert!(matches!(
        decode_import_request(&raw_request(
            guid,
            b"mock.echo",
            b"a.txt",
            &[(&long_key, &b"v"[..])],
            b""
        )),
        Err(ExternalImporterError::TooLarge {
            what: "settings key",
            limit: MAX_SETTINGS_KEY_BYTES,
            ..
        })
    ));
    let long_value = vec![b'v'; MAX_SETTING_VALUE_BYTES + 1];
    assert!(matches!(
        decode_import_request(&raw_request(
            guid,
            b"mock.echo",
            b"a.txt",
            &[(&b"k"[..], &long_value)],
            b""
        )),
        Err(ExternalImporterError::TooLarge {
            what: "settings value",
            limit: MAX_SETTING_VALUE_BYTES,
            ..
        })
    ));
    assert!(matches!(
        decode_import_request(&raw_request(
            guid,
            b"mock.echo",
            b"a.txt",
            &[(&b"bad key"[..], &b"v"[..])],
            b""
        )),
        Err(ExternalImporterError::InvalidField {
            what: "settings key",
            ..
        })
    ));
    assert!(matches!(
        decode_import_request(&raw_request(
            guid,
            b"mock.echo",
            b"a.txt",
            &[(&b"k"[..], &b"bad\nvalue"[..])],
            b""
        )),
        Err(ExternalImporterError::InvalidField {
            what: "settings value",
            ..
        })
    ));
    assert!(matches!(
        decode_import_request(&raw_request(
            guid,
            b"mock.echo",
            b"a.txt",
            &[(&b"k"[..], &b"1"[..]), (&b"k"[..], &b"2"[..])],
            b""
        )),
        Err(ExternalImporterError::InvalidField {
            what: "settings",
            ..
        })
    ));
    assert_eq!(
        decode_import_request(&raw_request(
            guid,
            b"mock.echo",
            b"a.txt",
            &[(&b"k"[..], &[0xff])],
            b""
        )),
        Err(ExternalImporterError::InvalidUtf8 {
            what: "settings value"
        })
    );

    // Source length checks: declared too large, or larger than the remaining
    // bytes, or mismatching trailing bytes.
    let src = raw_request(guid, b"mock.echo", b"a.txt", &[], b"hi");
    let src_len_offset = src.len() - 2 - 8;
    let mut too_large_source = src.clone();
    too_large_source[src_len_offset..src_len_offset + 8]
        .copy_from_slice(&(MAX_SOURCE_BYTES as u64 + 1).to_le_bytes());
    assert!(matches!(
        decode_import_request(&too_large_source),
        Err(ExternalImporterError::TooLarge {
            what: "source",
            limit: MAX_SOURCE_BYTES,
            ..
        })
    ));
    let mut short_source = src.clone();
    short_source[src_len_offset..src_len_offset + 8].copy_from_slice(&100u64.to_le_bytes());
    assert_eq!(
        decode_import_request(&short_source),
        Err(ExternalImporterError::Truncated { what: "source" })
    );
    let mut extra_source = src.clone();
    extra_source[src_len_offset..src_len_offset + 8].copy_from_slice(&1u64.to_le_bytes());
    assert_eq!(
        decode_import_request(&extra_source),
        Err(ExternalImporterError::TrailingBytes { remaining: 1 })
    );

    // Whole-message size limit is enforced before parsing.
    let oversized = vec![0u8; MAX_EXTERNAL_REQUEST_BYTES + 1];
    assert_eq!(
        decode_import_request(&oversized),
        Err(ExternalImporterError::TooLarge {
            what: "request",
            length: oversized.len() as u64,
            limit: MAX_EXTERNAL_REQUEST_BYTES,
        })
    );
}

#[test]
fn response_decoder_rejects_malformed_input() {
    let valid = raw_ok(&[(b"data", b"abc")]);

    let mut bad = valid.clone();
    bad[0] = b'X';
    assert_eq!(
        decode_import_response(&bad),
        Err(ExternalImporterError::BadMagic)
    );
    let mut bad = valid.clone();
    let version_at = EXTERNAL_IMPORTER_MAGIC.len();
    bad[version_at..version_at + 4].copy_from_slice(&3u32.to_le_bytes());
    assert_eq!(
        decode_import_response(&bad),
        Err(ExternalImporterError::UnsupportedVersion(3))
    );
    let mut bad = valid.clone();
    bad[version_at + 4] = 2;
    assert_eq!(
        decode_import_response(&bad),
        Err(ExternalImporterError::InvalidStatus(2))
    );

    // Every proper prefix is truncated.
    for cut in 0..valid.len() {
        assert!(
            matches!(
                decode_import_response(&valid[..cut]),
                Err(ExternalImporterError::Truncated { .. })
            ),
            "prefix of {cut} bytes must be rejected as truncated"
        );
    }
    // Trailing bytes.
    let mut trailing = valid.clone();
    trailing.extend_from_slice(b"junk");
    assert_eq!(
        decode_import_response(&trailing),
        Err(ExternalImporterError::TrailingBytes { remaining: 4 })
    );

    // Artifact count larger than possible is rejected without allocating.
    let mut huge_count = Vec::new();
    huge_count.extend_from_slice(EXTERNAL_IMPORTER_MAGIC);
    huge_count.extend_from_slice(&EXTERNAL_IMPORTER_VERSION.to_le_bytes());
    huge_count.push(0);
    huge_count.extend_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(
        decode_import_response(&huge_count),
        Err(ExternalImporterError::Truncated { what: "artifact" })
    );

    // Invalid UTF-8 label and error message.
    assert_eq!(
        decode_import_response(&raw_ok(&[(&[0xff], b"x")])),
        Err(ExternalImporterError::InvalidUtf8 {
            what: "artifact label"
        })
    );
    assert_eq!(
        decode_import_response(&raw_error(&[0xff])),
        Err(ExternalImporterError::InvalidUtf8 {
            what: "error message"
        })
    );

    // Error message over its limit.
    let mut long_error = raw_error(b"short");
    let msg_len_offset = raw_error(b"").len() - 4;
    long_error[msg_len_offset..msg_len_offset + 4]
        .copy_from_slice(&(MAX_EXTERNAL_ERROR_MESSAGE_BYTES as u32 + 1).to_le_bytes());
    assert_eq!(
        decode_import_response(&long_error),
        Err(ExternalImporterError::TooLarge {
            what: "error message",
            limit: MAX_EXTERNAL_ERROR_MESSAGE_BYTES,
            length: u64::from(MAX_EXTERNAL_ERROR_MESSAGE_BYTES as u32 + 1),
        })
    );

    // Declared artifact byte length larger than remaining input.
    let mut short_bytes = raw_ok(&[(b"data", b"abc")]);
    // Layout: 17-byte header, 2-byte label length, 4-byte "data" label,
    // then the 8-byte artifact byte length at offset 23.
    let data_len_offset = raw_ok(&[]).len() + 2 + 4;
    short_bytes[data_len_offset..data_len_offset + 8].copy_from_slice(&100u64.to_le_bytes());
    assert_eq!(
        decode_import_response(&short_bytes),
        Err(ExternalImporterError::Truncated {
            what: "artifact bytes"
        })
    );

    // Artifact contract violations are NOT rejected by the codec: labels,
    // duplicates, count and sizes are validated by the cook pipeline.
    let mut artifacts = Vec::new();
    for _ in 0..(MAX_ARTIFACTS_PER_ASSET + 1) {
        artifacts.push(Artifact {
            label: "bad label".to_string(),
            bytes: Vec::new(),
        });
    }
    let too_many = ExternalImportResponse::Ok { artifacts };
    let encoded = encode_import_response(&too_many).expect("codec allows invalid contract");
    let decoded = decode_import_response(&encoded).expect("decode allows invalid contract");
    assert_eq!(decoded, too_many);

    // Whole-response size limit is enforced before parsing.
    let oversized = vec![0u8; MAX_EXTERNAL_RESPONSE_BYTES + 1];
    assert_eq!(
        decode_import_response(&oversized),
        Err(ExternalImporterError::TooLarge {
            what: "response",
            length: oversized.len() as u64,
            limit: MAX_EXTERNAL_RESPONSE_BYTES,
        })
    );
}

#[test]
fn external_importer_construction_and_registry_are_atomic() {
    // Invalid names.
    for bad in ["", "Upper", "bad name", "bad/name", "caf\u{e9}"] {
        assert!(
            matches!(
                ExternalImporter::new(bad, mock_program()),
                Err(CookError::InvalidImporterId { .. })
            ),
            "name {bad:?} must be rejected"
        );
    }
    // Empty program path.
    match ExternalImporter::new("mock.echo", "") {
        Err(CookError::InvalidOption { name, .. }) => assert_eq!(name, "program"),
        other => panic!("expected invalid program option, got {other:?}"),
    }
    let importer = ExternalImporter::new("mock.echo", mock_program()).expect("valid importer");
    assert_eq!(importer.name(), "mock.echo");
    assert_eq!(importer.importer_name(), "mock.echo");
    assert_eq!(importer.version(), 1);
    assert_eq!(importer.program(), mock_program().as_path());

    // Batch registration succeeds and is deterministic.
    let mut registry = builtin_registry();
    let before_len = registry.len();
    let specs = vec![
        ("ext.one".to_string(), mock_program()),
        ("ext.two".to_string(), mock_program()),
    ];
    register_external_importers(&mut registry, &specs).expect("register");
    assert_eq!(registry.len(), before_len + 2);
    assert_eq!(registry.get("ext.one").map(Importer::name), Some("ext.one"));
    assert_eq!(registry.get("ext.one").map(Importer::version), Some(1));
    assert!(registry.get("ext.two").is_some());
    assert!(registry.get("mock.echo").is_none());

    // Conflict with a built-in name leaves the registry unchanged.
    let mut registry = builtin_registry();
    let names_before: Vec<String> = registry.names().into_iter().map(str::to_owned).collect();
    let conflicting = vec![
        ("ext.three".to_string(), mock_program()),
        ("text".to_string(), mock_program()),
    ];
    assert_eq!(
        register_external_importers(&mut registry, &conflicting),
        Err(CookError::DuplicateImporter {
            name: "text".to_string()
        })
    );
    let names_after: Vec<String> = registry.names().into_iter().map(str::to_owned).collect();
    assert_eq!(names_after, names_before);
    assert!(registry.get("ext.three").is_none());

    // Duplicate within the batch leaves the registry unchanged.
    let duplicate = vec![
        ("ext.a".to_string(), mock_program()),
        ("ext.a".to_string(), mock_program()),
    ];
    assert_eq!(
        register_external_importers(&mut registry, &duplicate),
        Err(CookError::DuplicateImporter {
            name: "ext.a".to_string()
        })
    );
    assert!(registry.get("ext.a").is_none());

    // Invalid later spec leaves the registry unchanged.
    let invalid = vec![
        ("ext.b".to_string(), mock_program()),
        ("Bad".to_string(), mock_program()),
    ];
    assert!(matches!(
        register_external_importers(&mut registry, &invalid),
        Err(CookError::InvalidImporterId { .. })
    ));
    assert!(registry.get("ext.b").is_none());

    // Empty program in a later spec leaves the registry unchanged.
    let empty_program = vec![
        ("ext.c".to_string(), mock_program()),
        ("ext.d".to_string(), PathBuf::new()),
    ];
    assert!(matches!(
        register_external_importers(&mut registry, &empty_program),
        Err(CookError::InvalidOption {
            name: "program",
            ..
        })
    ));
    assert!(registry.get("ext.c").is_none());
}

fn run_mock(
    importer_name: &str,
    settings: &[(&str, &str)],
    source: &[u8],
) -> Result<ImportOutput, CookError> {
    let importer = ExternalImporter::new(importer_name, mock_program())?;
    let settings: BTreeMap<String, String> = settings
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect();
    let guid = common::guid(0x42);
    let id = ImporterId::new("mock.echo").expect("id");
    let output = importer.import(&ImportInput {
        guid,
        path: "raw.bin",
        settings: &settings,
        source,
    })?;
    validate_import_output(guid, &id, &output)?;
    Ok(output)
}

#[test]
fn external_importer_runs_mock_process_for_success_error_and_failures() {
    // Success with default artifacts.
    let source = b"hello external importer";
    let output = run_mock("mock.echo", &[], source).expect("import ok");
    let labels: Vec<&str> = output.artifacts.iter().map(|a| a.label.as_str()).collect();
    assert_eq!(labels, vec!["data", "meta"]);
    assert_eq!(output.artifacts[0].bytes, source);
    let expected_meta = format!(
        "guid={} path=raw.bin bytes={} settings=0;",
        common::guid(0x42).to_hex(),
        source.len()
    );
    assert_eq!(output.artifacts[1].bytes, expected_meta.as_bytes());

    // Settings are forwarded (sorted) and can request an asset_id artifact.
    let output = run_mock(
        "mock.echo",
        &[("asset_id", "77"), ("zeta", "2"), ("alpha", "1")],
        b"x",
    )
    .expect("import with settings");
    let labels: Vec<&str> = output.artifacts.iter().map(|a| a.label.as_str()).collect();
    assert_eq!(labels, vec!["data", "meta", "asset_id"]);
    assert_eq!(output.artifacts[2].bytes, b"77");
    assert_eq!(
        output.artifacts[1].bytes,
        b"guid=42424242424242424242424242424242 path=raw.bin bytes=1 settings=3;alpha=1;asset_id=77;zeta=2;"
            .to_vec()
    );

    // Large source (> pipe buffer sizes) works without deadlocking.
    let large = vec![b'Z'; 400_000];
    let output = run_mock("mock.echo", &[], &large).expect("import large");
    assert_eq!(output.artifacts[0].bytes.len(), large.len());
    assert_eq!(output.artifacts[0].bytes, large);

    // Empty artifacts response is allowed.
    let output = run_mock("mock.echo", &[("empty", "1")], b"ignored").expect("empty ok");
    assert!(output.artifacts.is_empty());

    // Protocol error response (exit code 0) becomes CookError::Importer.
    match run_mock("mock.echo", &[("error", "1")], b"bad") {
        Err(CookError::Importer {
            asset,
            importer,
            message,
        }) => {
            assert_eq!(asset, common::guid(0x42));
            assert_eq!(importer.as_str(), "mock.echo");
            assert!(
                message.contains("requested failure for raw.bin"),
                "{message}"
            );
        }
        other => panic!("expected importer error, got {other:?}"),
    }

    // Non-zero exit with an invalid response is an importer error mentioning
    // the invalid response and the exit code.
    match run_mock("mock.echo", &[("crash", "1")], b"bad") {
        Err(CookError::Importer { message, .. }) => {
            assert!(
                message.contains("invalid external importer response"),
                "{message}"
            );
            assert!(message.contains("exit code 7"), "{message}");
        }
        other => panic!("expected importer error, got {other:?}"),
    }

    // Unknown mock importer name receives a protocol error response.
    match run_mock("mock.other", &[], b"x") {
        Err(CookError::Importer { message, .. }) => {
            assert!(message.contains("unknown mock importer"), "{message}");
        }
        other => panic!("expected importer error, got {other:?}"),
    }

    // Missing program is an importer error, not a panic.
    let missing = ExternalImporter::new("mock.echo", "definitely/not/a/real/program")
        .expect("construct with missing program");
    let settings = BTreeMap::new();
    let error = missing
        .import(&ImportInput {
            guid: common::guid(0x42),
            path: "raw.bin",
            settings: &settings,
            source: b"x",
        })
        .expect_err("missing program must fail");
    match error {
        CookError::Importer { message, .. } => {
            assert!(message.contains("failed to spawn"), "{message}");
        }
        other => panic!("expected importer error, got {other:?}"),
    }
}

fn save_project(temp: &common::TempDir, assets: Vec<ProjectAsset>) -> PathBuf {
    let config = ProjectConfig::new("assets", "cache/manifest.txt", "cache", assets)
        .expect("valid project config");
    let path = temp.join("proj/project.trit");
    config.save(&path).expect("save project");
    path
}

fn asset(guid_byte: u8, importer: &str, path: &str) -> ProjectAsset {
    ProjectAsset::new(common::guid(guid_byte), common::importer_id(importer), path)
}

#[test]
fn cli_cook_and_check_with_external_importer() {
    let temp = common::TempDir::new("ext-cli-cook");
    let guid = common::guid(0xa5);
    let project = save_project(&temp, vec![asset(0xa5, "mock.echo", "raw.bin")]);
    let project_str = project.to_str().expect("utf-8 path");
    let source = b"external importer source";
    temp.write("proj/assets/raw.bin", source);
    let manifest_path = temp.join("proj/cache/manifest.txt");
    let spec = format!("mock.echo={}", mock_program().display());

    // Flag after the subcommand.
    let outcome = run(&strings(&[
        "cook",
        "--project",
        project_str,
        "--external-importer",
        &spec,
    ]))
    .expect("cook with external importer");
    assert_eq!(outcome.exit_code, 0);
    let meta = format!(
        "guid={} path=raw.bin bytes={} settings=0;",
        guid.to_hex(),
        source.len()
    );
    let expected_bytes_written = source.len() + meta.len();
    let expected = format!(
        "cook: cooked=1 reused=0 artifacts_written=2 bytes_written={expected_bytes_written} manifest={}\n",
        manifest_path.display()
    );
    assert_eq!(
        outcome.stdout.replace('\\', "/"),
        expected.replace('\\', "/")
    );
    let manifest = trit_cook::CookManifest::load(&manifest_path).expect("manifest");
    let entry = manifest.get(guid).expect("entry");
    assert_eq!(entry.importer.as_str(), "mock.echo");
    assert_eq!(entry.importer_version, 1);
    assert_eq!(
        entry
            .artifacts
            .iter()
            .map(|a| a.label.as_str())
            .collect::<Vec<_>>(),
        vec!["data", "meta"]
    );
    let cache = trit_cook::CookCache::new(temp.join("proj/cache"));
    let data_artifact = entry
        .artifacts
        .iter()
        .find(|a| a.label == "data")
        .expect("data artifact");
    assert_eq!(
        cache.get(&data_artifact.hash).expect("read artifact"),
        Some(source.to_vec())
    );
    let meta_artifact = entry
        .artifacts
        .iter()
        .find(|a| a.label == "meta")
        .expect("meta artifact");
    assert_eq!(
        cache.get(&meta_artifact.hash).expect("read artifact"),
        Some(meta.as_bytes().to_vec())
    );

    // Second cook reuses without running the helper; global flag position
    // before the subcommand and `--flag=value` syntax both work.
    let second = run(&strings(&[
        "--external-importer",
        &spec,
        "cook",
        &format!("--project={project_str}"),
    ]))
    .expect("second cook");
    assert_eq!(second.exit_code, 0);
    let expected = format!(
        "cook: cooked=0 reused=1 artifacts_written=0 bytes_written=0 manifest={}\n",
        manifest_path.display()
    );
    assert_eq!(
        second.stdout.replace('\\', "/"),
        expected.replace('\\', "/")
    );

    // `check` accepts the external importer too.
    let clean = run(&strings(&[
        "check",
        "--project",
        project_str,
        &format!("--external-importer={spec}"),
    ]))
    .expect("check clean");
    assert_eq!(clean.exit_code, 0);
    assert_eq!(
        clean.stdout,
        "check: added=0 modified=0 removed=0 affected=0\n"
    );
    temp.write("proj/assets/raw.bin", b"changed source");
    let changed = run(&strings(&[
        "--external-importer",
        &spec,
        "check",
        "--project",
        project_str,
        "--fail-on-change",
    ]))
    .expect("check changed");
    assert_eq!(changed.exit_code, 1);
    assert!(changed.stdout.contains(&format!("  modified {guid}")));

    // The updated source cooks again through the helper.
    let third = run(&strings(&[
        "cook",
        "--project",
        project_str,
        "--external-importer",
        &spec,
    ]))
    .expect("third cook");
    assert_eq!(third.exit_code, 0);
    assert!(third
        .stdout
        .starts_with("cook: cooked=1 reused=0 artifacts_written=2"));

    // Program path containing spaces and `=` works (split at the first `=`).
    let spaced_dir = temp.join("program dir=with eq");
    fs::create_dir_all(&spaced_dir).expect("create spaced dir");
    let spaced_program = spaced_dir.join("mock tool.exe");
    fs::copy(mock_program(), &spaced_program).expect("copy mock binary");
    let spaced_spec = format!("mock.echo={}", spaced_program.display());
    let spaced = run(&strings(&[
        "cook",
        "--project",
        project_str,
        "--external-importer",
        &spaced_spec,
    ]))
    .expect("cook with spaced program path");
    assert_eq!(spaced.exit_code, 0);
    assert!(spaced.stdout.starts_with("cook: cooked=0 reused=1"));
}

#[test]
fn cli_external_importer_failures_and_usage_errors() {
    let temp = common::TempDir::new("ext-cli-errors");
    let project = save_project(
        &temp,
        vec![
            asset(0x01, "mock.echo", "ok.bin"),
            ProjectAsset::new(
                common::guid(0x02),
                common::importer_id("mock.echo"),
                "bad.bin",
            )
            .with_setting("error", "1"),
        ],
    );
    let project_str = project.to_str().expect("utf-8 path");
    temp.write("proj/assets/ok.bin", b"ok");
    temp.write("proj/assets/bad.bin", b"bad");
    let manifest_path = temp.join("proj/cache/manifest.txt");
    let spec = format!("mock.echo={}", mock_program().display());

    // Helper-reported error is an operation error and leaves no manifest.
    let error = expect_operation(run(&strings(&[
        "cook",
        "--project",
        project_str,
        "--external-importer",
        &spec,
    ])));
    assert!(error.contains("cook failed"), "{error}");
    assert!(error.contains("requested failure for bad.bin"), "{error}");
    assert!(!manifest_path.exists());

    // Unspawnable program is an operation error.
    let missing_spec = format!("mock.echo={}", temp.join("no-such-program").display());
    let error = expect_operation(run(&strings(&[
        "cook",
        "--project",
        project_str,
        "--external-importer",
        &missing_spec,
    ])));
    assert!(error.contains("cook failed"), "{error}");
    assert!(error.contains("failed to spawn"), "{error}");
    assert!(!manifest_path.exists());

    // Usage errors: malformed, invalid, duplicate, conflicting or misplaced
    // --external-importer options.
    expect_usage(run(&strings(&[
        "cook",
        "--project",
        project_str,
        "--external-importer",
    ])));
    expect_usage(run(&strings(&[
        "cook",
        "--project",
        project_str,
        "--external-importer=",
    ])));
    for bad in [
        "no-equals-sign",
        "=program",
        "BadName=program",
        "bad name=program",
        "mock.echo=",
    ] {
        let message = expect_usage(run(&strings(&[
            "cook",
            "--project",
            project_str,
            "--external-importer",
            bad,
        ])));
        assert!(message.contains("external-importer"), "{message}");
    }
    let duplicate_message = expect_usage(run(&strings(&[
        "cook",
        "--project",
        project_str,
        "--external-importer",
        &spec,
        "--external-importer",
        &spec,
    ])));
    assert!(
        duplicate_message.contains("duplicate"),
        "{duplicate_message}"
    );
    let builtin_message = expect_usage(run(&strings(&[
        "cook",
        "--project",
        project_str,
        "--external-importer",
        &format!("text={}", mock_program().display()),
    ])));
    assert!(builtin_message.contains("text"), "{builtin_message}");
    for command in ["verify", "bundle", "validate-scene", "help"] {
        let mut args = vec![command.to_string()];
        if command != "help" {
            args.push("--project".to_string());
            args.push(project_str.to_string());
        }
        args.push("--external-importer".to_string());
        args.push(spec.clone());
        let message = expect_usage(run(&args));
        assert!(message.contains("external-importer"), "{message}");
    }

    // `watch` checks the external spec at parse time too.
    expect_usage(run(&strings(&[
        "watch",
        "--project",
        project_str,
        "--once",
        "--external-importer",
        "Bad=program",
    ])));

    // `watch` works with an external importer: first poll cooks through the
    // helper, second poll reports no changes.
    let watch_project = save_project(&temp, vec![asset(0x21, "mock.echo", "watch.bin")]);
    let watch_str = watch_project.to_str().expect("utf-8 path");
    temp.write("proj/assets/watch.bin", b"watch source");
    let watched = run(&strings(&[
        "watch",
        "--project",
        watch_str,
        "--polls",
        "2",
        "--external-importer",
        &spec,
    ]))
    .expect("watch with external importer");
    assert_eq!(watched.exit_code, 0);
    assert!(watched.stdout.contains(
        "watch: poll=1 changed=1 added=1 modified=0 removed=0 affected=1 cooked=1 reused=0"
    ));
    assert!(watched.stdout.contains("watch: poll=2 no changes\n"));
    let manifest =
        trit_cook::CookManifest::load(&temp.join("proj/cache/manifest.txt")).expect("manifest");
    assert!(manifest.contains_key(common::guid(0x21)));
}
