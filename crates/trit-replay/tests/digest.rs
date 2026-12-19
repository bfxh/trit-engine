//! World digest behaviour through the public API (FNV vectors live in the unit tests).

use trit_replay::{apply_command, digest_world, ParseDigestError, ReplayCommand, WorldDigest};
use trit_world::World;

fn seeded_world() -> World {
    let mut world = World::new(2_000);
    world.zone_mut(1);
    world
}

#[test]
fn digest_display_hex_parse_and_bytes_roundtrip() {
    let world = seeded_world();
    let digest = digest_world(&world);

    let hex = digest.to_hex();
    assert_eq!(hex.len(), 32);
    assert!(hex
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(digest.to_string(), hex);
    assert_eq!(format!("{digest}"), hex);

    assert_eq!(hex.parse::<WorldDigest>().unwrap(), digest);
    assert_eq!(WorldDigest::from_hex(&hex).unwrap(), digest);
    assert_eq!(hex.to_uppercase().parse::<WorldDigest>().unwrap(), digest);
    assert_eq!(format!("{digest}").parse::<WorldDigest>().unwrap(), digest);

    let bytes = digest.as_bytes();
    assert_eq!(WorldDigest::from_bytes(bytes), digest);
    // Big-endian halves print most significant first.
    assert_eq!(
        format!(
            "{:016x}{:016x}",
            u64::from_be_bytes(bytes[..8].try_into().unwrap()),
            u64::from_be_bytes(bytes[8..].try_into().unwrap())
        ),
        hex
    );

    let bads = [
        String::new(),
        "00".to_owned(),
        hex[..31].to_owned(),
        format!("{hex}0"),
        format!("{hex}g"),
        format!(" {}", &hex[..31]),
        format!("{hex} "),
    ];
    for bad in &bads {
        assert_eq!(
            bad.parse::<WorldDigest>().unwrap_err(),
            ParseDigestError,
            "{bad:?}"
        );
        assert_eq!(WorldDigest::from_hex(bad).unwrap_err(), ParseDigestError);
    }
    assert_eq!(
        ParseDigestError.to_string(),
        "expected 32 hexadecimal digits"
    );
}

#[test]
fn digest_is_stable_for_equal_texts_and_changes_with_world_state() {
    let mut world = seeded_world();
    let d0 = digest_world(&world);
    assert_eq!(digest_world(&world), d0, "same world, same digest");

    // Same canonical text in another world instance gives the same digest.
    let reloaded = World::from_scene_text(&world.to_scene_text()).unwrap();
    assert_eq!(digest_world(&reloaded), d0);

    // Spawn changes the digest.
    let d1 = {
        apply_command(
            &mut world,
            &ReplayCommand::SpawnBox {
                zone: 1,
                center_mm: [0, 100, 0],
                half_mm: [50, 50, 50],
                velocity_mm_s: [0, 0, 0],
                mass: 1,
                asset: 0,
            },
        )
        .unwrap();
        digest_world(&world)
    };
    assert_ne!(d1, d0);
    assert_eq!(digest_world(&reloaded), d0, "earlier digest unchanged");

    // Teleport changes the digest.
    apply_command(
        &mut world,
        &ReplayCommand::Teleport {
            zone: 1,
            body: 1,
            center_mm: [10, 100, 0],
        },
    )
    .unwrap();
    let d2 = digest_world(&world);
    assert_ne!(d2, d1);

    // A tick changes the digest even with no commands: the ticks counter is scene text.
    world.tick(1_000_000);
    let d3 = digest_world(&world);
    assert_ne!(d3, d2);
    assert_eq!(digest_world(&world), d3);

    // Round-tripping through scene text preserves the digest.
    let text = world.to_scene_text();
    let restored = World::from_scene_text(&text).unwrap();
    assert_eq!(restored.to_scene_text(), text);
    assert_eq!(digest_world(&restored), d3);

    // Despawn changes the digest again.
    apply_command(&mut world, &ReplayCommand::Despawn { zone: 1, body: 1 }).unwrap();
    assert_ne!(digest_world(&world), d3);
}

#[test]
fn equal_command_sequences_on_separate_worlds_produce_equal_digests_and_text() {
    let build = || {
        let mut world = seeded_world();
        apply_command(
            &mut world,
            &ReplayCommand::AddStatic {
                zone: 1,
                min_mm: [-500, -50, -500],
                max_mm: [500, 0, 500],
                asset: 2,
            },
        )
        .unwrap();
        apply_command(
            &mut world,
            &ReplayCommand::SpawnBox {
                zone: 1,
                center_mm: [0, 100, 0],
                half_mm: [25, 25, 25],
                velocity_mm_s: [300, 0, 0],
                mass: 1,
                asset: 0,
            },
        )
        .unwrap();
        world.tick(16_666_666);
        world
    };
    let a = build();
    let b = build();
    assert_eq!(a.to_scene_text(), b.to_scene_text());
    assert_eq!(digest_world(&a), digest_world(&b));
}
