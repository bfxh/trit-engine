//! Shape casts and ray casts in `trit-physics`.

use trit_physics::{BodyDesc, CastHit, PhysicsWorld, Quat, Shape};

fn assert_near(actual: f64, expected: f64, what: &str) {
    assert!(
        (actual - expected).abs() < 1.0e-3,
        "{what}: got {actual}, expected {expected}"
    );
}

#[test]
fn cast_sphere_and_capsule_hit_floor_and_bodies() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    // Floor: box half [5, 1, 5] centred at y = -1 -> top face at y = 0.
    let floor = world.add_fixed(Shape::cuboid([5.0, 1.0, 5.0]), [0.0, -1.0, 0.0]);
    // Sphere body radius 1 at (3, 2, 0).
    let ball = world.add_dynamic(Shape::sphere(1.0), [3.0, 2.0, 0.0]);

    // Sphere radius 0.5 falling from y = 5 touches the floor at 5 - 0.5 = 4.5.
    let hit = world
        .cast_shape(
            Shape::sphere(0.5),
            Quat::IDENTITY,
            [0.0, 5.0, 0.0],
            [0.0, -1.0, 0.0],
            10.0,
        )
        .expect("sphere hits floor");
    assert_eq!(hit.body, floor);
    assert_near(hit.distance, 4.5, "sphere-floor distance");
    assert!(
        (hit.normal[1] - 1.0).abs() < 1.0e-3,
        "normal {:?}",
        hit.normal
    );
    assert!(hit.point[1].abs() < 1.0e-3, "contact point {:?}", hit.point);

    // Out of range by a hair: no hit.
    assert!(world
        .cast_shape(
            Shape::sphere(0.5),
            Quat::IDENTITY,
            [0.0, 5.0, 0.0],
            [0.0, -1.0, 0.0],
            4.4
        )
        .is_none());

    // Capsule radius 0.2 half height 0.5: foot 0.7 below its centre, so from
    // y = 3 it touches the floor after 2.3.
    let capsule = Shape::capsule(0.2, 0.5);
    let hit = world
        .cast_shape(
            capsule,
            Quat::IDENTITY,
            [0.0, 3.0, 0.0],
            [0.0, -1.0, 0.0],
            10.0,
        )
        .expect("capsule hits floor");
    assert_eq!(hit.body, floor);
    assert_near(hit.distance, 2.3, "capsule-floor distance");

    // Capsule above the sphere body at (3, 2, 0): the ball top is y = 3; the
    // capsule foot is 0.7 below its centre -> centre at 3.7. From y = 5 the
    // box-shaped sweep misses the ball only if x is far, so cast straight down.
    let hit = world
        .cast_shape(
            capsule,
            Quat::IDENTITY,
            [3.0, 5.0, 0.0],
            [0.0, -1.0, 0.0],
            10.0,
        )
        .expect("capsule hits ball");
    assert_eq!(hit.body, ball);
    assert_near(hit.distance, 1.3, "capsule-ball distance");

    // Invalid input finds nothing.
    assert!(world
        .cast_shape(
            Shape::sphere(0.5),
            Quat::IDENTITY,
            [0.0, 5.0, 0.0],
            [0.0, 0.0, 0.0],
            10.0
        )
        .is_none());
    assert!(world
        .cast_shape(
            Shape::sphere(0.5),
            Quat::IDENTITY,
            [0.0, 5.0, 0.0],
            [0.0, -1.0, 0.0],
            -1.0
        )
        .is_none());
    assert!(world
        .cast_shape(
            Shape::Sphere { radius: 0.0 },
            Quat::IDENTITY,
            [0.0, 5.0, 0.0],
            [0.0, -1.0, 0.0],
            10.0
        )
        .is_none());
}

#[test]
fn cast_box_respects_orientation_and_exclusion() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let floor = world.add_fixed(Shape::cuboid([5.0, 1.0, 5.0]), [0.0, -1.0, 0.0]);
    let shape = Shape::cuboid([0.5, 0.25, 0.5]);

    // Axis aligned: bottom 0.25 below centre; from y = 5 -> distance 4.75.
    let hit = world
        .cast_shape(
            shape,
            Quat::IDENTITY,
            [0.0, 5.0, 0.0],
            [0.0, -1.0, 0.0],
            10.0,
        )
        .unwrap();
    assert_eq!(hit.body, floor);
    assert_near(hit.distance, 4.75, "box-floor distance");

    // Rotated 45 degrees about z: the y half extent becomes
    // (0.5 + 0.25) / sqrt(2) = 0.53033.
    let rotation = Quat::from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_4);
    let hit = world
        .cast_shape(shape, rotation, [0.0, 5.0, 0.0], [0.0, -1.0, 0.0], 10.0)
        .unwrap();
    assert_eq!(hit.body, floor);
    assert_near(
        hit.distance,
        5.0 - 0.75 / 2.0_f64.sqrt(),
        "rotated distance",
    );

    // A body starting inside the floor reports 0; excluding the floor's own
    // overlap leaves only the floor as target, so exclusion of the floor skips it.
    let inside = world
        .cast_shape(
            shape,
            Quat::IDENTITY,
            [0.0, 0.0, 0.0],
            [0.0, -1.0, 0.0],
            10.0,
        )
        .expect("starts touching the floor");
    assert_eq!(inside.distance, 0.0);
    assert!(world
        .cast_shape_excluding(
            shape,
            Quat::IDENTITY,
            [0.0, 0.0, 0.0],
            [0.0, -1.0, 0.0],
            10.0,
            floor
        )
        .is_none());

    // Excluding the only obstacle leaves nothing; with a second body the sweep
    // passes the excluded one and hits the next.
    let above = world.add_dynamic(Shape::sphere(1.0), [0.0, 6.0, 0.0]);
    let hit = world
        .cast_shape_excluding(
            shape,
            Quat::IDENTITY,
            [0.0, 5.0, 0.0],
            [0.0, -1.0, 0.0],
            10.0,
            above,
        )
        .expect("passes the excluded sphere");
    assert_eq!(hit.body, floor);
    assert_near(hit.distance, 4.75, "excluded sweep distance");
}

#[test]
fn cast_away_from_everything_finds_nothing() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    world.add_fixed(Shape::cuboid([5.0, 1.0, 5.0]), [0.0, -1.0, 0.0]);
    let shape = Shape::cuboid([0.5, 0.25, 0.5]);
    assert!(world
        .cast_shape(
            shape,
            Quat::IDENTITY,
            [0.0, 5.0, 0.0],
            [0.0, 1.0, 0.0],
            10.0
        )
        .is_none());
}

#[test]
fn cast_rotated_capsule_against_box_edge() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    // Static box [0, 2] on every axis.
    world.add_fixed(Shape::cube(1.0), [1.0, 1.0, 1.0]);
    // Capsule lying along z (rotate the local y axis onto z): radius 0.25,
    // half height 0.5, centred at (4, 1.5, 1) so its body sits inside the
    // box's y and z spans, moving along -x. The box face is at x = 2 and the
    // capsule's x reach is its radius 0.25, so touch when its centre reaches
    // x = 2.25 -> distance 1.75 from x = 4.
    let rotation = Quat::from_axis_angle([1.0, 0.0, 0.0], std::f64::consts::FRAC_PI_2);
    let capsule = Shape::capsule(0.25, 0.5);
    let hit = world
        .cast_shape(capsule, rotation, [4.0, 1.5, 1.0], [-1.0, 0.0, 0.0], 10.0)
        .expect("hits the box side");
    assert_near(hit.distance, 1.75, "rotated capsule distance");
    assert!(
        (hit.normal[0] - 1.0).abs() < 1.0e-3,
        "normal {:?}",
        hit.normal
    );
}

#[test]
fn raycast_hits_sphere_box_and_capsule() {
    let mut world = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let sphere = world.add_dynamic(Shape::sphere(1.0), [0.0, 0.0, 0.0]);
    let capsule = world.add_dynamic(Shape::capsule(0.2, 0.5), [5.0, 0.0, 0.0]);
    let rotation = Quat::from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_4);

    // Ray through the sphere centre from the left: hits at x = -1 (distance 4).
    let hit: CastHit = world
        .raycast([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0], 100.0)
        .unwrap();
    assert_eq!(hit.body, sphere);
    assert_near(hit.distance, 4.0, "sphere ray");
    assert!(
        (hit.normal[0] + 1.0).abs() < 1.0e-9,
        "normal {:?}",
        hit.normal
    );

    // Capsule from the left at its centre height: cylinder surface at x = 4.8.
    let hit = world
        .raycast([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0], 100.0)
        .unwrap();
    assert_eq!(hit.body, sphere, "sphere is in front of the capsule");
    let mut world_capsule_only = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let capsule_only = world_capsule_only.add_dynamic(Shape::capsule(0.2, 0.5), [5.0, 0.0, 0.0]);
    let hit = world_capsule_only
        .raycast([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], 100.0)
        .unwrap();
    assert_eq!(hit.body, capsule_only);
    assert_near(hit.distance, 4.8, "capsule side ray");
    // Over the top cap: from (5, 3, 0) straight down the cap top is y = 0.7.
    let hit = world_capsule_only
        .raycast([5.0, 3.0, 0.0], [0.0, -1.0, 0.0], 100.0)
        .unwrap();
    assert_near(hit.distance, 2.3, "capsule cap ray");

    // Rotated box: the box half [1, 0.5, 1] is turned 45 degrees about z, so
    // at x = 0 its top surface is the local +y face: local y = 0.5 meets
    // x_l = 0.5, world y = (0.5 + 0.5)/sqrt(2) = 0.7071 above the centre at
    // y = -5, i.e. y = -4.2929. A ray from (0, 2, 0) straight down travels
    // 6.2929 before touching it; the face normal rotates to (-1, 1)/sqrt(2).
    let mut world_box = PhysicsWorld::new([0.0, 0.0, 0.0]);
    let boxed = world_box.add_body(
        BodyDesc::fixed(Shape::cuboid([1.0, 0.5, 1.0]))
            .at([0.0, -5.0, 0.0])
            .with_rotation(rotation),
    );
    let hit = world_box
        .raycast([0.0, 2.0, 0.0], [0.0, -1.0, 0.0], 100.0)
        .unwrap();
    assert_eq!(hit.body, boxed);
    let expected = 2.0 + 5.0 - 0.5 * 2.0_f64.sqrt();
    assert_near(hit.distance, expected, "rotated box ray");
    let s = std::f64::consts::FRAC_1_SQRT_2;
    assert!(
        (hit.normal[0] + s).abs() < 1.0e-3 && (hit.normal[1] - s).abs() < 1.0e-3,
        "normal {:?}",
        hit.normal
    );

    // Starting inside the sphere reports 0; out of range reports None; the
    // nearest body wins.
    let inside = world
        .raycast([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], 100.0)
        .unwrap();
    assert_eq!(inside.body, sphere);
    assert_eq!(inside.distance, 0.0);
    assert!(world
        .raycast([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0], 3.9)
        .is_none());
    assert!(world
        .raycast([-5.0, 0.0, 0.0], [0.0, 0.0, 0.0], 100.0)
        .is_none());
    let _ = (capsule, rotation);
}
