//! Scene files: ids, history and trigger state survive the round trip.

use trit_spatial::Aabb;
use trit_world::{SceneError, World, WorldSet};

const DT: u64 = 16_666_667;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

#[test]
fn a_world_round_trips_with_ids_history_and_trigger_state() {
    let mut world = World::new(2_000);
    world.set_bounds(1, Some(cube([0, 0, 0], 5_000)));
    let body = world.spawn_filtered(1, cube([0, 100, 0], 100), [10, 0, 0], 2, 3, 0b1010);
    let wall = world.add_static_filtered_asset(1, cube([1_000, 100, 0], 100), 4, 0b11, 9);
    let platform = world.add_platform(1, cube([0, 500, 0], 200), [0, 50, 0], 1, u16::MAX);
    let trigger = world.add_trigger(1, cube([0, 100, 0], 300));
    let second = world.spawn(2, cube([0, 100, 0], 50), [0, 0, 0], 1);
    assert_ne!(body, second);
    assert!(world.set_body_asset(1, body, 7));
    world.tick(DT);

    let text = world.to_scene_text();
    let mut loaded = World::from_scene_text(&text).expect("parse");

    assert_eq!(loaded.to_scene_text(), text, "the format is stable");
    assert_eq!(loaded.ticks(), 1);
    assert_eq!(loaded.body_count(), 2);
    assert_eq!(
        loaded.zone(1).expect("zone 1").bodies()[0].asset,
        7,
        "the per-body asset id survives v3"
    );
    assert_eq!(loaded.zone(1).expect("zone 1").bodies().len(), 1);
    assert_eq!(loaded.zone(1).expect("zone 1").statics().len(), 2);
    assert_eq!(
        loaded.static_asset(wall),
        Some(9),
        "the per-static asset id survives v5"
    );
    assert_eq!(
        loaded.zone(1).expect("zone 1").bodies()[0],
        world.zone(1).expect("zone 1").bodies()[0],
        "body id, position, velocity and filters all survive"
    );
    assert_eq!(loaded.platform(platform).expect("platform").zone, 1);
    assert_eq!(loaded.trigger(trigger).expect("trigger").zone, 1);
    assert_eq!(
        loaded.trigger_bodies(trigger),
        Some(&[body][..]),
        "a body already inside a trigger is inside after load"
    );
    assert!(
        loaded.trigger_events().is_empty(),
        "loading does not invent an Enter"
    );
    assert_eq!(loaded.bounds(1), world.bounds(1));
    assert_eq!(
        loaded.platform(wall),
        None,
        "a plain static is not a platform"
    );

    for _ in 0..5 {
        world.tick(DT);
        loaded.tick(DT);
    }
    let before: Vec<_> = world.bodies().copied().collect();
    let after: Vec<_> = loaded.bodies().copied().collect();
    assert_eq!(before, after, "the solver sees the same world after load");
}

#[test]
fn a_scene_set_round_trips_including_an_empty_scene() {
    let mut set = WorldSet::new();
    for scene in 0..3 {
        let index = set.add_scene(2_000);
        if scene > 0 {
            set.get_mut(index).expect("scene").spawn(
                1,
                cube([scene * 1_000, 100, 0], 100),
                [scene, 0, 0],
                1,
            );
        }
    }
    set.tick(DT);

    let text = set.to_scenes_text();
    let mut loaded = WorldSet::from_scenes_text(&text).expect("parse set");
    assert_eq!(loaded.to_scenes_text(), text);
    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded.ticks(), 1);
    assert_eq!(loaded.get(0).expect("empty").body_count(), 0);
    assert_eq!(loaded.get(1).expect("scene 1").body_count(), 1);

    for _ in 0..3 {
        set.tick(DT);
        loaded.tick(DT);
    }
    assert_eq!(loaded.ticks(), 4);
    for index in 0..3 {
        let before: Vec<_> = set.get(index).expect("scene").bodies().copied().collect();
        let after: Vec<_> = loaded
            .get(index)
            .expect("scene")
            .bodies()
            .copied()
            .collect();
        assert_eq!(before, after, "scene {index} diverged");
    }
}

#[test]
fn save_and_load_go_through_a_real_file() {
    let mut world = World::new(2_000);
    world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    let path =
        std::env::temp_dir().join(format!("trit-scene-roundtrip-{}.txt", std::process::id()));
    world.save_scene(&path).expect("write");
    let loaded = World::load_scene(&path).expect("read");
    std::fs::remove_file(&path).ok();
    assert_eq!(loaded.to_scene_text(), world.to_scene_text());
}

#[test]
fn malformed_scene_text_is_rejected_with_a_line() {
    let missing_end = "trit-world 1\ncell_mm 2000\nticks 0\nnext 1 1 1\n";
    let error = World::from_scene_text(missing_end).expect_err("missing end");
    assert!(
        matches!(error, SceneError::Parse { line: 4, .. }),
        "{error}"
    );

    let duplicate = "trit-world 1\ncell_mm 2000\nticks 0\nnext 3 1 1\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0\nend\n";
    let error = World::from_scene_text(duplicate).expect_err("duplicate id");
    assert!(
        format!("{error}").contains("duplicate body id 1"),
        "{error}"
    );

    let orphan_platform = "trit-world 1\ncell_mm 2000\nticks 0\nnext 1 2 1\n\
static 1 1 0 0 0 100 100 100 1 65535\n\
platform 1 2 0 0 0\nend\n";
    let error = World::from_scene_text(orphan_platform).expect_err("orphan platform");
    assert!(format!("{error}").contains("no matching static"), "{error}");
}

#[test]
fn a_bad_next_counter_cannot_reuse_an_id() {
    let text = "trit-world 1\ncell_mm 2000\nticks 0\nnext 1 1 1\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0\nend\n";
    let error = World::from_scene_text(text).expect_err("next body would collide");
    assert!(format!("{error}").contains("next body"), "{error}");
}

#[test]
fn version_one_migrates_to_version_twelve_and_keeps_empty_zones() {
    let v1 = "trit-world 1\ncell_mm 2000\nticks 3\nnext 2 1 1\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0\nend\n";
    let mut world = World::from_scene_text(v1).expect("v1 loads");
    assert_eq!(world.ticks(), 3);
    assert_eq!(world.body_count(), 1);

    let upgraded = world.to_scene_text();
    assert!(upgraded.starts_with("trit-world 18\n"), "{upgraded}");
    assert!(upgraded.contains("zone 1\n"), "{upgraded}");
    assert_eq!(
        World::from_scene_text(&upgraded)
            .expect("v5 loads")
            .to_scene_text(),
        upgraded
    );

    // An empty zone has no body to imply it; the current format writes it explicitly.
    world.zone_mut(9);
    let with_empty = world.to_scene_text();
    let loaded = World::from_scene_text(&with_empty).expect("v5 loads");
    assert!(loaded.zone(9).is_some(), "empty zone survived the save");
    assert_eq!(loaded.zone(9).expect("zone 9").bodies().len(), 0);
}

#[test]
fn body_friction_round_trips_and_default_is_omitted() {
    let mut world = World::new(2_000);
    let id = world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 2);
    let default_text = world.to_scene_text();
    assert!(default_text.starts_with("trit-world 18\n"));
    assert!(
        !default_text.contains("friction:"),
        "default friction 500 is omitted: {default_text}"
    );
    let loaded = World::from_scene_text(&default_text).expect("default loads");
    assert_eq!(
        loaded.zone(1).unwrap().body(id).unwrap().friction_permille,
        trit_world::DEFAULT_BODY_FRICTION_PERMILLE
    );

    assert!(world.set_body_friction(1, id, 250));
    let text = world.to_scene_text();
    assert!(text.contains(" friction:250"), "{text}");
    let loaded = World::from_scene_text(&text).expect("v18 friction loads");
    assert_eq!(loaded.to_scene_text(), text);
    assert_eq!(
        loaded.zone(1).unwrap().body(id).unwrap().friction_permille,
        250
    );

    // A v17 file has no friction token and loads with the default 500.
    let legacy = text.replacen("trit-world 18", "trit-world 17", 1);
    let legacy_without_friction = legacy.replace(" friction:250", "");
    let loaded = World::from_scene_text(&legacy_without_friction).expect("v17 loads");
    assert_eq!(
        loaded.zone(1).unwrap().body(id).unwrap().friction_permille,
        trit_world::DEFAULT_BODY_FRICTION_PERMILLE
    );

    // The setter clamps at 1000, and 1000 survives the round trip.
    assert!(world.set_body_friction(1, id, 1_500));
    assert_eq!(
        world.zone(1).unwrap().body(id).unwrap().friction_permille,
        1000
    );
    let text = world.to_scene_text();
    assert!(text.contains(" friction:1000"), "{text}");
    let loaded = World::from_scene_text(&text).expect("1000 loads");
    assert_eq!(
        loaded.zone(1).unwrap().body(id).unwrap().friction_permille,
        1000
    );

    for (from, to) in [
        (" friction:1000", " friction:1001"),
        (" friction:1000", " friction:abc"),
        (" friction:1000", " bouncy:1"),
    ] {
        let bad = text.replacen(from, to, 1);
        let error = World::from_scene_text(&bad).expect_err("bad friction token rejected");
        assert!(matches!(error, SceneError::Parse { .. }), "{error}");
    }
}
