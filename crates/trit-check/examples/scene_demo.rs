//! Eight streamed scenes, one of them moving: what multi-scene checking costs and
//! what it catches that a single merged scene cannot.
//!
//! ```text
//! cargo run --release -p trit-check --example scene_demo
//! TRIT_SCENE_COUNT=16 cargo run --release -p trit-check --example scene_demo
//! ```
//!
//! Three defects are injected on purpose and asserted: a prop from one level
//! poking into the next across a seam, the same body id used by two levels, and a
//! body hopping from one level to another carrying a stale previous position.
//! The last one must *not* be reported as a teleport — that is the whole point.

use std::time::Instant;

use trit_check::{Body, Camera, CheckConfig, Kind, Point, Scene, World, WorldKind};
use trit_latency::Percentiles;

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// `count` bodies on a lattice inside one scene, all 1 m cubes resting on the ground.
fn level(space: u64, origin_m: i64, count: u64) -> Scene {
    let per_row = 25u64;
    let bodies: Vec<Body> = (0..count)
        .map(|i| {
            let x = (i % per_row) as i64 * 2_000;
            let z = (i / per_row) as i64 * 2_000;
            Body::new(space * 100_000 + i + 1, space, Point::new(x, 500, z), 500)
        })
        .collect();
    Scene::new(space, Point::new(origin_m * 1_000, 0, 0))
        .with_bodies(bodies)
        .with_camera(Camera {
            space,
            eye_mm: Point::new(0, 4_000, 0),
        })
}

fn main() {
    let count = env_u64("TRIT_SCENE_COUNT", 8);
    let bodies_per_scene = env_u64("TRIT_SCENE_BODIES", 500);
    let frames = env_u64("TRIT_SCENE_FRAMES", 60);
    let config = CheckConfig::default();

    let mut world = World::new(config);
    for index in 0..count {
        // 60 m apart, each level 50 m wide: neighbours do not touch.
        world.add(level(index + 1, index as i64 * 60, bodies_per_scene));
    }

    // Frame loop: only scene 1 moves, and only by 50 mm a frame.
    let mut per_frame_ns = Vec::with_capacity(frames as usize);
    let mut walked = 0i64;
    let mut dirty_sizes = Vec::new();
    for frame in 0..frames {
        {
            let scene = world.scene_mut(1).expect("scene 1");
            // The last body sits at the end of its row, so walking along +x
            // moves it into empty space instead of through its neighbours.
            let mover = scene.bodies.last_mut().expect("body");
            mover.prev_center_mm = Some(mover.center_mm);
            mover.center_mm.x += 50;
            scene.mark_dirty();
        }
        walked += 50;
        let started = Instant::now();
        let report = world.check();
        per_frame_ns.push(started.elapsed().as_nanos() as u64);
        assert!(
            report.is_clean(),
            "frame with one moving scene: {}",
            report.summary()
        );
        // The very first check sees every scene dirty; after that only scene 1.
        let expected = if frame == 0 { count as usize } else { 1 };
        assert_eq!(report.dirty_scenes(), expected, "{}", report.summary());
        dirty_sizes.push(report.dirty_scenes());
    }
    let last = world.check();
    let steady_dirty = dirty_sizes.iter().skip(1).max().copied().unwrap_or(0);
    let total_bodies = count * bodies_per_scene;

    let p = Percentiles::from_samples(&per_frame_ns).expect("samples");
    println!(
        "{count} scenes x {bodies_per_scene} bodies = {total_bodies} bodies, {frames} frames, \
         one scene moving ({walked} mm)"
    );
    println!(
        "world check p50 {:.1} us, p90 {:.1} us, worst {:.1} us; every frame {} scene re-checked",
        p.p50 as f64 / 1e3,
        p.p90 as f64 / 1e3,
        p.max as f64 / 1e3,
        steady_dirty
    );
    println!("last: {}", last.summary());

    // Everything dirty: the frame after a load, or after a global teleport.
    let mut all_dirty = Vec::new();
    for _ in 0..5 {
        for scene in world.scenes().iter().map(|s| s.space).collect::<Vec<_>>() {
            world.scene_mut(scene).expect("scene").mark_dirty();
        }
        let started = Instant::now();
        let report = world.check();
        all_dirty.push(started.elapsed().as_nanos() as u64);
        assert!(report.is_clean());
        assert_eq!(report.dirty_scenes(), count as usize);
    }
    let all = Percentiles::from_samples(&all_dirty).expect("samples");
    println!(
        "all {count} scenes dirty: p50 {:.2} ms (one dirty scene is {:.2}x cheaper)",
        all.p50 as f64 / 1e6,
        all.p50 as f64 / p.p50 as f64
    );

    // The same bodies merged into a single scene in world coordinates: what was
    // possible before this module existed.
    let merged: Vec<Body> = world
        .scenes()
        .iter()
        .flat_map(|scene| {
            scene.bodies.iter().map(|body| {
                let mut body = *body;
                body.center_mm.x += scene.origin_mm.x;
                body.center_mm.z += scene.origin_mm.z;
                body.space = 0;
                body
            })
        })
        .collect();
    let mut merged_ns = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        let report = trit_check::check(
            &merged,
            Some(&Camera {
                space: 0,
                eye_mm: Point::new(0, 4_000, 0),
            }),
            &config,
        );
        merged_ns.push(started.elapsed().as_nanos() as u64);
        assert!(report.is_clean(), "{}", report.summary());
    }
    let merged_p = Percentiles::from_samples(&merged_ns).expect("samples");
    println!(
        "same bodies as one merged scene: p50 {:.2} ms, and no cross-scene check is even possible",
        merged_p.p50 as f64 / 1e6
    );

    // --- injected defects -------------------------------------------------
    println!("\ninjected defects (one check each):");

    // 1. A prop from scene 2 poking 120 mm into scene 1's last body.
    let mut world = World::new(config);
    for index in 0..count {
        world.add(level(index + 1, index as i64 * 60, bodies_per_scene));
    }
    {
        let scene_one = world.scene_mut(1).expect("scene 1");
        let anchor = scene_one.bodies[0].center_mm;
        let scene_two = world.scene_mut(2).expect("scene 2");
        // Scene 2's origin is 60 m out; put its first body at scene-1 x = 880 mm.
        scene_two.bodies[0].center_mm = Point::new(880 - 60_000, anchor.y, anchor.z);
        scene_two.mark_dirty();
    }
    let report = world.check();
    let ghost = report
        .findings()
        .iter()
        .find(|f| f.kind == WorldKind::GhostOverlap)
        .expect("ghost overlap");
    assert_eq!(ghost.amount_mm, 120, "{}", report.summary());
    println!(
        "  {:<14} {:>5} mm  scene {} id {} vs scene {} id {}  [{}]",
        WorldKind::GhostOverlap.name(),
        ghost.amount_mm,
        ghost.scene,
        ghost.id,
        ghost.other_scene.expect("other scene"),
        ghost.other.expect("other body"),
        ghost.severity
    );

    // 2. Two levels using the same id for their first body.
    let mut world = World::new(config);
    world.add(level(1, 0, 10));
    world.add(
        // Scene 1's first body is `1 * 100_000 + 1`; scene 2 reuses that id.
        Scene::new(2, Point::new(60_000, 0, 0)).with_bodies(vec![Body::new(
            100_001,
            2,
            Point::new(0, 500, 0),
            500,
        )]),
    );
    let report = world.check();
    let duplicate = report
        .findings()
        .iter()
        .find(|f| f.kind == WorldKind::DuplicateId)
        .unwrap_or_else(|| panic!("duplicate id not found: {}", report.summary()));
    println!(
        "  {:<14} id {} in scene {} and scene {}  [{}]",
        WorldKind::DuplicateId.name(),
        duplicate.id,
        duplicate.scene,
        duplicate.other_scene.expect("other scene"),
        duplicate.severity
    );

    // 3. A body hopping from scene 1 to scene 2 with scene 1's previous position.
    let mut world = World::new(config);
    world.add(level(1, 0, 10));
    world.add(level(2, 60, 10));
    world.check();
    let hopper = {
        let leaving = world.scene_mut(1).expect("scene 1").bodies.remove(0);
        Body::new(leaving.id, 2, Point::new(0, 500, 0), 500).moved_from(leaving.center_mm)
    };
    world.scene_mut(1).expect("scene 1").mark_dirty();
    {
        let scene_two = world.scene_mut(2).expect("scene 2");
        scene_two.bodies[0] = hopper;
        scene_two.mark_dirty();
    }
    let report = world.check();
    assert_eq!(report.count(WorldKind::SceneHop), 1, "{}", report.summary());
    let scene_two = report.scene(2).expect("scene 2");
    assert_eq!(
        scene_two.count(Kind::Teleport),
        0,
        "hop must not become a teleport"
    );
    assert_eq!(scene_two.count(Kind::Tunneling), 0);
    println!(
        "  {:<14} id {} left scene 1, old position dropped; scene 2 teleports {}  [{}]",
        WorldKind::SceneHop.name(),
        hopper.id,
        scene_two.count(Kind::Teleport),
        WorldKind::SceneHop.severity()
    );
    // 4. Streaming: unload a level, then bring it back. The unload must not leave
    // a stale position behind, and the reload must not read as a teleport.
    let mut world = World::new(config);
    for space in 1..=8u64 {
        world.add(level(space, (space - 1) as i64 * 60, 10));
    }
    assert!(world.check().is_clean());
    let unloaded = world.remove(3).expect("scene 3");
    let after_unload = world.check();
    assert_eq!(after_unload.active_scenes(), 7);
    assert!(after_unload.is_clean(), "{}", after_unload.summary());
    world.add(unloaded);
    let after_reload = world.check();
    assert_eq!(after_reload.active_scenes(), 8);
    assert_eq!(
        after_reload.count(WorldKind::SceneHop),
        0,
        "same space, same ids"
    );
    assert!(after_reload.is_clean(), "{}", after_reload.summary());
    println!(
        "\nunload scene 3 -> {} scenes, reload -> {} scenes, {} hops, clean: {}",
        after_unload.active_scenes(),
        after_reload.active_scenes(),
        after_reload.hops(),
        after_reload.is_clean()
    );
    println!(
        "world clean after the hop: {} (hop is info, not a defect)",
        report.is_clean()
    );
}
