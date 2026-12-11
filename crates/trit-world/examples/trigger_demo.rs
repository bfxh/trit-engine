//! A checkpoint volume reports the body crossing it, once each way.
//!
//! Run: `cargo run --release -p trit-world --example trigger_demo`

use trit_spatial::Aabb;
use trit_world::{TriggerPhase, World};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn main() {
    let mut world = World::new(1_000);
    let gate = world.add_trigger(0, cube([0, 0, 0], 100));
    let body = world.spawn(0, cube([-200, 0, 0], 50), [1_000, 0, 0], 1);
    println!("trigger {gate} on body {body}: 100 mm per tick");

    let mut enters = 0;
    let mut exits = 0;
    for tick in 1..=5 {
        world.tick(100_000_000);
        for event in world.trigger_events() {
            println!(
                "  tick {tick}: body {} {} trigger {}",
                event.body,
                match event.phase {
                    TriggerPhase::Enter => "entered",
                    TriggerPhase::Exit => "left",
                },
                event.trigger
            );
            match event.phase {
                TriggerPhase::Enter => enters += 1,
                TriggerPhase::Exit => exits += 1,
            }
        }
        let inside = world.trigger_bodies(gate).unwrap();
        println!(
            "  tick {tick}: inside {:?}, x = {}",
            inside,
            world.zone(0).unwrap().bodies()[0].center_mm[0]
        );
    }
    assert_eq!((enters, exits), (1, 1));
    assert!(world.trigger_bodies(gate).unwrap().is_empty());
}
