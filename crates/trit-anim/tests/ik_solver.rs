//! FABRIK IK solver tests.

use trit_anim::{solve_ik_chain, solve_ik_chain_scene, AnimError, IkChain};
use trit_scene::{EntityId, Scene, Transform};

fn id(raw: u64) -> EntityId {
    EntityId::new(raw).unwrap()
}

fn f3(v: [i64; 3]) -> [f64; 3] {
    [v[0] as f64, v[1] as f64, v[2] as f64]
}

fn len(a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

fn arm(iterations: u16, tolerance_mm: u32) -> IkChain {
    IkChain::new("arm", id(1), vec![id(2), id(3), id(4)], id(4))
        .with_iterations(iterations)
        .with_tolerance_mm(tolerance_mm)
}

#[test]
fn fabrik_reaches_target_and_preserves_bone_lengths() {
    let chain = arm(32, 1);
    let start = [[0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [0.0, 200.0, 0.0]];
    let target = [120.0, 120.0, 0.0];
    let solution = solve_ik_chain(&chain, &start, target, None).expect("solve");
    assert!(solution.reached, "{solution:?}");
    assert!(solution.error_mm <= 1.0, "error={}", solution.error_mm);
    assert!(solution.iterations >= 1);
    assert_eq!(solution.joint_positions_mm.len(), 3);
    let points = &solution.joint_positions_mm;
    assert_eq!(points[0], start[0], "root joint stays fixed");
    assert!((len(points[0], points[1]) - 100.0).abs() < 1e-6);
    assert!((len(points[1], points[2]) - 100.0).abs() < 1e-6);
    assert!(len(points[2], target) <= 1.0);
}

#[test]
fn unreachable_target_stretches_chain_straight() {
    let chain = arm(16, 1);
    let start = [[0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [0.0, 200.0, 0.0]];
    let target = [1000.0, 0.0, 0.0];
    let solution = solve_ik_chain(&chain, &start, target, None).expect("solve");
    assert!(!solution.reached);
    assert_eq!(solution.iterations, 0);
    assert!((solution.joint_positions_mm[1][0] - 100.0).abs() < 1e-6);
    assert!((solution.joint_positions_mm[2][0] - 200.0).abs() < 1e-6);
    assert!(solution.joint_positions_mm[1][1].abs() < 1e-6);
    assert!(solution.joint_positions_mm[2][1].abs() < 1e-6);
    assert!((solution.error_mm - 800.0).abs() < 1e-6);
    // A target exactly at full reach is treated as reachable.
    let reachable = solve_ik_chain(&chain, &start, [200.0, 0.0, 0.0], None).expect("solve");
    assert!(reachable.reached);
    assert!(reachable.error_mm <= 1.0);
}

#[test]
fn pole_rotates_the_bend_plane_without_changing_lengths() {
    let chain = arm(32, 1).with_pole(id(9));
    let start = [[0.0, 0.0, 0.0], [80.0, 60.0, 0.0], [80.0, 160.0, 0.0]];
    let target = [0.0, 160.0, 0.0];
    let without_pole = solve_ik_chain(&chain, &start, target, None).expect("solve");
    assert!(without_pole.reached);
    let mid_no_pole = without_pole.joint_positions_mm[1];
    assert!(mid_no_pole[2].abs() < 1e-3, "bends in the initial XY plane");

    let with_pole = solve_ik_chain(&chain, &start, target, Some([0.0, 0.0, 300.0])).expect("solve");
    assert!(with_pole.reached, "{with_pole:?}");
    let points = &with_pole.joint_positions_mm;
    let mid = points[1];
    assert!(
        mid[2] > 30.0,
        "bend is pulled toward the +Z pole: mid={mid:?}"
    );
    assert!(len(points[0], points[1]) - 100.0 < 1e-6);
    assert!(len(points[1], points[2]) - 100.0 < 1e-6);
    assert!(len(points[2], target) <= 1.0);
    // The opposite pole flips the bend to -Z.
    let flipped = solve_ik_chain(&chain, &start, target, Some([0.0, 0.0, -300.0])).expect("solve");
    assert!(flipped.joint_positions_mm[1][2] < -30.0);
}

#[test]
fn weight_blends_toward_the_solved_pose_and_zero_is_a_noop() {
    let start = [[0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [0.0, 200.0, 0.0]];
    let target = [200.0, 0.0, 0.0];
    let full = solve_ik_chain(&arm(16, 1), &start, target, None).expect("solve");
    assert!(full.reached);
    let half = solve_ik_chain(&arm(16, 1).with_weight(0.5), &start, target, None).expect("solve");
    // Full solve folds the chain onto +X: [0,0,0], [100,0,0], [200,0,0].
    let expected_mid = [50.0, 50.0, 0.0];
    for axis in 0..3 {
        assert!((half.joint_positions_mm[1][axis] - expected_mid[axis]).abs() < 1e-6);
    }
    assert!((half.joint_positions_mm[2][0] - 100.0).abs() < 1e-6);
    assert!(!half.reached, "half-weighted effector stops mid-way");
    let zero = solve_ik_chain(&arm(16, 1).with_weight(0.0), &start, target, None).expect("solve");
    assert_eq!(zero.joint_positions_mm, start);
    assert_eq!(zero.iterations, 0);
    assert!(!zero.reached);
}

#[test]
fn solver_rejects_bad_inputs() {
    let chain = arm(16, 1);
    assert!(matches!(
        solve_ik_chain(&chain, &[[0.0, 0.0, 0.0]], [1.0, 0.0, 0.0], None),
        Err(AnimError::InvalidIk(_))
    ));
    let start = [[0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [0.0, 200.0, 0.0]];
    assert!(matches!(
        solve_ik_chain(&chain, &start, [f64::NAN, 0.0, 0.0], None),
        Err(AnimError::InvalidIk(_))
    ));
    assert!(matches!(
        solve_ik_chain(
            &chain,
            &start,
            [10.0, 10.0, 0.0],
            Some([0.0, 0.0, f64::INFINITY])
        ),
        Err(AnimError::InvalidIk(_))
    ));
}

#[test]
fn scene_wrapper_reads_world_positions_and_pole() {
    let mut scene = Scene::new();
    let root = scene.spawn();
    let elbow = scene.spawn();
    let hand = scene.spawn();
    let pole = scene.spawn();
    scene.set_parent(elbow, Some(root)).unwrap();
    scene.set_parent(hand, Some(elbow)).unwrap();
    scene
        .set_transform(root, Transform::from_translation([0, 0, 0]))
        .unwrap();
    scene
        .set_transform(elbow, Transform::from_translation([80, 60, 0]))
        .unwrap();
    scene
        .set_transform(hand, Transform::from_translation([0, 100, 0]))
        .unwrap();
    scene
        .set_transform(pole, Transform::from_translation([0, 0, 300]))
        .unwrap();
    let chain = IkChain::new("arm", root, vec![root, elbow, hand], hand)
        .with_pole(pole)
        .with_iterations(32);
    // World positions: root (0,0,0), elbow (80,60,0), hand (80,160,0).
    assert_eq!(f3([80, 60, 0]), [80.0, 60.0, 0.0]);
    let solution = solve_ik_chain_scene(&scene, &chain, [0, 160, 0]).expect("solve");
    assert!(solution.reached, "{solution:?}");
    assert!(
        solution.joint_positions_mm[1][2] > 30.0,
        "pole pulls bend to +Z"
    );
    assert!(solution.error_mm <= 1.0);

    // Missing joint entity is an explicit error.
    let missing = IkChain::new("bad", root, vec![root, id(99), hand], id(99));
    assert!(matches!(
        solve_ik_chain_scene(&scene, &missing, [0, 0, 0]),
        Err(AnimError::InvalidIk(_))
    ));
}
