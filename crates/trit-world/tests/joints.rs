//! Integer joints in the authority layer: distance rods, hinges, springs, API,
//! determinism and scene-text v13.

use trit_spatial::{Aabb, Capsule};
use trit_world::{FieldKind, FieldSpec, JointKind, World, SCENE_VERSION};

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
        let c = center(&world, 1, door);
        let anchor = [c[0] - 1_000, c[1], c[2]];
        assert!(
            distance(anchor, [0, 1_000, 0]) <= 2.0,
            "anchor drifted: {anchor:?}"
        );
    }
    // A point-to-point constraint removes the relative velocity at the anchor,
    // so the pin holds the box centre where it started.
    let door_now = center(&world, 1, door);
    assert!(
        (door_now[0] - 1_000).abs() <= 4 && (door_now[1] - 1_000).abs() <= 4,
        "door slid off the pin: {door_now:?}"
    );
    let door_body = world.zone(1).unwrap().body(door).unwrap();
    assert_eq!(door_body.velocity_mm_s, [0, 0, 0]);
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
fn scene_text_v13_round_trips_every_joint_kind() {
    assert_eq!(SCENE_VERSION, 14);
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
    assert!(text.starts_with("trit-world 14\n"), "{text}");
    assert!(text.contains("next 4 1 1 1 4\n"), "{text}");
    assert!(
        text.contains("joint 1 1 1 2 distance 1 2 3 -4 -5 -6 1000\n"),
        "{text}"
    );
    assert!(
        text.contains("joint 2 1 2 3 hinge 4 0 0 -4 0 0 0 1000000 0 0 0 1000000\n"),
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
    assert!(upgraded.starts_with("trit-world 14\n"), "{upgraded}");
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
            "expected 13 fields",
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
