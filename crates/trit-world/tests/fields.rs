//! Integer force fields in `trit-world`: gravity, buoyancy, box accel and wind drag.

use trit_spatial::Aabb;
use trit_world::{FieldKind, FieldSpec, World, WorldSet, SCENE_VERSION};

const DT: u64 = 1_000_000_000 / 120;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn body_of(world: &World, zone: u64, id: u64) -> (i64, [i64; 3], [i64; 3]) {
    let body = world
        .zone(zone)
        .and_then(|z| z.body(id))
        .expect("body exists");
    (body.center_mm[1], body.center_mm, body.velocity_mm_s)
}

#[test]
fn no_fields_and_disabled_fields_leave_the_tick_identical() {
    let run = |field: Option<FieldSpec>| {
        let mut world = World::new(2_000);
        let body = world.spawn(1, cube([0, 1_000, 0], 100), [120, 0, -60], 1);
        if let Some(spec) = field {
            world.add_field(1, spec);
        }
        for _ in 0..30 {
            world.tick(DT);
        }
        body_of(&world, 1, body)
    };
    let base = run(None);
    let disabled = FieldSpec::new(FieldKind::BoxAccel {
        min_mm: [-10_000; 3],
        max_mm: [10_000; 3],
        accel_mm_s2: [100_000, 200_000, 300_000],
    })
    .with_enabled(false);
    assert_eq!(base, run(Some(disabled)));

    // An invalid field (zero softening) is also inert.
    let invalid = FieldSpec::new(FieldKind::PointGravity {
        center_mm: [0; 3],
        gm_mm3_s2: 1_000_000,
        softening_mm: 0,
        max_accel_mm_s2: 0,
    });
    assert_eq!(base, run(Some(invalid)));
}

#[test]
fn box_accel_pushes_only_bodies_inside_its_zone_and_box() {
    let mut world = World::new(2_000);
    let inside = world.spawn(1, cube([0, 1_000, 0], 100), [0, 0, 0], 1);
    let outside = world.spawn(1, cube([5_000, 1_000, 0], 100), [0, 0, 0], 1);
    let other_zone = world.spawn(2, cube([0, 1_000, 0], 100), [0, 0, 0], 1);
    world.add_field(
        1,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-1_000, 0, -1_000],
            max_mm: [1_000, 2_000, 1_000],
            accel_mm_s2: [0, 2_400, 0],
        }),
    );
    world.tick(DT);
    assert_eq!(
        body_of(&world, 1, inside).2,
        [0, 2_400 * DT as i64 / 1_000_000_000, 0],
        "dv = a * dt, truncated to whole mm/s"
    );
    assert_eq!(body_of(&world, 1, outside).2, [0, 0, 0]);
    assert_eq!(body_of(&world, 2, other_zone).2, [0, 0, 0]);

    // Boundaries are inclusive; a box with min > max captures nothing.
    let spec = FieldSpec::new(FieldKind::BoxAccel {
        min_mm: [-10, -10, -10],
        max_mm: [10, 10, 10],
        accel_mm_s2: [120, 0, 0],
    });
    assert_eq!(
        spec.velocity_delta([10, -10, 0], [0; 3], 1_000_000_000),
        [120, 0, 0]
    );
    assert_eq!(
        spec.velocity_delta([11, 0, 0], [0; 3], 1_000_000_000),
        [0; 3]
    );
    let inverted = FieldSpec::new(FieldKind::BoxAccel {
        min_mm: [10, -10, -10],
        max_mm: [-10, 10, 10],
        accel_mm_s2: [999, 0, 0],
    });
    assert_eq!(
        inverted.velocity_delta([0, 0, 0], [0; 3], 1_000_000_000),
        [0; 3]
    );
}

#[test]
fn buoyancy_restores_toward_reference_height() {
    let spec = FieldSpec::new(FieldKind::Buoyancy {
        reference_y_mm: 1_000,
        brunt_n2_micro_s2: 40_000, // N^2 = 0.04 1/s^2
        max_accel_mm_s2: 0,
    });
    // 300 mm above: a_y = -(0.04 * 300) = -12 mm/s^2.
    assert_eq!(
        spec.velocity_delta([0, 1_300, 0], [0; 3], 1_000_000_000),
        [0, -12, 0]
    );
    // 250 mm below: +10 mm/s^2.
    assert_eq!(
        spec.velocity_delta([0, 750, 0], [0; 3], 1_000_000_000),
        [0, 10, 0]
    );
    // At the reference height: zero.
    assert_eq!(
        spec.velocity_delta([123, 1_000, -55], [0; 3], 1_000_000_000),
        [0; 3]
    );

    // Clamp: accel = 0.04 * 10_000 = 400 -> clamped to 25.
    let clamped = FieldSpec::new(FieldKind::Buoyancy {
        reference_y_mm: 0,
        brunt_n2_micro_s2: 40_000,
        max_accel_mm_s2: 25,
    });
    assert_eq!(
        clamped.velocity_delta([0, 10_000, 0], [0; 3], 1_000_000_000),
        [0, -25, 0]
    );

    // World integration: one 0.1 s tick above the reference pushes the body down
    // (a_y = -12 mm/s^2 -> dv = -1 mm/s after truncation) and below it pushes up
    // (a_y = +10 mm/s^2 -> dv = +1 mm/s).
    let mut world = World::new(2_000);
    let high = world.spawn(1, cube([0, 1_300, 0], 100), [0, 0, 0], 1);
    let low = world.spawn(1, cube([3_000, 750, 0], 100), [0, 0, 0], 1);
    world.add_field(1, spec);
    world.tick(100_000_000);
    assert_eq!(
        body_of(&world, 1, high).2,
        [0, -1, 0],
        "above the reference falls"
    );
    assert_eq!(
        body_of(&world, 1, low).2,
        [0, 1, 0],
        "below the reference rises"
    );
}

#[test]
fn point_gravity_pulls_toward_center_and_clamps() {
    let spec = FieldSpec::new(FieldKind::PointGravity {
        center_mm: [0; 3],
        gm_mm3_s2: 1_000_000_000_000, // 1e12 mm^3/s^2
        softening_mm: 1_000,
        max_accel_mm_s2: 0,
    });
    // At the centre the pull is zero.
    assert_eq!(
        spec.velocity_delta([0, 0, 0], [0; 3], 1_000_000_000),
        [0; 3]
    );
    // 1000 mm on +x: a_x = GM * r / (r^2 + eps^2)^(3/2) = 1e12*1000/(2e6)^1.5.
    let expected = (1.0e12_f64 * 1_000.0 / (2_000_000.0_f64).powf(1.5)).round() as i64;
    let dv = spec.velocity_delta([1_000, 0, 0], [0; 3], 1_000_000_000);
    assert_eq!(dv, [expected, 0, 0]);
    // Lean bound: |a| <= (2/5) * GM / eps^2 = 0.4 * 1e12 / 1e6 = 400_000 mm/s^2.
    let bound = 0.4 * 1.0e12 / (1_000.0 * 1_000.0);
    for &position in &[[1_000, 0, 0], [0, 700, 300], [500, -500, 500], [50, 0, 0]] {
        let accel = spec.velocity_delta(position, [0; 3], 1_000_000_000);
        let norm =
            ((accel[0] as f64).powi(2) + (accel[1] as f64).powi(2) + (accel[2] as f64).powi(2))
                .sqrt();
        assert!(
            norm <= bound + 1.0,
            "|a| = {norm} > bound {bound} at {position:?}"
        );
    }
    // Opposite points get opposite accelerations; below the centre the pull points down.
    let left = spec.velocity_delta([-1_000, 0, 0], [0; 3], 1_000_000_000);
    let right = spec.velocity_delta([1_000, 0, 0], [0; 3], 1_000_000_000);
    assert_eq!(left, [-right[0], 0, 0]);
    assert!(spec.velocity_delta([0, -1_000, 0], [0; 3], 1_000_000_000)[1] < 0);

    // Clamp: with max_accel = 10 the component never exceeds 10 mm/s^2.
    let clamped = FieldSpec::new(FieldKind::PointGravity {
        center_mm: [0; 3],
        gm_mm3_s2: 1_000_000_000_000,
        softening_mm: 1_000,
        max_accel_mm_s2: 10,
    });
    let dv = clamped.velocity_delta([1_000, 0, 0], [0; 3], 1_000_000_000);
    assert_eq!(dv, [10, 0, 0]);
}

#[test]
fn wind_drag_blends_toward_wind_without_overshoot() {
    let wind = [600, 0, -300];
    let spec = FieldSpec::new(FieldKind::WindDrag {
        velocity_mm_s: wind,
        drag_micro_s: 1_000_000, // k = 1 /s
    });
    let at_rest = spec.velocity_delta([0; 3], [0; 3], DT);
    assert!(at_rest[0] > 0 && at_rest[0] < wind[0], "dv={at_rest:?}");
    assert!(at_rest[2] < 0 && at_rest[2] > wind[2], "dv={at_rest:?}");
    // At wind speed there is no push at all.
    assert_eq!(spec.velocity_delta([0; 3], wind, DT), [0; 3]);
    // drag = 0 is the identity.
    let no_drag = FieldSpec::new(FieldKind::WindDrag {
        velocity_mm_s: wind,
        drag_micro_s: 0,
    });
    assert_eq!(no_drag.velocity_delta([0; 3], [10, 20, 30], DT), [0; 3]);

    // World integration: velocity moves toward the wind and never overshoots,
    // even with an aggressive drag.
    let mut world = World::new(2_000);
    let body = world.spawn(1, cube([0, 1_000, 0], 100), [0, 0, 0], 1);
    world.add_field(
        1,
        FieldSpec::new(FieldKind::WindDrag {
            velocity_mm_s: [600, 0, 0],
            drag_micro_s: 1_000_000_000, // k = 1000 /s
        }),
    );
    let mut previous = 0i64;
    for _ in 0..60 {
        world.tick(DT);
        let vx = body_of(&world, 1, body).2[0];
        assert!(vx >= previous, "velocity is monotone toward the wind");
        assert!(vx <= 600, "no overshoot: vx={vx}");
        previous = vx;
    }
    assert!(
        previous > 400,
        "after 60 ticks the body is close to wind speed: {previous}"
    );

    // A body moving faster than the wind is slowed down, not reversed past it.
    let mut world = World::new(2_000);
    let fast = world.spawn(1, cube([0, 1_000, 0], 100), [900, 0, 0], 1);
    world.add_field(
        1,
        FieldSpec::new(FieldKind::WindDrag {
            velocity_mm_s: [100, 0, 0],
            drag_micro_s: 1_000_000_000,
        }),
    );
    world.tick(DT);
    let vx = body_of(&world, 1, fast).2[0];
    assert!((100..=900).contains(&vx), "vx={vx}");
}

#[test]
fn fields_add_up_by_id_and_world_is_deterministic() {
    let run = || {
        let mut world = World::new(2_000);
        let body = world.spawn(1, cube([0, 2_000, 0], 100), [50, 0, -20], 1);
        world.add_field(
            1,
            FieldSpec::new(FieldKind::Buoyancy {
                reference_y_mm: 1_000,
                brunt_n2_micro_s2: 20_000,
                max_accel_mm_s2: 500,
            }),
        );
        world.add_field(
            1,
            FieldSpec::new(FieldKind::WindDrag {
                velocity_mm_s: [400, 0, 100],
                drag_micro_s: 500_000,
            }),
        );
        world.add_field(
            1,
            FieldSpec::new(FieldKind::PointGravity {
                center_mm: [0, 0, 0],
                gm_mm3_s2: 1_000_000_000_000,
                softening_mm: 1_000,
                max_accel_mm_s2: 100_000,
            }),
        );
        let ids = world
            .fields()
            .iter()
            .map(|field| field.id)
            .collect::<Vec<_>>();
        for _ in 0..120 {
            world.tick(DT);
        }
        (body_of(&world, 1, body), ids)
    };
    let (state_a, ids_a) = run();
    let (state_b, ids_b) = run();
    assert_eq!(state_a, state_b, "identical worlds step to identical state");
    assert_eq!(ids_a, ids_b);
    assert!(ids_a.windows(2).all(|pair| pair[0] < pair[1]), "ids ascend");

    // Two box accelerations on the same zone sum up: x: 60+60, y: 0+120.
    let mut world = World::new(2_000);
    let body = world.spawn(1, cube([0, 1_000, 0], 100), [0, 0, 0], 1);
    world.add_field(
        1,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-1_000; 3],
            max_mm: [1_000; 3],
            accel_mm_s2: [60, 0, 0],
        }),
    );
    world.add_field(
        1,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-1_000; 3],
            max_mm: [1_000; 3],
            accel_mm_s2: [60, 120, 0],
        }),
    );
    world.tick(1_000_000_000);
    assert_eq!(body_of(&world, 1, body).2, [120, 120, 0]);
}

#[test]
fn field_management_set_remove_clear() {
    let mut world = World::new(2_000);
    let first = world.add_field(
        1,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-1_000; 3],
            max_mm: [1_000; 3],
            accel_mm_s2: [120, 0, 0],
        }),
    );
    let second = world.add_field(
        2,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-1_000; 3],
            max_mm: [1_000; 3],
            accel_mm_s2: [0, 120, 0],
        }),
    );
    assert_eq!(first, 1);
    assert_eq!(second, 2);
    assert_eq!(world.fields().len(), 2);
    assert_eq!(world.field(first).map(|field| field.zone), Some(1));

    // set_field replaces parameters and keeps the id.
    let body = world.spawn(1, cube([0, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.set_field(
        first,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-1_000; 3],
            max_mm: [1_000; 3],
            accel_mm_s2: [0, 0, 240],
        })
    ));
    assert!(!world.set_field(99, world.field(first).unwrap().spec));
    world.tick(1_000_000_000);
    assert_eq!(body_of(&world, 1, body).2, [0, 0, 240]);

    // remove_field drops only that field; clear_fields empties the table.
    assert!(world.remove_field(first));
    assert!(!world.remove_field(first));
    assert_eq!(world.fields().len(), 1);
    world.clear_fields();
    assert!(world.fields().is_empty());
    let third = world.add_field(
        1,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [0; 3],
            max_mm: [0; 3],
            accel_mm_s2: [0; 3],
        }),
    );
    assert_eq!(third, 3, "ids keep increasing after clear_fields");
}

#[test]
fn scene_text_round_trips_every_field_kind_and_next_field() {
    assert_eq!(SCENE_VERSION, 18);
    let gravity_spec = FieldSpec::new(FieldKind::PointGravity {
        center_mm: [10, -20, 30],
        gm_mm3_s2: 1_000_000_000_000,
        softening_mm: 1_000,
        max_accel_mm_s2: 50_000,
    });
    let buoyancy_spec = FieldSpec::new(FieldKind::Buoyancy {
        reference_y_mm: 900,
        brunt_n2_micro_s2: 20_000,
        max_accel_mm_s2: 300,
    });
    let box_spec = FieldSpec::new(FieldKind::BoxAccel {
        min_mm: [-100, 0, -100],
        max_mm: [100, 200, 100],
        accel_mm_s2: [60, 120, -30],
    })
    .with_enabled(false);
    let wind_spec = FieldSpec::new(FieldKind::WindDrag {
        velocity_mm_s: [500, 0, -250],
        drag_micro_s: 750_000,
    });
    let build_world = || {
        let mut world = World::new(2_000);
        world.spawn(1, cube([0, 1_000, 0], 100), [40, 0, -20], 1);
        world.add_static(1, Aabb::new([-500, -10, -500], [500, 0, 500]));
        let ids = [
            world.add_field(1, gravity_spec),
            world.add_field(1, buoyancy_spec),
            world.add_field(2, box_spec),
            world.add_field(1, wind_spec),
            world.add_field(1, box_spec),
        ];
        assert_eq!(ids, [1, 2, 3, 4, 5]);
        assert!(world.remove_field(5));
        world
    };
    let world = build_world();
    let body = 1;

    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 18\n"), "{text}");
    assert!(text.contains("next 2 2 1 6 1\n"), "{text}");
    assert!(
        text.contains("field 1 1 1 gravity 10 -20 30 1000000000000 1000 50000\n"),
        "{text}"
    );
    assert!(
        text.contains("field 2 1 1 buoyancy 900 20000 300\n"),
        "{text}"
    );
    assert!(
        text.contains("field 3 2 0 box -100 0 -100 100 200 100 60 120 -30\n"),
        "{text}"
    );
    assert!(
        text.contains("field 4 1 1 wind 500 0 -250 750000\n"),
        "{text}"
    );
    assert!(!text.contains("field 5 "), "{text}");

    let mut loaded = World::from_scene_text(&text).expect("v11 loads");
    assert_eq!(loaded.fields(), world.fields());
    assert_eq!(loaded.field(3).map(|field| field.spec), Some(box_spec));
    assert!(!loaded.field(3).is_some_and(|field| field.spec.enabled));
    assert_eq!(loaded.to_scene_text(), text, "byte-stable round trip");

    // A field added after a load never reuses the removed id 5.
    assert_eq!(loaded.add_field(1, wind_spec), 6);

    // Ticking across a save point is identical to ticking straight through.
    let mut straight = build_world();
    for _ in 0..10 {
        straight.tick(100_000_000);
    }
    let mut split = World::from_scene_text(&text).expect("reload at save point");
    for _ in 0..5 {
        split.tick(100_000_000);
    }
    let midpoint = split.to_scene_text();
    let mut resumed = World::from_scene_text(&midpoint).expect("resume from midpoint");
    for _ in 0..5 {
        resumed.tick(100_000_000);
    }
    assert_eq!(resumed.to_scene_text(), straight.to_scene_text());
    assert_eq!(body_of(&resumed, 1, body).2, body_of(&straight, 1, body).2);
}

#[test]
fn version_ten_scene_text_without_fields_loads_and_upgrades() {
    let text = "trit-world 10\ncell_mm 2000\nticks 5\nnext 2 1 1\nzone 1\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824\nend\n";
    let mut world = World::from_scene_text(text).expect("v10 still loads");
    assert!(world.fields().is_empty());
    let upgraded = world.to_scene_text();
    assert!(upgraded.starts_with("trit-world 18\n"), "{upgraded}");
    assert!(upgraded.contains("next 2 1 1 1 1\n"), "{upgraded}");
    assert!(!upgraded.contains("field "), "{upgraded}");
    let spec = FieldSpec::new(FieldKind::WindDrag {
        velocity_mm_s: [100, 0, 0],
        drag_micro_s: 250_000,
    });
    assert_eq!(
        world.add_field(1, spec),
        1,
        "missing next field starts at 1"
    );
    let reloaded = World::from_scene_text(&world.to_scene_text()).expect("v11 loads");
    assert_eq!(reloaded.fields(), world.fields());

    // A malformed field version number is still rejected with the range error.
    let bad = text.replacen("trit-world 10", "trit-world 19", 1);
    let error = World::from_scene_text(&bad).expect_err("future version rejected");
    assert!(format!("{error}").contains("trit-world 1"), "{error}");
}

#[test]
fn scene_text_keeps_next_field_after_clear_fields() {
    let spec = FieldSpec::new(FieldKind::Buoyancy {
        reference_y_mm: 0,
        brunt_n2_micro_s2: 1_000,
        max_accel_mm_s2: 0,
    });
    let mut world = World::new(2_000);
    assert_eq!(world.add_field(1, spec), 1);
    assert_eq!(world.add_field(1, spec), 2);
    world.clear_fields();
    let text = world.to_scene_text();
    assert!(text.contains("next 1 1 1 3 1\n"), "{text}");
    assert!(!text.contains("field "), "{text}");
    let mut loaded = World::from_scene_text(&text).expect("empty field table loads");
    assert!(loaded.fields().is_empty());
    assert_eq!(loaded.add_field(1, spec), 3, "cleared ids are not reused");
}

#[test]
fn scene_set_text_keeps_fields() {
    let spec = FieldSpec::new(FieldKind::WindDrag {
        velocity_mm_s: [100, 0, -50],
        drag_micro_s: 250_000,
    });
    let mut world = World::new(2_000);
    assert_eq!(world.add_field(1, spec), 1);
    let mut set = WorldSet::new();
    set.add(world);
    let text = set.to_scenes_text();
    assert!(text.starts_with("trit-scenes 1\n"), "{text}");
    let loaded = WorldSet::from_scenes_text(&text).expect("scene set loads");
    let worlds = loaded.worlds();
    assert_eq!(worlds.len(), 1);
    assert_eq!(worlds[0].fields().len(), 1);
    assert_eq!(worlds[0].fields()[0].spec, spec);
    assert_eq!(loaded.to_scenes_text(), text);
}

#[test]
fn scene_text_rejects_malformed_field_records() {
    let base = |fields: &str, next: &str| {
        format!("trit-world 14\ncell_mm 2000\nticks 0\nnext {next}\nzone 1\n{fields}end\n")
    };
    let cases: [(&str, &str); 8] = [
        (
            "field 1 1 1 box -10 -10 -10 10 10 10 60 0 0\nfield 1 1 1 wind 0 0 0 100\n",
            "duplicate field id",
        ),
        ("field 0 1 1 wind 0 0 0 100\n", "start at 1"),
        ("field 1 0 1 wind 0 0 0 100\n", "start at 1"),
        ("field 1 1 2 wind 0 0 0 100\n", "enabled flag"),
        ("field 1 1 1 gravity 0 0 0 1 1\n", "expected 11 fields"),
        ("field 1 1 1 bogus 1 2 3\n", "unknown field kind"),
        ("field 1 1 1 wind 0 0 0\n", "expected 9 fields"),
        (
            "field 1 1 1 wind 0 0 0 100\n",
            "`next field` does not exceed",
        ),
    ];
    for (fields, needle) in cases {
        let next = if needle.contains("next field") {
            "1 1 1 1"
        } else {
            "1 1 1 2"
        };
        let text = base(fields, next);
        let error = World::from_scene_text(&text).expect_err("malformed field record");
        assert!(
            format!("{error}").contains(needle),
            "expected `{needle}` for {text:?}, got {error}"
        );
    }

    // Records may arrive out of id order and still load in ascending id order;
    // domain-invalid parameters load too (they are inert, not a parse error).
    let text = base(
        "field 2 1 1 wind 10 0 0 100\n\
         field 1 1 1 gravity 0 0 0 1 0 0\n",
        "1 1 1 3",
    );
    let loaded = World::from_scene_text(&text).expect("out-of-order fields load");
    let ids: Vec<u64> = loaded.fields().iter().map(|field| field.id).collect();
    assert_eq!(ids, [1, 2]);
    assert!(
        !loaded.fields()[0].spec.is_active(),
        "zero softening is parsed but inert"
    );
    let canonical = loaded.to_scene_text();
    let rewritten = World::from_scene_text(&canonical).expect("canonical reloads");
    assert_eq!(rewritten.fields(), loaded.fields());
}
