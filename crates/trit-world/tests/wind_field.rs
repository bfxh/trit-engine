//! Deterministic integer full wind field (`FieldKind::Wind` / `WindField`).

use trit_spatial::Aabb;
use trit_world::{FieldKind, FieldSpec, WindField, World};

const DT: u64 = 1_000_000_000 / 120;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn storm() -> WindField {
    WindField {
        center_x_mm: 0,
        center_z_mm: 0,
        time_us: 1_250_000,
        height_mm: 100_000,
        core_radius_mm: 8_000,
        vortex_max_mm_s: 40_000,
        updraft_max_mm_s: 15_000,
        ambient_mm_s: 6_000,
        wind_dir_micro: [600_000, 800_000],
        gust_mm_s: 2_500,
        suction_micro: 0,
        tornado: false,
        drag_micro_s: 0,
    }
}

#[test]
fn boundary_layer_only_matches_closed_form() {
    let mut field = storm().with_time(0);
    field.gust_mm_s = 0;
    // No tornado, no gust, no drag: the wind is the boundary layer alone.
    let y = 50_000; // h/2 -> ratio 0.5 / 0.25 = 2 -> clamped to 1 -> bl = 1
    let w = field.wind_at([0, y, 0]);
    assert_eq!(w[1], 0);
    assert!((w[0] - 3_600).abs() <= 2, "{w:?}");
    assert!((w[2] - 4_800).abs() <= 2, "{w:?}");

    // Near the ground the profile falls off but stays positive.
    let low = field.wind_at([0, 1_000, 0]);
    assert!(low[1] == 0 && low[0] > 0 && low[0] < w[0], "{low:?}");
    // At or below y = 0 the clamp to 0.1 keeps a non-zero wind.
    let zero = field.wind_at([0, 0, 0]);
    assert_eq!(zero, field.wind_at([0, -5_000, 0]));
    assert!(zero[0] > 0);
}

#[test]
fn zero_parameters_and_disabled_or_invalid_fields_sample_zero() {
    let calm = WindField {
        ambient_mm_s: 0,
        gust_mm_s: 0,
        drag_micro_s: 100_000,
        ..storm()
    };
    assert_eq!(calm.wind_at([12_000, 40_000, -3_000]), [0, 0, 0]);
    assert!(calm.is_valid());

    // Every out-of-domain parameter invalidates the field.
    let mut bad = storm();
    bad.height_mm = 0;
    assert!(!bad.is_valid());
    assert_eq!(bad.wind_at([0, 10_000, 0]), [0, 0, 0]);
    let mut bad = storm();
    bad.wind_dir_micro = [600_000, 600_000];
    assert!(!bad.is_valid());
    let mut bad = storm();
    bad.vortex_max_mm_s = -1;
    assert!(!bad.is_valid());
    let mut bad = storm();
    bad.suction_micro = 1_000_000_001;
    assert!(!bad.is_valid());

    // A disabled field is inert on the tick.
    let mut world = World::new(2_000);
    let body = world.spawn(1, cube([0, 20_000, 0], 100), [0; 3], 1);
    world.add_field(
        1,
        FieldSpec::new(FieldKind::Wind(storm())).with_enabled(false),
    );
    for _ in 0..20 {
        world.tick(DT);
    }
    let landed = world.zone(1).unwrap().body(body).unwrap();
    assert_eq!(landed.velocity_mm_s, [0; 3]);
}

#[test]
fn samples_stay_inside_the_component_bounds() {
    let mut field = storm();
    field.tornado = true;
    field.suction_micro = 500_000;
    field.core_radius_mm = 20_000;
    field.gust_mm_s = 3_000;
    assert!(field.is_valid());
    let bx = field.wind_bound_x_mm_s();
    let by = field.wind_bound_y_mm_s();
    assert!(bx > 0 && by > 0);
    for &y in &[0, 10_000, 25_000, 50_000, 90_000] {
        for &x in &[-80_000, -30_000, -5_000, 0, 5_000, 30_000, 80_000] {
            for &z in &[-40_000, -1_000, 0, 1_000, 40_000] {
                let w = field.wind_at([x, y, z]);
                assert!(w[0].abs() <= bx, "{w:?} x bound {bx}");
                assert!(w[1].abs() <= by, "{w:?} y bound {by}");
                assert!(w[2].abs() <= bx, "{w:?} z bound {bx}");
            }
        }
    }
}

#[test]
fn sampling_is_deterministic_and_tornado_changes_the_field() {
    let mut field = storm();
    let base_a = field.wind_at([12_000, 30_000, 7_000]);
    for _ in 0..5 {
        assert_eq!(field.wind_at([12_000, 30_000, 7_000]), base_a);
    }
    field.tornado = true;
    field.suction_micro = 400_000;
    let tornado = field.wind_at([12_000, 30_000, 7_000]);
    assert_ne!(tornado, base_a);
    // Inside the core the updraft is positive.
    let core = field.wind_at([0, 20_000, 0]);
    assert!(core[1] > 0, "{core:?}");
    // Near the axis the small-radius shortcut yields 0.3 * wmax updraft.
    let axis = field.wind_at([0, 20_000, 0]);
    assert!(axis[1] > 0);
}

#[test]
fn world_tick_drags_bodies_toward_the_wind() {
    let mut field = storm();
    field.gust_mm_s = 0;
    let expected = field.wind_at([0, 20_000, 0]);
    assert!(expected[0] != 0 && expected[2] != 0);

    let mut world = World::new(2_000);
    let body = world.spawn(1, cube([0, 20_000, 0], 100), [0; 3], 1);
    world.add_field(
        1,
        FieldSpec::new(FieldKind::Wind(WindField {
            drag_micro_s: 500_000,
            ..field
        })),
    );
    world.tick(DT);
    let moved = world.zone(1).unwrap().body(body).unwrap();
    // One tick of implicit drag: v' = v + (u - v) * k dt / (1 + k dt).
    let kdt = 0.5 * DT as f64 * 1e-9;
    let weight = kdt / (1.0 + kdt);
    let expect_x = (expected[0] as f64 * weight).round() as i64;
    assert!(
        (moved.velocity_mm_s[0] - expect_x).abs() <= 1,
        "{:?}",
        moved.velocity_mm_s
    );
    assert_eq!(moved.velocity_mm_s[1], 0, "no tornado -> no vertical wind");
    assert!((moved.velocity_mm_s[2] as f64 - expected[2] as f64 * weight).abs() <= 1.5);
}

#[test]
fn storm_field_roundtrips_scene_text_and_set_text() {
    let mut world = World::new(2_000);
    world.zone_mut(3);
    let mut field = storm();
    field.tornado = true;
    field.suction_micro = 400_000;
    field.drag_micro_s = 250_000;
    let id = world.add_field(3, FieldSpec::new(FieldKind::Wind(field)));
    assert_eq!(id, 1);

    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 17\n"), "{text}");
    assert!(
        text.contains(
            "field 1 3 1 storm 0 0 1250000 100000 8000 40000 15000 6000 600000 800000 2500 400000 1 250000\n"
        ),
        "{text}"
    );
    let loaded = World::from_scene_text(&text).unwrap();
    assert_eq!(loaded.to_scene_text(), text);
    assert_eq!(loaded.field(1).unwrap().spec.kind, FieldKind::Wind(field));

    // A disabled storm records its flag and stays loaded disabled.
    let disabled = FieldSpec::new(FieldKind::Wind(field)).with_enabled(false);
    let mut world = World::new(2_000);
    world.zone_mut(3);
    world.add_field(3, disabled);
    let text = world.to_scene_text();
    assert!(text.contains("field 1 3 0 storm "), "{text}");
    let loaded = World::from_scene_text(&text).unwrap();
    assert_eq!(loaded.field(1).unwrap().spec, disabled);

    // `WorldSet` carries the same records.
    let mut set = trit_world::WorldSet::new();
    set.add(world);
    let set_text = set.to_scenes_text();
    let back = trit_world::WorldSet::from_scenes_text(&set_text).unwrap();
    assert_eq!(back.to_scenes_text(), set_text);
    assert_eq!(back.worlds()[0].field(1).unwrap().spec, disabled);
}

#[test]
fn malformed_storm_records_are_rejected() {
    let base = "trit-world 14\ncell_mm 2000\nticks 0\nnext 1 1 1 2\nzone 1\n";
    // cx cz time height rc0 vmax wmax amb wdx wdz gust suction tornado drag
    let good = "field 1 1 1 storm 0 0 0 100000 4000 0 0 1000 1000000 0 0 0 0 0\nend\n";
    assert!(World::from_scene_text(&format!("{base}{good}")).is_ok());

    // Tornado flag other than 0 or 1 (the second-to-last number).
    let bad_flag = "field 1 1 1 storm 0 0 0 100000 4000 0 0 1000 1000000 0 0 0 2 0\nend\n";
    let error = World::from_scene_text(&format!("{base}{bad_flag}")).expect_err("tornado flag 2");
    assert!(error.to_string().contains("tornado flag"), "{error}");

    // Wrong token count.
    let short = "field 1 1 1 storm 0 0 0 100000 4000 0 0 1000 1000000 0 0 0\nend\n";
    let error = World::from_scene_text(&format!("{base}{short}")).expect_err("short record");
    assert!(error.to_string().contains("expected 19 fields"), "{error}");
}

trait WithTime {
    fn with_time(self, time_us: i64) -> Self;
}

impl WithTime for WindField {
    fn with_time(mut self, time_us: i64) -> Self {
        self.time_us = time_us;
        self
    }
}
