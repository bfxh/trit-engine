//! `tests` for `frame.rs`, split out in round 106: same tests,
//! same module path, the production file stays readable.

use super::*;
use crate::math::Quat;

fn identity() -> FrameTransform {
    FrameTransform::IDENTITY
}

fn translated(x: i64, y: i64, z: i64) -> FrameTransform {
    FrameTransform::from_translation(Vec3Mm::new(x, y, z))
}

#[test]
fn builds_root_and_children_with_paths() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let system = graph
        .add_child(universe, "Sol", FrameKind::StarSystem, identity())
        .unwrap();
    let planet = graph
        .add_child(system, "Terra", FrameKind::Planet, translated(10, 0, 0))
        .unwrap();

    assert_eq!(graph.path(planet).unwrap(), vec![universe, system, planet]);
    assert_eq!(
        graph.world_transform(planet).unwrap().translation_mm,
        Vec3Mm::new(10, 0, 0)
    );
    assert_eq!(graph.children(system).count(), 1);
}

#[test]
fn missing_parent_is_explicit() {
    let mut graph = FrameGraph::new();
    let missing = FrameId::new(99);
    let err = graph
        .add_child(missing, "orphan", FrameKind::Other, identity())
        .unwrap_err();
    assert_eq!(err, KernelError::ParentFrameNotFound(missing));
}

#[test]
fn unknown_frame_paths_and_transforms_are_explicit() {
    let graph = FrameGraph::new();
    let missing = FrameId::new(7);

    assert_eq!(
        graph.path(missing).unwrap_err(),
        KernelError::FrameNotFound(missing)
    );
    assert_eq!(
        graph.world_transform(missing).unwrap_err(),
        KernelError::FrameNotFound(missing)
    );
}

#[test]
fn world_transform_composes_child_translation() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let system = graph
        .add_child(
            universe,
            "Sol",
            FrameKind::StarSystem,
            translated(100, 0, 0),
        )
        .unwrap();
    let planet = graph
        .add_child(system, "Terra", FrameKind::Planet, translated(10, 20, 0))
        .unwrap();

    assert_eq!(
        graph.world_transform(planet).unwrap().translation_mm,
        Vec3Mm::new(110, 20, 0)
    );
}

#[test]
fn rebase_preserves_child_world_transform_identity_rotation() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let surface = graph
        .add_child(universe, "Surface", FrameKind::Surface, translated(0, 0, 0))
        .unwrap();
    let landing = graph
        .add_child(
            surface,
            "Landing",
            FrameKind::LandingZone,
            translated(10, 0, 0),
        )
        .unwrap();

    let before = graph.world_transform(landing).unwrap();
    let event = graph
        .rebase_origin(surface, Vec3Mm::new(4_000_000, 0, 0))
        .unwrap();
    let after = graph.world_transform(landing).unwrap();

    assert_eq!(event.old_origin_mm, Vec3Mm::ZERO);
    assert_eq!(event.new_origin_mm, Vec3Mm::new(4_000_000, 0, 0));
    assert_eq!(before.translation_mm, after.translation_mm);
    assert_eq!(
        graph.get(landing).unwrap().transform().translation_mm,
        Vec3Mm::new(-3_999_990, 0, 0)
    );
}

#[test]
fn rebase_preserves_child_world_transform_with_rotated_frame() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let surface = graph
        .add_child(
            universe,
            "Surface",
            FrameKind::Surface,
            FrameTransform::new(
                Vec3Mm::ZERO,
                Quat::from_axis_angle([0.0, 0.0, 1.0], std::f64::consts::FRAC_PI_2),
            ),
        )
        .unwrap();
    let landing = graph
        .add_child(
            surface,
            "Landing",
            FrameKind::LandingZone,
            translated(10, 0, 0),
        )
        .unwrap();

    let before = graph.world_transform(landing).unwrap();
    graph
        .rebase_origin(surface, Vec3Mm::new(4_000_000, 0, 0))
        .unwrap();
    let after = graph.world_transform(landing).unwrap();

    // Rounding to millimetres is expected; the world position must not drift
    // by more than one millimetre.
    assert!((before.translation_mm.x - after.translation_mm.x).abs() <= 1);
    assert!((before.translation_mm.y - after.translation_mm.y).abs() <= 1);
    assert!((before.translation_mm.z - after.translation_mm.z).abs() <= 1);
}

#[test]
fn rebase_preserves_child_world_transform_with_rotated_parent() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let planet = graph
        .add_child(
            universe,
            "Planet",
            FrameKind::Planet,
            FrameTransform::new(
                Vec3Mm::new(1_000_000, 0, 0),
                Quat::from_axis_angle([0.0, 0.0, 1.0], 0.30),
            ),
        )
        .unwrap();
    let surface = graph
        .add_child(
            planet,
            "Surface",
            FrameKind::Surface,
            FrameTransform::from_translation(Vec3Mm::new(0, 6_000_000_000, 0)),
        )
        .unwrap();
    let landing = graph
        .add_child(
            surface,
            "Landing",
            FrameKind::LandingZone,
            translated(10, 0, 0),
        )
        .unwrap();

    let before = graph.world_transform(landing).unwrap();
    graph
        .rebase_origin(surface, Vec3Mm::new(4_000_000, 0, 0))
        .unwrap();
    let after = graph.world_transform(landing).unwrap();

    assert!((before.translation_mm.x - after.translation_mm.x).abs() <= 1);
    assert!((before.translation_mm.y - after.translation_mm.y).abs() <= 1);
    assert!((before.translation_mm.z - after.translation_mm.z).abs() <= 1);
}

#[test]
fn rebase_overflow_is_atomic() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let surface = graph
        .add_child(
            universe,
            "Surface",
            FrameKind::Surface,
            translated(i64::MAX, 0, 0),
        )
        .unwrap();

    let before = graph.get(surface).unwrap().transform();
    let err = graph
        .rebase_origin(surface, Vec3Mm::new(1, 0, 0))
        .unwrap_err();
    assert_eq!(err, KernelError::Overflow);
    assert_eq!(graph.get(surface).unwrap().transform(), before);
}

#[test]
fn set_local_transform_moves_a_frame_and_returns_the_previous_value() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let system = graph
        .add_child(universe, "Sol", FrameKind::StarSystem, identity())
        .unwrap();
    let planet = graph
        .add_child(system, "Terra", FrameKind::Planet, translated(10, 0, 0))
        .unwrap();

    let old = graph
        .set_local_transform(planet, translated(250, 0, 0))
        .unwrap();
    assert_eq!(old.translation_mm, Vec3Mm::new(10, 0, 0));
    assert_eq!(
        graph.world_transform(planet).unwrap().translation_mm,
        Vec3Mm::new(250, 0, 0)
    );
    assert_eq!(
        graph.get(planet).unwrap().transform().translation_mm,
        Vec3Mm::new(250, 0, 0)
    );
}

#[test]
fn set_local_transform_rejects_bad_input_without_mutating() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let before = graph.get(universe).unwrap().transform();

    let nan_rotation = Quat {
        x: f64::NAN,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };
    assert_eq!(
        graph
            .set_local_transform(
                universe,
                FrameTransform::new(Vec3Mm::new(1, 2, 3), nan_rotation)
            )
            .unwrap_err(),
        KernelError::InvalidTransform
    );
    assert_eq!(graph.get(universe).unwrap().transform(), before);
    assert_eq!(
        graph
            .set_local_transform(FrameId::new(999), identity())
            .unwrap_err(),
        KernelError::FrameNotFound(FrameId::new(999))
    );
}

#[test]
fn remove_frame_only_removes_leaves() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let system = graph
        .add_child(universe, "Sol", FrameKind::StarSystem, identity())
        .unwrap();
    let planet = graph
        .add_child(system, "Terra", FrameKind::Planet, translated(10, 0, 0))
        .unwrap();

    assert_eq!(
        graph.remove_frame(system).unwrap_err(),
        KernelError::FrameHasChildren(system)
    );
    assert_eq!(graph.len(), 3);

    let removed = graph.remove_frame(planet).unwrap();
    assert_eq!(removed.id(), planet);
    assert_eq!(graph.len(), 2);
    assert_eq!(graph.children(system).count(), 0);
    assert_eq!(
        graph.world_transform(planet).unwrap_err(),
        KernelError::FrameNotFound(planet)
    );
    assert_eq!(
        graph.remove_frame(planet).unwrap_err(),
        KernelError::FrameNotFound(planet)
    );

    // Ids of removed frames are never handed out again.
    let next = graph
        .add_child(system, "Mars", FrameKind::Planet, identity())
        .unwrap();
    assert_ne!(next, planet);
}

#[test]
fn reparent_keep_world_preserves_world_transform() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let system = graph
        .add_child(
            universe,
            "Sol",
            FrameKind::StarSystem,
            translated(100, 0, 0),
        )
        .unwrap();
    let planet = graph
        .add_child(system, "Terra", FrameKind::Planet, translated(10, 20, 0))
        .unwrap();
    let other = graph
        .add_child(
            universe,
            "Other",
            FrameKind::StarSystem,
            FrameTransform::new(Vec3Mm::new(0, 500, 0), Quat::IDENTITY),
        )
        .unwrap();
    let landing = graph
        .add_child(
            planet,
            "Landing",
            FrameKind::LandingZone,
            translated(7, 0, 0),
        )
        .unwrap();

    let before = graph.world_transform(landing).unwrap();
    let old_parent = graph.reparent(landing, other, true).unwrap();
    assert_eq!(old_parent, Some(planet));
    let after = graph.world_transform(landing).unwrap();
    assert_eq!(after.translation_mm, before.translation_mm);
    assert_eq!(graph.path(landing).unwrap(), vec![universe, other, landing]);
    assert_eq!(graph.get(landing).unwrap().parent(), Some(other));
}

#[test]
fn reparent_without_keep_world_carries_local_transform() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let other = graph
        .add_child(universe, "Other", FrameKind::Other, translated(1000, 0, 0))
        .unwrap();
    let moving = graph
        .add_child(universe, "Moving", FrameKind::Other, translated(10, 0, 0))
        .unwrap();

    graph.reparent(moving, other, false).unwrap();
    assert_eq!(
        graph.world_transform(moving).unwrap().translation_mm,
        Vec3Mm::new(1010, 0, 0)
    );
}

#[test]
fn reparent_rejects_cycles_and_missing_frames() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let system = graph
        .add_child(universe, "Sol", FrameKind::StarSystem, identity())
        .unwrap();
    let planet = graph
        .add_child(system, "Terra", FrameKind::Planet, identity())
        .unwrap();

    assert_eq!(
        graph.reparent(system, planet, true).unwrap_err(),
        KernelError::FrameCycle
    );
    assert_eq!(
        graph.reparent(system, system, false).unwrap_err(),
        KernelError::FrameCycle
    );
    assert_eq!(
        graph.reparent(planet, FrameId::new(999), true).unwrap_err(),
        KernelError::ParentFrameNotFound(FrameId::new(999))
    );
    assert_eq!(
        graph
            .reparent(FrameId::new(999), universe, true)
            .unwrap_err(),
        KernelError::FrameNotFound(FrameId::new(999))
    );
    // Failed reparents left the topology alone.
    assert_eq!(graph.path(planet).unwrap(), vec![universe, system, planet]);
}

#[test]
fn deep_rotated_chain_world_transform_stays_within_half_a_millimetre() {
    // Six rotated/nested levels: the old per-level rounding accumulated
    // ~1 mm of drift here; single-rounding keeps it inside half a mm.
    let level = std::f64::consts::PI / 180.0;
    let steps = [
        FrameTransform::from_translation(Vec3Mm::new(1_000_000_000_000, 0, 0)),
        FrameTransform::new(
            Vec3Mm::ZERO,
            Quat::from_axis_angle([0.0, 0.0, 1.0], 23.0 * level),
        ),
        FrameTransform::new(
            Vec3Mm::new(3_000_000_000, 1_000_000_000, 0),
            Quat::from_axis_angle([1.0, 0.0, 0.0], 17.0 * level),
        ),
        FrameTransform::new(
            Vec3Mm::new(123_456_789, 5_432_100, 7_777_777),
            Quat::from_axis_angle([0.0, 1.0, 0.0], 40.0 * level),
        ),
        FrameTransform::new(
            Vec3Mm::new(10_000, 20_000, 30_000),
            Quat::from_axis_angle([0.0, 0.0, 1.0], 63.0 * level),
        ),
        FrameTransform::new(
            Vec3Mm::new(500, 600, 700),
            Quat::from_axis_angle([1.0, 0.0, 0.0], 51.0 * level),
        ),
    ];

    let mut graph = FrameGraph::new();
    let mut parent = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let mut exact_translation = [0.0_f64; 3];
    let mut exact_rotation = Quat::IDENTITY;

    for (index, step) in steps.iter().enumerate() {
        let cursor = graph
            .add_child(parent, format!("L{index}"), FrameKind::Other, *step)
            .unwrap();
        parent = cursor;

        let rotated = exact_rotation.rotate_vec3(step.translation_mm.to_f64());
        for (sum, value) in exact_translation.iter_mut().zip(rotated) {
            *sum += value;
        }
        exact_rotation = (exact_rotation * step.rotation).normalize();

        let world = graph.world_transform(cursor).unwrap();
        let got = world.translation_mm.to_f64();
        for (axis, (got, exact)) in got.iter().zip(exact_translation).enumerate() {
            let error = (got - exact).abs();
            assert!(
                error <= 0.500_001,
                "level {index} axis {axis}: got {got}, exact {exact}, error {error} mm"
            );
        }
    }
}

#[test]
fn world_transform_does_not_swallow_small_offsets_beside_huge_translations() {
    let mut graph = FrameGraph::new();
    let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
    let big = 9_000_000_000_000_000_000_i64;
    let system = graph
        .add_child(
            universe,
            "Sol",
            FrameKind::StarSystem,
            translated(big, 0, 0),
        )
        .unwrap();
    let planet = graph
        .add_child(system, "Terra", FrameKind::Planet, translated(1_000, 0, 0))
        .unwrap();

    // `big` is beyond f64's exact-integer range (2^53); accumulating the
    // chain in f64 would drop the 1_000 mm offset entirely.
    assert_eq!(
        graph.world_transform(planet).unwrap().translation_mm,
        Vec3Mm::new(big + 1_000, 0, 0)
    );
}
