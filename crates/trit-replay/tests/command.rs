//! Replay commands: validation, effects, zone rules and the broad-phase cell budget.

use trit_replay::{
    apply_command, digest_world, ReplayCommand, ReplayEffect, ReplayError, MAX_BOX_CELLS,
    MAX_SIGNAL_BYTES,
};
use trit_world::{
    FieldKind, FieldSpec, JointKind, World, WorldJointSettings, IDENTITY_ORIENTATION_Q30,
    LAYER_DEFAULT, MAX_BODY_SPIN_MRAD_S, QUAT_ONE,
};

fn world_with_zones() -> World {
    let mut world = World::new(2_000);
    world.zone_mut(1);
    world.zone_mut(2);
    world
}

fn spawn_box(zone: u64, center_mm: [i64; 3]) -> ReplayCommand {
    ReplayCommand::SpawnBox {
        zone,
        center_mm,
        half_mm: [10, 10, 10],
        velocity_mm_s: [1, 2, 3],
        mass: 5,
        asset: 9,
    }
}

fn add_static(zone: u64) -> ReplayCommand {
    ReplayCommand::AddStatic {
        zone,
        min_mm: [-100, -10, -100],
        max_mm: [100, 10, 100],
        asset: 42,
    }
}

fn assert_err_unchanged(
    world: &mut World,
    command: &ReplayCommand,
    check: impl Fn(&ReplayError) -> bool,
) {
    let before_text = world.to_scene_text();
    let before_digest = digest_world(world);
    let error = apply_command(world, command).expect_err("command must fail");
    assert!(check(&error), "unexpected error: {error}");
    assert_eq!(
        world.to_scene_text(),
        before_text,
        "failed command changed the world"
    );
    assert_eq!(digest_world(world), before_digest);
}

#[test]
fn every_command_kind_applies_with_the_expected_effect() {
    let mut world = world_with_zones();

    // SpawnBox: fields land on the body, layer/mask are the world defaults.
    let effect = apply_command(&mut world, &spawn_box(1, [0, 100, 0])).unwrap();
    assert_eq!(effect, ReplayEffect::Body(1));
    {
        let body = world.zone(1).and_then(|zone| zone.body(1)).expect("body 1");
        assert_eq!(body.center_mm, [0, 100, 0]);
        assert_eq!(body.half_mm, [10, 10, 10]);
        assert_eq!(body.velocity_mm_s, [1, 2, 3]);
        assert_eq!(body.mass, 5);
        assert_eq!(body.asset, 9);
        assert_eq!(body.layer, LAYER_DEFAULT);
        assert_eq!(body.mask, u16::MAX);
    }
    assert!(
        world.zone(2).unwrap().bodies().is_empty(),
        "other zones untouched"
    );

    // AddStatic: stable id and asset round-trip.
    let effect = apply_command(&mut world, &add_static(1)).unwrap();
    assert_eq!(effect, ReplayEffect::Static(1));
    assert_eq!(world.zone(1).unwrap().statics().len(), 1);
    assert_eq!(world.static_asset(1), Some(42));

    // Teleport, SetVelocity, SetBodyAsset: in-place changes.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::Teleport {
                zone: 1,
                body: 1,
                center_mm: [200, 300, 400],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        world.zone(1).unwrap().body(1).unwrap().center_mm,
        [200, 300, 400]
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetVelocity {
                zone: 1,
                body: 1,
                velocity_mm_s: [-7, 8, -9],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        world.zone(1).unwrap().body(1).unwrap().velocity_mm_s,
        [-7, 8, -9]
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodyAsset {
                zone: 1,
                body: 1,
                asset: 77,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.zone(1).unwrap().body(1).unwrap().asset, 77);
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodyFriction {
                zone: 1,
                body: 1,
                friction_permille: 250,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        world.zone(1).unwrap().body(1).unwrap().friction_permille,
        250
    );

    // Signal: emits text, never changes the world.
    let before = digest_world(&world);
    let text = "hello\n世界\t✓".to_owned();
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::Signal(text.clone())).unwrap(),
        ReplayEffect::Signal(text)
    );
    assert_eq!(digest_world(&world), before);

    // RemoveStatic and Despawn.
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::RemoveStatic { zone: 1, id: 1 }).unwrap(),
        ReplayEffect::Changed
    );
    assert!(world.zone(1).unwrap().statics().is_empty());
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::Despawn { zone: 1, body: 1 }).unwrap(),
        ReplayEffect::Changed
    );
    assert!(world.zone(1).unwrap().body(1).is_none());

    // Ids are world-wide and never reused, so the next spawn is body 2.
    assert_eq!(
        apply_command(&mut world, &spawn_box(2, [0, 0, 0])).unwrap(),
        ReplayEffect::Body(2)
    );
}

#[test]
fn zone_zero_and_unknown_zones_are_rejected_without_creating_zones() {
    let mut world = world_with_zones();
    let zone_commands = |zone: u64| -> Vec<ReplayCommand> {
        vec![
            spawn_box(zone, [0, 0, 0]),
            ReplayCommand::Despawn { zone, body: 1 },
            ReplayCommand::Teleport {
                zone,
                body: 1,
                center_mm: [0, 0, 0],
            },
            ReplayCommand::SetVelocity {
                zone,
                body: 1,
                velocity_mm_s: [0, 0, 0],
            },
            ReplayCommand::SetBodyAsset {
                zone,
                body: 1,
                asset: 1,
            },
            add_static(zone),
            ReplayCommand::RemoveStatic { zone, id: 1 },
        ]
    };

    for zone in [0u64, 3, u64::MAX] {
        for command in zone_commands(zone) {
            let expected_zone = zone;
            assert_err_unchanged(
                &mut world,
                &command,
                |error| matches!(error, ReplayError::ZoneNotFound(z) if *z == expected_zone),
            );
        }
        assert!(
            world.zone(zone).is_none(),
            "zone {zone} was created implicitly"
        );
    }

    // Zone 0 gets its own message; unknown zones name themselves.
    assert_eq!(
        ReplayError::ZoneNotFound(0).to_string(),
        "zone 0 is not a valid zone"
    );
    assert_eq!(
        ReplayError::ZoneNotFound(3).to_string(),
        "zone 3 does not exist"
    );

    // A mod-style spawn into a zone nobody created is refused: the caller must
    // seed zones (the same rule as the editor), not rely on World::spawn.
    let mut fresh = World::new(2_000);
    let before = fresh.to_scene_text();
    let error = apply_command(&mut fresh, &spawn_box(7, [0, 500, 0])).unwrap_err();
    assert!(matches!(error, ReplayError::ZoneNotFound(7)), "{error}");
    assert_eq!(fresh.to_scene_text(), before);
    assert!(fresh.zone(7).is_none());
    assert!(fresh.zones().is_empty());
}

#[test]
fn invalid_geometry_is_rejected_before_mutation() {
    let mut world = world_with_zones();
    apply_command(&mut world, &spawn_box(1, [0, 100, 0])).unwrap();
    apply_command(&mut world, &add_static(1)).unwrap();

    // SpawnBox: half extents must be strictly positive.
    for half in [[0, 10, 10], [10, -1, 10], [10, 10, i64::MIN]] {
        let command = ReplayCommand::SpawnBox {
            zone: 1,
            center_mm: [0, 0, 0],
            half_mm: half,
            velocity_mm_s: [0; 3],
            mass: 1,
            asset: 0,
        };
        assert_err_unchanged(
            &mut world,
            &command,
            |error| matches!(error, ReplayError::NonPositiveHalf(h) if *h == half),
        );
    }

    // SpawnBox: center +/- half must stay inside i64.
    for (center, half, axis) in [
        ([i64::MAX, 0, 0], [1, 1, 1], 0usize),
        ([0, i64::MIN, 0], [1, 1, 1], 1usize),
        ([0, 0, i64::MIN + 5], [10, 10, 10], 2usize),
    ] {
        let command = ReplayCommand::SpawnBox {
            zone: 1,
            center_mm: center,
            half_mm: half,
            velocity_mm_s: [0; 3],
            mass: 1,
            asset: 0,
        };
        assert_err_unchanged(
            &mut world,
            &command,
            |error| matches!(error, ReplayError::CoordinateOverflow { axis: a } if *a == axis),
        );
    }

    // AddStatic: min <= max on every axis.
    for (min, max, axis) in [
        ([10, 0, 0], [0, 0, 0], 0usize),
        ([0, 5, 0], [0, 4, 0], 1usize),
        ([0, 0, 10], [0, 0, 5], 2usize),
    ] {
        let command = ReplayCommand::AddStatic {
            zone: 1,
            min_mm: min,
            max_mm: max,
            asset: 0,
        };
        assert_err_unchanged(
            &mut world,
            &command,
            |error| matches!(error, ReplayError::InvertedBounds { axis: a } if *a == axis),
        );
    }

    // AddStatic: max - min must fit in i64.
    for (min, max, axis) in [
        ([i64::MIN, 0, 0], [i64::MAX, 0, 0], 0usize),
        ([0, -1, 0], [0, i64::MAX, 0], 1usize),
        ([0, 0, i64::MIN], [0, 0, 0], 2usize),
    ] {
        let command = ReplayCommand::AddStatic {
            zone: 1,
            min_mm: min,
            max_mm: max,
            asset: 0,
        };
        assert_err_unchanged(
            &mut world,
            &command,
            |error| matches!(error, ReplayError::CoordinateOverflow { axis: a } if *a == axis),
        );
    }

    // Teleport: center +/- the existing body's half must fit in i64.
    for (center, axis) in [([i64::MAX, 0, 0], 0usize), ([0, i64::MIN, 0], 1usize)] {
        let command = ReplayCommand::Teleport {
            zone: 1,
            body: 1,
            center_mm: center,
        };
        assert_err_unchanged(
            &mut world,
            &command,
            |error| matches!(error, ReplayError::CoordinateOverflow { axis: a } if *a == axis),
        );
    }

    // The still-live body and static kept their original values.
    let body = world.zone(1).unwrap().body(1).unwrap();
    assert_eq!(body.center_mm, [0, 100, 0]);
    assert_eq!(world.zone(1).unwrap().statics().len(), 1);
}

#[test]
fn missing_targets_are_rejected_without_mutation() {
    let mut world = world_with_zones();
    // Body 1 lives in zone 2 only.
    apply_command(&mut world, &spawn_box(2, [0, 0, 0])).unwrap();
    apply_command(&mut world, &add_static(2)).unwrap();

    assert_err_unchanged(
        &mut world,
        &ReplayCommand::Despawn { zone: 1, body: 1 },
        |error| matches!(error, ReplayError::BodyNotFound { zone: 1, body: 1 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::Teleport {
            zone: 1,
            body: 1,
            center_mm: [1, 2, 3],
        },
        |error| matches!(error, ReplayError::BodyNotFound { zone: 1, body: 1 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetVelocity {
            zone: 1,
            body: 1,
            velocity_mm_s: [1, 2, 3],
        },
        |error| matches!(error, ReplayError::BodyNotFound { zone: 1, body: 1 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetBodyAsset {
            zone: 1,
            body: 1,
            asset: 5,
        },
        |error| matches!(error, ReplayError::BodyNotFound { zone: 1, body: 1 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetVelocity {
            zone: 2,
            body: 99,
            velocity_mm_s: [1, 2, 3],
        },
        |error| matches!(error, ReplayError::BodyNotFound { zone: 2, body: 99 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::RemoveStatic { zone: 1, id: 1 },
        |error| matches!(error, ReplayError::StaticNotFound { zone: 1, id: 1 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::RemoveStatic { zone: 2, id: 99 },
        |error| matches!(error, ReplayError::StaticNotFound { zone: 2, id: 99 }),
    );

    // The body and static in zone 2 still exist and are untouched.
    let body = world.zone(2).unwrap().body(1).unwrap();
    assert_eq!(body.center_mm, [0, 0, 0]);
    assert_eq!(body.velocity_mm_s, [1, 2, 3]);
    assert_eq!(world.zone(2).unwrap().statics().len(), 1);
}

#[test]
fn enormous_boxes_are_rejected_by_the_broad_phase_cell_budget() {
    let mut world = world_with_zones();
    let before = world.to_scene_text();

    // cell_mm = 2000, half = 101_000: cells [-51, 50] on each axis -> 102^3 cells.
    let too_big = 102u128 * 102 * 102;
    assert!(too_big > u128::from(MAX_BOX_CELLS));
    let spawn = ReplayCommand::SpawnBox {
        zone: 1,
        center_mm: [0, 0, 0],
        half_mm: [101_000, 101_000, 101_000],
        velocity_mm_s: [0; 3],
        mass: 1,
        asset: 0,
    };
    assert_err_unchanged(
        &mut world,
        &spawn,
        |error| matches!(error, ReplayError::BoundsTooLarge { cells } if *cells == too_big),
    );
    let add = ReplayCommand::AddStatic {
        zone: 1,
        min_mm: [-101_000, -101_000, -101_000],
        max_mm: [101_000, 101_000, 101_000],
        asset: 0,
    };
    assert_err_unchanged(
        &mut world,
        &add,
        |error| matches!(error, ReplayError::BoundsTooLarge { cells } if *cells == too_big),
    );
    assert_eq!(world.to_scene_text(), before);
    assert_eq!(world.body_count(), 0);
    assert!(world.zone(1).unwrap().statics().is_empty());
    assert_eq!(world.zone(1).unwrap().grid().len(), 0);

    // A box saturating the cell product is still reported without overflow panic:
    // min [0; 3], max [i64::MAX; 3] has valid i64 widths but ~4.6e15 cells per axis.
    let huge = ReplayCommand::AddStatic {
        zone: 1,
        min_mm: [0; 3],
        max_mm: [i64::MAX; 3],
        asset: 0,
    };
    assert_err_unchanged(
        &mut world,
        &huge,
        |error| matches!(error, ReplayError::BoundsTooLarge { cells } if *cells == u128::MAX),
    );

    // The budget follows the target zone's grid cell size. On a 500 mm grid the
    // same half extent touches 102 cells per axis (rejected); on a 2000 mm grid it
    // touches 26 per axis (17,576 cells, accepted).
    let half = [25_400, 25_400, 25_400];
    let mut coarse = World::new(500);
    coarse.zone_mut(1);
    assert_eq!(coarse.zone(1).unwrap().grid().cell_mm(), 500);
    let command = ReplayCommand::SpawnBox {
        zone: 1,
        center_mm: [0; 3],
        half_mm: half,
        velocity_mm_s: [0; 3],
        mass: 1,
        asset: 0,
    };
    let coarse_before = coarse.to_scene_text();
    assert_err_unchanged(
        &mut coarse,
        &command,
        |error| matches!(error, ReplayError::BoundsTooLarge { cells } if *cells == 102u128.pow(3)),
    );
    assert_eq!(coarse.to_scene_text(), coarse_before);

    let mut fine = World::new(2_000);
    fine.zone_mut(1);
    assert_eq!(
        apply_command(&mut fine, &command).unwrap(),
        ReplayEffect::Body(1),
        "same box on a 2000 mm grid touches only 26^3 cells"
    );
}

#[test]
fn signal_payload_is_bounded_and_does_not_touch_the_world() {
    let mut world = world_with_zones();
    let before = world.to_scene_text();

    let max = "s".repeat(MAX_SIGNAL_BYTES);
    let effect = apply_command(&mut world, &ReplayCommand::Signal(max.clone())).unwrap();
    assert_eq!(effect, ReplayEffect::Signal(max));
    assert_eq!(world.to_scene_text(), before);

    let too_long = ReplayCommand::Signal("s".repeat(MAX_SIGNAL_BYTES + 1));
    assert_err_unchanged(&mut world, &too_long, |error| {
        matches!(
            error,
            ReplayError::LimitExceeded { what: "signal bytes", value, max }
                if *value == (MAX_SIGNAL_BYTES + 1) as u64 && *max == MAX_SIGNAL_BYTES as u64
        )
    });

    // Multi-byte text is measured in UTF-8 bytes, not characters.
    let unicode = "é".repeat(MAX_SIGNAL_BYTES / 2 + 1);
    let too_long_unicode = ReplayCommand::Signal(unicode);
    assert_err_unchanged(&mut world, &too_long_unicode, |error| {
        matches!(
            error,
            ReplayError::LimitExceeded {
                what: "signal bytes",
                ..
            }
        )
    });
}

#[test]
fn field_commands_add_set_and_remove_with_explicit_effects() {
    let mut world = world_with_zones();
    let empty = world.to_scene_text();
    assert!(world.fields().is_empty());

    let gravity = FieldSpec::new(FieldKind::PointGravity {
        center_mm: [0, 500, 0],
        gm_mm3_s2: 1_000_000,
        softening_mm: 100,
        max_accel_mm_s2: 9_800,
    });

    // AddField returns the new id and records zone + spec in the world text.
    let effect = apply_command(
        &mut world,
        &ReplayCommand::AddField {
            zone: 1,
            spec: gravity,
        },
    )
    .unwrap();
    assert_eq!(effect, ReplayEffect::Field(1));
    let with_first = world.to_scene_text();
    assert_ne!(with_first, empty, "field changes the world digest input");
    assert_ne!(
        digest_world(&world),
        digest_world(&World::from_scene_text(&empty).unwrap())
    );
    assert_eq!(world.field(1).unwrap().zone, 1);
    assert_eq!(world.field(1).unwrap().spec, gravity);
    assert!(with_first.contains("field 1 1 1 gravity 0 500 0 1000000 100 9800\n"));

    // A second field gets the next id even when added to another zone.
    let wind = FieldSpec::new(FieldKind::WindDrag {
        velocity_mm_s: [300, 0, 0],
        drag_micro_s: 250_000,
    });
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::AddField {
                zone: 2,
                spec: wind,
            },
        )
        .unwrap(),
        ReplayEffect::Field(2)
    );

    // SetField replaces the spec (including its enabled flag) and changes the digest.
    let before_set = digest_world(&world);
    let disabled_buoyancy = FieldSpec::new(FieldKind::Buoyancy {
        reference_y_mm: 1_000,
        brunt_n2_micro_s2: 40_000,
        max_accel_mm_s2: 500,
    })
    .with_enabled(false);
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetField {
                id: 1,
                spec: disabled_buoyancy,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_ne!(digest_world(&world), before_set);
    assert_eq!(world.field(1).unwrap().spec, disabled_buoyancy);
    assert_eq!(world.field(1).unwrap().zone, 1, "SetField keeps the zone");
    assert!(world
        .to_scene_text()
        .contains("field 1 1 0 buoyancy 1000 40000 500\n"));

    // RemoveField removes exactly that field; the removed id stays retired.
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::RemoveField { id: 2 }).unwrap(),
        ReplayEffect::Changed
    );
    assert!(world.field(2).is_none());
    assert_eq!(world.fields().len(), 1);
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::AddField {
                zone: 1,
                spec: wind,
            },
        )
        .unwrap(),
        ReplayEffect::Field(3),
        "removed ids are not reused"
    );
}

#[test]
fn field_command_errors_leave_the_world_unchanged() {
    let mut world = world_with_zones();
    let gravity = FieldSpec::new(FieldKind::PointGravity {
        center_mm: [0; 3],
        gm_mm3_s2: 1_000,
        softening_mm: 50,
        max_accel_mm_s2: 0,
    });
    let before = world.to_scene_text();

    // AddField to a missing or zero zone.
    for zone in [0u64, 9] {
        assert_err_unchanged(
            &mut world,
            &ReplayCommand::AddField {
                zone,
                spec: gravity,
            },
            |error| matches!(error, ReplayError::ZoneNotFound(z) if *z == zone),
        );
    }

    // SetField / RemoveField naming a field that does not exist.
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetField {
            id: 1,
            spec: gravity,
        },
        |error| matches!(error, ReplayError::FieldNotFound { id: 1 }),
    );
    assert_err_unchanged(&mut world, &ReplayCommand::RemoveField { id: 1 }, |error| {
        matches!(error, ReplayError::FieldNotFound { id: 1 })
    });

    assert_eq!(
        world.to_scene_text(),
        before,
        "failed commands changed nothing"
    );

    // Removing twice: the second removal fails and leaves the rest intact.
    apply_command(
        &mut world,
        &ReplayCommand::AddField {
            zone: 1,
            spec: gravity,
        },
    )
    .unwrap();
    apply_command(&mut world, &ReplayCommand::RemoveField { id: 1 }).unwrap();
    let after = world.to_scene_text();
    assert_err_unchanged(&mut world, &ReplayCommand::RemoveField { id: 1 }, |error| {
        matches!(error, ReplayError::FieldNotFound { id: 1 })
    });
    assert_eq!(world.to_scene_text(), after);
    assert!(!after.contains("field "));

    // Error Display strings are human readable.
    assert_eq!(
        ReplayError::FieldNotFound { id: 7 }.to_string(),
        "field 7 does not exist"
    );
    assert_eq!(
        ReplayError::InvalidFieldEnabled(2).to_string(),
        "field enabled flag must be 0 or 1, found 2"
    );
    assert_eq!(
        ReplayError::UnknownFieldKind(9).to_string(),
        "unknown field kind tag 9"
    );
}

#[test]
fn joint_commands_add_set_and_remove_with_explicit_effects() {
    let mut world = world_with_zones();
    apply_command(&mut world, &spawn_box(1, [0, 0, 0])).unwrap();
    apply_command(&mut world, &spawn_box(1, [300, 0, 0])).unwrap();
    let before = world.to_scene_text();
    assert!(world.joints().is_empty());

    let distance = JointKind::Distance {
        anchor_a_mm: [0, 0, 0],
        anchor_b_mm: [1, 0, 0],
        rest_mm: 299,
    };
    let effect = apply_command(
        &mut world,
        &ReplayCommand::AddJoint {
            zone: 1,
            a: 1,
            b: 2,
            kind: distance,
        },
    )
    .unwrap();
    assert_eq!(effect, ReplayEffect::Joint(1));
    assert_eq!(world.joint(1).unwrap().zone, 1);
    assert_eq!(world.joint(1).unwrap().kind, distance);
    let with_first = world.to_scene_text();
    assert_ne!(with_first, before, "a joint changes the digest input");
    assert!(with_first.contains("joint 1 1 1 2 distance 0 0 0 1 0 0 299\n"));

    // SetJoint replaces the parameters in place and keeps the id.
    let hinge = JointKind::Hinge {
        anchor_a_mm: [0, 0, 0],
        anchor_b_mm: [-10, 0, 0],
        axis_a_micro: [0, 1_000_000, 0],
        axis_b_micro: [0, 1_000_000, 0],
    };
    let before_set = digest_world(&world);
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::SetJoint { id: 1, kind: hinge }).unwrap(),
        ReplayEffect::Changed
    );
    assert_ne!(digest_world(&world), before_set);
    assert_eq!(world.joint(1).unwrap().kind, hinge);
    assert_eq!(
        world.joint(1).unwrap().zone,
        1,
        "SetJoint keeps zone and bodies"
    );

    // RemoveJoint retires the id; a fresh add gets the next id.
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::RemoveJoint { id: 1 }).unwrap(),
        ReplayEffect::Changed
    );
    assert!(world.joint(1).is_none());
    let spring = JointKind::Spring {
        anchor_a_mm: [0, 0, 0],
        anchor_b_mm: [0, 0, 0],
        rest_mm: 300,
        stiffness_n_m: 40,
        damping_ns_m: 4,
    };
    let cross_zone = apply_command(
        &mut world,
        &ReplayCommand::AddJoint {
            zone: 2,
            a: 1,
            b: 2,
            kind: spring,
        },
    );
    assert!(
        matches!(
            cross_zone,
            Err(ReplayError::BodyNotFound { zone: 2, body: 1 })
        ),
        "bodies live in zone 1 only: {cross_zone:?}"
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::AddJoint {
                zone: 1,
                a: 1,
                b: 2,
                kind: spring,
            },
        )
        .unwrap(),
        ReplayEffect::Joint(2),
        "removed ids are not reused"
    );
}

#[test]
fn set_joint_angle_selects_hinge_turn_and_validates() {
    let mut world = world_with_zones();
    apply_command(&mut world, &spawn_box(1, [0, 0, 0])).unwrap();
    apply_command(&mut world, &spawn_box(1, [300, 0, 0])).unwrap();
    let hinge = JointKind::Hinge {
        anchor_a_mm: [0, 0, 0],
        anchor_b_mm: [-300, 0, 0],
        axis_a_micro: [0, 1_000_000, 0],
        axis_b_micro: [0, 1_000_000, 0],
    };
    apply_command(
        &mut world,
        &ReplayCommand::AddJoint {
            zone: 1,
            a: 1,
            b: 2,
            kind: hinge,
        },
    )
    .unwrap();
    assert_eq!(world.hinge_angle_urad(1), Some(0));
    let turn = 6_283_186i64;
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetJointAngle {
                id: 1,
                angle_urad: turn,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        world.hinge_angle_urad(1),
        Some(turn),
        "the setter selects the same wrapped pose on turn 1"
    );
    assert!(
        world.to_scene_text().contains(&format!("angle:{turn}")),
        "the selected turn reaches the scene record"
    );

    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetJointAngle {
            id: 9,
            angle_urad: turn,
        },
        |error| matches!(error, ReplayError::JointNotFound { id: 9 }),
    );
    apply_command(
        &mut world,
        &ReplayCommand::SetJoint {
            id: 1,
            kind: JointKind::Distance {
                anchor_a_mm: [0, 0, 0],
                anchor_b_mm: [0, 0, 0],
                rest_mm: 300,
            },
        },
    )
    .unwrap();
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetJointAngle {
            id: 1,
            angle_urad: turn,
        },
        |error| matches!(error, ReplayError::InvalidJoint),
    );
}

#[test]
fn set_joint_settings_command_validates_and_updates() {
    let mut world = world_with_zones();
    apply_command(&mut world, &spawn_box(1, [0, 0, 0])).unwrap();
    apply_command(&mut world, &spawn_box(1, [300, 0, 0])).unwrap();
    apply_command(
        &mut world,
        &ReplayCommand::AddJoint {
            zone: 1,
            a: 1,
            b: 2,
            kind: JointKind::Distance {
                anchor_a_mm: [0, 0, 0],
                anchor_b_mm: [0, 0, 0],
                rest_mm: 300,
            },
        },
    )
    .unwrap();
    let before = world.to_scene_text();
    let before_digest = digest_world(&world);

    let settings = WorldJointSettings {
        limits_urad: Some([-1_000, 2_000]),
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_500,
            max_torque_mnm: 2_500,
        }),
        break_impulse: Some(500),
        collide_connected: true,
    };
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetJointSettings { id: 1, settings },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.joint(1).unwrap().settings, settings);
    assert_ne!(digest_world(&world), before_digest);
    let updated = world.to_scene_text();
    assert!(updated.contains(
        "distance 0 0 0 0 0 0 300 break:500 collide:1 limits:-1000:2000 motor:1500:2500\n"
    ));

    // Clearing the settings removes the trailing tokens again.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetJointSettings {
                id: 1,
                settings: WorldJointSettings::default(),
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        world.joint(1).unwrap().settings,
        WorldJointSettings::default()
    );
    assert_eq!(world.to_scene_text(), before);

    // Invalid settings and missing joints leave the world unchanged.
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetJointSettings {
            id: 1,
            settings: WorldJointSettings {
                limits_urad: None,
                motor: None,
                break_impulse: Some(-1),
                collide_connected: false,
            },
        },
        |error| matches!(error, ReplayError::InvalidJoint),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetJointSettings { id: 9, settings },
        |error| matches!(error, ReplayError::JointNotFound { id: 9 }),
    );
    assert_eq!(world.to_scene_text(), before);
}

#[test]
fn joint_command_errors_leave_the_world_unchanged() {
    let mut world = world_with_zones();
    apply_command(&mut world, &spawn_box(1, [0, 0, 0])).unwrap();
    apply_command(&mut world, &spawn_box(1, [300, 0, 0])).unwrap();
    let before = world.to_scene_text();
    let distance = JointKind::Distance {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [0; 3],
        rest_mm: 300,
    };

    // AddJoint naming a missing or zero zone.
    for zone in [0u64, 9] {
        assert_err_unchanged(
            &mut world,
            &ReplayCommand::AddJoint {
                zone,
                a: 1,
                b: 2,
                kind: distance,
            },
            |error| matches!(error, ReplayError::ZoneNotFound(z) if *z == zone),
        );
    }

    // AddJoint naming a missing body, the same body twice, or invalid parameters.
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::AddJoint {
            zone: 1,
            a: 1,
            b: 99,
            kind: distance,
        },
        |error| matches!(error, ReplayError::BodyNotFound { zone: 1, body: 99 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::AddJoint {
            zone: 1,
            a: 1,
            b: 1,
            kind: distance,
        },
        |error| matches!(error, ReplayError::InvalidJoint),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::AddJoint {
            zone: 1,
            a: 1,
            b: 2,
            kind: JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: -1,
            },
        },
        |error| matches!(error, ReplayError::InvalidJoint),
    );

    // SetJoint / RemoveJoint naming a joint that does not exist.
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetJoint {
            id: 1,
            kind: distance,
        },
        |error| matches!(error, ReplayError::JointNotFound { id: 1 }),
    );
    assert_err_unchanged(&mut world, &ReplayCommand::RemoveJoint { id: 1 }, |error| {
        matches!(error, ReplayError::JointNotFound { id: 1 })
    });
    assert_eq!(
        world.to_scene_text(),
        before,
        "failed commands changed nothing"
    );

    // Removing twice: the second removal fails and keeps the joint list empty.
    apply_command(
        &mut world,
        &ReplayCommand::AddJoint {
            zone: 1,
            a: 1,
            b: 2,
            kind: distance,
        },
    )
    .unwrap();
    apply_command(&mut world, &ReplayCommand::RemoveJoint { id: 1 }).unwrap();
    let after = world.to_scene_text();
    assert_err_unchanged(&mut world, &ReplayCommand::RemoveJoint { id: 1 }, |error| {
        matches!(error, ReplayError::JointNotFound { id: 1 })
    });
    assert_eq!(world.to_scene_text(), after);
    assert!(!after.contains("joint "));

    // Error Display strings are human readable.
    assert_eq!(
        ReplayError::JointNotFound { id: 7 }.to_string(),
        "joint 7 does not exist"
    );
    assert_eq!(
        ReplayError::InvalidJoint.to_string(),
        "joint command is invalid"
    );
    assert_eq!(
        ReplayError::UnknownJointKind(9).to_string(),
        "unknown joint kind tag 9"
    );
}

#[test]
fn orientation_and_spin_commands_apply_validate_and_normalise() {
    let mut world = world_with_zones();
    assert_eq!(
        apply_command(&mut world, &spawn_box(1, [0, 100, 0])).unwrap(),
        ReplayEffect::Body(1)
    );

    // Non-unit quaternion: the world normalises it, and both current and
    // previous orientation jump together (no interpolation smear).
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodyOrientation {
                zone: 1,
                body: 1,
                orientation_q30: [0, 0, 0, 1],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    {
        let body = world.zone(1).unwrap().body(1).unwrap();
        assert_eq!(body.orientation_q30, IDENTITY_ORIENTATION_Q30);
        assert_eq!(body.prev_orientation_q30, body.orientation_q30);
    }

    // A real rotation lands on the Q30 unit sphere (within rounding).
    let scale = QUAT_ONE as f64;
    let s = (std::f64::consts::FRAC_PI_8.sin() * scale).round() as i32;
    let c = (std::f64::consts::FRAC_PI_8.cos() * scale).round() as i32;
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodyOrientation {
                zone: 1,
                body: 1,
                orientation_q30: [0, 0, s, c],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    {
        let body = world.zone(1).unwrap().body(1).unwrap();
        assert!(
            (body.orientation_q30[2] - s).abs() <= 2,
            "{:?}",
            body.orientation_q30
        );
        assert!(
            (body.orientation_q30[3] - c).abs() <= 2,
            "{:?}",
            body.orientation_q30
        );
        assert_eq!(body.prev_orientation_q30, body.orientation_q30);
    }

    // Spin is written as-is in range and clamped at the world limit.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodySpin {
                zone: 1,
                body: 1,
                spin_mrad_s: [200, -100, 50],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        world
            .zone(1)
            .unwrap()
            .body(1)
            .unwrap()
            .angular_velocity_mrad_s,
        [200, -100, 50]
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodySpin {
                zone: 1,
                body: 1,
                spin_mrad_s: [i64::MAX, i64::MIN, 7],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        world
            .zone(1)
            .unwrap()
            .body(1)
            .unwrap()
            .angular_velocity_mrad_s,
        [MAX_BODY_SPIN_MRAD_S, -MAX_BODY_SPIN_MRAD_S, 7]
    );

    // Missing/foreign targets fail without touching the world.
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetBodyOrientation {
            zone: 0,
            body: 1,
            orientation_q30: [0, 0, 0, QUAT_ONE],
        },
        |error| matches!(error, ReplayError::ZoneNotFound(0)),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetBodySpin {
            zone: 1,
            body: 99,
            spin_mrad_s: [1, 2, 3],
        },
        |error| matches!(error, ReplayError::BodyNotFound { zone: 1, body: 99 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetBodyOrientation {
            zone: 1,
            body: 99,
            orientation_q30: [0, 0, 0, QUAT_ONE],
        },
        |error| matches!(error, ReplayError::BodyNotFound { zone: 1, body: 99 }),
    );
}

#[test]
fn set_body_friction_validates_domain_and_targets() {
    let mut world = world_with_zones();
    assert_eq!(
        apply_command(&mut world, &spawn_box(1, [0, 100, 0])).unwrap(),
        ReplayEffect::Body(1)
    );
    assert_eq!(
        world.zone(1).unwrap().body(1).unwrap().friction_permille,
        trit_world::DEFAULT_BODY_FRICTION_PERMILLE
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodyFriction {
                zone: 1,
                body: 1,
                friction_permille: 1000,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        world.zone(1).unwrap().body(1).unwrap().friction_permille,
        1000
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodyFriction {
                zone: 1,
                body: 1,
                friction_permille: 0,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.zone(1).unwrap().body(1).unwrap().friction_permille, 0);

    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetBodyFriction {
            zone: 1,
            body: 1,
            friction_permille: 1001,
        },
        |error| matches!(error, ReplayError::InvalidBodyFriction(1001)),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetBodyFriction {
            zone: 0,
            body: 1,
            friction_permille: 500,
        },
        |error| matches!(error, ReplayError::ZoneNotFound(0)),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetBodyFriction {
            zone: 1,
            body: 99,
            friction_permille: 500,
        },
        |error| matches!(error, ReplayError::BodyNotFound { zone: 1, body: 99 }),
    );
}

#[test]
fn world_and_body_sleep_commands_validate_and_change_state() {
    let mut world = world_with_zones();
    assert_eq!(
        apply_command(&mut world, &spawn_box(1, [0, 100, 0])).unwrap(),
        ReplayEffect::Body(1)
    );
    assert!(!world.sleep_enabled());
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetWorldSleeping { enabled: true }
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert!(world.sleep_enabled());
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodySleeping {
                zone: 1,
                body: 1,
                sleeping: true,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert!(world.is_sleeping(1, 1));
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodySleeping {
                zone: 1,
                body: 1,
                sleeping: false,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert!(!world.is_sleeping(1, 1));

    // Toggling sleeping off wakes every sleeper.
    assert!(world.sleep_body(1, 1));
    apply_command(
        &mut world,
        &ReplayCommand::SetWorldSleeping { enabled: false },
    )
    .unwrap();
    assert!(!world.sleep_enabled());
    assert!(!world.is_sleeping(1, 1));

    // An immovable body can never sleep.
    let immovable_id = match apply_command(
        &mut world,
        &ReplayCommand::SpawnBox {
            zone: 1,
            center_mm: [300, 100, 0],
            half_mm: [50, 50, 50],
            velocity_mm_s: [0; 3],
            mass: 0,
            asset: 0,
        },
    )
    .unwrap()
    {
        ReplayEffect::Body(id) => id,
        other => panic!("expected spawned immovable body, got {other:?}"),
    };
    assert_eq!(immovable_id, 2);
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetBodySleeping {
            zone: 1,
            body: immovable_id,
            sleeping: true,
        },
        |error| matches!(error, ReplayError::ImmobileBody { zone: 1, body: 2 }),
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodySleeping {
                zone: 1,
                body: immovable_id,
                sleeping: false,
            },
        )
        .unwrap(),
        ReplayEffect::Changed,
        "waking an immovable body is a harmless no-op"
    );

    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetBodySleeping {
            zone: 0,
            body: 1,
            sleeping: true,
        },
        |error| matches!(error, ReplayError::ZoneNotFound(0)),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetBodySleeping {
            zone: 1,
            body: 99,
            sleeping: true,
        },
        |error| matches!(error, ReplayError::BodyNotFound { zone: 1, body: 99 }),
    );
}

#[test]
fn static_friction_command_validates_static_and_domain() {
    let mut world = world_with_zones();
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::AddStatic {
                zone: 1,
                min_mm: [-500, -100, -500],
                max_mm: [500, 0, 500],
                asset: 0,
            },
        )
        .unwrap(),
        ReplayEffect::Static(1)
    );
    assert_eq!(world.static_friction(1), Some(500));
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetStaticFriction {
                zone: 1,
                id: 1,
                friction_permille: 250,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.static_friction(1), Some(250));
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetStaticFriction {
                zone: 1,
                id: 1,
                friction_permille: 0,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.static_friction(1), Some(0));

    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetStaticFriction {
            zone: 1,
            id: 1,
            friction_permille: 1001,
        },
        |error| matches!(error, ReplayError::InvalidStaticFriction(1001)),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetStaticFriction {
            zone: 1,
            id: 99,
            friction_permille: 500,
        },
        |error| matches!(error, ReplayError::StaticNotFound { zone: 1, id: 99 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetStaticFriction {
            zone: 0,
            id: 1,
            friction_permille: 500,
        },
        |error| matches!(error, ReplayError::ZoneNotFound(0)),
    );
}

#[test]
fn advanced_physics_commands_apply_and_report_effects() {
    let mut world = world_with_zones();

    // SpawnCapsule: vertical envelope is [r, r + h, r].
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SpawnCapsule {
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
        )
        .unwrap(),
        ReplayEffect::Body(1)
    );
    {
        let body = world.zone(1).unwrap().body(1).unwrap();
        assert_eq!(body.center_mm, [0, 100, 0]);
        assert_eq!(body.half_mm, [10, 30, 10]);
        assert_eq!(body.layer, 2);
        assert_eq!(body.mask, 0x00ff);
        assert_eq!(body.asset, 11);
        assert_eq!(body.mass, 5);
    }

    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBodyFilter {
                zone: 1,
                body: 1,
                layer: 7,
                mask: 9,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.zone(1).unwrap().body(1).unwrap().layer, 7);
    assert_eq!(world.zone(1).unwrap().body(1).unwrap().mask, 9);

    // ResizeBodyBox keeps the feet at 70 mm: new half_y 15 -> center_y 85.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::ResizeBodyBox {
                zone: 1,
                body: 1,
                half_mm: [20, 15, 25],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    {
        let body = world.zone(1).unwrap().body(1).unwrap();
        assert_eq!(body.center_mm, [0, 85, 0]);
        assert_eq!(body.half_mm, [20, 15, 25]);
    }

    // ResizeBodyCapsule keeps the same 70 mm feet: r=10, h=30 -> half_y 40, center_y 110.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::ResizeBodyCapsule {
                zone: 1,
                body: 1,
                radius_mm: 10,
                half_height_mm: 30,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    {
        let body = world.zone(1).unwrap().body(1).unwrap();
        assert_eq!(body.center_mm, [0, 110, 0]);
        assert_eq!(body.half_mm, [10, 40, 10]);
    }

    // Impulse of 10 mass·(mm/s) on a 5 mass body adds 2 mm/s on x.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::ApplyBodyImpulse {
                zone: 1,
                body: 1,
                impulse_mass_mm_s: [10, 0, 0],
                offset_mm: [0, 5, 0],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.zone(1).unwrap().body(1).unwrap().velocity_mm_s[0], 2);

    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::ApplyBodyAngularImpulse {
                zone: 1,
                body: 1,
                torque_impulse: [0, 0, 100],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::WakeAllBodies).unwrap(),
        ReplayEffect::Changed
    );

    // Capsule static, then translate it and edit its filter, asset and rolling grip.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::AddStaticCapsule {
                zone: 1,
                center_mm: [500, 100, 0],
                radius_mm: 20,
                half_height_mm: 30,
                layer: 3,
                mask: 0x0f0f,
                asset: 12,
            },
        )
        .unwrap(),
        ReplayEffect::Static(1)
    );
    {
        let wall = world
            .zone(1)
            .unwrap()
            .statics()
            .iter()
            .find(|wall| wall.id() == 1)
            .copied()
            .unwrap();
        assert!(wall.shape().is_capsule());
        assert_eq!(wall.layer(), 3);
        assert_eq!(wall.mask(), 0x0f0f);
        assert_eq!(wall.aabb().min, [480, 50, -20]);
        assert_eq!(wall.aabb().max, [520, 150, 20]);
    }
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::MoveStatic {
                zone: 1,
                id: 1,
                min_mm: [580, 50, -20],
                max_mm: [620, 150, 20],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        world.zone(1).unwrap().statics()[0].aabb().min,
        [580, 50, -20]
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetStaticFilter {
                zone: 1,
                id: 1,
                layer: 7,
                mask: 9,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.zone(1).unwrap().statics()[0].layer(), 7);
    assert_eq!(world.zone(1).unwrap().statics()[0].mask(), 9);
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetStaticAsset {
                zone: 1,
                id: 1,
                asset: 55,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.static_asset(1), Some(55));
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetStaticRollingGrip {
                zone: 1,
                id: 1,
                grip_permille: 600,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.static_rolling_grip(1), Some(600));

    // Box and capsule platforms with editable velocity, friction and grip.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::AddPlatform {
                zone: 1,
                min_mm: [-500, 0, -500],
                max_mm: [500, 40, 500],
                velocity_mm_s: [100, 0, 0],
                layer: 1,
                mask: 0xffff,
            },
        )
        .unwrap(),
        ReplayEffect::Static(2)
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::AddCapsulePlatform {
                zone: 1,
                center_mm: [0, 500, 0],
                radius_mm: 25,
                half_height_mm: 50,
                velocity_mm_s: [0, 50, 0],
                layer: 1,
                mask: 0xffff,
            },
        )
        .unwrap(),
        ReplayEffect::Static(3)
    );
    assert_eq!(world.platform(2).unwrap().velocity_mm_s, [100, 0, 0]);
    assert_eq!(world.platform(3).unwrap().velocity_mm_s, [0, 50, 0]);
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetPlatformVelocity {
                id: 2,
                velocity_mm_s: [-20, 5, 0],
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.platform(2).unwrap().velocity_mm_s, [-20, 5, 0]);
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetPlatformFriction {
                id: 2,
                friction_permille: 350,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.platform(2).unwrap().friction_permille, 350);
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetPlatformRollingGrip {
                id: 2,
                grip_permille: 450,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(world.platform(2).unwrap().rolling_grip_permille, 450);

    // Triggers add and remove with their own effect.
    let trigger_effect = apply_command(
        &mut world,
        &ReplayCommand::AddTrigger {
            zone: 1,
            min_mm: [-50, -50, -50],
            max_mm: [50, 50, 50],
        },
    )
    .unwrap();
    let ReplayEffect::Trigger(trigger_id) = trigger_effect else {
        panic!("expected a trigger effect, got {trigger_effect:?}");
    };
    assert!(world.trigger(trigger_id).is_some());
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::RemoveTrigger { id: trigger_id },).unwrap(),
        ReplayEffect::Changed
    );
    assert!(world.trigger(trigger_id).is_none());

    // Zone bounds can be installed and cleared.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBounds {
                zone: 1,
                bounds: Some(([-900, -100, -900], [900, 600, 900])),
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert_eq!(
        world.bounds(1).map(|aabb| (aabb.min, aabb.max)),
        Some(([-900, -100, -900], [900, 600, 900]))
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SetBounds {
                zone: 1,
                bounds: None,
            },
        )
        .unwrap(),
        ReplayEffect::Changed
    );
    assert!(world.bounds(1).is_none());
}

#[test]
fn advanced_physics_command_errors_leave_the_world_unchanged() {
    let mut world = world_with_zones();
    assert_eq!(
        apply_command(&mut world, &spawn_box(1, [0, 100, 0])).unwrap(),
        ReplayEffect::Body(1)
    );
    assert_eq!(
        apply_command(&mut world, &add_static(1)).unwrap(),
        ReplayEffect::Static(1)
    );

    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SpawnCapsule {
            zone: 1,
            center_mm: [0, 100, 0],
            radius_mm: 0,
            half_height_mm: 10,
            velocity_mm_s: [0; 3],
            mass: 1,
            layer: 1,
            mask: u16::MAX,
            asset: 0,
        },
        |error| matches!(error, ReplayError::InvalidCapsuleShape),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SpawnCapsule {
            zone: 1,
            center_mm: [0, 100, 0],
            radius_mm: 10,
            half_height_mm: -1,
            velocity_mm_s: [0; 3],
            mass: 1,
            layer: 1,
            mask: u16::MAX,
            asset: 0,
        },
        |error| matches!(error, ReplayError::InvalidCapsuleShape),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::ResizeBodyBox {
            zone: 1,
            body: 1,
            half_mm: [10, -1, 10],
        },
        |error| matches!(error, ReplayError::NegativeHalf([10, -1, 10])),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetStaticRollingGrip {
            zone: 1,
            id: 1,
            grip_permille: 1001,
        },
        |error| matches!(error, ReplayError::InvalidStaticGrip(1001)),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetPlatformVelocity {
            id: 99,
            velocity_mm_s: [1, 0, 0],
        },
        |error| matches!(error, ReplayError::PlatformNotFound(99)),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetPlatformFriction {
            id: 99,
            friction_permille: 1001,
        },
        |error| matches!(error, ReplayError::PlatformNotFound(99)),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetPlatformRollingGrip {
            id: 99,
            grip_permille: 1001,
        },
        |error| matches!(error, ReplayError::PlatformNotFound(99)),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::RemoveTrigger { id: 99 },
        |error| matches!(error, ReplayError::TriggerNotFound(99)),
    );

    // A capsule static can be translated but not resized.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::AddStaticCapsule {
                zone: 1,
                center_mm: [300, 100, 0],
                radius_mm: 20,
                half_height_mm: 30,
                layer: 1,
                mask: u16::MAX,
                asset: 0,
            },
        )
        .unwrap(),
        ReplayEffect::Static(2)
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::MoveStatic {
            zone: 1,
            id: 2,
            min_mm: [280, 40, -30],
            max_mm: [320, 160, 30],
        },
        |error| matches!(error, ReplayError::InvalidStaticResize),
    );

    // Massless bodies refuse impulses.
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::SpawnCapsule {
                zone: 1,
                center_mm: [0, 300, 0],
                radius_mm: 10,
                half_height_mm: 10,
                velocity_mm_s: [0; 3],
                mass: 0,
                layer: 1,
                mask: u16::MAX,
                asset: 0,
            },
        )
        .unwrap(),
        ReplayEffect::Body(2)
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::ApplyBodyImpulse {
            zone: 1,
            body: 2,
            impulse_mass_mm_s: [10, 0, 0],
            offset_mm: [0; 3],
        },
        |error| matches!(error, ReplayError::ImmobileBody { zone: 1, body: 2 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::ApplyBodyAngularImpulse {
            zone: 1,
            body: 2,
            torque_impulse: [10, 0, 0],
        },
        |error| matches!(error, ReplayError::ImmobileBody { zone: 1, body: 2 }),
    );
    assert_err_unchanged(
        &mut world,
        &ReplayCommand::SetStaticAsset {
            zone: 1,
            id: 99,
            asset: 5,
        },
        |error| matches!(error, ReplayError::StaticNotFound { zone: 1, id: 99 }),
    );
}

#[test]
fn clear_commands_empty_fields_and_joints_and_report_changes() {
    let mut world = world_with_zones();
    assert_eq!(
        apply_command(&mut world, &spawn_box(1, [0, 100, 0])).unwrap(),
        ReplayEffect::Body(1)
    );
    assert_eq!(
        apply_command(&mut world, &spawn_box(1, [0, 300, 0])).unwrap(),
        ReplayEffect::Body(2)
    );
    assert_eq!(
        apply_command(
            &mut world,
            &ReplayCommand::AddField {
                zone: 1,
                spec: FieldSpec::new(FieldKind::BoxAccel {
                    min_mm: [-100, 0, -100],
                    max_mm: [100, 400, 100],
                    accel_mm_s2: [0, -500, 0],
                }),
            },
        )
        .unwrap(),
        ReplayEffect::Field(1)
    );
    assert_eq!(world.fields().len(), 1);
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::ClearFields).unwrap(),
        ReplayEffect::Changed
    );
    assert!(world.fields().is_empty());

    let joint = apply_command(
        &mut world,
        &ReplayCommand::AddJoint {
            zone: 1,
            a: 1,
            b: 2,
            kind: JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 200,
            },
        },
    )
    .unwrap();
    let ReplayEffect::Joint(joint_id) = joint else {
        panic!("expected a joint effect, got {joint:?}");
    };
    assert_eq!(world.joints().len(), 1);
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::ClearJoints).unwrap(),
        ReplayEffect::Changed
    );
    assert!(world.joints().is_empty());
    assert_eq!(
        apply_command(&mut world, &ReplayCommand::RemoveJoint { id: joint_id },)
            .unwrap_err()
            .to_string(),
        format!("joint {joint_id} does not exist")
    );
}
