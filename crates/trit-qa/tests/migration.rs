//! Format detection and version migration tests.
//!
//! Version 1 is the first frozen baseline of every public format: there is no
//! historical v0, so migration either canonicalizes a v1 document (identity
//! upgrade) or refuses it with a precise error. These tests pin that contract
//! for every family, both binary families and the `TRITRUNTIMESAVE` container.

mod common;

use common::{BINARY_FIXTURES, RUNTIME_REPLAY_V1, RUNTIME_SAVE_V1, RUNTIME_SAVE_V2, TEXT_FIXTURES};
use trit_qa::migration::{
    current_version, detect, detect_format, max_bytes, migrate_binary, migrate_text,
    supported_families, FormatEncoding, FormatFamily, FormatVersion, MigratedBinary, MigratedText,
    MigrationError,
};

/// Families whose strict parsers accept a missing final newline and whose
/// canonical serializer restores it.
const NEWLINE_TOLERANT: [FormatFamily; 6] = [
    FormatFamily::Scene,
    FormatFamily::Prefab,
    FormatFamily::PrefabLibrary,
    FormatFamily::ComponentSchema,
    FormatFamily::SceneDiff,
    FormatFamily::AnimClip,
];

/// Families whose parsers reject anything but the exact canonical text,
/// including a missing final newline.
const STRICT_FINAL_NEWLINE: [FormatFamily; 4] = [
    FormatFamily::CookProject,
    FormatFamily::CookManifest,
    FormatFamily::CookBundle,
    FormatFamily::RuntimeCheckpoint,
];

/// Replaces the version token of the fixture's first header line.
fn with_header_version(text: &str, family: FormatFamily, version: &str) -> String {
    let line_end = text.find('\n').unwrap_or(text.len());
    let (line, rest) = text.split_at(line_end);
    let (magic, _) = line
        .split_once(' ')
        .unwrap_or_else(|| panic!("{family}: fixture must have a header line"));
    assert_eq!(magic, family.header(), "{family}: fixture header");
    format!("{magic} {version}{rest}")
}

/// Longest prefix of `text` of at most `max_bytes` bytes without splitting a
/// UTF-8 code point.
fn prefix_at_char_boundary(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Rewrites the body of a `TRITRUNTIMESAVE` container and recomputes the FNV-1a
/// 64 body digest, so the container passes the outer checksum and exercises
/// the library's own validation.
fn rewrite_save(bytes: &[u8], mutate: impl FnOnce(&str) -> String) -> Vec<u8> {
    let text = std::str::from_utf8(bytes).expect("container is UTF-8");
    let mut parts = text.splitn(3, '\n');
    let magic = parts.next().expect("magic line");
    let digest = parts.next().expect("digest line");
    assert_eq!(digest.len(), 16, "body digest line");
    let body = parts.next().expect("body");
    let new_body = mutate(body);
    let new_digest = trit_save::body_digest(new_body.as_bytes());
    format!("{magic}\n{new_digest}\n{new_body}").into_bytes()
}

#[test]
fn supported_families_cover_all_public_formats_at_v1() {
    let families = supported_families();
    assert_eq!(families, &FormatFamily::ALL);
    assert_eq!(families.len(), 12);
    assert_eq!(families.len(), TEXT_FIXTURES.len() + BINARY_FIXTURES.len());

    let mut names: Vec<&str> = families.iter().map(|family| family.name()).collect();
    for family in families {
        let expected = if matches!(
            family,
            FormatFamily::RuntimeCheckpoint | FormatFamily::SceneRuntimeSave
        ) {
            2
        } else {
            1
        };
        assert_eq!(current_version(*family), expected, "{family}");
        assert!(max_bytes(*family).is_some());
        assert!(!family.header().is_empty());
        assert_eq!(format!("{family}"), family.name());
    }
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), families.len(), "family names must be unique");

    assert_eq!(format!("{}", FormatFamily::Scene), "scene");
    assert_eq!(
        format!(
            "{}",
            FormatVersion {
                family: FormatFamily::RuntimeCheckpoint,
                version: 1
            }
        ),
        "runtime_checkpoint 1"
    );

    // Encoding and entry-point classification.
    assert_eq!(
        FormatFamily::SceneReplayRuntime.encoding(),
        FormatEncoding::Binary
    );
    for family in families {
        if *family == FormatFamily::SceneReplayRuntime {
            continue;
        }
        assert_eq!(family.encoding(), FormatEncoding::Text, "{family}");
    }
    assert!(FormatFamily::SceneRuntimeSave.is_binary_entry_point());
    assert!(FormatFamily::SceneReplayRuntime.is_binary_entry_point());
    for family in [
        FormatFamily::Scene,
        FormatFamily::Prefab,
        FormatFamily::PrefabLibrary,
        FormatFamily::ComponentSchema,
        FormatFamily::SceneDiff,
        FormatFamily::AnimClip,
        FormatFamily::CookProject,
        FormatFamily::CookManifest,
        FormatFamily::CookBundle,
        FormatFamily::RuntimeCheckpoint,
    ] {
        assert!(!family.is_binary_entry_point(), "{family}");
    }

    // Size limits are the owning crates' constants.
    assert_eq!(
        max_bytes(FormatFamily::Scene),
        Some(trit_scene::MAX_TEXT_BYTES)
    );
    assert_eq!(
        max_bytes(FormatFamily::PrefabLibrary),
        Some(trit_scene::MAX_PREFAB_LIBRARY_BYTES)
    );
    assert_eq!(
        max_bytes(FormatFamily::AnimClip),
        Some(trit_anim::MAX_CLIP_TEXT_BYTES)
    );
    assert_eq!(
        max_bytes(FormatFamily::CookProject),
        Some(trit_assets::project::MAX_PROJECT_BYTES)
    );
    assert_eq!(
        max_bytes(FormatFamily::CookManifest),
        Some(trit_cook::MAX_MANIFEST_BYTES)
    );
    assert_eq!(
        max_bytes(FormatFamily::CookBundle),
        Some(trit_cook::MAX_BUNDLE_BYTES)
    );
    assert_eq!(
        max_bytes(FormatFamily::RuntimeCheckpoint),
        Some(trit_scene_runtime::MAX_CHECKPOINT_BYTES)
    );
    assert_eq!(
        max_bytes(FormatFamily::SceneRuntimeSave),
        Some(trit_save::MAX_SAVE_BYTES)
    );
    assert_eq!(
        max_bytes(FormatFamily::SceneReplayRuntime),
        Some(trit_replay::MAX_RUNTIME_REPLAY_BYTES)
    );
}

#[test]
fn text_fixtures_migrate_to_stable_canonical_v1() {
    for (family, file, text) in TEXT_FIXTURES {
        let version = current_version(family);
        assert_eq!(
            detect_format(text.as_bytes()),
            Some(FormatVersion { family, version }),
            "{family} ({file}): detection"
        );
        let first = migrate_text(text).unwrap_or_else(|error| panic!("{family} ({file}): {error}"));
        assert_eq!(
            first,
            MigratedText {
                family,
                from_version: version,
                to_version: version,
                text: text.to_owned(),
                migrated: false,
            },
            "{family} ({file}): canonical current-version fixture must migrate to itself"
        );
        let second = migrate_text(&first.text).unwrap_or_else(|error| panic!("{family}: {error}"));
        assert_eq!(
            second, first,
            "{family} ({file}): re-migration must be stable"
        );
    }
    // The frozen version 1 checkpoint baseline upgrades to the v2 fixture.
    let v1 = common::RUNTIME_CHECKPOINT_V1;
    assert_eq!(
        migrate_text(v1).expect("v1 checkpoint migrates"),
        MigratedText {
            family: FormatFamily::RuntimeCheckpoint,
            from_version: 1,
            to_version: 2,
            text: common::RUNTIME_CHECKPOINT_V2.to_owned(),
            migrated: true,
        }
    );
}

#[test]
fn text_migration_restores_a_missing_final_newline_for_tolerant_families() {
    for (family, file, text) in TEXT_FIXTURES {
        let stripped = text.strip_suffix('\n').expect("fixture ends with newline");
        let result = migrate_text(stripped);
        if NEWLINE_TOLERANT.contains(&family) {
            let migrated = result.unwrap_or_else(|error| panic!("{family} ({file}): {error}"));
            assert_eq!(migrated.family, family);
            assert_eq!((migrated.from_version, migrated.to_version), (1, 1));
            assert_eq!(
                migrated.text, text,
                "{family} ({file}): canonical text restored"
            );
            assert!(
                migrated.migrated,
                "{family} ({file}): adding the final newline is a migration change"
            );
            assert!(!migrate_text(&migrated.text).unwrap().migrated);
        } else {
            assert!(
                STRICT_FINAL_NEWLINE.contains(&family),
                "{family}: classify the family as newline tolerant or strict"
            );
            assert!(
                matches!(result, Err(MigrationError::Parse(_))),
                "{family} ({file}): strict canonical parser must reject the missing newline, got {result:?}"
            );
        }
    }
    // Explicit spot check of the documented behaviour.
    let scene_without_newline = common::SCENE_V1.strip_suffix('\n').unwrap();
    let migrated = migrate_text(scene_without_newline).unwrap();
    assert!(migrated.migrated);
    assert_eq!(migrated.from_version, 1);
    assert_eq!(migrated.to_version, 1);
    assert_eq!(migrated.text, common::SCENE_V1);
}

#[test]
fn non_canonical_and_corrupted_text_is_rejected() {
    // Header-level corruption is not even recognized as a format.
    let crlf = common::SCENE_V1.replace('\n', "\r\n");
    assert!(matches!(
        migrate_text(&crlf),
        Err(MigrationError::UnknownFormat)
    ));
    let leading_space = format!(" {}", common::SCENE_V1);
    assert!(matches!(
        migrate_text(&leading_space),
        Err(MigrationError::UnknownFormat)
    ));

    // Recognized headers with broken bodies are reported as parse errors.
    assert!(matches!(
        migrate_text("trit-scene 1"),
        Err(MigrationError::Parse(_))
    ));
    let truncated = prefix_at_char_boundary(common::SCENE_V1, common::SCENE_V1.len() / 2);
    assert!(matches!(
        migrate_text(truncated),
        Err(MigrationError::Parse(_))
    ));
    let bad_next_id = common::SCENE_V1.replacen("next_id 6", "next_id 5", 1);
    assert!(matches!(
        migrate_text(&bad_next_id),
        Err(MigrationError::Parse(_))
    ));
    let bad_value = common::SCENE_V1.replacen("visible true", "visible yes", 1);
    assert!(matches!(
        migrate_text(&bad_value),
        Err(MigrationError::Parse(_))
    ));
    let extra_blank_line = common::SCENE_V1.replacen("end\n", "end\n\n", 1);
    assert!(matches!(
        migrate_text(&extra_blank_line),
        Err(MigrationError::Parse(_))
    ));
    let double_newline = common::SCENE_V1.replacen("trit-scene 1\n", "trit-scene 1\n\n", 1);
    assert!(matches!(
        migrate_text(&double_newline),
        Err(MigrationError::Parse(_))
    ));

    // Every text fixture cut at half its length is rejected by its strict parser.
    for (family, file, text) in TEXT_FIXTURES {
        let cut = prefix_at_char_boundary(text, text.len() / 2);
        let error = migrate_text(cut).expect_err("truncated fixture must be rejected");
        assert!(
            matches!(error, MigrationError::Parse(_)),
            "{family} ({file}): expected Parse for truncated input, got {error:?}"
        );
        assert!(!error.to_string().is_empty());
    }
}

#[test]
fn future_versions_are_rejected_for_every_text_family() {
    for (family, file, text) in TEXT_FIXTURES {
        let current = current_version(family);
        for found in [current + 1, 99, u32::MAX] {
            let mutated = with_header_version(text, family, &found.to_string());
            assert_eq!(
                detect_format(mutated.as_bytes()),
                Some(FormatVersion {
                    family,
                    version: found
                }),
                "{family} ({file}): header v{found} is still detected"
            );
            let error = migrate_text(&mutated).expect_err("future version must be refused");
            match error {
                MigrationError::FutureVersion {
                    family: got_family,
                    found: got_found,
                } => {
                    assert_eq!(got_family, family, "{family} ({file})");
                    assert_eq!(got_found, found, "{family} ({file})");
                }
                other => {
                    panic!("{family} ({file}): expected FutureVersion({found}), got {other:?}")
                }
            }
            assert!(error.to_string().contains(&found.to_string()));
        }
    }
}

#[test]
fn unknown_versions_and_malformed_header_tokens_are_rejected() {
    for (family, file, text) in TEXT_FIXTURES {
        // Version 0 never existed as a public format; it is unsupported, not migrated.
        let zero = with_header_version(text, family, "0");
        match migrate_text(&zero) {
            Err(MigrationError::UnsupportedVersion {
                family: got_family,
                found: 0,
                supported,
            }) => {
                assert_eq!(got_family, family, "{family} ({file})");
                assert_eq!(supported, current_version(family), "{family} ({file})");
            }
            other => panic!("{family} ({file}): expected UnsupportedVersion(0), got {other:?}"),
        }

        // Non-canonical or malformed version tokens are not detected at all.
        for token in [
            "01",
            "+1",
            "-1",
            "1x",
            "1 ",
            "1 extra",
            "1.0",
            "x",
            "",
            "4294967296",
        ] {
            let bad = with_header_version(text, family, token);
            assert_eq!(
                detect_format(bad.as_bytes()),
                None,
                "{family} ({file}): token {token:?} must not be detected"
            );
            assert!(
                matches!(migrate_text(&bad), Err(MigrationError::UnknownFormat)),
                "{family} ({file}): token {token:?} must be UnknownFormat"
            );
        }
    }
}

#[test]
fn garbage_and_unknown_magic_is_rejected() {
    for garbage in [
        "",
        "\n",
        "\r\n",
        " ",
        "hello world",
        "trit-scene",
        "trit-scene ",
        "trit-sc",
        "TRIT-SCENE 1\n",
        "Trit-Scene 1\n",
        "trit-scene\t1\n",
        "\0trit-scene 1\n",
        "trit-scene 1\r\nnext_id 1\n",
        "trit-scene 1\rnext_id 1\n",
        "trit-prefab-libx 1\n",
        "{\"json\":true}\n",
    ] {
        assert_eq!(detect_format(garbage.as_bytes()), None, "{garbage:?}");
        assert!(
            matches!(migrate_text(garbage), Err(MigrationError::UnknownFormat)),
            "{garbage:?} must be UnknownFormat"
        );
        assert!(
            matches!(
                migrate_binary(garbage.as_bytes()),
                Err(MigrationError::UnknownFormat)
            ),
            "{garbage:?} must be UnknownFormat for the binary entry point"
        );
    }
    assert!(matches!(
        migrate_binary(b"\xff\xfe\xfd\x00garbage"),
        Err(MigrationError::UnknownFormat)
    ));

    // Prefix overlap must not confuse the family lookup.
    assert_eq!(
        detect_format(b"trit-scene-diff 1\n"),
        Some(FormatVersion {
            family: FormatFamily::SceneDiff,
            version: 1
        })
    );
    assert_eq!(
        detect_format(b"trit-scene-runtime-checkpoint 1\n"),
        Some(FormatVersion {
            family: FormatFamily::RuntimeCheckpoint,
            version: 1
        })
    );
    assert_eq!(
        detect_format(b"trit-prefab-lib 1\n"),
        Some(FormatVersion {
            family: FormatFamily::PrefabLibrary,
            version: 1
        })
    );
    // A header without a trailing newline is still detected (the body is not).
    assert_eq!(
        detect_format(b"trit-scene 1"),
        Some(FormatVersion {
            family: FormatFamily::Scene,
            version: 1
        })
    );
}

#[test]
fn replay_binary_migration_roundtrip_and_version_checks() {
    let detected = detect(RUNTIME_REPLAY_V1).expect("replay fixture is detected");
    assert_eq!(
        detected.format_version(),
        FormatVersion {
            family: FormatFamily::SceneReplayRuntime,
            version: 1
        }
    );
    assert_eq!(detected.encoding, FormatEncoding::Binary);

    let migrated = migrate_binary(RUNTIME_REPLAY_V1).expect("v1 replay migrates");
    assert_eq!(
        migrated,
        MigratedBinary {
            family: FormatFamily::SceneReplayRuntime,
            from_version: 1,
            to_version: 1,
            migrated: false,
            bytes: RUNTIME_REPLAY_V1.to_vec(),
        }
    );
    // Stable on a second pass.
    assert_eq!(migrate_binary(&migrated.bytes).unwrap(), migrated);

    // Future versions are refused from the 4-byte header before any decode.
    for found in [2u32, 99, u32::MAX] {
        let mut bytes = RUNTIME_REPLAY_V1.to_vec();
        bytes[17..21].copy_from_slice(&found.to_le_bytes());
        assert_eq!(
            detect_format(&bytes),
            Some(FormatVersion {
                family: FormatFamily::SceneReplayRuntime,
                version: found
            })
        );
        match migrate_binary(&bytes) {
            Err(MigrationError::FutureVersion {
                family: FormatFamily::SceneReplayRuntime,
                found: got,
            }) => assert_eq!(got, found),
            other => panic!("expected FutureVersion({found}), got {other:?}"),
        }
    }

    // Version 0 is unsupported, not a historical format.
    let mut zero = RUNTIME_REPLAY_V1.to_vec();
    zero[17..21].copy_from_slice(&0u32.to_le_bytes());
    assert!(matches!(
        migrate_binary(&zero),
        Err(MigrationError::UnsupportedVersion {
            family: FormatFamily::SceneReplayRuntime,
            found: 0,
            supported: 1
        })
    ));

    // A truncated header cannot even be detected.
    assert_eq!(detect_format(&RUNTIME_REPLAY_V1[..17]), None);
    assert_eq!(detect_format(&RUNTIME_REPLAY_V1[..20]), None);
    assert!(matches!(
        migrate_binary(&RUNTIME_REPLAY_V1[..20]),
        Err(MigrationError::UnknownFormat)
    ));
    // Header-only version 1 is detected, then rejected by the decoder.
    assert!(matches!(
        migrate_binary(&RUNTIME_REPLAY_V1[..21]),
        Err(MigrationError::Parse(_))
    ));

    // Valid header + checksum, damaged payload: decoder rejects (never panics).
    let mut truncated = RUNTIME_REPLAY_V1.to_vec();
    truncated.pop();
    assert!(matches!(
        migrate_binary(&truncated),
        Err(MigrationError::Parse(_))
    ));
    let mut flipped = RUNTIME_REPLAY_V1.to_vec();
    let last = flipped.len() - 1;
    flipped[last] ^= 0x80;
    assert!(matches!(
        migrate_binary(&flipped),
        Err(MigrationError::Parse(_))
    ));
    let mut trailing = RUNTIME_REPLAY_V1.to_vec();
    trailing.push(0);
    assert!(matches!(
        migrate_binary(&trailing),
        Err(MigrationError::Parse(_))
    ));
    let mut bad_checksum = RUNTIME_REPLAY_V1.to_vec();
    bad_checksum[21] ^= 0xff;
    assert!(matches!(
        migrate_binary(&bad_checksum),
        Err(MigrationError::Parse(_))
    ));
    let mut bad_magic = RUNTIME_REPLAY_V1.to_vec();
    bad_magic[0] = b'X';
    assert!(matches!(
        migrate_binary(&bad_magic),
        Err(MigrationError::UnknownFormat)
    ));
}

#[test]
fn binary_entry_points_reject_the_wrong_kind_of_document() {
    // Text families belong to `migrate_text`.
    assert!(matches!(
        migrate_binary(common::SCENE_V1.as_bytes()),
        Err(MigrationError::Parse(_))
    ));
    assert!(matches!(
        migrate_binary(common::ANIM_CLIP_V1.as_bytes()),
        Err(MigrationError::Parse(_))
    ));
    // The version is checked before the entry-point mismatch.
    let future_scene = with_header_version(common::SCENE_V1, FormatFamily::Scene, "2");
    assert!(matches!(
        migrate_binary(future_scene.as_bytes()),
        Err(MigrationError::FutureVersion {
            family: FormatFamily::Scene,
            found: 2
        })
    ));

    // The binary replay belongs to `migrate_binary`.
    let fake_replay_text = "TRITSCENERTREPLAY\u{1}\0\0\0";
    assert_eq!(
        detect_format(fake_replay_text.as_bytes()),
        Some(FormatVersion {
            family: FormatFamily::SceneReplayRuntime,
            version: 1
        })
    );
    assert!(matches!(
        migrate_text(fake_replay_text),
        Err(MigrationError::Parse(_))
    ));
    let future_replay_text = "TRITSCENERTREPLAY\u{2}\0\0\0";
    assert!(matches!(
        migrate_text(future_replay_text),
        Err(MigrationError::FutureVersion {
            family: FormatFamily::SceneReplayRuntime,
            found: 2
        })
    ));
}

#[test]
fn runtime_save_container_migration_validates_and_refuses_future_versions() {
    // Version 1 container -> canonical version 2 container (payload upgraded).
    let v1_text = std::str::from_utf8(RUNTIME_SAVE_V1).expect("save container is UTF-8");
    let detected = detect(RUNTIME_SAVE_V1).expect("save container is detected");
    assert_eq!(detected.family, FormatFamily::SceneRuntimeSave);
    assert_eq!(detected.version, 1);
    assert_eq!(detected.encoding, FormatEncoding::Text);

    let v2_text = std::str::from_utf8(RUNTIME_SAVE_V2).expect("v2 save container is UTF-8");
    let binary = migrate_binary(RUNTIME_SAVE_V1).expect("v1 save container migrates as binary");
    assert_eq!(
        binary,
        MigratedBinary {
            family: FormatFamily::SceneRuntimeSave,
            from_version: 1,
            to_version: 2,
            migrated: true,
            bytes: RUNTIME_SAVE_V2.to_vec(),
        }
    );
    assert!(!migrate_binary(&binary.bytes).unwrap().migrated);
    let as_text = migrate_text(v1_text).expect("v1 save container migrates as text");
    assert_eq!(
        as_text,
        MigratedText {
            family: FormatFamily::SceneRuntimeSave,
            from_version: 1,
            to_version: 2,
            text: v2_text.to_owned(),
            migrated: true,
        }
    );

    // Canonical v2 container migrates to itself through both entry points.
    let detected_v2 = detect(RUNTIME_SAVE_V2).expect("v2 save container is detected");
    assert_eq!(detected_v2.family, FormatFamily::SceneRuntimeSave);
    assert_eq!(detected_v2.version, 2);
    let identity = migrate_binary(RUNTIME_SAVE_V2).expect("v2 save container migrates");
    assert_eq!(
        identity,
        MigratedBinary {
            family: FormatFamily::SceneRuntimeSave,
            from_version: 2,
            to_version: 2,
            migrated: false,
            bytes: RUNTIME_SAVE_V2.to_vec(),
        }
    );
    assert_eq!(migrate_binary(&identity.bytes).unwrap(), identity);
    let text_identity = migrate_text(v2_text).expect("v2 save container migrates as text");
    assert_eq!(
        text_identity,
        MigratedText {
            family: FormatFamily::SceneRuntimeSave,
            from_version: 2,
            to_version: 2,
            text: v2_text.to_owned(),
            migrated: false,
        }
    );

    // Future and unknown header versions are refused before any decoding.
    for found in [3u32, 99] {
        let mutated = v2_text.replacen(
            "TRITRUNTIMESAVE 2\n",
            &format!("TRITRUNTIMESAVE {found}\n"),
            1,
        );
        assert_eq!(
            detect_format(mutated.as_bytes()),
            Some(FormatVersion {
                family: FormatFamily::SceneRuntimeSave,
                version: found
            })
        );
        for error in [
            migrate_binary(mutated.as_bytes()).expect_err("future save version must be refused"),
            migrate_text(&mutated).expect_err("future save version must be refused"),
        ] {
            assert!(
                matches!(
                    error,
                    MigrationError::FutureVersion {
                        family: FormatFamily::SceneRuntimeSave,
                        found: got
                    } if got == found
                ),
                "unexpected error: {error:?}"
            );
        }
    }
    let zero = v2_text.replacen("TRITRUNTIMESAVE 2\n", "TRITRUNTIMESAVE 0\n", 1);
    assert!(matches!(
        migrate_binary(zero.as_bytes()),
        Err(MigrationError::UnsupportedVersion {
            family: FormatFamily::SceneRuntimeSave,
            found: 0,
            supported: 2
        })
    ));
}

#[test]
fn runtime_save_container_rejects_corruption_and_malicious_metadata() {
    // Truncated and header-only containers.
    let truncated = &RUNTIME_SAVE_V2[..RUNTIME_SAVE_V2.len() - 10];
    assert!(matches!(
        migrate_binary(truncated),
        Err(MigrationError::Parse(_))
    ));
    assert!(matches!(
        migrate_binary(b"TRITRUNTIMESAVE 2\n"),
        Err(MigrationError::Parse(_))
    ));
    assert!(matches!(
        migrate_binary(b"TRITRUNTIMESAVE 2\n0000000000000000\n"),
        Err(MigrationError::Parse(_))
    ));

    // Wrong body digest.
    let text = std::str::from_utf8(RUNTIME_SAVE_V2).unwrap();
    let mut bad_digest = String::new();
    bad_digest.push_str("TRITRUNTIMESAVE 2\n");
    bad_digest.push_str("0000000000000000\n");
    bad_digest.push_str(text.splitn(3, '\n').nth(2).unwrap());
    assert!(matches!(
        migrate_binary(bad_digest.as_bytes()),
        Err(MigrationError::Parse(_))
    ));

    // Body valid UTF-8 but not a valid container body.
    let mut bad_utf8 = b"TRITRUNTIMESAVE 2\n".to_vec();
    let body = b"\xff\xfe";
    bad_utf8.extend_from_slice(trit_save::body_digest(body).as_bytes());
    bad_utf8.push(b'\n');
    bad_utf8.extend_from_slice(body);
    assert!(matches!(
        migrate_binary(&bad_utf8),
        Err(MigrationError::Parse(_))
    ));

    // Correct outer digest, tampered payload: the library rejects the payload
    // digest / checkpoint cross-check.
    let tampered_payload = rewrite_save(RUNTIME_SAVE_V2, |body| {
        body.replacen("resource score int:12", "resource score int:13", 1)
    });
    assert_ne!(tampered_payload, RUNTIME_SAVE_V2);
    assert!(matches!(
        migrate_binary(&tampered_payload),
        Err(MigrationError::Parse(_))
    ));

    // Correct outer digest, inconsistent tick metadata in the header.
    let tampered_tick = rewrite_save(RUNTIME_SAVE_V2, |body| {
        body.replacen("tick 5\n", "tick 6\n", 1)
    });
    assert!(matches!(
        migrate_binary(&tampered_tick),
        Err(MigrationError::Parse(_))
    ));

    // Slot names that could escape the staging directory are rejected before
    // any path is built.
    for bad_slot in ["../evil", "slot/child", "slot one", "SLOT", ""] {
        let hostile = rewrite_save(RUNTIME_SAVE_V2, |body| {
            body.replacen("slot slot_1\n", &format!("slot {bad_slot}\n"), 1)
        });
        assert!(
            matches!(migrate_binary(&hostile), Err(MigrationError::Parse(_))),
            "slot {bad_slot:?} must be rejected"
        );
    }

    // Generation 0 is outside the 16-digit generation grammar.
    let zero_generation = rewrite_save(RUNTIME_SAVE_V2, |body| {
        body.replacen("generation 1\n", "generation 0\n", 1)
    });
    assert!(matches!(
        migrate_binary(&zero_generation),
        Err(MigrationError::Parse(_))
    ));
    // A valid container whose slot metadata was renamed consistently with the
    // staged layout is accepted: the slot name is metadata, not a fixed value.
    let renamed_slot = rewrite_save(RUNTIME_SAVE_V2, |body| {
        body.replacen("slot slot_1\n", "slot other_slot\n", 1)
    });
    let migrated = migrate_binary(&renamed_slot).expect("renamed slot container is valid");
    assert_eq!(migrated.bytes, renamed_slot);
    assert!(!migrated.migrated);
}

#[test]
fn oversized_documents_are_rejected_before_parsing() {
    let limit = max_bytes(FormatFamily::CookProject).expect("project limit");
    assert_eq!(limit, 4 * 1024 * 1024);
    let mut oversized = String::with_capacity(limit + 32);
    oversized.push_str("trit-cook-project 1\n");
    oversized.push_str(&"x".repeat(limit));
    assert!(oversized.len() > limit);
    assert_eq!(
        detect_format(oversized.as_bytes()),
        Some(FormatVersion {
            family: FormatFamily::CookProject,
            version: 1,
        })
    );
    let error = migrate_text(&oversized).expect_err("oversized project must be refused");
    assert!(matches!(error, MigrationError::TooLarge), "got {error:?}");
    assert!(!error.to_string().is_empty());
}

#[test]
fn migration_error_display_and_source_are_informative() {
    let io_error = MigrationError::Io(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "denied",
    ));
    assert!(std::error::Error::source(&io_error).is_some());
    assert!(io_error.to_string().contains("denied"));
    assert!(std::error::Error::source(&MigrationError::UnknownFormat).is_none());
    assert!(MigrationError::TooLarge.to_string().contains("size limit"));
    let future = MigrationError::FutureVersion {
        family: FormatFamily::Scene,
        found: 3,
    };
    assert_eq!(
        future.to_string(),
        "scene: version 3 is newer than the supported version 1"
    );
    let unsupported = MigrationError::UnsupportedVersion {
        family: FormatFamily::Scene,
        found: 0,
        supported: 1,
    };
    assert_eq!(
        unsupported.to_string(),
        "scene: version 0 is not supported (this build supports version 1)"
    );
    assert!(MigrationError::Parse("boom".to_owned())
        .to_string()
        .contains("boom"));
}
