//! Binary format: roundtrips, strict rejection of corrupt data, allocation guards
//! and atomic file save/load behaviour.

mod common;

use std::fs;

use common::TempDir;
use trit_replay::{
    digest_world, Replay, ReplayCommand, ReplayError, ReplayRecorder, WorldDigest,
    MAX_COMMANDS_PER_FRAME, MAX_DT_NS, MAX_FRAMES, MAX_INITIAL_WORLD_BYTES, MAX_REPLAY_BYTES,
    MAX_SIGNAL_BYTES,
};
use trit_world::{FieldKind, FieldSpec, JointKind, WindField, World, WorldJointSettings};

const DT: u64 = 1_000_000;

fn seeded_world() -> World {
    let mut world = World::new(2_000);
    world.zone_mut(1);
    world
}

/// A real recording that uses every command variant plus Unicode, newline and
/// empty signals.
fn recording() -> Replay {
    let mut world = seeded_world();
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    recorder
        .step(
            &mut world,
            &[
                ReplayCommand::AddStatic {
                    zone: 1,
                    min_mm: [-500, -50, -500],
                    max_mm: [500, 0, 500],
                    asset: 9,
                },
                ReplayCommand::SpawnBox {
                    zone: 1,
                    center_mm: [0, 100, 0],
                    half_mm: [25, 25, 25],
                    velocity_mm_s: [120, 0, 0],
                    mass: 3,
                    asset: 4,
                },
                ReplayCommand::Signal("信号\n\t\r\"\\✓🎉".to_owned()),
                ReplayCommand::Signal(String::new()),
                ReplayCommand::AddField {
                    zone: 1,
                    spec: FieldSpec::new(FieldKind::PointGravity {
                        center_mm: [0, 500, 0],
                        gm_mm3_s2: 1_000_000,
                        softening_mm: 100,
                        max_accel_mm_s2: 9_800,
                    }),
                },
            ],
        )
        .unwrap();
    recorder
        .step(
            &mut world,
            &[
                ReplayCommand::SetVelocity {
                    zone: 1,
                    body: 1,
                    velocity_mm_s: [0, 300, 0],
                },
                ReplayCommand::SetBodyAsset {
                    zone: 1,
                    body: 1,
                    asset: 77,
                },
                ReplayCommand::Teleport {
                    zone: 1,
                    body: 1,
                    center_mm: [10, 200, -10],
                },
                ReplayCommand::AddField {
                    zone: 1,
                    spec: FieldSpec::new(FieldKind::Buoyancy {
                        reference_y_mm: 250,
                        brunt_n2_micro_s2: 4_000,
                        max_accel_mm_s2: 1_200,
                    }),
                },
                ReplayCommand::SetField {
                    id: 1,
                    spec: FieldSpec::new(FieldKind::BoxAccel {
                        min_mm: [-300, 0, -300],
                        max_mm: [300, 400, 300],
                        accel_mm_s2: [0, -500, 0],
                    })
                    .with_enabled(false),
                },
                ReplayCommand::AddField {
                    zone: 1,
                    spec: FieldSpec::new(FieldKind::Wind(WindField {
                        center_x_mm: 2_000,
                        center_z_mm: -1_500,
                        time_us: 4_250_000,
                        height_mm: 120_000,
                        core_radius_mm: 9_000,
                        vortex_max_mm_s: 42_000,
                        updraft_max_mm_s: 18_000,
                        ambient_mm_s: 6_500,
                        wind_dir_micro: [600_000, 800_000],
                        gust_mm_s: 3_200,
                        suction_micro: 400_000,
                        tornado: true,
                        drag_micro_s: 150_000,
                    })),
                },
            ],
        )
        .unwrap();
    recorder
        .step(
            &mut world,
            &[
                ReplayCommand::RemoveStatic { zone: 1, id: 1 },
                ReplayCommand::Despawn { zone: 1, body: 1 },
                ReplayCommand::AddField {
                    zone: 1,
                    spec: FieldSpec::new(FieldKind::WindDrag {
                        velocity_mm_s: [400, 0, -100],
                        drag_micro_s: 250_000,
                    }),
                },
                ReplayCommand::RemoveField { id: 2 },
            ],
        )
        .unwrap();
    recorder.finish()
}

fn other_recording() -> Replay {
    let mut world = seeded_world();
    let mut recorder = ReplayRecorder::new(&world, 2 * DT).unwrap();
    recorder
        .step(&mut world, &[ReplayCommand::Signal("other".to_owned())])
        .unwrap();
    recorder.finish()
}

/// Representative valid header pieces: canonical text of an empty seeded world.
fn valid_head_parts() -> (String, WorldDigest) {
    let world = seeded_world();
    (world.to_scene_text(), digest_world(&world))
}

/// Independent FNV-1a 64 (the file checksum) for crafting checksum-valid payloads.
fn fnv64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Wrap a payload in magic, the current version and a correct checksum.
fn wrap(payload: &[u8]) -> Vec<u8> {
    wrap_version(payload, 10)
}

/// Wrap a payload in magic, an explicit format version and a correct checksum.
fn wrap_version(payload: &[u8], version: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(22 + payload.len());
    out.extend_from_slice(b"TRITREPLAY");
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&fnv64(payload).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn push_u32(payload: &mut Vec<u8>, value: u32) {
    payload.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(payload: &mut Vec<u8>, value: u64) {
    payload.extend_from_slice(&value.to_le_bytes());
}

/// `dt`, initial text, initial digest and frame count.
fn head(dt: u64, text: &str, digest: WorldDigest, frame_count: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    push_u64(&mut payload, dt);
    push_u32(&mut payload, text.len() as u32);
    payload.extend_from_slice(text.as_bytes());
    payload.extend_from_slice(&digest.as_bytes());
    push_u32(&mut payload, frame_count);
    payload
}

/// Fixed frame header: index, digest and command count.
fn frame_head(payload: &mut Vec<u8>, index: u64, digest: WorldDigest, command_count: u32) {
    push_u64(payload, index);
    payload.extend_from_slice(&digest.as_bytes());
    push_u32(payload, command_count);
}

#[test]
fn recorded_replay_roundtrips_with_magic_version_and_checksum() {
    let replay = recording();
    let bytes = replay.to_bytes();

    assert_eq!(&bytes[..10], b"TRITREPLAY");
    assert_eq!(&bytes[10..14], &10u32.to_le_bytes());
    let stored = u64::from_le_bytes(bytes[14..22].try_into().unwrap());
    assert_eq!(stored, fnv64(&bytes[22..]));

    let decoded = Replay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(decoded.len(), 3);
    assert_eq!(decoded.dt_ns(), DT);
    assert_eq!(decoded.initial_text(), replay.initial_text());
    assert_eq!(decoded.initial_digest(), digest_world(&seeded_world()));
    assert_eq!(
        decoded.to_bytes(),
        bytes,
        "decoded replay re-encodes byte-identically"
    );

    // Signals survive with Unicode, control characters and the empty string.
    assert_eq!(
        decoded.frames()[0].commands()[2],
        ReplayCommand::Signal("信号\n\t\r\"\\✓🎉".to_owned())
    );
    assert_eq!(
        decoded.frames()[0].commands()[3],
        ReplayCommand::Signal(String::new())
    );
    assert_eq!(decoded.frames()[1].commands().len(), 6);
    assert_eq!(decoded.frames()[2].commands().len(), 4);

    // The decoded replay still plays cleanly and ends at the recorded digest.
    let report = decoded.play().unwrap();
    assert!(report.is_clean(), "{:?}", report.divergence);
    assert_eq!(report.frames_played, 3);
    assert_eq!(report.final_digest, decoded.frames()[2].digest());
}

#[test]
fn extreme_but_applicable_values_roundtrip_through_recording() {
    // mass u32::MAX (immovable), asset u64::MAX, maximum-length signal made of
    // multi-byte characters and ASCII, and a one-nanosecond step.
    let signals = [
        "é".repeat(MAX_SIGNAL_BYTES / 2),
        "a".repeat(MAX_SIGNAL_BYTES),
    ];
    assert_eq!(signals[0].len(), MAX_SIGNAL_BYTES);
    assert_eq!(signals[1].len(), MAX_SIGNAL_BYTES);

    let mut world = seeded_world();
    let mut recorder = ReplayRecorder::new(&world, 1).unwrap();
    recorder
        .step(
            &mut world,
            &[
                ReplayCommand::SpawnBox {
                    zone: 1,
                    center_mm: [0, 1_000, 0],
                    half_mm: [10, 10, 10],
                    velocity_mm_s: [0, 0, 0],
                    mass: u32::MAX,
                    asset: u64::MAX,
                },
                ReplayCommand::AddStatic {
                    zone: 1,
                    min_mm: [-100, -100, -100],
                    max_mm: [100, 100, 100],
                    asset: u64::MAX,
                },
                ReplayCommand::Signal(signals[0].clone()),
                ReplayCommand::Signal(signals[1].clone()),
            ],
        )
        .unwrap();
    let replay = recorder.finish();

    let bytes = replay.to_bytes();
    let decoded = Replay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(decoded.to_bytes(), bytes);
    assert_eq!(
        decoded.frames()[0].commands()[0],
        ReplayCommand::SpawnBox {
            zone: 1,
            center_mm: [0, 1_000, 0],
            half_mm: [10, 10, 10],
            velocity_mm_s: [0, 0, 0],
            mass: u32::MAX,
            asset: u64::MAX,
        }
    );
    assert_eq!(
        decoded.frames()[0].commands()[2],
        ReplayCommand::Signal(signals[0].clone())
    );
    assert_eq!(
        decoded.frames()[0].commands()[3],
        ReplayCommand::Signal(signals[1].clone())
    );
    assert!(decoded.play().unwrap().is_clean());
}

#[test]
fn bad_magic_version_header_and_checksum_are_rejected() {
    let bytes = recording().to_bytes();

    // Bad magic.
    let mut bad = bytes.clone();
    bad[0] ^= 0xff;
    assert!(matches!(
        Replay::from_bytes(&bad),
        Err(ReplayError::BadMagic)
    ));
    let mut bad = bytes.clone();
    bad[9] = b'X';
    assert!(matches!(
        Replay::from_bytes(&bad),
        Err(ReplayError::BadMagic)
    ));

    // Unsupported version (the version field is checked before the checksum).
    for version in [0u32, 11, u32::MAX] {
        let mut bad = bytes.clone();
        bad[10..14].copy_from_slice(&version.to_le_bytes());
        match Replay::from_bytes(&bad) {
            Err(ReplayError::UnsupportedVersion(found)) => assert_eq!(found, version),
            other => panic!("expected UnsupportedVersion({version}), got {other:?}"),
        }
    }

    // Truncated header: shorter than magic or shorter than the 22-byte header.
    for cut in [0usize, 1, 9, 10, 13, 14, 21] {
        assert!(
            matches!(
                Replay::from_bytes(&bytes[..cut]),
                Err(ReplayError::Truncated)
            ),
            "cut at {cut}"
        );
    }

    // Truncating a valid file breaks the checksum first.
    match Replay::from_bytes(&bytes[..bytes.len() - 1]) {
        Err(ReplayError::ChecksumMismatch { expected, actual }) => {
            assert_eq!(
                expected,
                u64::from_le_bytes(bytes[14..22].try_into().unwrap())
            );
            assert_ne!(expected, actual);
        }
        other => panic!("expected ChecksumMismatch, got {other:?}"),
    }

    // Flip a payload byte: checksum mismatch naming stored and computed values.
    let mut bad = bytes.clone();
    *bad.last_mut().unwrap() ^= 0x01;
    let expected = u64::from_le_bytes(bad[14..22].try_into().unwrap());
    let actual = fnv64(&bad[22..]);
    match Replay::from_bytes(&bad) {
        Err(ReplayError::ChecksumMismatch {
            expected: e,
            actual: a,
        }) => {
            assert_eq!(e, expected);
            assert_eq!(a, actual);
            assert_ne!(e, a);
        }
        other => panic!("expected ChecksumMismatch, got {other:?}"),
    }
}

#[test]
fn truncated_payloads_and_trailing_bytes_are_rejected() {
    let bytes = recording().to_bytes();
    let payload = &bytes[22..];

    // Checksum-valid payloads truncated at several structural boundaries.
    for cut in [
        0usize,
        4,
        8,
        10,
        8 + 4 + 5,
        payload.len() / 2,
        payload.len() - 1,
    ] {
        let truncated = wrap(&payload[..cut]);
        assert!(
            matches!(Replay::from_bytes(&truncated), Err(ReplayError::Truncated)),
            "payload cut at {cut}: {:?}",
            Replay::from_bytes(&truncated)
        );
    }

    // Trailing bytes after a complete payload, with a valid checksum.
    for extra in [1usize, 2, 7] {
        let mut padded = payload.to_vec();
        padded.extend(std::iter::repeat_n(0u8, extra));
        let wrapped = wrap(&padded);
        match Replay::from_bytes(&wrapped) {
            Err(ReplayError::TrailingBytes { extra: got }) => assert_eq!(got, extra),
            other => panic!("expected TrailingBytes({extra}), got {other:?}"),
        }
    }
}

#[test]
fn semantic_corruption_is_rejected() {
    let (text, digest) = valid_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x5a; 16]);

    // Unknown command tag.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(0xee);
    match Replay::from_bytes(&wrap(&payload)) {
        Err(ReplayError::UnknownCommandTag(tag)) => assert_eq!(tag, 0xee),
        other => panic!("expected UnknownCommandTag, got {other:?}"),
    }

    // Invalid UTF-8 in the initial world text.
    let mut payload = Vec::new();
    push_u64(&mut payload, DT);
    push_u32(&mut payload, 3);
    payload.extend_from_slice(&[0x74, 0xff, 0x0a]);
    payload.extend_from_slice(&[0u8; 16]);
    push_u32(&mut payload, 0);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::InvalidUtf8)
    ));

    // Invalid UTF-8 in a signal payload.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(8);
    push_u32(&mut payload, 2);
    payload.extend_from_slice(&[0xff, 0xfe]);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::InvalidUtf8)
    ));

    // dt = 0 and dt above the maximum.
    assert!(matches!(
        Replay::from_bytes(&wrap(&head(0, &text, digest, 0))),
        Err(ReplayError::ZeroDt)
    ));
    match Replay::from_bytes(&wrap(&head(MAX_DT_NS + 1, &text, digest, 0))) {
        Err(ReplayError::LimitExceeded {
            what: "dt_ns",
            value,
            max,
        }) => {
            assert_eq!(value, MAX_DT_NS + 1);
            assert_eq!(max, MAX_DT_NS);
        }
        other => panic!("expected dt limit, got {other:?}"),
    }

    // Duplicate frame index.
    let mut payload = head(DT, &text, digest, 2);
    frame_head(&mut payload, 0, frame_digest, 0);
    frame_head(&mut payload, 0, frame_digest, 0);
    match Replay::from_bytes(&wrap(&payload)) {
        Err(ReplayError::DuplicateFrame(frame)) => assert_eq!(frame, 0),
        other => panic!("expected DuplicateFrame, got {other:?}"),
    }

    // Skipped first frame index and a gap between frames.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 1, frame_digest, 0);
    match Replay::from_bytes(&wrap(&payload)) {
        Err(ReplayError::FrameGap { expected, found }) => {
            assert_eq!(expected, 0);
            assert_eq!(found, 1);
        }
        other => panic!("expected FrameGap, got {other:?}"),
    }
    let mut payload = head(DT, &text, digest, 2);
    frame_head(&mut payload, 0, frame_digest, 0);
    frame_head(&mut payload, 2, frame_digest, 0);
    match Replay::from_bytes(&wrap(&payload)) {
        Err(ReplayError::FrameGap { expected, found }) => {
            assert_eq!(expected, 1);
            assert_eq!(found, 2);
        }
        other => panic!("expected FrameGap, got {other:?}"),
    }

    // Stored initial digest does not match the initial text.
    let mut wrong = digest.as_bytes();
    wrong[0] ^= 0x01;
    let wrong = WorldDigest::from_bytes(wrong);
    match Replay::from_bytes(&wrap(&head(DT, &text, wrong, 0))) {
        Err(ReplayError::InitialDigestMismatch { expected, actual }) => {
            assert_eq!(expected, wrong);
            assert_eq!(actual, digest);
        }
        other => panic!("expected InitialDigestMismatch, got {other:?}"),
    }

    // Initial text that is not a scene at all fails parsing.
    let garbage = "trit-world 10\nnot a scene\n";
    assert!(matches!(
        Replay::from_bytes(&wrap(&head(
            DT,
            garbage,
            WorldDigest::from_bytes([0; 16]),
            0
        ))),
        Err(ReplayError::Scene(_))
    ));
}

#[test]
fn valid_non_canonical_initial_text_is_canonicalized_after_digest_check() {
    let (text, digest) = valid_head_parts();
    let commented = format!("# saved by a tool\n\n{text}");
    assert_ne!(commented, text);
    // The stored digest is the digest of the canonical text, not of the raw bytes.
    let payload = head(DT, &text, digest, 0);
    let decoded = Replay::from_bytes(&wrap(&payload)).unwrap();
    assert_eq!(decoded.initial_text(), text);

    // Same digest rule: comments and blank lines are fine because parsing
    // canonicalizes before comparing, and the stored replay is canonical.
    let decoded = Replay::from_bytes(&wrap(&head(DT, &commented, digest, 0))).unwrap();
    assert_eq!(decoded.initial_text(), text);
    assert_eq!(
        decoded.to_bytes(),
        Replay::from_bytes(&decoded.to_bytes()).unwrap().to_bytes()
    );
}

#[test]
fn version_one_files_still_decode_but_cannot_carry_field_commands() {
    // A v1 file is the v2 payload of a replay that uses no field commands.
    let replay = other_recording();
    let bytes = replay.to_bytes();
    let as_v1 = wrap_version(&bytes[22..], 1);
    let decoded = Replay::from_bytes(&as_v1).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(
        decoded.to_bytes(),
        bytes,
        "re-encoding upgrades the file to version 10"
    );

    // The same v1 header in front of a payload that contains a field command is
    // rejected as an unknown tag, not silently misread.
    let with_fields = recording().to_bytes();
    match Replay::from_bytes(&wrap_version(&with_fields[22..], 1)) {
        Err(ReplayError::UnknownCommandTag(tag)) => assert_eq!(tag, 9),
        other => panic!("expected UnknownCommandTag(9), got {other:?}"),
    }
}

#[test]
fn malformed_field_specs_are_rejected() {
    let (text, digest) = valid_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x44; 16]);

    // AddField with enabled byte 2.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(9);
    push_u64(&mut payload, 1);
    payload.extend_from_slice(&[2, 1]);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::InvalidFieldEnabled(2))
    ));

    // SetField with an unknown kind tag.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(10);
    push_u64(&mut payload, 1);
    payload.extend_from_slice(&[1, 9]);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::UnknownFieldKind(9))
    ));

    // A field spec cut short inside its parameters is truncated.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(9);
    push_u64(&mut payload, 1);
    payload.extend_from_slice(&[1, 2]);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::Truncated)
    ));

    // A full wind spec (kind 5) with a tornado flag of 2 is rejected.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(9);
    push_u64(&mut payload, 1);
    payload.extend_from_slice(&[1, 5]);
    for _ in 0..13 {
        payload.extend_from_slice(&0i64.to_le_bytes());
    }
    payload.push(2);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::InvalidFieldFlag(2))
    ));
    assert_eq!(
        ReplayError::InvalidFieldFlag(2).to_string(),
        "field flag must be 0 or 1, found 2"
    );
}

#[test]
fn joint_commands_roundtrip_and_older_versions_reject_them() {
    let mut world = seeded_world();
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    let boxes = [
        ReplayCommand::SpawnBox {
            zone: 1,
            center_mm: [0, 100, 0],
            half_mm: [25, 25, 25],
            velocity_mm_s: [0, 0, 0],
            mass: 1,
            asset: 0,
        },
        ReplayCommand::SpawnBox {
            zone: 1,
            center_mm: [300, 100, 0],
            half_mm: [25, 25, 25],
            velocity_mm_s: [0, 0, 0],
            mass: 1,
            asset: 0,
        },
    ];
    recorder.step(&mut world, &boxes).unwrap();
    let add_distance = ReplayCommand::AddJoint {
        zone: 1,
        a: 1,
        b: 2,
        kind: JointKind::Distance {
            anchor_a_mm: [1, -2, 3],
            anchor_b_mm: [-4, 5, -6],
            rest_mm: 299,
        },
    };
    recorder
        .step(&mut world, std::slice::from_ref(&add_distance))
        .unwrap();
    let set_hinge = ReplayCommand::SetJoint {
        id: 1,
        kind: JointKind::Hinge {
            anchor_a_mm: [0, 0, 0],
            anchor_b_mm: [1, 0, 0],
            axis_a_micro: [0, 0, 1_000_000],
            axis_b_micro: [0, 0, 1_000_000],
        },
    };
    recorder
        .step(&mut world, std::slice::from_ref(&set_hinge))
        .unwrap();
    let add_spring = ReplayCommand::AddJoint {
        zone: 1,
        a: 1,
        b: 2,
        kind: JointKind::Spring {
            anchor_a_mm: [0, 0, 0],
            anchor_b_mm: [0, 0, 0],
            rest_mm: 150,
            stiffness_n_m: 40,
            damping_ns_m: 4,
        },
    };
    recorder
        .step(&mut world, std::slice::from_ref(&add_spring))
        .unwrap();
    let remove = ReplayCommand::RemoveJoint { id: 2 };
    recorder
        .step(&mut world, std::slice::from_ref(&remove))
        .unwrap();
    let replay = recorder.finish();

    let bytes = replay.to_bytes();
    assert_eq!(&bytes[10..14], &10u32.to_le_bytes());
    let decoded = Replay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(decoded.frames()[1].commands()[0], add_distance);
    assert_eq!(decoded.frames()[2].commands()[0], set_hinge);
    assert_eq!(decoded.frames()[3].commands()[0], add_spring);
    assert_eq!(decoded.frames()[4].commands()[0], remove);
    assert_eq!(decoded.to_bytes(), bytes, "byte-identical re-encoding");
    let report = decoded.play().unwrap();
    assert!(report.is_clean(), "{:?}", report.divergence);
    assert_eq!(report.effects.joints_added, 2);

    // Version 1 and version 2 headers cannot carry joint commands.
    for version in [1u32, 2] {
        match Replay::from_bytes(&wrap_version(&bytes[22..], version)) {
            Err(ReplayError::UnknownCommandTag(tag)) => assert_eq!(tag, 12),
            other => panic!("expected UnknownCommandTag(12) at v{version}, got {other:?}"),
        }
    }
}

#[test]
fn joint_settings_commands_roundtrip_and_older_versions_reject_them() {
    let mut world = seeded_world();
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    recorder
        .step(
            &mut world,
            &[
                ReplayCommand::SpawnBox {
                    zone: 1,
                    center_mm: [0, 100, 0],
                    half_mm: [25, 25, 25],
                    velocity_mm_s: [0, 0, 0],
                    mass: 1,
                    asset: 0,
                },
                ReplayCommand::SpawnBox {
                    zone: 1,
                    center_mm: [300, 100, 0],
                    half_mm: [25, 25, 25],
                    velocity_mm_s: [0, 0, 0],
                    mass: 1,
                    asset: 0,
                },
            ],
        )
        .unwrap();
    recorder
        .step(
            &mut world,
            &[ReplayCommand::AddJoint {
                zone: 1,
                a: 1,
                b: 2,
                kind: JointKind::Distance {
                    anchor_a_mm: [0, 0, 0],
                    anchor_b_mm: [0, 0, 0],
                    rest_mm: 300,
                },
            }],
        )
        .unwrap();
    let some = ReplayCommand::SetJointSettings {
        id: 1,
        settings: WorldJointSettings {
            limits_urad: Some([-120_000, 300_000]),
            motor: Some(trit_world::WorldJointMotor {
                target_velocity_mrad_s: 1_500,
                max_torque_mnm: 2_500,
            }),
            break_impulse: Some(1_234),
            collide_connected: true,
        },
    };
    recorder
        .step(&mut world, std::slice::from_ref(&some))
        .unwrap();
    let none = ReplayCommand::SetJointSettings {
        id: 1,
        settings: WorldJointSettings {
            limits_urad: None,
            motor: None,
            break_impulse: None,
            collide_connected: false,
        },
    };
    recorder
        .step(&mut world, std::slice::from_ref(&none))
        .unwrap();
    let replay = recorder.finish();

    let bytes = replay.to_bytes();
    assert_eq!(&bytes[10..14], &10u32.to_le_bytes());
    let decoded = Replay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(decoded.frames()[2].commands()[0], some);
    assert_eq!(decoded.frames()[3].commands()[0], none);
    assert_eq!(decoded.to_bytes(), bytes, "byte-identical re-encoding");
    let report = decoded.play().unwrap();
    assert!(report.is_clean(), "{:?}", report.divergence);
    assert_eq!(report.effects.changed, 2);

    // Version 4 predates SetJointSettings and must reject its tag.
    match Replay::from_bytes(&wrap_version(&bytes[22..], 4)) {
        Err(ReplayError::UnknownCommandTag(tag)) => assert_eq!(tag, 17),
        other => panic!("expected UnknownCommandTag(17) at v4, got {other:?}"),
    }
}

#[test]
fn malformed_joint_settings_commands_are_rejected() {
    let (text, digest) = valid_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x46; 16]);
    let settings_payload = |has_break: u8,
                            threshold: i64,
                            collide: u8,
                            limits: Option<[i64; 2]>,
                            motor: Option<(i64, i64)>| {
        let mut payload = head(DT, &text, digest, 1);
        frame_head(&mut payload, 0, frame_digest, 1);
        payload.push(17);
        push_u64(&mut payload, 1);
        payload.push(has_break);
        payload.extend_from_slice(&threshold.to_le_bytes());
        payload.push(collide);
        payload.push(u8::from(limits.is_some()));
        let [limit_min, limit_max] = limits.unwrap_or([0, 0]);
        payload.extend_from_slice(&limit_min.to_le_bytes());
        payload.extend_from_slice(&limit_max.to_le_bytes());
        payload.push(u8::from(motor.is_some()));
        let (target, torque) = motor.unwrap_or((0, 0));
        payload.extend_from_slice(&target.to_le_bytes());
        payload.extend_from_slice(&torque.to_le_bytes());
        payload
    };

    // Cut short inside the fixed-width settings body.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(17);
    push_u64(&mut payload, 1);
    payload.extend_from_slice(&[0u8; 9]);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::Truncated)
    ));

    // Every presence flag must be 0 or 1.
    let base = settings_payload(0, 0, 0, None, None);
    let cmd = base.len() - 53;
    let flag_offsets = [
        cmd + 1 + 8,                      // has_break
        cmd + 1 + 8 + 1 + 8,              // collide_connected
        cmd + 1 + 8 + 1 + 8 + 1,          // has_limits
        cmd + 1 + 8 + 1 + 8 + 1 + 1 + 16, // has_motor
    ];
    for offset in flag_offsets {
        let mut bad = base.clone();
        bad[offset] = 2;
        match Replay::from_bytes(&wrap(&bad)) {
            Err(ReplayError::InvalidJointFlag(2)) => {}
            other => panic!("expected InvalidJointFlag(2), got {other:?}"),
        }
    }
    assert_eq!(
        ReplayError::InvalidJointFlag(2).to_string(),
        "joint settings flag must be 0 or 1, found 2"
    );

    // Absent fields must be zero, present thresholds non-negative, limits
    // ordered and torque non-negative.
    for payload in [
        settings_payload(0, 7, 0, None, None),
        settings_payload(1, -5, 0, None, None),
        settings_payload(1, i64::MIN, 1, None, None),
        settings_payload(0, 0, 0, Some([7, 0]), None),
        settings_payload(0, 0, 0, None, Some((1, -5))),
    ] {
        assert!(
            matches!(
                Replay::from_bytes(&wrap(&payload)),
                Err(ReplayError::InvalidJointSettings)
            ),
            "bad settings should be rejected"
        );
    }
    // Absent limits/motor must carry zero payload words.
    let mut bad_absent_limits = head(DT, &text, digest, 1);
    frame_head(&mut bad_absent_limits, 0, frame_digest, 1);
    bad_absent_limits.push(17);
    push_u64(&mut bad_absent_limits, 1);
    bad_absent_limits.push(0);
    bad_absent_limits.extend_from_slice(&0i64.to_le_bytes());
    bad_absent_limits.push(0);
    bad_absent_limits.push(0);
    bad_absent_limits.extend_from_slice(&1i64.to_le_bytes());
    bad_absent_limits.extend_from_slice(&0i64.to_le_bytes());
    bad_absent_limits.push(0);
    bad_absent_limits.extend_from_slice(&0i64.to_le_bytes());
    bad_absent_limits.extend_from_slice(&0i64.to_le_bytes());
    assert!(matches!(
        Replay::from_bytes(&wrap(&bad_absent_limits)),
        Err(ReplayError::InvalidJointSettings)
    ));
    assert_eq!(
        ReplayError::InvalidJointSettings.to_string(),
        "joint settings are out of domain"
    );
}

#[test]
fn version_five_joint_settings_decode_without_limits_or_motor() {
    let (text, digest) = valid_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x47; 16]);
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(17);
    push_u64(&mut payload, 1);
    payload.push(1);
    payload.extend_from_slice(&2500i64.to_le_bytes());
    payload.push(1);
    let old_bytes = wrap_version(&payload, 5);
    let decoded = Replay::from_bytes(&old_bytes).unwrap();
    assert_eq!(
        decoded.frames()[0].commands()[0],
        ReplayCommand::SetJointSettings {
            id: 1,
            settings: WorldJointSettings {
                limits_urad: None,
                motor: None,
                break_impulse: Some(2_500),
                collide_connected: true,
            },
        }
    );
    // Re-encoding upgrades the file to version 10.
    let upgraded = decoded.to_bytes();
    assert_eq!(&upgraded[10..14], &10u32.to_le_bytes());
}

#[test]
fn malformed_joint_specs_are_rejected() {
    let (text, digest) = valid_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x45; 16]);

    // AddJoint with an unknown kind tag.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(12);
    push_u64(&mut payload, 1);
    push_u64(&mut payload, 1);
    push_u64(&mut payload, 2);
    payload.push(9);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::UnknownJointKind(9))
    ));

    // SetJoint whose spring spec is cut short inside its parameters.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(13);
    push_u64(&mut payload, 1);
    payload.push(3);
    payload.extend_from_slice(&[0u8; 40]);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::Truncated)
    ));

    // RemoveJoint with a complete body but a missing trailing id byte.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(14);
    payload.extend_from_slice(&[0u8; 7]);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::Truncated)
    ));
}

#[test]
fn absurd_lengths_are_rejected_before_allocation() {
    let (text, digest) = valid_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x33; 16]);

    // Enormous initial text lengths are refused before the payload length is even
    // compared with the remaining bytes, so nothing is allocated.
    for text_len in [MAX_INITIAL_WORLD_BYTES + 1, u32::MAX as usize] {
        let mut payload = Vec::new();
        push_u64(&mut payload, DT);
        push_u32(&mut payload, text_len as u32);
        match Replay::from_bytes(&wrap(&payload)) {
            Err(ReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "initial world text bytes");
                assert_eq!(value, text_len as u64);
                assert_eq!(max, MAX_INITIAL_WORLD_BYTES as u64);
            }
            other => panic!("expected initial text limit, got {other:?}"),
        }
    }
    // Within the limit but longer than the payload: truncated, no allocation.
    let mut payload = Vec::new();
    push_u64(&mut payload, DT);
    push_u32(&mut payload, 1_000);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::Truncated)
    ));

    // Frame count limits.
    for count in [MAX_FRAMES as u32 + 1, u32::MAX] {
        let payload = head(DT, &text, digest, count);
        match Replay::from_bytes(&wrap(&payload)) {
            Err(ReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "frames");
                assert_eq!(value, count as u64);
                assert_eq!(max, MAX_FRAMES as u64);
            }
            other => panic!("expected frames limit, got {other:?}"),
        }
    }
    // A plausible count without enough frame bytes is rejected as truncated before
    // reserving the frame vector.
    assert!(matches!(
        Replay::from_bytes(&wrap(&head(DT, &text, digest, 3))),
        Err(ReplayError::Truncated)
    ));

    // Command count limits within the first frame.
    for count in [MAX_COMMANDS_PER_FRAME as u32 + 1, u32::MAX] {
        let mut payload = head(DT, &text, digest, 1);
        frame_head(&mut payload, 0, frame_digest, count);
        match Replay::from_bytes(&wrap(&payload)) {
            Err(ReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "commands per frame");
                assert_eq!(value, count as u64);
                assert_eq!(max, MAX_COMMANDS_PER_FRAME as u64);
            }
            other => panic!("expected command limit, got {other:?}"),
        }
    }
    // Command count within the limit but more than the remaining bytes.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 5);
    payload.push(8);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::Truncated)
    ));

    // Signal length limit, checked before allocating the string.
    for len in [MAX_SIGNAL_BYTES as u32 + 1, u32::MAX] {
        let mut payload = head(DT, &text, digest, 1);
        frame_head(&mut payload, 0, frame_digest, 1);
        payload.push(8);
        push_u32(&mut payload, len);
        match Replay::from_bytes(&wrap(&payload)) {
            Err(ReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "signal bytes");
                assert_eq!(value, len as u64);
                assert_eq!(max, MAX_SIGNAL_BYTES as u64);
            }
            other => panic!("expected signal limit, got {other:?}"),
        }
    }
    // Signal length within the limit but beyond the payload.
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(8);
    push_u32(&mut payload, 100);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload)),
        Err(ReplayError::Truncated)
    ));

    // Whole-file limit is checked before the magic.
    let huge = vec![0u8; MAX_REPLAY_BYTES + 1];
    match Replay::from_bytes(&huge) {
        Err(ReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "replay bytes");
            assert_eq!(value, (MAX_REPLAY_BYTES + 1) as u64);
            assert_eq!(max, MAX_REPLAY_BYTES as u64);
        }
        other => panic!("expected replay bytes limit, got {other:?}"),
    }
}

#[test]
fn save_load_roundtrip_overwrite_and_failure_cleanup() {
    let dir = TempDir::new("save");
    let target = dir.join("run.tritreplay");
    let first = recording();
    let second = other_recording();
    assert_ne!(first, second);

    // First save: no staging file remains.
    first.save(&target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), first.to_bytes());
    assert_eq!(dir.entry_names(), vec!["run.tritreplay".to_owned()]);
    let loaded = Replay::load(&target).unwrap();
    assert_eq!(loaded, first);
    assert!(loaded.play().unwrap().is_clean());

    // Overwriting an existing file replaces it atomically and keeps the directory clean.
    second.save(&target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), second.to_bytes());
    assert_eq!(dir.entry_names(), vec!["run.tritreplay".to_owned()]);
    assert_eq!(Replay::load(&target).unwrap(), second);

    // Saving onto a directory fails, leaves the directory (and the old file) intact
    // and removes the staged temp file.
    let blocked = dir.join("blocked");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("keep.txt"), b"keep me").unwrap();
    let error = first
        .save(&blocked)
        .expect_err("a directory is not a file destination");
    assert!(matches!(error, ReplayError::Io(_)), "{error}");
    assert!(blocked.is_dir());
    assert_eq!(fs::read(blocked.join("keep.txt")).unwrap(), b"keep me");
    assert_eq!(
        fs::read(&target).unwrap(),
        second.to_bytes(),
        "old file survives"
    );
    assert_eq!(
        dir.entry_names(),
        vec!["blocked".to_owned(), "run.tritreplay".to_owned()],
        "staging file removed"
    );

    // Saving into a missing parent directory fails and leaves nothing behind.
    let missing = dir.join("no-such-dir").join("run.tritreplay");
    let error = first.save(&missing).expect_err("missing parent");
    assert!(matches!(error, ReplayError::Io(_)), "{error}");
    assert_eq!(
        dir.entry_names(),
        vec!["blocked".to_owned(), "run.tritreplay".to_owned()]
    );

    // Loading problems map to explicit errors.
    assert!(matches!(
        Replay::load(dir.join("absent.replay")),
        Err(ReplayError::Io(_))
    ));
    assert!(matches!(Replay::load(&blocked), Err(ReplayError::Io(_))));
    let garbage = dir.join("garbage.bin");
    fs::write(&garbage, b"definitely not a replay").unwrap();
    assert!(matches!(Replay::load(&garbage), Err(ReplayError::BadMagic)));
    assert_eq!(
        dir.entry_names(),
        vec![
            "blocked".to_owned(),
            "garbage.bin".to_owned(),
            "run.tritreplay".to_owned()
        ]
    );

    // A later valid save still works.
    let final_path = dir.join("final.replay");
    first.save(&final_path).unwrap();
    assert_eq!(Replay::load(&final_path).unwrap(), first);
    assert_eq!(fs::read(&final_path).unwrap(), first.to_bytes());
}

#[test]
fn load_rejects_an_oversized_sparse_file_before_reading_it() {
    // A file larger than MAX_REPLAY_BYTES on disk is refused from its metadata; the
    // contents are never read or decoded. Written as a sparse file where supported
    // so the test does not need to materialise 16 MiB of zeros on disk.
    let dir = TempDir::new("oversized");
    let path = dir.join("huge.replay");
    let file = fs::File::create(&path).unwrap();
    file.set_len(MAX_REPLAY_BYTES as u64 + 1).unwrap();
    drop(file);
    match Replay::load(&path) {
        Err(ReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "replay bytes");
            assert_eq!(value, MAX_REPLAY_BYTES as u64 + 1);
            assert_eq!(max, MAX_REPLAY_BYTES as u64);
        }
        other => panic!("expected replay bytes limit, got {other:?}"),
    }
}

#[cfg(windows)]
#[test]
fn windows_locked_destination_keeps_old_file_and_cleans_stage() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = TempDir::new("locked");
    let target = dir.join("run.tritreplay");
    let first = recording();
    let second = other_recording();
    first.save(&target).unwrap();
    let original = fs::read(&target).unwrap();

    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&target)
        .expect("open destination without sharing");
    let error = second
        .save(&target)
        .expect_err("a locked destination must fail the rename");
    assert!(matches!(error, ReplayError::Io(_)), "{error}");
    drop(lock);

    assert_eq!(
        fs::read(&target).unwrap(),
        original,
        "the old replay survives the failed replacement"
    );
    assert_eq!(
        dir.entry_names(),
        vec!["run.tritreplay".to_owned()],
        "the staged temp file was removed"
    );
    assert_eq!(Replay::load(&target).unwrap(), first);

    // After unlocking, retrying the same save succeeds and replaces the file.
    second.save(&target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), second.to_bytes());
    assert_eq!(Replay::load(&target).unwrap(), second);
    assert_eq!(dir.entry_names(), vec!["run.tritreplay".to_owned()]);
}

#[test]
fn set_joint_angle_command_roundtrips_and_requires_version_seven() {
    let (text, digest) = valid_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x48; 16]);
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(18);
    push_u64(&mut payload, 7);
    payload.extend_from_slice(&(-123_456i64).to_le_bytes());
    let decoded = Replay::from_bytes(&wrap(&payload)).unwrap();
    assert_eq!(
        decoded.frames()[0].commands()[0],
        ReplayCommand::SetJointAngle {
            id: 7,
            angle_urad: -123_456,
        }
    );
    let bytes = decoded.to_bytes();
    assert_eq!(&bytes[10..14], &10u32.to_le_bytes());
    assert_eq!(Replay::from_bytes(&bytes).unwrap(), decoded);

    match Replay::from_bytes(&wrap_version(&payload, 6)) {
        Err(ReplayError::UnknownCommandTag(tag)) => assert_eq!(tag, 18),
        other => panic!("expected UnknownCommandTag(18) at v6, got {other:?}"),
    }
    let mut truncated = payload.clone();
    truncated.pop();
    assert!(matches!(
        Replay::from_bytes(&wrap(&truncated)),
        Err(ReplayError::Truncated)
    ));
}

#[test]
fn set_body_friction_command_roundtrips_and_requires_version_eight() {
    let (text, digest) = valid_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x49; 16]);
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 1);
    payload.push(19);
    push_u64(&mut payload, 1);
    push_u64(&mut payload, 3);
    payload.extend_from_slice(&250u16.to_le_bytes());
    let decoded = Replay::from_bytes(&wrap(&payload)).unwrap();
    assert_eq!(
        decoded.frames()[0].commands()[0],
        ReplayCommand::SetBodyFriction {
            zone: 1,
            body: 3,
            friction_permille: 250,
        }
    );
    let bytes = decoded.to_bytes();
    assert_eq!(&bytes[10..14], &10u32.to_le_bytes());
    assert_eq!(Replay::from_bytes(&bytes).unwrap(), decoded);

    // Version 8 files carrying body friction still decode unchanged.
    assert_eq!(
        Replay::from_bytes(&wrap_version(&payload, 8)).unwrap(),
        decoded
    );
    match Replay::from_bytes(&wrap_version(&payload, 7)) {
        Err(ReplayError::UnknownCommandTag(tag)) => assert_eq!(tag, 19),
        other => panic!("expected UnknownCommandTag(19) at v7, got {other:?}"),
    }

    let mut too_large = payload.clone();
    let len = too_large.len();
    too_large[len - 2..].copy_from_slice(&1001u16.to_le_bytes());
    assert!(matches!(
        Replay::from_bytes(&wrap(&too_large)),
        Err(ReplayError::InvalidBodyFriction(1001))
    ));

    let mut truncated = payload.clone();
    truncated.pop();
    assert!(matches!(
        Replay::from_bytes(&wrap(&truncated)),
        Err(ReplayError::Truncated)
    ));
}

#[test]
fn sleep_and_static_friction_commands_roundtrip_and_require_version_nine() {
    let (text, digest) = valid_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x4a; 16]);
    let mut payload = head(DT, &text, digest, 1);
    frame_head(&mut payload, 0, frame_digest, 3);
    let commands_start = payload.len();

    payload.push(20);
    payload.push(1);

    payload.push(21);
    push_u64(&mut payload, 1);
    push_u64(&mut payload, 3);
    payload.push(1);

    payload.push(22);
    push_u64(&mut payload, 1);
    push_u64(&mut payload, 2);
    payload.extend_from_slice(&250u16.to_le_bytes());

    let decoded = Replay::from_bytes(&wrap(&payload)).unwrap();
    assert_eq!(
        decoded.frames()[0].commands(),
        &[
            ReplayCommand::SetWorldSleeping { enabled: true },
            ReplayCommand::SetBodySleeping {
                zone: 1,
                body: 3,
                sleeping: true,
            },
            ReplayCommand::SetStaticFriction {
                zone: 1,
                id: 2,
                friction_permille: 250,
            },
        ]
    );
    let bytes = decoded.to_bytes();
    assert_eq!(&bytes[10..14], &10u32.to_le_bytes());
    assert_eq!(Replay::from_bytes(&bytes).unwrap(), decoded);

    match Replay::from_bytes(&wrap_version(&payload, 8)) {
        Err(ReplayError::UnknownCommandTag(tag)) => assert_eq!(tag, 20),
        other => panic!("expected UnknownCommandTag(20) at v8, got {other:?}"),
    }

    // Invalid sleep flag bytes are rejected for both tag 20 and tag 21.
    let mut bad_world_flag = payload.clone();
    bad_world_flag[commands_start + 1] = 2;
    assert!(matches!(
        Replay::from_bytes(&wrap(&bad_world_flag)),
        Err(ReplayError::InvalidSleepFlag(2))
    ));
    let mut bad_body_flag = payload.clone();
    bad_body_flag[commands_start + 2 + 17] = 2;
    assert!(matches!(
        Replay::from_bytes(&wrap(&bad_body_flag)),
        Err(ReplayError::InvalidSleepFlag(2))
    ));

    // Static friction above 1000 is rejected by the codec.
    let mut too_large = payload.clone();
    let len = too_large.len();
    too_large[len - 2..].copy_from_slice(&1001u16.to_le_bytes());
    assert!(matches!(
        Replay::from_bytes(&wrap(&too_large)),
        Err(ReplayError::InvalidStaticFriction(1001))
    ));

    let mut truncated = payload.clone();
    truncated.pop();
    assert!(matches!(
        Replay::from_bytes(&wrap(&truncated)),
        Err(ReplayError::Truncated)
    ));
}

#[test]
fn advanced_physics_commands_roundtrip_and_require_version_ten() {
    let mut world = seeded_world();
    let mut recorder = ReplayRecorder::new(&world, DT).unwrap();
    let commands = vec![
        ReplayCommand::SpawnCapsule {
            zone: 1,
            center_mm: [0, 100, 0],
            radius_mm: 10,
            half_height_mm: 20,
            velocity_mm_s: [0, 0, 0],
            mass: 5,
            layer: 2,
            mask: 0x00ff,
            asset: 11,
        },
        ReplayCommand::SetBodyFilter {
            zone: 1,
            body: 1,
            layer: 3,
            mask: 0x0f0f,
        },
        ReplayCommand::ResizeBodyBox {
            zone: 1,
            body: 1,
            half_mm: [12, 12, 12],
        },
        ReplayCommand::ResizeBodyCapsule {
            zone: 1,
            body: 1,
            radius_mm: 12,
            half_height_mm: 12,
        },
        ReplayCommand::ApplyBodyImpulse {
            zone: 1,
            body: 1,
            impulse_mass_mm_s: [10, 0, 0],
            offset_mm: [0, 2, 0],
        },
        ReplayCommand::ApplyBodyAngularImpulse {
            zone: 1,
            body: 1,
            torque_impulse: [0, 0, 5],
        },
        ReplayCommand::WakeAllBodies,
        ReplayCommand::AddStaticCapsule {
            zone: 1,
            center_mm: [500, 100, 0],
            radius_mm: 20,
            half_height_mm: 30,
            layer: 3,
            mask: 0x0f0f,
            asset: 12,
        },
        ReplayCommand::MoveStatic {
            zone: 1,
            id: 1,
            min_mm: [580, 50, -20],
            max_mm: [620, 150, 20],
        },
        ReplayCommand::SetStaticFilter {
            zone: 1,
            id: 1,
            layer: 5,
            mask: 7,
        },
        ReplayCommand::SetStaticAsset {
            zone: 1,
            id: 1,
            asset: 55,
        },
        ReplayCommand::SetStaticRollingGrip {
            zone: 1,
            id: 1,
            grip_permille: 600,
        },
        ReplayCommand::AddPlatform {
            zone: 1,
            min_mm: [-500, 0, -500],
            max_mm: [500, 40, 500],
            velocity_mm_s: [100, 0, 0],
            layer: 1,
            mask: 0xffff,
        },
        ReplayCommand::AddCapsulePlatform {
            zone: 1,
            center_mm: [0, 500, 0],
            radius_mm: 25,
            half_height_mm: 50,
            velocity_mm_s: [0, 50, 0],
            layer: 1,
            mask: 0xffff,
        },
        ReplayCommand::SetPlatformVelocity {
            id: 2,
            velocity_mm_s: [-20, 5, 0],
        },
        ReplayCommand::SetPlatformFriction {
            id: 2,
            friction_permille: 350,
        },
        ReplayCommand::SetPlatformRollingGrip {
            id: 2,
            grip_permille: 450,
        },
        ReplayCommand::AddTrigger {
            zone: 1,
            min_mm: [-50, -50, -50],
            max_mm: [50, 50, 50],
        },
        ReplayCommand::RemoveTrigger { id: 1 },
        ReplayCommand::SetBounds {
            zone: 1,
            bounds: Some(([-900, -100, -900], [900, 600, 900])),
        },
        ReplayCommand::ClearFields,
        ReplayCommand::ClearJoints,
    ];
    recorder.step(&mut world, &commands).unwrap();
    let replay = recorder.finish();
    let bytes = replay.to_bytes();
    assert_eq!(&bytes[10..14], &10u32.to_le_bytes());
    let decoded = Replay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded.frames()[0].commands(), commands.as_slice());
    assert_eq!(decoded.to_bytes(), bytes);

    // A version-9 file cannot carry any v10 tag.
    match Replay::from_bytes(&wrap_version(&bytes[22..], 9)) {
        Err(ReplayError::UnknownCommandTag(tag)) => assert_eq!(tag, 23),
        other => panic!("expected UnknownCommandTag(23) at v9, got {other:?}"),
    }
}

#[test]
fn malformed_v10_commands_are_rejected() {
    let (text, digest) = valid_head_parts();
    let frame_digest = WorldDigest::from_bytes([0x56; 16]);

    let payload_for = |tag: u8, body: &[u8]| {
        let mut payload = head(DT, &text, digest, 1);
        frame_head(&mut payload, 0, frame_digest, 1);
        payload.push(tag);
        payload.extend_from_slice(body);
        payload
    };

    // SetStaticRollingGrip above 1000‰.
    let mut body = Vec::new();
    push_u64(&mut body, 1);
    push_u64(&mut body, 1);
    body.extend_from_slice(&1001u16.to_le_bytes());
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload_for(34, &body))),
        Err(ReplayError::InvalidStaticGrip(1001))
    ));

    // SetPlatformFriction above 1000‰.
    let mut body = Vec::new();
    push_u64(&mut body, 2);
    body.extend_from_slice(&1001u16.to_le_bytes());
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload_for(38, &body))),
        Err(ReplayError::InvalidPlatformFriction(1001))
    ));

    // SetPlatformRollingGrip above 1000‰.
    let mut body = Vec::new();
    push_u64(&mut body, 2);
    body.extend_from_slice(&1001u16.to_le_bytes());
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload_for(39, &body))),
        Err(ReplayError::InvalidPlatformGrip(1001))
    ));

    // SetBounds with a flag byte other than 0 or 1.
    let mut body = Vec::new();
    push_u64(&mut body, 1);
    body.push(2);
    body.extend_from_slice(&[0u8; 48]);
    assert!(matches!(
        Replay::from_bytes(&wrap(&payload_for(42, &body))),
        Err(ReplayError::InvalidBoundsFlag(2))
    ));
}
