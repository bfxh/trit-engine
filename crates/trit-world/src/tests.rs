//! `tests` for `lib.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;

fn box_at(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

#[test]
fn a_body_moves_and_the_grid_follows_it() {
    let mut world = World::new(2_000);
    let id = world.spawn(1, box_at([0, 0, 0], 250), [1_000, 0, 0], 1);

    let stats = world.tick(100_000_000);
    assert_eq!(stats.bodies, 1);
    assert_eq!(stats.grid_rebuilds, 1);
    let body = world.zone(1).unwrap().body(id).expect("body");
    assert_eq!(body.center_mm[0], 100, "1 m/s for 100 ms");
    assert_eq!(body.prev_center_mm[0], 0);

    let hits = world.zone(1).unwrap().grid().query(box_at([100, 0, 0], 10));
    assert_eq!(hits.len(), 1, "grid was rebuilt at the new position");
    assert_eq!(world.grid_rebuilds(), 1);
}

#[test]
fn zones_do_not_collide_with_each_other() {
    let mut world = World::new(500);
    let mut ids = Vec::new();
    for zone in 0..2u64 {
        ids.push(world.spawn(zone, box_at([0, 0, 0], 250), [1_000, 0, 0], 1));
    }
    let stats = world.tick(100_000_000);
    assert_eq!(stats.bodies, 2);
    assert_eq!(stats.solver.spaces, 2);
    for (zone, id) in ids.iter().enumerate() {
        let body = world.zone(zone as u64).unwrap().body(*id).unwrap();
        assert_eq!(body.center_mm[0], 100, "zone {zone} moved on its own");
    }
}

#[test]
fn a_wall_stops_a_body_and_the_solver_reports_it() {
    let mut world = World::new(500);
    world.add_static(7, box_at([900, 0, 0], 100)); // inner face at x = 800
    let id = world.spawn(7, box_at([0, 0, 0], 100), [1_000, 0, 0], 1);
    let mut blocked = 0;
    // 1 m/s with integer millimetres per step: give it plenty of steps.
    for _ in 0..200 {
        blocked += world.tick(16_666_666).solver.blocked;
    }
    let body = world.zone(7).unwrap().body(id).unwrap();
    // The solver keeps SKIN_MM of clearance, so "touching" is 680, not 700.
    assert_eq!(body.center_mm[0], 700 - trit_sim::SKIN_MM);
    assert!(blocked >= 1, "the solver counted the blocked steps");
}

#[test]
fn despawning_removes_it_from_the_solver_too() {
    let mut world = World::new(500);
    let id = world.spawn(1, box_at([0, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.despawn(1, id));
    assert_eq!(world.body_count(), 0);
    assert!(world.sim().space(1).unwrap().mover(id).is_none());
    assert!(!world.despawn(1, id));
}

#[test]
fn setting_a_velocity_shows_up_next_tick() {
    let mut world = World::new(500);
    let id = world.spawn(3, box_at([0, 0, 0], 100), [0, 0, 0], 1);
    assert!(world.set_velocity(3, id, [0, 0, 2_000]));
    world.tick(50_000_000);
    let body = world.zone(3).unwrap().body(id).unwrap();
    assert_eq!(body.center_mm[2], 100, "2 m/s for 50 ms");
}

#[test]
fn an_impulse_changes_the_velocity_the_world_reports() {
    // Two equal bodies, one moving: after the contact both should be moving,
    // and the copy in `Body` must follow the solver, not the spawn value.
    let mut world = World::new(500);
    world.spawn(1, box_at([0, 0, 0], 100), [1_000, 0, 0], 1);
    world.spawn(1, box_at([300, 0, 0], 100), [0, 0, 0], 1);
    for _ in 0..10 {
        world.tick(16_666_666);
    }
    let second = world.zone(1).unwrap().body(2).unwrap();
    assert!(
        second.center_mm[0] > 300,
        "pushed to {}",
        second.center_mm[0]
    );
    assert!(second.velocity_mm_s[0] > 0, "and kept the momentum");
}
