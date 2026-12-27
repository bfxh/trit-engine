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
    assert!(upgraded.starts_with("trit-world 20\n"), "{upgraded}");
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
    assert!(default_text.starts_with("trit-world 20\n"));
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
    let legacy = text.replacen("trit-world 20", "trit-world 17", 1);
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

#[test]
fn static_friction_round_trips_defaults_and_rejects_bad_tokens() {
    let mut world = World::new(2_000);
    let wall = world.add_static(1, Aabb::new([-500, -100, -500], [500, 0, 500]));
    assert_eq!(world.static_friction(wall), Some(500));
    assert_eq!(world.static_friction(wall + 1), None);
    assert!(!world.set_static_friction(2, wall, 250));
    assert!(!world.set_static_friction(1, wall + 1, 250));

    let default_text = world.to_scene_text();
    assert!(
        !default_text.contains("friction:"),
        "default static friction 500 is omitted: {default_text}"
    );
    assert_eq!(
        World::from_scene_text(&default_text)
            .unwrap()
            .to_scene_text(),
        default_text
    );

    assert!(world.set_static_friction(1, wall, 250));
    assert_eq!(world.static_friction(wall), Some(250));
    let text = world.to_scene_text();
    assert!(text.contains("grip:1000 friction:250"), "{text}");
    let loaded = World::from_scene_text(&text).expect("v19 static friction loads");
    assert_eq!(loaded.static_friction(wall), Some(250));
    assert_eq!(loaded.to_scene_text(), text);

    // A v18 file has no static `friction:` token and loads with 500.
    let legacy = text
        .replacen("trit-world 20", "trit-world 18", 1)
        .replace(" friction:250", "");
    let loaded = World::from_scene_text(&legacy).expect("v18 static loads");
    assert_eq!(loaded.static_friction(wall), Some(500));

    // The setter clamps at 1000 and resetting to 500 removes the token.
    assert!(world.set_static_friction(1, wall, 1_500));
    assert_eq!(world.static_friction(wall), Some(1_000));
    assert!(world.to_scene_text().contains(" friction:1000"));
    assert!(world.set_static_friction(1, wall, 500));
    assert!(!world.to_scene_text().contains("friction:"));
    assert_eq!(world.static_friction(wall), Some(500));

    // Removing the static drops its override so a later static with the same
    // id cannot inherit stale friction.
    assert!(world.set_static_friction(1, wall, 100));
    assert!(world.remove_static(1, wall));
    assert_eq!(world.static_friction(wall), None);
    let replacement = world.add_static(1, Aabb::new([-500, -100, -500], [500, 0, 500]));
    assert_ne!(replacement, wall);
    assert_eq!(world.static_friction(replacement), Some(500));

    let bad_static = world
        .to_scene_text()
        .replace("grip:1000", "grip:1000 friction:200");
    let loaded = World::from_scene_text(&bad_static).expect("custom token loads");
    assert_eq!(loaded.static_friction(replacement), Some(200));
    for (from, to) in [
        (" friction:200", " friction:1001"),
        (" friction:200", " friction:abc"),
        (" friction:200", " dust:1"),
    ] {
        let bad = bad_static.replacen(from, to, 1);
        let error = World::from_scene_text(&bad).expect_err("bad static friction rejected");
        assert!(matches!(error, SceneError::Parse { .. }), "{error}");
    }
}

#[test]
fn sleep_state_round_trips_and_legacy_scenes_load_awake() {
    let mut world = World::new(2_000);
    world.add_static(1, Aabb::new([-500, -100, -500], [500, 0, 500]));
    let a = world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    let b = world.spawn(1, cube([300, 100, 0], 100), [0, 0, 0], 1);

    assert!(!world.is_sleeping(1, a));
    world.set_sleeping_enabled(true);
    assert!(world.sleep_enabled());
    assert!(world.sleep_body(1, a));
    assert!(world.is_sleeping(1, a));
    assert!(world.sleep_body(1, b));
    let text = world.to_scene_text();
    assert!(text.contains("sleep_enabled 1\n"), "{text}");
    assert!(text.contains(&format!("asleep 1 {a}\n")), "{text}");
    assert!(text.contains(&format!("asleep 1 {b}\n")), "{text}");

    let loaded = World::from_scene_text(&text).expect("v19 sleep state loads");
    assert!(loaded.sleep_enabled());
    assert!(loaded.is_sleeping(1, a));
    assert!(loaded.is_sleeping(1, b));
    assert_eq!(loaded.to_scene_text(), text);
    // Restored sleeping bodies stay asleep under gravity + contact ticks.
    world.tick(100_000_000);
    let mut reloaded = loaded;
    reloaded.tick(100_000_000);
    assert!(reloaded.is_sleeping(1, a));
    assert_eq!(
        reloaded.zone(1).unwrap().body(a).unwrap().center_mm,
        [0, 100, 0]
    );
    // Waking one body clears only that body's sleep flag.
    assert!(reloaded.wake_body(1, a));
    let woke = World::from_scene_text(&reloaded.to_scene_text()).unwrap();
    assert!(!woke.is_sleeping(1, a));
    assert!(woke.is_sleeping(1, b));

    // Enabled but all awake writes only the enable record.
    let mut awake = World::new(2_000);
    awake.spawn(1, cube([0, 100, 0], 100), [0; 3], 1);
    awake.set_sleeping_enabled(true);
    let awake_text = awake.to_scene_text();
    assert!(awake_text.contains("sleep_enabled 1\n"));
    assert!(!awake_text.contains("asleep "));
    let awake_loaded = World::from_scene_text(&awake_text).unwrap();
    assert!(awake_loaded.sleep_enabled());

    // A v18 scene knows neither record: sleeping stays disabled and bodies awake.
    let legacy = text
        .replacen("trit-world 20", "trit-world 18", 1)
        .replace("sleep_enabled 1\n", "")
        .replace(&format!("asleep 1 {a}\n"), "")
        .replace(&format!("asleep 1 {b}\n"), "");
    let legacy_loaded = World::from_scene_text(&legacy).expect("v18 loads");
    assert!(!legacy_loaded.sleep_enabled());
    assert!(!legacy_loaded.is_sleeping(1, a));
    assert!(!legacy_loaded.is_sleeping(1, b));
}

#[test]
fn sleep_scene_records_validate_targets_values_and_duplicates() {
    let mut world = World::new(2_000);
    let dynamic = world.spawn(1, cube([0, 100, 0], 100), [0; 3], 1);
    let immovable = world.spawn(1, cube([300, 100, 0], 100), [0; 3], 0);
    assert_ne!(dynamic, immovable);
    let base = world.to_scene_text();
    let with = |extra: &str| base.replacen("end\n", &format!("{extra}end\n"), 1);

    let valid = with(&format!("asleep 1 {dynamic}\n"));
    let loaded = World::from_scene_text(&valid).expect("asleep dynamic body");
    assert!(loaded.is_sleeping(1, dynamic));
    assert!(!loaded.sleep_enabled());

    let cases = [
        (with("asleep 1 999\n"), "does not exist"),
        (with("asleep 2 1\n"), "missing zone"),
        (with(&format!("asleep 1 {immovable}\n")), "immovable"),
        (
            with(&format!("asleep 1 {dynamic}\nasleep 1 {dynamic}\n")),
            "duplicate sleeping",
        ),
        (with("asleep 0 1\n"), "start at 1"),
        (with("asleep 1\n"), "fields"),
        (with("sleep_enabled 2\n"), "0 or 1"),
        (
            with("sleep_enabled 1\nsleep_enabled 1\n"),
            "duplicate `sleep_enabled`",
        ),
    ];
    for (text, needle) in cases {
        let error = World::from_scene_text(&text).expect_err("malformed sleep record rejected");
        assert!(format!("{error}").contains(needle), "{error} / {text}");
    }
}

#[test]
fn solver_record_round_trips_and_legacy_scenes_use_defaults() {
    let default_world = World::new(2_000);
    let default_text = default_world.to_scene_text();
    assert!(
        default_text.contains("\nsolver 16 1 3 1 4 0\n"),
        "{default_text}"
    );
    let reloaded = World::from_scene_text(&default_text).unwrap();
    assert_eq!(reloaded.sim().push_passes(), 16);
    assert!(reloaded.sim().swept());
    assert_eq!(reloaded.sim().sweep_passes(), 3);
    assert!(reloaded.sim().impulses());
    assert_eq!(reloaded.sim().max_slides(), 4);
    assert!(!reloaded.sim().contacts_enabled());

    let tuned = World::new(2_000)
        .with_push_passes(0)
        .with_swept(false)
        .with_sweep_passes(7)
        .with_impulses(false)
        .with_max_slides(2)
        .with_contacts(true);
    let text = tuned.to_scene_text();
    assert!(text.contains("\nsolver 0 0 7 0 2 1\n"), "{text}");
    let loaded = World::from_scene_text(&text).expect("custom solver loads");
    assert_eq!(loaded.sim().push_passes(), 0);
    assert!(!loaded.sim().swept());
    assert_eq!(loaded.sim().sweep_passes(), 7);
    assert!(!loaded.sim().impulses());
    assert_eq!(loaded.sim().max_slides(), 2);
    assert!(loaded.sim().contacts_enabled());
    assert_eq!(loaded.to_scene_text(), text);

    // A v19 scene has no solver record and loads with World::new defaults.
    let legacy = text
        .replace("trit-world 20", "trit-world 19")
        .replace("solver 0 0 7 0 2 1\n", "");
    let legacy_loaded = World::from_scene_text(&legacy).expect("v19 scene loads");
    assert_eq!(legacy_loaded.sim().push_passes(), 16);
    assert!(legacy_loaded.sim().swept());
    assert_eq!(legacy_loaded.sim().sweep_passes(), 3);
    assert!(legacy_loaded.sim().impulses());
    assert_eq!(legacy_loaded.sim().max_slides(), 4);
    assert!(!legacy_loaded.sim().contacts_enabled());

    let base = default_text.replacen("solver 16 1 3 1 4 0\n", "", 1);
    let with = |record: &str| base.replacen("end\n", &format!("{record}end\n"), 1);
    let duplicate = default_text.replacen("end\n", "solver 16 1 3 1 4 0\nend\n", 1);
    let cases = [
        (duplicate, "duplicate `solver`"),
        (with("solver 16 2 3 1 4 0\n"), "`swept` must be 0 or 1"),
        (with("solver 16 1 3 1 4 2\n"), "`contacts` must be 0 or 1"),
        (
            with("solver 16 1 3 1 0 0\n"),
            "`max_slides` must be at least 1",
        ),
        (with("solver 256 1 3 1 4 0\n"), "exceeds 255"),
        (with("solver 16 1 3 1 4\n"), "fields"),
        (with("solver -1 1 3 1 4 0\n"), "not a number"),
    ];
    for (bad, needle) in cases {
        let error = World::from_scene_text(&bad).expect_err("bad solver record rejected");
        assert!(format!("{error}").contains(needle), "{error} / {bad}");
    }
}
