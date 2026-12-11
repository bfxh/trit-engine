//! A door that goes through the player.
//!
//! `World::move_static` is a teleport, so a sliding door is never blocked by a
//! body and never blocks one. Between two frames the door is on the other side of
//! the player, who was never touched — the classic "门把人夹穿" that a per-frame
//! overlap test cannot see at either end.
//!
//! The edit is the only place that knows both boxes, so the world records the
//! crossing there and the next tick hands it to the checker.
//!
//! Run: `cargo run --release -p trit-check --example door_sweep_demo`

use trit_check::{check_world, CheckConfig, Kind};
use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn main() {
    let mut world = World::new(2_000);
    let door = world.add_static(1, Aabb::new([-100, 0, -1_000], [100, 3_000, 1_000]));
    let body = world.spawn(1, cube([500, 100, 0], 100), [0, 0, 0], 1);
    println!("door {door} stands at x = 0, body {body} stands at x = 500");

    // One edit: the door jumps 800 mm to the right, straight through the body.
    world.move_static(1, door, Aabb::new([700, 0, -1_000], [900, 3_000, 1_000]));
    world.tick(16_666_667);

    for sweep in world.static_sweeps() {
        println!(
            "sweep: geometry {} crossed body {} after {} mm of travel",
            sweep.geometry, sweep.body, sweep.travelled_mm
        );
    }
    let report = check_world(&world, None, &CheckConfig::default());
    println!("check after the edit: {}", report.summary());
    let finding = report
        .findings()
        .iter()
        .find(|f| f.kind == Kind::StaticSweep)
        .expect("the crossing is the whole point of this demo");
    println!(
        "  {} body {} vs geometry {:?}, first contact at {} mm",
        finding.kind.name(),
        finding.id,
        finding.other,
        finding.amount_mm
    );

    // The same move, ending *inside* the body, is an overlap instead of a sweep:
    // the two kinds do not double-count one defect.
    let mut second = World::new(2_000);
    let door2 = second.add_static(1, Aabb::new([-100, 0, -1_000], [100, 3_000, 1_000]));
    second.spawn(1, cube([500, 100, 0], 100), [0, 0, 0], 1);
    second.move_static(1, door2, Aabb::new([300, 0, -1_000], [500, 3_000, 1_000]));
    let before = check_world(&second, None, &CheckConfig::default());
    println!(
        "door stops inside the body: {} sweeps, {} overlaps",
        second.static_sweeps().len(),
        before.count(Kind::StaticOverlap)
    );
}
