//! Stuck through the checker: the count is history, so only the world bridge can
//! report it. Two claims:
//!
//! 1. a body pressed against a wall for `stuck_ticks` becomes a `stuck` finding;
//! 2. the same bodies checked without the bridge (a bare list) cannot produce it.

use trit_check::{bodies_of, check, check_world, CheckConfig, Kind};
use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

#[test]
fn a_body_pressed_for_half_a_second_is_stuck() {
    let mut world = World::new(2_000);
    world.add_static(7, cube([3_000, 500, 0], 250));
    let body = world.spawn(7, cube([2_450, 300, 0], 300), [0; 3], 1);
    let config = CheckConfig::default();
    for _ in 0..config.stuck_ticks {
        assert!(world.set_velocity(7, body, [60_000, 0, 0]));
        world.tick(100_000_000);
    }

    let report = check_world(&world, None, &config);
    assert_eq!(report.count(Kind::Stuck), 1, "{}", report.summary());
    let finding = report
        .findings()
        .iter()
        .find(|f| f.kind == Kind::Stuck)
        .expect("stuck");
    assert_eq!(finding.id, body);
    assert_eq!(finding.amount_mm, i64::from(config.stuck_ticks));
}

#[test]
fn a_bare_body_list_cannot_see_stuck() {
    let mut world = World::new(2_000);
    world.add_static(7, cube([3_000, 500, 0], 250));
    let body = world.spawn(7, cube([2_450, 300, 0], 300), [0; 3], 1);
    for _ in 0..40 {
        assert!(world.set_velocity(7, body, [60_000, 0, 0]));
        world.tick(100_000_000);
    }
    let report = check(&bodies_of(&world), None, &CheckConfig::default());
    assert_eq!(report.count(Kind::Stuck), 0);
}
