//! Integer joints in the authority layer: distance rods, hinges, springs, API,
//! determinism and scene-text v13.

use trit_spatial::{Aabb, Capsule};
use trit_world::{FieldKind, FieldSpec, JointKind, World, WorldJointSettings, SCENE_VERSION};

fn sphere_radius() -> Capsule {
    Capsule::new(100, 0)
}

fn spawn_sphere(world: &mut World, zone: u64, center: [i64; 3], mass: u32) -> u64 {
    world.spawn_capsule_filtered(
        zone,
        center,
        sphere_radius(),
        [0, 0, 0],
        mass,
        0x0001,
        u16::MAX,
    )
}

fn center(world: &World, zone: u64, body: u64) -> [i64; 3] {
    world
        .zone(zone)
        .and_then(|zone| zone.body(body))
        .expect("body")
        .center_mm
}

/// World-space position of a body-local anchor, rotating the offset by the
/// body's Q30 orientation with the same truncating integer formula as the
/// authority layer.
fn local_point(world: &World, zone: u64, body: u64, local_mm: [i64; 3]) -> [i64; 3] {
    let body = world
        .zone(zone)
        .and_then(|zone| zone.body(body))
        .expect("body");
    let q = body.orientation_q30.map(i128::from);
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    let scale = 1i128 << 30;
    let v = local_mm.map(i128::from);
    let tx = 2 * (y * v[2] - z * v[1]) / scale;
    let ty = 2 * (z * v[0] - x * v[2]) / scale;
    let tz = 2 * (x * v[1] - y * v[0]) / scale;
    let r = [
        v[0] + (w * tx + (y * tz - z * ty)) / scale,
        v[1] + (w * ty + (z * tx - x * tz)) / scale,
        v[2] + (w * tz + (x * ty - y * tx)) / scale,
    ];
    [
        (body.center_mm[0] as i128 + r[0]) as i64,
        (body.center_mm[1] as i128 + r[1]) as i64,
        (body.center_mm[2] as i128 + r[2]) as i64,
    ]
}

/// Velocity of the material point at `local_mm` (mm/s), matching the
/// authority layer's `v + ω × r / 1000`.
fn local_velocity(world: &World, zone: u64, body: u64, local_mm: [i64; 3]) -> [i64; 3] {
    let body = world
        .zone(zone)
        .and_then(|zone| zone.body(body))
        .expect("body");
    let anchor = local_point(world, zone, body.id, local_mm);
    let arm = [
        anchor[0] as i128 - body.center_mm[0] as i128,
        anchor[1] as i128 - body.center_mm[1] as i128,
        anchor[2] as i128 - body.center_mm[2] as i128,
    ];
    let spin = body.angular_velocity_mrad_s.map(i128::from);
    let cross = [
        spin[1] * arm[2] - spin[2] * arm[1],
        spin[2] * arm[0] - spin[0] * arm[2],
        spin[0] * arm[1] - spin[1] * arm[0],
    ];
    [0, 1, 2].map(|axis| (body.velocity_mm_s[axis] as i128 + cross[axis] / 1_000) as i64)
}

fn distance(a: [i64; 3], b: [i64; 3]) -> f64 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    ((d[0] as f64).powi(2) + (d[1] as f64).powi(2) + (d[2] as f64).powi(2)).sqrt()
}

const DT: u64 = 1_000_000_000 / 60;

#[test]
fn distance_joint_holds_a_rod_and_keeps_the_centre_of_mass() {
    let mut world = World::new(2_000);
    let a = spawn_sphere(&mut world, 1, [-500, 0, 0], 1);
    let b = spawn_sphere(&mut world, 1, [500, 0, 0], 1);
    let id = world
        .add_joint(
            1,
            a,
            b,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1_000,
            },
        )
        .expect("joint");
    assert_eq!(id, 1);

    // Push the two apart: the rod must hold and the midpoint must not drift.
    world.set_velocity(1, a, [-400, 0, 0]);
    world.set_velocity(1, b, [400, 0, 0]);
    for _ in 0..60 {
        world.tick(DT);
        let pa = center(&world, 1, a);
        let pb = center(&world, 1, b);
        assert!(
            (distance(pa, pb) - 1_000.0).abs() <= 2.0,
            "rod length drifted: {pa:?} {pb:?}"
        );
        let mid = (pa[0] + pb[0]) / 2;
        assert!(mid.abs() <= 1, "centre of mass drifted: {mid}");
    }
    let va = world.zone(1).unwrap().body(a).unwrap().velocity_mm_s;
    let vb = world.zone(1).unwrap().body(b).unwrap().velocity_mm_s;
    assert!(va[0].abs() < 20 && vb[0].abs() < 20, "{va:?} {vb:?}");
}

#[test]
fn distance_joint_to_an_immovable_pivot_lets_the_bob_swing() {
    let mut world = World::new(2_000);
    let pivot = spawn_sphere(&mut world, 1, [0, 2_000, 0], 0);
    let bob = spawn_sphere(&mut world, 1, [1_500, 2_000, 0], 1);
    world
        .add_joint(
            1,
            pivot,
            bob,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1_500,
            },
        )
        .expect("rod");
    // Sideways velocity: the rod keeps the radius, so the bob moves along the
    // circle and the pivot never moves.
    world.set_velocity(1, bob, [0, 0, 600]);
    for _ in 0..90 {
        world.tick(DT);
        let len = distance(center(&world, 1, bob), [0, 2_000, 0]);
        assert!((len - 1_500.0).abs() <= 2.0, "bob left the circle: {len}");
    }
    assert_eq!(center(&world, 1, pivot), [0, 2_000, 0]);
    let bob_now = center(&world, 1, bob);
    assert!(bob_now[2] > 100, "bob never moved: {bob_now:?}");
}

#[test]
fn hinge_keeps_the_anchor_points_coincident() {
    let mut world = World::new(2_000);
    let post = spawn_sphere(&mut world, 1, [0, 1_000, 0], 0);
    // A box whose centre starts 1000 mm to the right of the post, with its
    // anchor at local (-1000, 0, 0): the two anchors coincide.
    let door = world.spawn(
        1,
        Aabb::new([900, 900, -100], [1_100, 1_100, 100]),
        [0, 0, 400],
        2,
    );
    world
        .add_joint(
            1,
            post,
            door,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [-1_000, 0, 0],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
        )
        .expect("hinge");
    for _ in 0..60 {
        world.tick(DT);
        let anchor = local_point(&world, 1, door, [-1_000, 0, 0]);
        assert!(
            distance(anchor, [0, 1_000, 0]) <= 4.0,
            "anchor drifted: {anchor:?}"
        );
    }
    // A point-to-point constraint removes relative velocity at the pin while
    // letting the door swing: the centre follows a 1000 mm circle around the
    // post and picks up spin so the material anchor point stays put.
    let door_now = center(&world, 1, door);
    let radius = distance([door_now[0], 0, door_now[2]], [0, 0, 0]);
    assert!(
        (radius - 1_000.0).abs() <= 4.0 && (door_now[1] - 1_000).abs() <= 4,
        "door slid off the pin: {door_now:?} radius {radius}"
    );
    assert!(
        door_now[2] > 100,
        "door never swung around the pin: {door_now:?}"
    );
    let anchor_velocity = local_velocity(&world, 1, door, [-1_000, 0, 0]);
    assert!(
        anchor_velocity.iter().all(|value| value.abs() <= 2),
        "pin point still sliding: {anchor_velocity:?}"
    );
    let door_body = world.zone(1).unwrap().body(door).unwrap();
    assert!(
        door_body.angular_velocity_mrad_s[1].abs() > 200,
        "door never picked up hinge spin: {:?}",
        door_body.angular_velocity_mrad_s
    );
}

#[test]
fn spring_relaxes_to_its_rest_length() {
    let mut world = World::new(2_000);
    let wall = spawn_sphere(&mut world, 1, [0, 2_000, 0], 0);
    let ball = spawn_sphere(&mut world, 1, [0, 1_000, 0], 1);
    world
        .add_joint(
            1,
            wall,
            ball,
            JointKind::Spring {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1_500,
                stiffness_n_m: 40,
                damping_ns_m: 4,
            },
        )
        .expect("spring");
    for _ in 0..600 {
        world.tick(DT);
    }
    let p = center(&world, 1, ball);
    let dist = distance(p, [0, 2_000, 0]);
    assert!((dist - 1_500.0).abs() < 12.0, "spring settled at {dist}");
    assert!(
        (p[1] - 500).abs() < 12,
        "spring pushed the ball wrong: {p:?}"
    );
    assert!(p[0].abs() <= 1 && p[2].abs() <= 1, "{p:?}");
}

#[test]
fn a_spring_and_a_field_compose_before_the_solver_step() {
    let mut world = World::new(2_000);
    let wall = spawn_sphere(&mut world, 1, [0, 3_000, 0], 0);
    let ball = spawn_sphere(&mut world, 1, [0, 2_000, 0], 1);
    world
        .add_joint(
            1,
            wall,
            ball,
            JointKind::Spring {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1_000,
                stiffness_n_m: 200,
                damping_ns_m: 20,
            },
        )
        .expect("spring");
    // Gravity pulls the ball down; the spring at rest 1000 holds it up. The
    // box stops below the wall so only the ball feels the field.
    world.add_field(
        1,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-10_000, -10_000, -10_000],
            max_mm: [10_000, 2_500, 10_000],
            accel_mm_s2: [0, -9_810, 0],
        }),
    );
    for _ in 0..900 {
        world.tick(DT);
    }
    let p = center(&world, 1, ball);
    // Static hang: k·x = m·g → x = 9.81 / 200 = 0.04905 m = 49 mm.
    let expected_y = 3_000 - 1_000 - 49;
    assert!(
        (p[1] - expected_y).abs() < 30,
        "spring+gravity hang at {p:?}, expected y≈{expected_y}"
    );
    assert_eq!(center(&world, 1, wall), [0, 3_000, 0], "wall was pushed");
}

#[test]
fn joint_api_bookkeeping_and_invalid_arguments() {
    let mut world = World::new(2_000);
    let a = spawn_sphere(&mut world, 1, [0, 0, 0], 1);
    let b = spawn_sphere(&mut world, 1, [1_000, 0, 0], 1);
    let rod = JointKind::Distance {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [0; 3],
        rest_mm: 1_000,
    };

    // Invalid adds return None without consuming an id.
    assert!(world.add_joint(9, a, b, rod).is_none(), "missing zone");
    assert!(world.add_joint(1, a, 99, rod).is_none(), "missing body");
    assert!(world.add_joint(1, a, a, rod).is_none(), "same body");
    assert!(
        world
            .add_joint(
                1,
                a,
                b,
                JointKind::Distance {
                    anchor_a_mm: [0; 3],
                    anchor_b_mm: [0; 3],
                    rest_mm: -1,
                }
            )
            .is_none(),
        "negative rest length"
    );
    assert!(
        world
            .add_joint(
                1,
                a,
                b,
                JointKind::Hinge {
                    anchor_a_mm: [0; 3],
                    anchor_b_mm: [0; 3],
                    axis_a_micro: [0, 0, 0],
                    axis_b_micro: [0, 1_000_000, 0],
                }
            )
            .is_none(),
        "zero hinge axis"
    );
    assert!(
        world
            .add_joint(
                1,
                a,
                b,
                JointKind::Spring {
                    anchor_a_mm: [0; 3],
                    anchor_b_mm: [0; 3],
                    rest_mm: 1_000,
                    stiffness_n_m: -1,
                    damping_ns_m: 0,
                }
            )
            .is_none(),
        "negative stiffness"
    );
    assert_eq!(world.joint_count(), 0);
    assert!(world.joints().is_empty());

    let first = world.add_joint(1, a, b, rod).expect("rod");
    let second = world
        .add_joint(
            1,
            a,
            b,
            JointKind::Spring {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 500,
                stiffness_n_m: 10,
                damping_ns_m: 1,
            },
        )
        .expect("spring");
    assert_eq!(first, 1);
    assert_eq!(second, 2);
    assert_eq!(world.joint_count(), 2);
    assert_eq!(world.joint(first).unwrap().a, a);
    assert_eq!(world.joint(first).unwrap().b, b);
    assert_eq!(world.joint(first).unwrap().zone, 1);

    assert!(world.set_joint(second, rod));
    assert!(matches!(
        world.joint(second).unwrap().kind,
        JointKind::Distance { rest_mm: 1_000, .. }
    ));
    assert!(!world.set_joint(99, rod), "missing id");
    assert!(
        !world.set_joint(
            99,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: -5,
            }
        ),
        "invalid kind is refused before the id lookup"
    );

    // Despawning a body removes every joint that names it.
    assert!(world.despawn(1, b));
    assert_eq!(world.joint_count(), 0);
    assert!(world.add_joint(1, a, a, rod).is_none());

    let c = spawn_sphere(&mut world, 1, [0, 1_000, 0], 1);
    let third = world.add_joint(1, a, c, rod).expect("rod");
    assert_eq!(third, 3, "ids keep increasing");
    assert!(world.remove_joint(third));
    assert!(!world.remove_joint(third));
    world.add_joint(1, a, c, rod).expect("rod");
    world.clear_joints();
    assert_eq!(world.joint_count(), 0);
    assert_eq!(world.add_joint(1, a, c, rod), Some(5));
}

fn chain_snapshot() -> Vec<[i64; 3]> {
    let mut world = World::new(2_000);
    let anchor = spawn_sphere(&mut world, 1, [0, 3_000, 0], 0);
    let first = spawn_sphere(&mut world, 1, [1_500, 3_000, 0], 1);
    let second = spawn_sphere(&mut world, 1, [3_000, 3_000, 0], 1);
    world
        .add_joint(
            1,
            anchor,
            first,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1_500,
            },
        )
        .expect("rod");
    world
        .add_joint(
            1,
            first,
            second,
            JointKind::Spring {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1_200,
                stiffness_n_m: 25,
                damping_ns_m: 2,
            },
        )
        .expect("spring");
    world.add_field(
        1,
        FieldSpec::new(FieldKind::BoxAccel {
            min_mm: [-100_000; 3],
            max_mm: [100_000; 3],
            accel_mm_s2: [0, -9_810, 0],
        }),
    );
    world.set_velocity(1, second, [0, 0, 400]);
    let mut frames = Vec::new();
    for frame in 0..180 {
        world.tick(DT);
        if frame % 30 == 0 {
            frames.push(center(&world, 1, second));
        }
    }
    frames
}

#[test]
fn joint_solver_is_bit_deterministic() {
    let first = chain_snapshot();
    let second = chain_snapshot();
    assert_eq!(first, second);
    assert_ne!(first[0], [3_000, 3_000, 0], "the chain never moved");
}

#[test]
fn scene_text_v15_round_trips_every_joint_kind() {
    assert_eq!(SCENE_VERSION, 20);
    let mut world = World::new(2_000);
    let a = spawn_sphere(&mut world, 1, [0, 2_000, 0], 0);
    let b = spawn_sphere(&mut world, 1, [1_000, 2_000, 0], 1);
    let c = spawn_sphere(&mut world, 1, [2_000, 2_000, 0], 1);
    world
        .add_joint(
            1,
            a,
            b,
            JointKind::Distance {
                anchor_a_mm: [1, 2, 3],
                anchor_b_mm: [-4, -5, -6],
                rest_mm: 1_000,
            },
        )
        .unwrap();
    world
        .add_joint(
            1,
            b,
            c,
            JointKind::Hinge {
                anchor_a_mm: [4, 0, 0],
                anchor_b_mm: [-4, 0, 0],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 0, 1_000_000],
            },
        )
        .unwrap();
    world
        .add_joint(
            1,
            a,
            c,
            JointKind::Spring {
                anchor_a_mm: [0, 0, 0],
                anchor_b_mm: [0, 0, 0],
                rest_mm: 2_000,
                stiffness_n_m: 35,
                damping_ns_m: 7,
            },
        )
        .unwrap();
    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 20\n"), "{text}");
    assert!(text.contains("next 4 1 1 1 4\n"), "{text}");
    assert!(
        text.contains("joint 1 1 1 2 distance 1 2 3 -4 -5 -6 1000\n"),
        "{text}"
    );
    assert!(
        text.contains("joint 2 1 2 3 hinge 4 0 0 -4 0 0 0 1000000 0 0 0 1000000 angle:0\n"),
        "{text}"
    );
    assert!(
        text.contains("joint 3 1 1 3 spring 0 0 0 0 0 0 2000 35 7\n"),
        "{text}"
    );

    let mut loaded = World::from_scene_text(&text).expect("v13 loads");
    assert_eq!(loaded.joints(), world.joints());
    assert_eq!(loaded.to_scene_text(), text);
    assert_eq!(
        loaded.add_joint(
            1,
            a,
            b,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1,
            }
        ),
        Some(4),
        "next joint survives a round trip"
    );
}

#[test]
fn older_scene_text_without_joints_loads_with_next_joint_one() {
    let text = "trit-world 12\ncell_mm 2000\nticks 0\nnext 2 1 1 1\nzone 1\n\
body 1 1 100 100 100 0 1000 0 0 1000 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824\nend\n";
    let world = World::from_scene_text(text).expect("v12 still loads");
    assert!(world.joints().is_empty());
    let upgraded = world.to_scene_text();
    assert!(upgraded.starts_with("trit-world 20\n"), "{upgraded}");
    assert!(upgraded.contains("next 2 1 1 1 1\n"), "{upgraded}");
}

#[test]
fn malformed_joint_records_are_rejected() {
    let base = "trit-world 14\ncell_mm 2000\nticks 0\nnext 3 1 1 1 {next_joint}\nzone 1\n\
body 1 1 100 100 100 0 1000 0 0 1000 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824\n\
body 1 2 100 100 100 2000 1000 0 2000 1000 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824\n\
{joint}end\n";
    let cases = [
        // duplicate joint id
        (
            "2",
            "joint 1 1 1 2 distance 0 0 0 0 0 0 1000\njoint 1 1 1 2 distance 0 0 0 0 0 0 500\n",
            "duplicate joint id",
        ),
        // unknown kind
        (
            "2",
            "joint 1 1 1 2 rope 0 0 0 0 0 0 1000\n",
            "unknown joint kind",
        ),
        // wrong field count for distance
        (
            "2",
            "joint 1 1 1 2 distance 0 0 0 0 0 0\n",
            // version 15: trailing settings are optional on every joint kind.
            "expected at least 13 fields",
        ),
        // negative rest length
        (
            "2",
            "joint 1 1 1 2 distance 0 0 0 0 0 0 -1\n",
            "out of domain",
        ),
        // zero hinge axis
        (
            "2",
            "joint 1 1 1 2 hinge 0 0 0 0 0 0 0 0 0 0 0 1000000\n",
            "out of domain",
        ),
        // same body twice
        (
            "2",
            "joint 1 1 1 1 distance 0 0 0 0 0 0 1000\n",
            "two different",
        ),
        // missing body
        (
            "2",
            "joint 1 1 1 9 distance 0 0 0 0 0 0 1000\n",
            "does not exist",
        ),
        // missing zone
        (
            "2",
            "joint 1 7 1 2 distance 0 0 0 0 0 0 1000\n",
            "missing zone",
        ),
        // next joint not past the largest id
        (
            "1",
            "joint 1 1 1 2 distance 0 0 0 0 0 0 1000\n",
            "`next joint` does not exceed",
        ),
        // zero id
        (
            "2",
            "joint 0 1 1 2 distance 0 0 0 0 0 0 1000\n",
            "start at 1",
        ),
    ];
    for (next_joint, joint, needle) in cases {
        let text = base
            .replacen("{next_joint}", next_joint, 1)
            .replacen("{joint}", joint, 1);
        let error = World::from_scene_text(&text).expect_err(needle);
        let message = format!("{error}");
        assert!(
            message.contains(needle),
            "wanted `{needle}`, got `{message}`"
        );
    }
}

fn rod_kind(rest_mm: i64) -> JointKind {
    JointKind::Distance {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [0; 3],
        rest_mm,
    }
}

fn two_body_rod(settings: WorldJointSettings) -> (World, u64, u64, u64) {
    let mut world = World::new(2_000);
    let a = spawn_sphere(&mut world, 1, [-500, 0, 0], 1);
    let b = spawn_sphere(&mut world, 1, [500, 0, 0], 1);
    let id = world
        .add_joint_with_settings(1, a, b, rod_kind(1_000), settings)
        .expect("rod");
    (world, id, a, b)
}

#[test]
fn joint_settings_defaults_validation_and_setter() {
    let default = WorldJointSettings::default();
    assert_eq!(default.break_impulse, None);
    assert!(!default.collide_connected);
    assert!(default.is_valid());
    assert!(!WorldJointSettings {
        break_impulse: Some(-1),
        ..default
    }
    .is_valid());
    assert!(WorldJointSettings {
        break_impulse: Some(0),
        ..default
    }
    .is_valid());
    assert!(!WorldJointSettings {
        limits_urad: Some([10, 9]),
        ..default
    }
    .is_valid());
    assert!(WorldJointSettings {
        limits_urad: Some([10, 10]),
        ..default
    }
    .is_valid());
    assert!(!WorldJointSettings {
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 0,
            max_torque_mnm: -1,
        }),
        ..default
    }
    .is_valid());
    assert!(WorldJointSettings {
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: -50,
            max_torque_mnm: 0,
        }),
        ..default
    }
    .is_valid());

    let mut world = World::new(2_000);
    let a = spawn_sphere(&mut world, 1, [0, 0, 0], 1);
    let b = spawn_sphere(&mut world, 1, [500, 0, 0], 1);
    let first = world
        .add_joint(1, a, b, rod_kind(500))
        .expect("default rod");
    assert_eq!(first, 1);
    assert_eq!(world.joint(first).unwrap().settings, default);

    let tuned = WorldJointSettings {
        limits_urad: Some([-10_000, 20_000]),
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_000,
            max_torque_mnm: 2_000,
        }),
        break_impulse: Some(750),
        collide_connected: true,
    };
    let second = world
        .add_joint_with_settings(1, a, b, rod_kind(500), tuned)
        .expect("tuned rod");
    assert_eq!(second, 2);
    assert_eq!(world.joint(second).unwrap().settings, tuned);

    let invalid = WorldJointSettings {
        break_impulse: Some(-1),
        ..default
    };
    let count = world.joint_count();
    assert_eq!(
        world.add_joint_with_settings(1, a, b, rod_kind(500), invalid),
        None
    );
    assert_eq!(world.joint_count(), count);
    assert!(!world.set_joint_settings(second, invalid));
    assert!(!world.set_joint_settings(9_999, tuned));
    assert_eq!(world.joint(second).unwrap().settings, tuned);

    let updated = WorldJointSettings {
        limits_urad: None,
        motor: None,
        break_impulse: None,
        collide_connected: true,
    };
    assert!(world.set_joint_settings(second, updated));
    assert_eq!(world.joint(second).unwrap().settings, updated);
    // Rejected adds did not consume an id.
    let third = world.add_joint(1, a, b, rod_kind(500)).expect("third");
    assert_eq!(third, 3);
}

#[test]
fn distance_joint_breaks_above_its_threshold_and_not_at_it() {
    // Equal unit masses moving apart at 800 mm/s relative: after the solver
    // step the displacement is 7 mm per body and the reduced-mass load is
    // max(800, 14·60)/2 = 420 kg·mm/s.
    let mut breaks = two_body_rod(WorldJointSettings {
        limits_urad: None,
        motor: None,
        break_impulse: Some(419),
        collide_connected: false,
    });
    let (ref mut world, id, a, b) = breaks;
    world.set_velocity(1, a, [-400, 0, 0]);
    world.set_velocity(1, b, [400, 0, 0]);
    world.tick(DT);
    assert!(world.joint(id).is_none(), "over-threshold rod must break");
    assert_eq!(world.joint_count(), 0);
    assert!(
        distance(center(world, 1, a), center(world, 1, b)) > 1_010.0,
        "a broken rod must stop constraining the bodies"
    );

    let (mut holds, id, a, b) = two_body_rod(WorldJointSettings {
        limits_urad: None,
        motor: None,
        break_impulse: Some(420),
        collide_connected: false,
    });
    holds.set_velocity(1, a, [-400, 0, 0]);
    holds.set_velocity(1, b, [400, 0, 0]);
    holds.tick(DT);
    assert!(
        holds.joint(id).is_some(),
        "a load equal to the threshold must not break the joint"
    );
    assert!(
        (distance(center(&holds, 1, a), center(&holds, 1, b)) - 1_000.0).abs() <= 2.0,
        "the intact rod still holds its rest length"
    );

    // A zero threshold breaks on any nonzero load but not on a quiet tick.
    let mut quiet = World::new(2_000);
    let qa = spawn_sphere(&mut quiet, 1, [-500, 0, 0], 1);
    let qb = spawn_sphere(&mut quiet, 1, [500, 0, 0], 1);
    let qid = quiet
        .add_joint_with_settings(
            1,
            qa,
            qb,
            rod_kind(1_000),
            WorldJointSettings {
                limits_urad: None,
                motor: None,
                break_impulse: Some(0),
                collide_connected: false,
            },
        )
        .expect("quiet rod");
    quiet.tick(DT);
    assert!(
        quiet.joint(qid).is_some(),
        "zero load must not trip Some(0)"
    );
}

#[test]
fn hinge_joint_breaks_above_its_threshold_and_not_at_it() {
    fn hinge_setup(threshold: i64) -> (World, u64, u64) {
        let mut world = World::new(2_000);
        let post = spawn_sphere(&mut world, 1, [0, 1_000, 0], 0);
        let door = world.spawn(
            1,
            Aabb::new([900, 900, -100], [1_100, 1_100, 100]),
            [0, 0, 400],
            2,
        );
        let id = world
            .add_joint_with_settings(
                1,
                post,
                door,
                JointKind::Hinge {
                    anchor_a_mm: [0; 3],
                    anchor_b_mm: [-1_000, 0, 0],
                    axis_a_micro: [0, 1_000_000, 0],
                    axis_b_micro: [0, 1_000_000, 0],
                },
                WorldJointSettings {
                    limits_urad: None,
                    motor: None,
                    break_impulse: Some(threshold),
                    collide_connected: false,
                },
            )
            .expect("hinge");
        (world, id, door)
    }

    // Pivot mass 0, door mass 2 moving 400 mm/s tangentially: the anchor is
    // 1000 mm from the centre, so the effective inverse mass along Z is
    // `1/m + L²/I_yy = 0.5 + 75 = 75.5 1/kg`. The solver step leaves a 7 mm
    // gap, so the demand speed is max(400, 7·60) = 420 mm/s and the floor load
    // is `floor(420 / 75.5) = 5` kg·mm/s (about 5560 kg·mm²/s about the pin).
    let (mut breaks, id, door) = hinge_setup(4);
    breaks.tick(DT);
    assert!(
        breaks.joint(id).is_none(),
        "over-threshold hinge must break"
    );
    let broken = breaks.zone(1).unwrap().body(door).unwrap();
    assert_eq!(broken.velocity_mm_s, [0, 0, 400]);
    assert!(broken.center_mm[2] > 0, "unhinged door keeps moving");

    let (mut holds, id, door) = hinge_setup(5);
    holds.tick(DT);
    assert!(holds.joint(id).is_some(), "load 5 must not break at 5");
    let held = holds.zone(1).unwrap().body(door).unwrap();
    assert!(
        held.angular_velocity_mrad_s[1].abs() > 300,
        "hinged door should swing about the pin: {:?}",
        held.angular_velocity_mrad_s
    );
    let anchor = local_point(&holds, 1, door, [-1_000, 0, 0]);
    assert!(
        distance(anchor, [0, 1_000, 0]) <= 4.0,
        "held door left the pin: {anchor:?}"
    );
}

#[test]
fn spring_joint_breaks_above_its_threshold_before_applying_force() {
    fn spring_setup(threshold: i64) -> (World, u64, u64) {
        let mut world = World::new(2_000);
        let wall = spawn_sphere(&mut world, 1, [0, 2_000, 0], 0);
        let ball = spawn_sphere(&mut world, 1, [0, 1_000, 0], 1);
        let id = world
            .add_joint_with_settings(
                1,
                wall,
                ball,
                JointKind::Spring {
                    anchor_a_mm: [0; 3],
                    anchor_b_mm: [0; 3],
                    rest_mm: 500,
                    stiffness_n_m: 100,
                    damping_ns_m: 0,
                },
                WorldJointSettings {
                    limits_urad: None,
                    motor: None,
                    break_impulse: Some(threshold),
                    collide_connected: false,
                },
            )
            .expect("spring");
        (world, id, ball)
    }

    // 100 N/m × 0.5 m extension = 50 N; over 1/60 s that is 833 kg·mm/s.
    let (mut breaks, id, ball) = spring_setup(800);
    breaks.tick(DT);
    assert!(breaks.joint(id).is_none(), "over-threshold spring breaks");
    assert_eq!(
        breaks.zone(1).unwrap().body(ball).unwrap().velocity_mm_s,
        [0, 0, 0],
        "a broken spring must not apply its impulse"
    );

    let (mut holds, id, ball) = spring_setup(900);
    holds.tick(DT);
    assert!(holds.joint(id).is_some(), "below-threshold spring stays");
    let velocity = holds.zone(1).unwrap().body(ball).unwrap().velocity_mm_s;
    assert!(
        velocity[1] > 0,
        "intact spring pulls the ball up: {velocity:?}"
    );
}

#[test]
fn collide_connected_controls_sphere_contacts_and_runtime_update() {
    let mut world = World::new(2_000);
    let a = spawn_sphere(&mut world, 1, [0, 0, 0], 1);
    let b = spawn_sphere(&mut world, 1, [150, 0, 0], 1);
    // Zero-stiffness spring: only the contact filter acts.
    let inert = JointKind::Spring {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [0; 3],
        rest_mm: 150,
        stiffness_n_m: 0,
        damping_ns_m: 0,
    };
    let id = world
        .add_joint_with_settings(1, a, b, inert, WorldJointSettings::default())
        .expect("spring");
    for _ in 0..5 {
        world.tick(DT);
    }
    assert_eq!(
        center(&world, 1, a),
        [0, 0, 0],
        "default filter skips contact"
    );
    assert_eq!(center(&world, 1, b), [150, 0, 0]);

    assert!(world.set_joint_settings(
        id,
        WorldJointSettings {
            limits_urad: None,
            motor: None,
            break_impulse: None,
            collide_connected: true,
        }
    ));
    world.tick(DT);
    let separation = distance(center(&world, 1, a), center(&world, 1, b));
    assert!(
        separation > 151.0,
        "collide_connected=true must let overlapping spheres push apart: {separation}"
    );
}

#[test]
fn collide_connected_controls_box_contacts_and_runtime_update() {
    let mut world = World::new(2_000);
    let a = world.spawn(1, Aabb::new([-50, -50, -50], [50, 50, 50]), [0, 0, 0], 1);
    let b = world.spawn(1, Aabb::new([-10, -50, -50], [90, 50, 50]), [0, 0, 0], 1);
    let inert = JointKind::Spring {
        anchor_a_mm: [0; 3],
        anchor_b_mm: [0; 3],
        rest_mm: 40,
        stiffness_n_m: 0,
        damping_ns_m: 0,
    };
    let id = world
        .add_joint_with_settings(1, a, b, inert, WorldJointSettings::default())
        .expect("spring");
    for _ in 0..5 {
        world.tick(DT);
    }
    assert_eq!(center(&world, 1, a), [0, 0, 0], "filter skips OBB contact");
    assert_eq!(center(&world, 1, b), [40, 0, 0]);

    assert!(world.set_joint_settings(
        id,
        WorldJointSettings {
            limits_urad: None,
            motor: None,
            break_impulse: None,
            collide_connected: true,
        }
    ));
    world.tick(DT);
    let separation = distance(center(&world, 1, a), center(&world, 1, b));
    assert!(
        separation > 41.0,
        "collide_connected=true must let overlapping boxes separate: {separation}"
    );
}

#[test]
fn scene_text_v16_round_trips_joint_settings_and_rejects_bad_tokens() {
    let mut world = World::new(2_000);
    let a = spawn_sphere(&mut world, 1, [0, 2_000, 0], 1);
    let b = spawn_sphere(&mut world, 1, [1_000, 2_000, 0], 1);
    let c = spawn_sphere(&mut world, 1, [2_000, 2_000, 0], 1);
    world
        .add_joint_with_settings(
            1,
            a,
            b,
            rod_kind(1_000),
            WorldJointSettings {
                limits_urad: None,
                motor: None,
                break_impulse: Some(1_234),
                collide_connected: true,
            },
        )
        .unwrap();
    world
        .add_joint_with_settings(
            1,
            b,
            c,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
            WorldJointSettings {
                limits_urad: Some([-1_000, 2_000]),
                motor: Some(trit_world::WorldJointMotor {
                    target_velocity_mrad_s: 1_500,
                    max_torque_mnm: 2_500,
                }),
                break_impulse: None,
                collide_connected: true,
            },
        )
        .unwrap();
    world
        .add_joint_with_settings(
            1,
            a,
            c,
            JointKind::Spring {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 2_000,
                stiffness_n_m: 35,
                damping_ns_m: 7,
            },
            WorldJointSettings {
                limits_urad: None,
                motor: None,
                break_impulse: Some(0),
                collide_connected: false,
            },
        )
        .unwrap();
    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 20\n"), "{text}");
    assert!(text.contains("break:1234 collide:1\n"), "{text}");
    assert!(
        text.contains(
            "hinge 0 0 0 0 0 0 0 1000000 0 0 1000000 0 collide:1 limits:-1000:2000 motor:1500:2500 angle:0\n"
        ),
        "{text}"
    );
    assert!(
        text.contains("spring 0 0 0 0 0 0 2000 35 7 break:0\n"),
        "{text}"
    );
    let loaded = World::from_scene_text(&text).expect("v16 loads");
    assert_eq!(loaded.joints(), world.joints());
    assert_eq!(loaded.to_scene_text(), text);

    // Older headers still load and default every joint's settings.
    let v14 = "trit-world 14\ncell_mm 2000\nticks 0\nnext 3 1 1 1 2\nzone 1\n\
body 1 1 100 100 100 0 1000 0 0 1000 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824\n\
body 1 2 100 100 100 2000 1000 0 2000 1000 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824\n\
joint 1 1 1 2 distance 0 0 0 0 0 0 2000\nend\n";
    let old = World::from_scene_text(v14).expect("v14 with default joint loads");
    assert_eq!(old.joints()[0].settings, WorldJointSettings::default());
    let v15 = "trit-world 15\ncell_mm 2000\nticks 0\nnext 3 1 1 1 2\nzone 1\n\
body 1 1 100 100 100 0 1000 0 0 1000 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824\n\
body 1 2 100 100 100 2000 1000 0 2000 1000 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824\n\
joint 1 1 1 2 distance 0 0 0 0 0 0 2000 break:50 collide:1\nend\n";
    let v15_loaded = World::from_scene_text(v15).expect("v15 loads");
    assert_eq!(
        v15_loaded.joints()[0].settings,
        WorldJointSettings {
            limits_urad: None,
            motor: None,
            break_impulse: Some(50),
            collide_connected: true,
        }
    );

    let base = "trit-world 20\ncell_mm 2000\nticks 0\nnext 3 1 1 1 2\nzone 1\n\
body 1 1 100 100 100 0 1000 0 0 1000 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824\n\
body 1 2 100 100 100 2000 1000 0 2000 1000 0 0 0 0 1 1 65535 0 0 box spin:0:0:0 quat:0:0:0:1073741824\n\
{joint}end\n";
    let bad = [
        (
            "joint 1 1 1 2 distance 0 0 0 0 0 0 1000 bounce:1\n",
            "unknown joint setting",
        ),
        (
            "joint 1 1 1 2 distance 0 0 0 0 0 0 1000 break:10 break:20\n",
            "duplicate `break:`",
        ),
        (
            "joint 1 1 1 2 distance 0 0 0 0 0 0 1000 collide:1 collide:0\n",
            "duplicate `collide:`",
        ),
        (
            "joint 1 1 1 2 distance 0 0 0 0 0 0 1000 collide:2\n",
            "must be 0 or 1",
        ),
        (
            "joint 1 1 1 2 distance 0 0 0 0 0 0 1000 break:abc\n",
            "invalid joint break threshold",
        ),
        (
            "joint 1 1 1 2 distance 0 0 0 0 0 0 1000 break:-1\n",
            "out of domain",
        ),
        (
            "joint 1 1 1 2 hinge 0 0 0 0 0 0 0 1000000 0 0 1000000 0 limits:1\n",
            "expects min:max",
        ),
        (
            "joint 1 1 1 2 hinge 0 0 0 0 0 0 0 1000000 0 0 1000000 0 limits:a:b\n",
            "invalid joint lower limit",
        ),
        (
            "joint 1 1 1 2 hinge 0 0 0 0 0 0 0 1000000 0 0 1000000 0 limits:10:5\n",
            "out of domain",
        ),
        (
            "joint 1 1 1 2 hinge 0 0 0 0 0 0 0 1000000 0 0 1000000 0 limits:0:10 limits:0:20\n",
            "duplicate `limits:`",
        ),
        (
            "joint 1 1 1 2 hinge 0 0 0 0 0 0 0 1000000 0 0 1000000 0 motor:1\n",
            "expects target:torque",
        ),
        (
            "joint 1 1 1 2 hinge 0 0 0 0 0 0 0 1000000 0 0 1000000 0 motor:x:1\n",
            "invalid joint motor target",
        ),
        (
            "joint 1 1 1 2 hinge 0 0 0 0 0 0 0 1000000 0 0 1000000 0 motor:1:x\n",
            "invalid joint motor torque",
        ),
        (
            "joint 1 1 1 2 hinge 0 0 0 0 0 0 0 1000000 0 0 1000000 0 motor:1000:-1\n",
            "out of domain",
        ),
        (
            "joint 1 1 1 2 hinge 0 0 0 0 0 0 0 1000000 0 0 1000000 0 motor:1:2 motor:3:4\n",
            "duplicate `motor:`",
        ),
    ];
    for (joint, needle) in bad {
        let text = base.replacen("{joint}", joint, 1);
        let error = World::from_scene_text(&text).expect_err(needle);
        assert!(
            format!("{error}").contains(needle),
            "wanted `{needle}`, got `{error}`"
        );
    }
}

fn hinged_door(settings: WorldJointSettings) -> (World, u64, u64) {
    let mut world = World::new(4_000);
    let post = spawn_sphere(&mut world, 1, [0, 1_000, 0], 0);
    let door = world.spawn(
        1,
        Aabb::new([900, 900, -100], [1_100, 1_100, 100]),
        [0, 0, 0],
        2,
    );
    let id = world
        .add_joint_with_settings(
            1,
            post,
            door,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [-1_000, 0, 0],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
            settings,
        )
        .expect("hinge");
    (world, id, door)
}

fn world_spin(world: &World, zone: u64, body: u64) -> [i64; 3] {
    world
        .zone(zone)
        .unwrap()
        .body(body)
        .unwrap()
        .angular_velocity_mrad_s
}

#[test]
fn hinge_angle_urad_tracks_oriented_relative_rotation() {
    let (mut world, id, door) = hinged_door(WorldJointSettings::default());
    assert_eq!(world.hinge_angle_urad(id), Some(0));

    let q30 = 1_073_741_824i32;
    let diag = 759_250_125i32;
    assert!(world.set_body_orientation_q30(1, door, [0, diag, 0, diag]));
    let plus = world.hinge_angle_urad(id).expect("hinge angle");
    assert!((plus - 1_570_796).abs() <= 2_500, "quarter turn: {plus}");

    assert!(world.set_body_orientation_q30(1, door, [0, -diag, 0, diag]));
    let minus = world.hinge_angle_urad(id).expect("hinge angle");
    assert!(
        (minus + 1_570_796).abs() <= 2_500,
        "negative quarter turn: {minus}"
    );

    assert!(world.set_body_orientation_q30(1, door, [0, q30, 0, 0]));
    let half = world.hinge_angle_urad(id).expect("hinge angle");
    assert!(
        (half.abs() - 3_141_593).abs() <= 3_000,
        "half turn is ±π: {half}"
    );

    // A non-hinge joint has no angle.
    let mut rod = World::new(2_000);
    let a = spawn_sphere(&mut rod, 1, [-500, 0, 0], 1);
    let b = spawn_sphere(&mut rod, 1, [500, 0, 0], 1);
    let rod_id = rod
        .add_joint(1, a, b, rod_kind(1_000))
        .expect("distance joint");
    assert_eq!(rod.hinge_angle_urad(rod_id), None);
    assert_eq!(rod.hinge_angle_urad(99), None);
}

fn rotated_body_y(q: [i32; 4]) -> [f64; 3] {
    let scale = 1 << 30;
    let q = q.map(|value| value as f64 / scale as f64);
    let norm = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    let [x, y, z, w] = q.map(|value| value / norm);
    [
        2.0 * (x * y - w * z),
        1.0 - 2.0 * (x * x + z * z),
        2.0 * (w * x + y * z),
    ]
}

#[test]
fn hinge_axes_stay_parallel_after_tilt_and_off_axis_spin() {
    let mut world = World::new(4_000);
    let post = spawn_sphere(&mut world, 1, [0, 0, 0], 0);
    let boxy = world.spawn(
        1,
        Aabb::new([-100, -100, -100], [100, 100, 100]),
        [0, 0, 0],
        2,
    );
    world
        .add_joint(
            1,
            post,
            boxy,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
        )
        .expect("hinge");

    // Tilt B by 0.2 rad about X and give it spin about both off-axis
    // directions; the hinge must remove both and leave the Y axis parallel.
    let half = 0.1_f64;
    let q = [
        (half.sin() * 1_073_741_824.0).round() as i32,
        0,
        0,
        (half.cos() * 1_073_741_824.0).round() as i32,
    ];
    assert!(world.set_body_orientation_q30(1, boxy, q));
    assert!(world.set_body_spin(1, boxy, [1_500, 0, -800]));

    // The split orientation pass removes most of the tilt in the first tick;
    // a velocity-only Baumgarte pass would leave ~0.16 rad (cos ~0.987).
    world.tick(DT);
    let after_one = rotated_body_y(world.zone(1).unwrap().body(boxy).unwrap().orientation_q30);
    assert!(
        after_one[1] > 0.998,
        "split orientation correction did not run: axis={after_one:?}"
    );
    for _ in 0..11 {
        world.tick(DT);
    }
    let body = world.zone(1).unwrap().body(boxy).unwrap();
    let axis = rotated_body_y(body.orientation_q30);
    assert!(
        axis[1] > 0.999_95,
        "hinge axes stayed tilted: axis={axis:?} spin={:?} pose={:?}",
        body.angular_velocity_mrad_s,
        body.orientation_q30
    );
    assert!(
        body.angular_velocity_mrad_s[0].abs() < 20 && body.angular_velocity_mrad_s[2].abs() < 20,
        "off-axis spin survived: {:?}",
        body.angular_velocity_mrad_s
    );
    assert!(
        body.center_mm.iter().all(|value| value.abs() <= 2),
        "coincident hinge centres drifted: {:?}",
        body.center_mm
    );
}

#[test]
fn hinge_alignment_impulse_counts_toward_break_budget() {
    let mut world = World::new(4_000);
    let post = spawn_sphere(&mut world, 1, [0, 0, 0], 0);
    let boxy = world.spawn(
        1,
        Aabb::new([-100, -100, -100], [100, 100, 100]),
        [0, 0, 0],
        2,
    );
    // Ix = 2·(100²+100²)/3 = 13333 kg·mm²; cancelling 1500 mrad/s about X
    // needs ~20000 kg·mm²/s, which is above this 5 kg·mm/s budget (5000).
    let id = world
        .add_joint_with_settings(
            1,
            post,
            boxy,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
            WorldJointSettings {
                limits_urad: None,
                motor: None,
                break_impulse: Some(5),
                collide_connected: false,
            },
        )
        .expect("hinge");
    assert!(world.set_body_spin(1, boxy, [1_500, 0, 0]));
    world.tick(DT);
    assert!(
        world.joint(id).is_none(),
        "alignment impulse over budget must break the hinge"
    );
    let spin_x = world
        .zone(1)
        .unwrap()
        .body(boxy)
        .unwrap()
        .angular_velocity_mrad_s[0];
    assert!(
        spin_x > 800 && spin_x < 1_400,
        "only the remaining budget may be applied, got spin_x={spin_x}"
    );
}

#[test]
fn hinge_motor_drives_relative_spin_and_respects_torque_cap() {
    // The door's inertia about its pin is `I_yy + m·L² = 2,013,333 kg·mm²`.
    // 130 N·m can supply the 2,013,333 kg·mm²/s needed to reach 1000 mrad/s
    // in one 60 Hz tick.
    let (mut world, id, door) = hinged_door(WorldJointSettings {
        limits_urad: None,
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_000,
            max_torque_mnm: 130_000,
        }),
        break_impulse: None,
        collide_connected: false,
    });
    world.tick(DT);
    let spin = world_spin(&world, 1, door);
    assert!(
        (spin[1] - 1_000).abs() <= 2,
        "motor should reach its target speed: {spin:?}"
    );
    // Joint spin is integrated into orientation on the next tick, the same
    // explicit step the centre translation uses.
    let angle_after_one = world.hinge_angle_urad(id).expect("angle");
    assert!(
        angle_after_one.abs() <= 1_000,
        "motor spin applies on the next tick: {angle_after_one}"
    );
    world.tick(DT);
    let angle_after_two = world.hinge_angle_urad(id).expect("angle");
    assert!(
        (14_000..19_000).contains(&angle_after_two),
        "one tick at 1000 mrad/s is about 16.7 mrad: {angle_after_two}"
    );
    world.tick(DT);
    let angle_after_three = world.hinge_angle_urad(id).expect("angle");
    assert!(
        angle_after_three > angle_after_two + 10_000,
        "motor keeps turning the door: {angle_after_two} -> {angle_after_three}"
    );

    // A 10 N·m cap limits the first-tick spin well below the target:
    // 10 N·m · (1/60 s) / I_pin ≈ 82.8 mrad/s.
    let (mut capped, _, capped_door) = hinged_door(WorldJointSettings {
        limits_urad: None,
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_000,
            max_torque_mnm: 10_000,
        }),
        break_impulse: None,
        collide_connected: false,
    });
    capped.tick(DT);
    let first = world_spin(&capped, 1, capped_door)[1];
    assert!(
        (80..=86).contains(&first),
        "10 N·m should add about 82 mrad/s per tick: {first}"
    );
    for _ in 0..30 {
        capped.tick(DT);
    }
    let settled = world_spin(&capped, 1, capped_door)[1];
    assert!(
        (settled - 1_000).abs() <= 3,
        "motor keeps accelerating until the target: {settled}"
    );
}

#[test]
fn hinge_limit_position_projection_pulls_a_deep_overshoot_back_to_the_stop() {
    let (mut world, id, _door) = hinged_door(WorldJointSettings {
        limits_urad: Some([-50_000, 50_000]),
        motor: None,
        break_impulse: None,
        collide_connected: false,
    });
    // Deep yaw offset: -0.09 rad is 40 mrad past the lower stop.
    let half = -0.045_f64;
    let scale = (1i64 << 30) as f64;
    let s = (half.sin() * scale).round() as i32;
    let w = (half.cos() * scale).round() as i32;
    assert!(world.set_body_orientation_q30(1, _door, [0, s, 0, w]));
    let before = world.hinge_angle_urad(id).expect("hinge angle");
    assert!(
        (before + 90_000).abs() <= 1_000,
        "setup angle should be -90 mrad, got {before}"
    );

    world.tick(DT);
    let after = world.hinge_angle_urad(id).expect("hinge angle");
    assert!(
        (-51_000..=51_000).contains(&after),
        "one tick of position projection should bring a deep overshoot back to the stop, got {after}"
    );
}

#[test]
fn deep_hinge_limit_overshoot_does_not_inject_velocity_or_energy() {
    let (mut world, id, door) = hinged_door(WorldJointSettings {
        limits_urad: Some([-50_000, 50_000]),
        motor: None,
        break_impulse: None,
        collide_connected: false,
    });
    // Start 0.9 rad past the lower stop: pure position error, zero velocity.
    let half = -0.5_f64;
    let scale = (1i64 << 30) as f64;
    let s = (half.sin() * scale).round() as i32;
    let w = (half.cos() * scale).round() as i32;
    assert!(world.set_body_orientation_q30(1, door, [0, s, 0, w]));
    let before = world.hinge_angle_urad(id).expect("hinge angle");
    assert!(
        before < -850_000,
        "setup should be deep past the stop: {before}"
    );
    assert_eq!(
        world
            .zone(1)
            .unwrap()
            .body(door)
            .unwrap()
            .angular_velocity_mrad_s,
        [0; 3]
    );

    world.tick(DT);
    let after = world.hinge_angle_urad(id).expect("hinge angle");
    let body = *world.zone(1).unwrap().body(door).unwrap();
    assert!(
        (-51_000..=51_000).contains(&after),
        "the position pass pulls the door back to the stop: {after}"
    );
    // The removed Baumgarte velocity bias means a position-only correction
    // does not leave spin behind. Any residual would inject energy every tick
    // the door remains past the stop.
    assert_eq!(
        body.angular_velocity_mrad_s, [0; 3],
        "deep limit position correction must not inject angular velocity"
    );
    assert_eq!(body.velocity_mm_s, [0; 3], "no linear velocity injected");
    let energy = world
        .zone(1)
        .unwrap()
        .bodies()
        .iter()
        .map(|body| {
            let v = body.velocity_mm_s;
            let w_spin = body.angular_velocity_mrad_s;
            (v.iter().map(|x| x * x).sum::<i64>() + w_spin.iter().map(|x| x * x).sum::<i64>())
                as i128
        })
        .sum::<i128>();
    assert_eq!(energy, 0, "no kinetic energy injected by the limit stop");
}

#[test]
fn hinge_limits_stop_rotation_and_push_back_inside_the_range() {
    let (mut unconstrained, _, _unconstrained_door) = hinged_door(WorldJointSettings {
        limits_urad: None,
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_000,
            max_torque_mnm: 1_000,
        }),
        break_impulse: None,
        collide_connected: false,
    });
    for _ in 0..120 {
        unconstrained.tick(DT);
    }
    let free_angle = unconstrained.hinge_angle_urad(1).expect("hinge angle");
    assert!(
        free_angle.abs() > 50_000,
        "unlimited motor turns the door to its stop-free angle: {free_angle}"
    );

    let (mut limited, id, door) = hinged_door(WorldJointSettings {
        limits_urad: Some([-50_000, 50_000]),
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_000,
            max_torque_mnm: 1_000,
        }),
        break_impulse: None,
        collide_connected: false,
    });
    let mut max_seen = i64::MIN;
    for _ in 0..120 {
        limited.tick(DT);
        let angle = limited.hinge_angle_urad(id).expect("hinge angle");
        max_seen = max_seen.max(angle);
        assert!(
            (-70_000..=80_000).contains(&angle),
            "upper limit must hold the door near 50 mrad: {angle}"
        );
    }
    assert!(
        max_seen <= 80_000,
        "door drifted past the upper stop: {max_seen}"
    );
    assert!(
        limited.joint(id).is_some(),
        "an intact limit joint stays present"
    );
    let _ = door;

    // Start just past the lower stop with no motor: the limit pushes the door
    // back inside the allowed range instead of leaving it outside.
    let (mut lower, lower_id, lower_door) = hinged_door(WorldJointSettings {
        limits_urad: Some([-50_000, 50_000]),
        motor: None,
        break_impulse: None,
        collide_connected: false,
    });
    let half_angle = 51_000.0_f64 / 2.0 / 1_000_000.0;
    let sin_half = (half_angle.sin() * 1_073_741_824.0).round() as i32;
    let cos_half = (half_angle.cos() * 1_073_741_824.0).round() as i32;
    assert!(lower.set_body_orientation_q30(1, lower_door, [0, -sin_half, 0, cos_half]));
    let before = lower.hinge_angle_urad(lower_id).expect("angle");
    assert!(
        before <= -50_500 && before > -54_000,
        "starts below the lower stop: {before}"
    );
    for _ in 0..120 {
        lower.tick(DT);
    }
    let after = lower.hinge_angle_urad(lower_id).expect("angle");
    assert!(
        (-50_000..=50_000).contains(&after) && after > before,
        "lower limit must push the door back into range: {before} -> {after}"
    );
    assert!(
        lower_spin_is_settled(&lower, lower_door),
        "limit push should settle: {:?}",
        world_spin(&lower, 1, lower_door)
    );
}

fn lower_spin_is_settled(world: &World, body: u64) -> bool {
    world_spin(world, 1, body)[1].abs() <= 20
}

#[test]
fn hinge_actuator_load_counts_toward_break_threshold() {
    // Reaching 1000 mrad/s about the pin on this 1 m door takes about
    // 2,013,333 kg·mm²/s of angular impulse; 100 kg·mm/s of break budget is
    // 100,000 of those units (about 49 mrad/s at the pin), so the joint breaks
    // after transmitting the partial budget.
    let (mut world, id, door) = hinged_door(WorldJointSettings {
        limits_urad: None,
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_000,
            max_torque_mnm: 130_000,
        }),
        break_impulse: Some(100),
        collide_connected: false,
    });
    world.tick(DT);
    assert!(
        world.joint(id).is_none(),
        "motor impulse above the break budget removes the joint"
    );
    let spin = world_spin(&world, 1, door)[1];
    assert!(
        spin > 0 && spin < 1_000,
        "only the remaining impulse budget is applied: {spin}"
    );

    // A generous threshold (3000 kg·mm/s = 3,000,000 angular units) keeps
    // the same motor alive at its target speed.
    let (mut intact, intact_id, intact_door) = hinged_door(WorldJointSettings {
        limits_urad: None,
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_000,
            max_torque_mnm: 130_000,
        }),
        break_impulse: Some(3_000),
        collide_connected: false,
    });
    intact.tick(DT);
    assert!(intact.joint(intact_id).is_some());
    assert!((world_spin(&intact, 1, intact_door)[1] - 1_000).abs() <= 2);
}

#[test]
fn hinge_anchor_rotates_with_the_body_orientation() {
    let mut world = World::new(2_000);
    let post = spawn_sphere(&mut world, 1, [0, 1_000, 0], 0);
    let door = world.spawn(
        1,
        Aabb::new([900, 900, -100], [1_100, 1_100, 100]),
        [0; 3],
        2,
    );
    // Rotate the door 90° about Y before adding the hinge. Its local anchor
    // (-1000, 0, 0) now points along +Z, so the hinge must pull the rotated
    // anchor back to the post rather than treating the offset as world-axis.
    let diag = 759_250_125_i32;
    assert!(world.set_body_orientation_q30(1, door, [0, diag, 0, diag]));
    let rotated_anchor = local_point(&world, 1, door, [-1_000, 0, 0]);
    assert!(
        rotated_anchor[2] > 950 && rotated_anchor[0] > 950,
        "orientation must rotate the local anchor: {rotated_anchor:?}"
    );
    world
        .add_joint(
            1,
            post,
            door,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [-1_000, 0, 0],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
        )
        .expect("hinge");
    for _ in 0..10 {
        world.tick(DT);
    }
    let pin = center(&world, 1, post);
    let anchor = local_point(&world, 1, door, [-1_000, 0, 0]);
    assert!(
        distance(anchor, pin) <= 5.0,
        "rotated anchor left the pin: anchor={anchor:?} pin={pin:?}"
    );
    let axis = {
        let body = world.zone(1).unwrap().body(door).unwrap();
        let q = body.orientation_q30;
        // Body-local +Y transformed by the Q30 orientation (world Y in the
        // vertical door frame); just check the hinge did not flip the pallet.
        let (x, y, z, w) = (q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64);
        let s = (1u64 << 30) as f64;
        [
            2.0 * (x * y + z * w) / (s * s),
            1.0 - 2.0 * (x * x + z * z) / (s * s),
            2.0 * (y * z - x * w) / (s * s),
        ]
    };
    assert!(
        axis[1] > 0.999,
        "hinge axis tilted after rotation: {axis:?}"
    );
}

#[test]
fn off_centre_distance_anchor_produces_lever_arm_spin() {
    let mut world = World::new(2_000);
    let post = spawn_sphere(&mut world, 1, [0, 0, 0], 0);
    let crate_body = world.spawn(
        1,
        Aabb::new([900, -100, -100], [1_100, 100, 100]),
        [0; 3],
        2,
    );
    let diag = 759_250_125_i32;
    assert!(world.set_body_orientation_q30(1, crate_body, [0, diag, 0, diag]));
    // The box-local +X anchor now points along -Z; the rod pulls from a
    // displaced point 1 m from the centre of mass, so the correction both
    // translates and spins the box about Y.
    world
        .add_joint(
            1,
            post,
            crate_body,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [1_000, 0, 0],
                rest_mm: 1_000,
            },
        )
        .expect("distance");
    let initial_anchor = local_point(&world, 1, crate_body, [1_000, 0, 0]);
    assert!(
        initial_anchor[2] < -950,
        "local +X should rotate to -Z: {initial_anchor:?}"
    );
    // Give the body a velocity with a component along the rod so the velocity
    // constraint, not just the split position pass, must respond at the anchor.
    world.set_velocity(1, crate_body, [0, 0, -300]);
    world.tick(DT);
    let first_anchor = local_point(&world, 1, crate_body, [1_000, 0, 0]);
    let first_spin = world_spin(&world, 1, crate_body);
    // The linearised split correction converges over a few ticks; the lever
    // arm still produces a nonzero spin on the very first tick.
    for _ in 0..8 {
        world.tick(DT);
    }
    let anchor = local_point(&world, 1, crate_body, [1_000, 0, 0]);
    let len = distance(anchor, [0, 0, 0]);
    assert!(
        (len - 1_000.0).abs() <= 5.0,
        "rotated distance anchor holds rest length: {anchor:?} len={len} (first={first_anchor:?})"
    );
    let spin = world_spin(&world, 1, crate_body);
    assert!(
        first_spin[1].abs() > 20,
        "first-tick off-centre rod impulse must spin the box about Y: {first_spin:?}"
    );
    assert!(
        spin[1].abs() > 20,
        "off-centre rod spin should persist: {spin:?}"
    );
}

#[test]
fn hinge_antiparallel_axes_recover_to_alignment() {
    let mut world = World::new(2_000);
    let post = spawn_sphere(&mut world, 1, [0, 0, 0], 0);
    let bob = world.spawn(1, Aabb::new([-100, -100, -100], [100, 100, 100]), [0; 3], 2);
    // Rotate body b 180° about X: its local +Y hinge axis starts at world -Y,
    // exactly opposite body a's +Y axis where cross(a, b) vanishes.
    assert!(world.set_body_orientation_q30(1, bob, [1 << 30, 0, 0, 0]));
    world
        .add_joint(
            1,
            post,
            bob,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
        )
        .expect("hinge");
    for tick in 0..30 {
        world.tick(DT);
        let body = world.zone(1).unwrap().body(bob).unwrap();
        let q = body.orientation_q30;
        let (x, y, z, w) = (q[0] as f64, q[1] as f64, q[2] as f64, q[3] as f64);
        let s = (1u64 << 30) as f64;
        let axis = [
            2.0 * (x * y + z * w) / (s * s),
            1.0 - 2.0 * (x * x + z * z) / (s * s),
            2.0 * (y * z - x * w) / (s * s),
        ];
        assert!(
            axis[1] > 0.999,
            "anti-parallel hinge did not realign at tick {tick}: {axis:?}"
        );
        let c = body.center_mm;
        assert!(
            c[0].abs() <= 5 && c[1].abs() <= 5 && c[2].abs() <= 5,
            "hinge drifted at tick {tick}: {c:?}"
        );
    }
}

#[test]
fn hinge_cumulative_angle_keeps_counting_past_one_turn() {
    let (mut world, id, _door) = hinged_door(WorldJointSettings {
        limits_urad: None,
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_000,
            max_torque_mnm: 1_000,
        }),
        break_impulse: None,
        collide_connected: false,
    });
    assert_eq!(world.hinge_angle_urad(id), Some(0));
    let mut previous = 0i64;
    for tick in 0..600 {
        world.tick(DT);
        let angle = world.hinge_angle_urad(id).expect("hinge angle");
        assert!(
            angle + 50_000 >= previous,
            "cumulative angle jumped backwards at tick {tick}: {previous} -> {angle}"
        );
        previous = angle;
    }
    let end = world.hinge_angle_urad(id).expect("hinge angle");
    assert!(
        end > 6_500_000 && end < 11_000_000,
        "motor should carry the cumulative angle past 2π (wrapped query would stay in ±π): {end}"
    );
    // Selecting another branch with the setter moves the reported cumulative
    // angle by whole turns without moving the bodies.
    assert!(world.set_joint_angle(id, end + 2 * 6_283_186));
    let shifted = world.hinge_angle_urad(id).expect("hinge angle");
    assert!(
        (shifted - (end + 2 * 6_283_186)).abs() <= 2,
        "set_joint_angle selects turn k: {shifted}"
    );
}

#[test]
fn hinge_limits_beyond_pi_hold_the_cumulative_angle() {
    let (mut world, id, door) = hinged_door(WorldJointSettings {
        limits_urad: Some([5_000_000, 7_000_000]),
        motor: Some(trit_world::WorldJointMotor {
            target_velocity_mrad_s: 1_000,
            max_torque_mnm: 100_000,
        }),
        break_impulse: None,
        collide_connected: false,
    });
    // Place the door on the wrapped equivalent of 5 rad (-1.283 rad) and
    // select turn 1 so the lower stop starts exactly at the pose.
    let wrapped = (5_000_000 - 6_283_186) as f64 / 1_000_000.0;
    let half = wrapped / 2.0;
    let scale = (1i64 << 30) as f64;
    let s = (half.sin() * scale).round() as i32;
    let w = (half.cos() * scale).round() as i32;
    assert!(world.set_body_orientation_q30(1, door, [0, s, 0, w]));
    assert!(world.set_joint_angle(id, 5_000_000));
    assert!(
        (world.hinge_angle_urad(id).expect("angle") - 5_000_000).abs() <= 3_000,
        "setup selects the 5 rad branch"
    );
    let mut max_seen = i64::MIN;
    for tick in 0..600 {
        world.tick(DT);
        let angle = world.hinge_angle_urad(id).expect("hinge angle");
        max_seen = max_seen.max(angle);
        assert!(
            angle <= 7_300_000,
            "upper stop at 7 rad must hold a cumulative-angle hinge at tick {tick}: {angle}"
        );
    }
    let end = world.hinge_angle_urad(id).expect("hinge angle");
    assert!(
        (6_500_000..=7_050_000).contains(&end),
        "motor should settle against the beyond-π upper stop near 7 rad: {end}"
    );
    assert!(
        max_seen >= 6_500_000,
        "limit must let the hinge turn past π before stopping: max={max_seen}"
    );
    assert!(world.joint(id).is_some(), "unbroken beyond-π hinge stays");
}

#[test]
fn hinge_cumulative_angle_round_trips_scene_v17_and_v16_falls_back_to_pose() {
    let (mut world, id, door) = hinged_door(WorldJointSettings {
        limits_urad: Some([5_000_000, 7_000_000]),
        motor: None,
        break_impulse: None,
        collide_connected: false,
    });
    let target = 7_500_000i64;
    // Pose the door at the wrapped equivalent of 7.5 rad, then declare turn 1.
    let wrapped = (target - 6_283_186) as f64 / 1_000_000.0;
    let half = wrapped / 2.0;
    let scale = (1i64 << 30) as f64;
    let s = (half.sin() * scale).round() as i32;
    let w = (half.cos() * scale).round() as i32;
    assert!(world.set_body_orientation_q30(1, door, [0, s, 0, w]));
    assert!(world.set_joint_angle(id, target));
    assert!(
        (world.hinge_angle_urad(id).expect("angle") - target).abs() <= 3_000,
        "setup selects the 7.5 rad branch"
    );
    let text = world.to_scene_text();
    assert!(text.starts_with("trit-world 20\n"), "{text}");
    let joint_line = text
        .lines()
        .find(|line| line.starts_with("joint "))
        .expect("hinge joint record");
    let encoded_angle: i64 = joint_line
        .split("angle:")
        .nth(1)
        .and_then(|tail| tail.split_whitespace().next())
        .and_then(|token| token.parse().ok())
        .expect("v17 hinge record carries `angle:`");
    assert!(
        (encoded_angle - target).abs() <= 3_000,
        "v17 hinge record carries the explicit cumulative angle: {encoded_angle}"
    );
    let loaded = World::from_scene_text(&text).expect("v17 loads");
    let loaded_joint = loaded.joint(id).expect("loaded hinge");
    assert_eq!(loaded_joint.kind, world.joint(id).unwrap().kind);
    assert_eq!(loaded_joint.settings, world.joint(id).unwrap().settings);
    assert!(
        (loaded_joint.angle_urad - encoded_angle).abs() <= 2,
        "stored angle round-trips: {} vs {encoded_angle}",
        loaded_joint.angle_urad
    );
    assert!(
        (loaded.hinge_angle_urad(id).expect("angle") - target).abs() <= 3_000,
        "saved cumulative angle survives reload"
    );

    // A v16 save has no `angle:` token: its hinge starts on the branch nearest
    // the current wrapped pose, not at zero.
    let (mut quarter, quarter_id, quarter_door) = hinged_door(WorldJointSettings::default());
    let half = std::f64::consts::FRAC_PI_4;
    let scale = (1i64 << 30) as f64;
    let s = (half.sin() * scale).round() as i32;
    let w = (half.cos() * scale).round() as i32;
    assert!(quarter.set_body_orientation_q30(1, quarter_door, [0, s, 0, w]));
    let v17 = quarter.to_scene_text();
    let expected = quarter.hinge_angle_urad(quarter_id).expect("angle");
    assert!(
        (expected - 1_570_796).abs() <= 2_500,
        "quarter turn encoded in v17 save: {expected}"
    );
    let mut v16 = v17.replacen("trit-world 20", "trit-world 16", 1);
    v16 = v16.replace(&format!(" angle:{expected}"), "");
    let old = World::from_scene_text(&v16).expect("v16 loads");
    let recovered = old.hinge_angle_urad(quarter_id).expect("angle");
    assert!(
        (recovered - expected).abs() <= 2_500,
        "v16 fallback starts from the wrapped body pose: {recovered} vs {expected}"
    );
}
