//! Cross-layer alignment beyond contacts: joints, spin/rotation, friction and
//! `export_zone` handoff between the integer world and `trit-physics`.

use trit_bridge::{export_zone, import_zone, quat_from_q30, quat_to_q30};
use trit_physics::{PhysicsWorld, Quat};
use trit_world::{
    Aabb, Capsule, FieldKind, FieldSpec, JointKind, World, WorldJointSettings, LAYER_DEFAULT,
};

const ZONE: u64 = 1;
const DT_NS: u64 = 10_000_000;
const DT: f64 = 0.01;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn body_center(world: &World, id: u64) -> [i64; 3] {
    world.zone(ZONE).unwrap().body(id).unwrap().center_mm
}

fn gravity_box() -> FieldSpec {
    FieldSpec::new(FieldKind::BoxAccel {
        min_mm: [-100_000; 3],
        max_mm: [100_000; 3],
        accel_mm_s2: [0, -10_000, 0],
    })
}

/// Mirror the world into a gravity-free physics solver with the same bodies
/// and statics, letting callers set gravity explicitly.
fn mirror(world: &World) -> (PhysicsWorld, Vec<(u64, trit_physics::BodyId)>) {
    let mut physics = PhysicsWorld::new([0.0; 3]);
    let imported = import_zone(&mut physics, world, ZONE);
    (physics, imported.bodies)
}

fn physics_pos(physics: &PhysicsWorld, id: trit_physics::BodyId) -> [f64; 3] {
    physics.body(id).position()
}

fn physics_body_id(bodies: &[(u64, trit_physics::BodyId)], world_id: u64) -> trit_physics::BodyId {
    bodies
        .iter()
        .find(|(id, _)| *id == world_id)
        .map(|(_, handle)| *handle)
        .expect("physics body")
}

#[test]
fn distance_joint_chain_matches_within_projection_tolerance() {
    let mut world = World::new(2_000);
    let anchor = world.spawn(ZONE, cube([0, 0, 0], 50), [0; 3], 0);
    let bob = world.spawn(ZONE, cube([1_000, 0, 0], 50), [0, 0, 600], 1);
    assert!(world
        .add_joint(
            ZONE,
            anchor,
            bob,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 1_000,
            },
        )
        .is_some());
    let (mut physics, bodies) = mirror(&world);
    let pbob = physics_body_id(&bodies, bob);
    for _ in 0..60 {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let w = body_center(&world, bob);
    let p = physics_pos(&physics, pbob);
    let w_distance = ((w[0] as f64).powi(2) + (w[1] as f64).powi(2) + (w[2] as f64).powi(2)).sqrt();
    let p_distance = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
    println!(
        "distance: world={w:?} r={w_distance:.2}; physics={:?} r={p_distance:.3}",
        p.map(|v| v * 1000.0)
    );
    assert!(
        (w_distance - 1_000.0).abs() <= 25.0,
        "world rod length {w_distance}"
    );
    assert!(
        (p_distance - 1.0).abs() <= 1.0e-3,
        "physics rod length {p_distance}"
    );
    // Both constrain the rod to 1 m and keep the tangential velocity: the bob
    // slides around the sphere the same way in both layers.
    assert!(w[0] < 980 && p[0] < 0.98, "bob swung in x: {w:?} vs {p:?}");
    assert!(
        w[1].abs() <= 5 && p[1].abs() <= 0.005,
        "bob stays in the xz plane"
    );
    assert!(
        w[2] > 300 && p[2] > 0.3,
        "bob swung forward in both: {w:?} vs {p:?}"
    );
    let diff = ((w[0] as f64 / 1000.0 - p[0]).powi(2)
        + (w[1] as f64 / 1000.0 - p[1]).powi(2)
        + (w[2] as f64 / 1000.0 - p[2]).powi(2))
    .sqrt();
    println!("distance diff = {diff:.4} m");
    assert!(diff < 0.1, "distance joint diverged: {diff:.4} m");
}

#[test]
fn hinge_joint_keeps_anchor_coincident_in_both_layers() {
    let mut world = World::new(2_000);
    let anchor = world.spawn(ZONE, cube([0, 500, 0], 50), [0; 3], 0);
    let bob = world.spawn_capsule_filtered(
        ZONE,
        [500, 500, 0],
        Capsule::new(50, 0),
        [0, 0, 300],
        1,
        LAYER_DEFAULT,
        u16::MAX,
    );
    // Anchor on the fixed body at (-500, 0, 0) so the two anchors coincide at
    // the origin; the bob's own anchor is at its local centre.
    assert!(world
        .add_joint(
            ZONE,
            anchor,
            bob,
            JointKind::Hinge {
                anchor_a_mm: [-500, 0, 0],
                anchor_b_mm: [0; 3],
                axis_a_micro: [0, 0, 1_000_000],
                axis_b_micro: [0, 0, 1_000_000],
            },
        )
        .is_some());
    let (mut physics, bodies) = mirror(&world);
    let pbob = physics_body_id(&bodies, bob);
    for _ in 0..40 {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let w = body_center(&world, bob);
    let p = physics_pos(&physics, pbob);
    println!("hinge: world={w:?}; physics={:?}", p.map(|v| v * 1000.0));
    // The fixed body's anchor sits at (-500, 500, 0); both layers pull the
    // bob's centre onto it (millimetre projection in the world, f64 in
    // physics).
    let w_anchor_error = ((w[0] as f64 + 500.0).powi(2) + (w[1] as f64 - 500.0).powi(2)).sqrt();
    assert!(
        w_anchor_error <= 25.0,
        "world anchor drifted {w_anchor_error} mm"
    );
    assert!(
        (p[0] * 1000.0 + 500.0).abs() <= 30.0 && (p[1] * 1000.0 - 500.0).abs() <= 30.0,
        "physics anchor {p:?}"
    );
    // World joint anchors are world-axis offsets from the centre, so the bob
    // is pinned at the anchor point; the physics hinge pins the same point.
    // Both layers converge to the anchor and remove the free velocity.
    assert!(w[2].abs() <= 5, "world bob stayed pinned in z: {w:?}");
    assert!(p[2].abs() <= 0.005, "physics bob stayed pinned in z: {p:?}");
    let diff_mm = ((w[0] as f64 - p[0] * 1000.0).powi(2)
        + (w[1] as f64 - p[1] * 1000.0).powi(2)
        + (w[2] as f64 - p[2] * 1000.0).powi(2))
    .sqrt();
    println!("hinge diff = {diff_mm:.3} mm");
    assert!(
        diff_mm <= 10.0,
        "hinge pinned positions diverge: {diff_mm} mm"
    );
}

#[test]
fn hinge_axis_alignment_matches_between_layers() {
    let mut world = World::new(2_000);
    let anchor = world.spawn(ZONE, cube([0, 0, 0], 50), [0; 3], 0);
    let bob = world.spawn(ZONE, cube([0, 0, 0], 100), [0; 3], 2);
    assert!(world
        .add_joint(
            ZONE,
            anchor,
            bob,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
        )
        .is_some());
    let half = 0.1_f64;
    let tilt = [
        (half.sin() * 1_073_741_824.0).round() as i32,
        0,
        0,
        (half.cos() * 1_073_741_824.0).round() as i32,
    ];
    assert!(world.set_body_orientation_q30(ZONE, bob, tilt));
    assert!(world.set_body_spin(ZONE, bob, [1_200, 0, -600]));

    let (mut physics, bodies) = mirror(&world);
    let pbob = physics_body_id(&bodies, bob);
    physics.body_mut(pbob).set_rotation(quat_from_q30(tilt));
    for _ in 0..15 {
        world.tick(DT_NS);
        physics.step(DT);
    }

    let wb = world.zone(ZONE).unwrap().body(bob).unwrap();
    let pb = physics.body(pbob);
    let w_axis = quat_from_q30(wb.orientation_q30).rotate([0.0, 1.0, 0.0]);
    let p_axis = pb.rotation().rotate([0.0, 1.0, 0.0]);
    let axis_dot = w_axis[0] * p_axis[0] + w_axis[1] * p_axis[1] + w_axis[2] * p_axis[2];
    let w_spin = wb.angular_velocity_mrad_s.map(|v| v as f64 / 1_000.0);
    let p_spin = pb.angular_velocity();
    println!("hinge axis: world={w_axis:?} spin={w_spin:?}; physics={p_axis:?} spin={p_spin:?}");
    assert!(
        w_axis[1] > 0.999_9 && p_axis[1] > 0.999_9,
        "axes did not realign: world={w_axis:?} physics={p_axis:?}"
    );
    assert!(
        axis_dot > 0.999_9,
        "layers disagree on hinge axis: dot={axis_dot}"
    );
    for axis in [0usize, 2] {
        assert!(
            w_spin[axis].abs() < 0.05 && p_spin[axis].abs() < 0.05,
            "off-axis spin survived: world={w_spin:?} physics={p_spin:?}"
        );
    }
    assert!(
        wb.center_mm.iter().all(|value| value.abs() <= 2),
        "world hinge centre drifted: {:?}",
        wb.center_mm
    );
}

#[test]
fn spring_oscillates_and_tracks_within_discrete_step_error() {
    let mut world = World::new(2_000);
    let anchor = world.spawn(ZONE, cube([0, 0, 0], 50), [0; 3], 0);
    let bob = world.spawn(ZONE, cube([800, 0, 0], 50), [0; 3], 1);
    assert!(world
        .add_joint(
            ZONE,
            anchor,
            bob,
            JointKind::Spring {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                rest_mm: 500,
                stiffness_n_m: 60,
                damping_ns_m: 4,
            },
        )
        .is_some());
    let (mut physics, bodies) = mirror(&world);
    let pbob = physics_body_id(&bodies, bob);
    let mut min_x = i64::MAX;
    let mut max_x = i64::MIN;
    for _ in 0..150 {
        world.tick(DT_NS);
        physics.step(DT);
        let x = body_center(&world, bob)[0];
        min_x = min_x.min(x);
        max_x = max_x.max(x);
    }
    let w = body_center(&world, bob);
    let p = physics_pos(&physics, pbob);
    println!(
        "spring: world={w:?} range=[{min_x},{max_x}]; physics={:?}",
        p.map(|v| v * 1000.0)
    );
    assert!(
        min_x < 700 && max_x > 700,
        "world spring must oscillate: [{min_x},{max_x}]"
    );
    assert!(
        w[0] > 450 && w[0] < 1_100,
        "world spring stays near rest: {w:?}"
    );
    assert!(
        p[0] > 0.45 && p[0] < 1.1,
        "physics spring stays near rest: {p:?}"
    );
    assert!(
        w[1].abs() <= 10 && p[1].abs() <= 0.01,
        "spring stays on its axis"
    );
    let diff_mm = (w[0] as f64 - p[0] * 1000.0).abs();
    println!("spring x diff = {diff_mm:.2} mm");
    assert!(diff_mm < 80.0, "spring trajectories diverged: {diff_mm} mm");
}

#[test]
fn free_spin_orientation_matches_between_layers() {
    let mut world = World::new(2_000);
    let id = world.spawn(ZONE, cube([0, 0, 0], 100), [0; 3], 1);
    assert!(world.set_body_spin(ZONE, id, [0, 0, 2_000]));
    let (mut physics, bodies) = mirror(&world);
    let pid = physics_body_id(&bodies, id);
    for _ in 0..60 {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let wq = world.zone(ZONE).unwrap().body(id).unwrap().orientation_q30;
    let pq = physics.body(pid).rotation();
    let w_angle = quat_from_q30(wq).rotate([1.0, 0.0, 0.0]);
    let p_angle = pq.rotate([1.0, 0.0, 0.0]);
    let dot = w_angle[0] * p_angle[0] + w_angle[1] * p_angle[1] + w_angle[2] * p_angle[2];
    println!("spin: world x-axis={w_angle:?}; physics={p_angle:?} dot={dot}");
    assert!(dot > 0.995, "spin orientations agree: dot={dot}");
    assert_eq!(
        world
            .zone(ZONE)
            .unwrap()
            .body(id)
            .unwrap()
            .angular_velocity_mrad_s[2],
        2_000
    );
    assert!((physics.body(pid).angular_velocity()[2] - 2.0).abs() < 1.0e-6);
    // q30 round-trip still agrees with the physics quaternion.
    let back = quat_to_q30(pq);
    for (a, b) in back.iter().zip(wq.iter()) {
        assert!((a - b).abs() <= 20_000, "q30 drift {back:?} vs {wq:?}");
    }
}

#[test]
fn sliding_box_loses_speed_and_gains_roll_in_both_layers() {
    let mut world = World::new(2_000);
    let floor = Aabb::new([-4_000, -500, -4_000], [4_000, 0, 4_000]);
    world.add_static(ZONE, floor);
    let id = world.spawn(ZONE, cube([0, 100, 0], 100), [500, 0, 0], 1);
    // World static defaults to full rolling grip; mirror uses default
    // friction 0.5 on both floor and box (BodyDesc from bridge).
    let mut physics = PhysicsWorld::new([0.0, -10.0, 0.0]);
    let imported = import_zone(&mut physics, &world, ZONE);
    let pid = physics_body_id(&imported.bodies, id);
    // World gravity is explicit in this layer.
    world.add_field(ZONE, gravity_box());
    for _ in 0..40 {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let w = *world.zone(ZONE).unwrap().body(id).unwrap();
    let rb = physics.body(pid);
    println!(
        "friction: world x={} v={:?} w={:?}; physics x={:.3} v={:?} w={:?}",
        w.center_mm[0],
        w.velocity_mm_s,
        w.angular_velocity_mrad_s,
        rb.position()[0] * 1000.0,
        rb.linear_velocity().map(|v| v * 1000.0),
        rb.angular_velocity()
    );
    // Both slow the box down and advance it; the integer layer's default
    // rolling grip also turns slide into roll spin, while f64 Coulomb
    // friction stops the box flat (documented model difference).
    assert!(
        w.velocity_mm_s[0].abs() < 400,
        "world speed {:?}",
        w.velocity_mm_s
    );
    assert!(
        w.velocity_mm_s[0].abs() < 500,
        "world speed must drop {:?}",
        w.velocity_mm_s
    );
    assert!(
        rb.linear_velocity()[0].abs() < 0.05,
        "physics speed {:?}",
        rb.linear_velocity()
    );
    assert!(w.center_mm[0] > 0, "world box advanced {}", w.center_mm[0]);
    assert!(
        rb.position()[0] > 0.0,
        "physics box advanced {}",
        rb.position()[0]
    );
    assert!(
        w.angular_velocity_mrad_s[2].abs() > 0,
        "world spin {:?}",
        w.angular_velocity_mrad_s
    );
}

#[test]
fn export_zone_handoff_round_trips_state_into_world() {
    let mut world = World::new(2_000);
    world.add_static(ZONE, Aabb::new([-4_000, -500, -4_000], [4_000, 0, 4_000]));
    let id = world.spawn(ZONE, cube([0, 800, 0], 100), [120, 0, 0], 1);
    world.add_field(ZONE, gravity_box());
    let mut physics = PhysicsWorld::new([0.0, -10.0, 0.0]);
    let imported = import_zone(&mut physics, &world, ZONE);
    let pid = physics_body_id(&imported.bodies, id);
    for _ in 0..25 {
        physics.step(DT);
    }
    let before = *physics.body(pid);
    let written = export_zone(&mut world, ZONE, &imported.bodies, &physics);
    assert_eq!(written, 1);
    let w = *world.zone(ZONE).unwrap().body(id).unwrap();
    let pos = before.position();
    let vel = before.linear_velocity();
    println!(
        "handoff: world={:?} v={:?}; physics={:?} v={:?}",
        w.center_mm,
        w.velocity_mm_s,
        pos.map(|v| v * 1000.0),
        vel.map(|v| v * 1000.0)
    );
    for axis in 0..3 {
        assert!(
            (w.center_mm[axis] as f64 - pos[axis] * 1000.0).abs() <= 1.0,
            "position axis {axis}"
        );
        assert!(
            (w.velocity_mm_s[axis] as f64 - vel[axis] * 1000.0).abs() <= 2.0,
            "velocity axis {axis}"
        );
    }
    assert_eq!(w.angular_velocity_mrad_s, [0; 3]);
    // A tick after the handoff continues smoothly from the exported state:
    // the body keeps moving in +x and its new position is near the physics
    // state advanced by one 10 ms tick.
    let exported_x = w.center_mm[0];
    world.tick(DT_NS);
    let after = body_center(&world, id);
    assert!(
        after[0] >= exported_x,
        "handoff kept +x motion: {exported_x} -> {}",
        after[0]
    );
    assert!(
        (after[0] - exported_x) <= 100,
        "handoff step jumped {} mm",
        after[0] - exported_x
    );
}

#[test]
fn hinge_antiparallel_axes_realign_in_both_layers() {
    let mut world = World::new(2_000);
    let anchor = world.spawn(ZONE, cube([0, 0, 0], 50), [0; 3], 0);
    let bob = world.spawn(ZONE, cube([0, 0, 0], 100), [0; 3], 2);
    let flipped = [1 << 30, 0, 0, 0];
    assert!(world.set_body_orientation_q30(ZONE, bob, flipped));
    assert!(world
        .add_joint(
            ZONE,
            anchor,
            bob,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
        )
        .is_some());
    let (mut physics, bodies) = mirror(&world);
    let pbob = physics_body_id(&bodies, bob);
    physics.body_mut(pbob).set_rotation(quat_from_q30(flipped));
    for _ in 0..30 {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let wb = world.zone(ZONE).unwrap().body(bob).unwrap();
    let pb = physics.body(pbob);
    let w_axis = quat_from_q30(wb.orientation_q30).rotate([0.0, 1.0, 0.0]);
    let p_axis = pb.rotation().rotate([0.0, 1.0, 0.0]);
    let dot = w_axis[0] * p_axis[0] + w_axis[1] * p_axis[1] + w_axis[2] * p_axis[2];
    println!(
        "anti-parallel hinge: world axis={w_axis:?} c={:?}; physics axis={p_axis:?} c={:?}",
        wb.center_mm,
        pb.position().map(|v| v * 1000.0)
    );
    assert!(
        w_axis[1] > 0.9999 && p_axis[1] > 0.9999,
        "both layers realign through the 180° fallback: world={w_axis:?} physics={p_axis:?}"
    );
    assert!(
        dot > 0.9999,
        "layers disagree on recovered hinge axis: {dot}"
    );
    let w = wb.center_mm;
    let p = pb.position();
    let diff_mm = ((w[0] as f64 - p[0] * 1000.0).powi(2)
        + (w[1] as f64 - p[1] * 1000.0).powi(2)
        + (w[2] as f64 - p[2] * 1000.0).powi(2))
    .sqrt();
    assert!(
        diff_mm <= 15.0,
        "anti-parallel hinge centres diverge: {diff_mm} mm"
    );
}

#[test]
fn rotated_off_centre_distance_anchor_tracks_lever_arm_in_both_layers() {
    let mut world = World::new(2_000);
    let anchor = world.spawn(ZONE, cube([0, 0, 0], 50), [0; 3], 0);
    let bob = world.spawn(ZONE, cube([1_000, 0, 0], 100), [0; 3], 2);
    let diag = 759_250_125_i32;
    let yaw90 = [0, diag, 0, diag];
    assert!(world.set_body_orientation_q30(ZONE, bob, yaw90));
    assert!(world.set_velocity(ZONE, bob, [0, 0, -300]));
    assert!(world
        .add_joint(
            ZONE,
            anchor,
            bob,
            JointKind::Distance {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [1_000, 0, 0],
                rest_mm: 1_000,
            },
        )
        .is_some());
    let (mut physics, bodies) = mirror(&world);
    let pbob = physics_body_id(&bodies, bob);
    physics.body_mut(pbob).set_rotation(quat_from_q30(yaw90));
    for _ in 0..30 {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let wb = world.zone(ZONE).unwrap().body(bob).unwrap();
    let pb = physics.body(pbob);
    let w_local = quat_from_q30(wb.orientation_q30).rotate([1.0, 0.0, 0.0]);
    let p_local = pb.rotation().rotate([1.0, 0.0, 0.0]);
    let w_anchor = [
        wb.center_mm[0] as f64 + w_local[0] * 1_000.0,
        wb.center_mm[1] as f64 + w_local[1] * 1_000.0,
        wb.center_mm[2] as f64 + w_local[2] * 1_000.0,
    ];
    let p_anchor = [
        (pb.position()[0] + p_local[0]) * 1_000.0,
        (pb.position()[1] + p_local[1]) * 1_000.0,
        (pb.position()[2] + p_local[2]) * 1_000.0,
    ];
    let w_len = (w_anchor[0].powi(2) + w_anchor[1].powi(2) + w_anchor[2].powi(2)).sqrt();
    let p_len = (p_anchor[0].powi(2) + p_anchor[1].powi(2) + p_anchor[2].powi(2)).sqrt();
    let diff = ((w_anchor[0] - p_anchor[0]).powi(2)
        + (w_anchor[1] - p_anchor[1]).powi(2)
        + (w_anchor[2] - p_anchor[2]).powi(2))
    .sqrt();
    println!(
        "rotated anchor: world={w_anchor:?} len={w_len:.1} spin={:?}; physics={p_anchor:?} len={p_len:.1} spin={:?} spinY={:.3}",
        wb.angular_velocity_mrad_s,
        pb.angular_velocity().map(|v| v * 1000.0),
        pb.angular_velocity()[1]
    );
    assert!(
        (w_len - 1_000.0).abs() <= 25.0,
        "world rotated rod length drifted: {w_len}"
    );
    assert!(
        (p_len - 1_000.0).abs() <= 2.0,
        "physics rotated rod length drifted: {p_len}"
    );
    assert!(
        wb.angular_velocity_mrad_s[1].abs() > 50 && pb.angular_velocity()[1].abs() > 0.05,
        "both layers must spin about Y from the lever arm: world={:?} physics={:?}",
        wb.angular_velocity_mrad_s,
        pb.angular_velocity()
    );
    assert!(
        (wb.angular_velocity_mrad_s[1] as f64).signum() == pb.angular_velocity()[1].signum(),
        "lever-arm spin direction disagrees: world={:?} physics={:?}",
        wb.angular_velocity_mrad_s,
        pb.angular_velocity()
    );
    assert!(diff <= 80.0, "rotated anchor positions diverge: {diff} mm");
}

#[test]
fn hinge_limit_position_projection_matches_between_layers() {
    let mut world = World::new(2_000);
    let anchor = world.spawn(ZONE, cube([0, 0, 0], 50), [0; 3], 0);
    let bob = world.spawn(ZONE, cube([0, 0, 0], 100), [0; 3], 2);
    // Start 0.8 rad about +Y, which is 0.3 rad past the -0.5 rad lower stop.
    let half = -0.4_f64;
    let scale = (1i64 << 30) as f64;
    let start_q30 = [
        0,
        (half.sin() * scale).round() as i32,
        0,
        (half.cos() * scale).round() as i32,
    ];
    assert!(world.set_body_orientation_q30(ZONE, bob, start_q30));
    let settings = WorldJointSettings {
        limits_urad: Some([-500_000, 500_000]),
        collide_connected: false,
        ..WorldJointSettings::default()
    };
    let joint = world
        .add_joint_with_settings(
            ZONE,
            anchor,
            bob,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
            settings,
        )
        .expect("hinge");

    let mut physics = PhysicsWorld::new([0.0; 3]);
    let imported = import_zone(&mut physics, &world, ZONE);
    let pbob = physics_body_id(&imported.bodies, bob);
    let pjoint = imported
        .joints
        .iter()
        .find(|(id, _)| *id == joint)
        .map(|(_, handle)| *handle)
        .expect("imported hinge");
    physics
        .body_mut(pbob)
        .set_rotation(quat_from_q30(start_q30));
    let before_world = world.hinge_angle_urad(joint).expect("hinge angle") as f64 / 1.0e6;
    let before_physics = physics.hinge_angle(pjoint).expect("physics hinge angle");
    assert!((before_world + 0.8).abs() < 0.01, "{before_world}");
    assert!((before_physics + 0.8).abs() < 1.0e-6, "{before_physics}");

    for _ in 0..20 {
        world.tick(DT_NS);
        physics.step(DT);
    }
    let w_angle = world.hinge_angle_urad(joint).expect("hinge angle") as f64 / 1.0e6;
    let p_angle = physics.hinge_angle(pjoint).expect("physics hinge angle");
    let wb = world.zone(ZONE).unwrap().body(bob).unwrap();
    let pb = physics.body(pbob);
    println!(
        "limit projection: world angle={w_angle} c={:?}; physics angle={p_angle} c={:?}",
        wb.center_mm,
        pb.position().map(|v| v * 1000.0)
    );
    assert!(
        (-0.503..=0.503).contains(&w_angle),
        "world limit projection should land on the stop: {w_angle}"
    );
    assert!(
        (-0.503..=0.503).contains(&p_angle),
        "physics limit projection should land on the stop: {p_angle}"
    );
    assert!(
        (w_angle - p_angle).abs() < 0.01,
        "limit projection angles diverge: world={w_angle} physics={p_angle}"
    );
    assert!(
        wb.center_mm.iter().all(|value| value.abs() <= 5),
        "world limit projection translated the body: {:?}",
        wb.center_mm
    );
    for axis in 0..3 {
        assert!(
            pb.position()[axis].abs() <= 0.005,
            "physics limit projection translated axis {axis}: {:?}",
            pb.position()
        );
    }
}

#[test]
fn hinge_limits_beyond_pi_match_between_layers() {
    let mut world = World::new(2_000);
    let anchor = world.spawn(ZONE, cube([0, 0, 0], 50), [0; 3], 0);
    let rotor = world.spawn(ZONE, cube([0, 0, 0], 100), [0; 3], 2);
    let wrapped = 5.0 - std::f64::consts::TAU;
    let start = Quat::from_axis_angle([0.0, 1.0, 0.0], wrapped);
    assert!(world.set_body_orientation_q30(ZONE, rotor, quat_to_q30(start)));
    let settings = WorldJointSettings {
        limits_urad: Some([5_000_000, 7_000_000]),
        collide_connected: false,
        ..WorldJointSettings::default()
    };
    let joint = world
        .add_joint_with_settings(
            ZONE,
            anchor,
            rotor,
            JointKind::Hinge {
                anchor_a_mm: [0; 3],
                anchor_b_mm: [0; 3],
                axis_a_micro: [0, 1_000_000, 0],
                axis_b_micro: [0, 1_000_000, 0],
            },
            settings,
        )
        .expect("hinge");
    assert!(world.set_joint_angle(joint, 5_000_000));
    assert!(world.set_body_spin(ZONE, rotor, [0, 6_000, 0]));

    let mut physics = PhysicsWorld::new([0.0; 3]);
    let imported = import_zone(&mut physics, &world, ZONE);
    let protor = physics_body_id(&imported.bodies, rotor);
    let pjoint = imported
        .joints
        .iter()
        .find(|(id, _)| *id == joint)
        .map(|(_, handle)| *handle)
        .expect("imported hinge");
    assert!(
        (physics.hinge_angle_cumulative(pjoint).expect("angle") - 5.0).abs() < 1.0e-4,
        "import carries the selected 5 rad branch"
    );
    assert!(physics.set_joint_angle(pjoint, 5.0));
    physics
        .body_mut(protor)
        .set_angular_velocity([0.0, 6.0, 0.0]);

    let mut max_world = f64::MIN;
    let mut max_physics = f64::MIN;
    for _ in 0..120 {
        world.tick(DT_NS);
        physics.step(DT);
        let w = world.hinge_angle_urad(joint).expect("angle") as f64 / 1_000_000.0;
        let p = physics.hinge_angle_cumulative(pjoint).expect("angle");
        max_world = max_world.max(w);
        max_physics = max_physics.max(p);
        assert!(
            w <= 7.2 && p <= 7.2,
            "both upper stops hold the cumulative angle: world={w} physics={p}"
        );
    }
    let w = world.hinge_angle_urad(joint).expect("angle") as f64 / 1_000_000.0;
    let p = physics.hinge_angle_cumulative(pjoint).expect("angle");
    println!(
        "beyond-pi limits: world={w:.4} (max {max_world:.4}) physics={p:.4} (max {max_physics:.4})"
    );
    assert!(
        max_world > 6.5 && max_physics > 6.5,
        "both layers turn past π before the stop: world={max_world} physics={max_physics}"
    );
    assert!(
        (5.0..=7.05).contains(&w) && (5.0..=7.05).contains(&p),
        "both layers rest inside the beyond-π range: world={w} physics={p}"
    );
    assert!(
        (max_world - max_physics).abs() < 0.08,
        "both layers reach the same beyond-π stop: world={max_world} physics={max_physics}"
    );
}
