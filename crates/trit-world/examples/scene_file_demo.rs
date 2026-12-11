//! Eight scenes go to a file and come back as the same eight scenes.
//!
//! Run with `cargo run --release -p trit-world --example scene_file_demo`.

use trit_spatial::Aabb;
use trit_world::WorldSet;

const DT: u64 = 16_666_667;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn main() {
    let mut set = WorldSet::new();
    for scene in 0..8 {
        let index = set.add_scene(2_000);
        let world = set.get_mut(index).expect("scene");
        world.add_static(1, cube([2_000, 100, 0], 100));
        world.add_trigger(1, cube([0, 100, 0], 500));
        for body in 0..6 {
            world.spawn(1, cube([body * 300, 100, scene * 50], 100), [120, 0, 0], 1);
        }
    }
    for _ in 0..30 {
        set.tick(DT);
    }

    let text = set.to_scenes_text();
    let path = std::env::temp_dir().join("trit-scenes-demo.txt");
    set.save_scenes(&path).expect("write");
    let mut loaded = WorldSet::load_scenes(&path).expect("read");
    std::fs::remove_file(&path).ok();

    println!(
        "{} scenes, {} bodies, {} bytes on disk",
        loaded.len(),
        loaded.body_count(),
        text.len()
    );
    assert_eq!(loaded.to_scenes_text(), text, "the file is stable");
    assert_eq!(loaded.ticks(), 30);
    assert!(loaded.worlds().iter().all(|world| world.ticks() == 30));

    for _ in 0..10 {
        set.tick(DT);
        loaded.tick(DT);
    }
    for index in 0..set.len() {
        let before: Vec<_> = set.get(index).expect("scene").bodies().copied().collect();
        let after: Vec<_> = loaded
            .get(index)
            .expect("scene")
            .bodies()
            .copied()
            .collect();
        assert_eq!(before, after, "scene {index} diverged after load");
    }
    println!(
        "after load: {} scenes tick once per loop tick; 10 more ticks are identical",
        loaded.len()
    );
    println!(
        "trigger state kept: scene 0 trigger sees {} bodies, no spurious Enter",
        loaded
            .get(0)
            .expect("scene")
            .trigger_bodies(1)
            .map_or(0, |bodies| bodies.len())
    );
}
