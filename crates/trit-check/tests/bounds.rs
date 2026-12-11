//! Bodies leaving the level: the one game check that is not about geometry.
//!
//! The solver never pushes against bounds, so a body outside them is invisible to
//! every overlap-based check. Four claims:
//!
//! 1. a body outside the bounds is reported, with how far out it is;
//! 2. a body inside (or flush) is not;
//! 3. a body in another zone is not judged against these bounds;
//! 4. the gate calls it `out-of-bounds`, and no push can explain it away.

use trit_check::{
    check_bounded, check_world, Body, Bounds, CheckConfig, Gate, GateVerdict, Kind, Point,
};
use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn level() -> Aabb {
    // x, z in -1000..1000, y in 0..2000.
    Aabb::new([-1_000, 0, -1_000], [1_000, 2_000, 1_000])
}

#[test]
fn a_body_past_the_edge_reports_how_far() {
    let body = Body::new(1, 7, Point::new(1_300, 500, 0), 100);
    let report = check_bounded(
        &[body],
        &[],
        &[Bounds::new(7, level())],
        None,
        &CheckConfig::default(),
    );
    assert_eq!(report.count(Kind::OutOfBounds), 1, "{}", report.summary());
    assert_eq!(
        report.findings()[0].amount_mm,
        400,
        "max x is 1400, bound 1000"
    );
    assert_eq!(report.findings()[0].id, 1);
}

#[test]
fn a_body_inside_or_flush_is_not_reported() {
    let inside = Body::new(1, 7, Point::new(0, 500, 0), 100);
    let flush = Body::new(2, 7, Point::new(900, 500, 0), 100);
    let report = check_bounded(
        &[inside, flush],
        &[],
        &[Bounds::new(7, level())],
        None,
        &CheckConfig::default(),
    );
    assert_eq!(report.count(Kind::OutOfBounds), 0, "{}", report.summary());
}

#[test]
fn bounds_only_apply_to_their_own_zone() {
    let body = Body::new(1, 8, Point::new(9_300, 500, 0), 100);
    let report = check_bounded(
        &[body],
        &[],
        &[Bounds::new(7, level())],
        None,
        &CheckConfig::default(),
    );
    assert_eq!(report.count(Kind::OutOfBounds), 0);
}

#[test]
fn the_gate_names_leaving_the_level() {
    let mut world = World::new(1_000);
    world.set_bounds(7, Some(level()));
    world.spawn(7, cube([1_300, 500, 0], 100), [0; 3], 1);
    world.tick(8_333_333);

    let report = check_world(&world, None, &CheckConfig::default());
    assert_eq!(report.count(Kind::OutOfBounds), 1, "{}", report.summary());

    let mut gate = Gate::default();
    assert_eq!(
        gate.judge(&world),
        GateVerdict::OutOfBounds {
            bodies: 1,
            zone: Some(7)
        }
    );
    assert!(!gate.is_ok());
    assert_eq!(gate.out_of_bounds(), 1);
}
