//! Level packages: manifest, scene files, asset references, version migration.

use std::path::{Path, PathBuf};

use trit_spatial::{Aabb, Capsule, Shape};
use trit_world::{LevelPack, PackError, World, WorldSet};

const DT: u64 = 16_666_667;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("trit-pack-{}-{tag}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    dir
}

fn write(path: impl AsRef<Path>, text: &str) {
    std::fs::create_dir_all(path.as_ref().parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

#[test]
fn a_pack_round_trips_scenes_assets_and_ticks() {
    let mut pack = LevelPack::new("demo-level");
    pack.add_asset("crate", "assets/crate.glb").expect("asset");
    for scene in 0..3 {
        let mut world = World::new(2_000);
        if scene > 0 {
            world.spawn(1, cube([scene * 1_000, 100, 0], 100), [10, 0, 0], 1);
        }
        pack.add_world(world).expect("scene");
    }
    pack.worlds_mut().tick(DT);

    let dir = temp_dir("roundtrip");
    pack.save(&dir).expect("save");
    assert_eq!(pack.missing_assets(&dir).len(), 1, "asset is a reference");
    write(dir.join("assets/crate.glb"), "glb");
    assert!(pack.missing_assets(&dir).is_empty());
    assert!(pack.asset_path(&dir, "crate").expect("path").is_file());

    let loaded = LevelPack::load(&dir).expect("load");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(loaded.name(), "demo-level");
    assert_eq!(loaded.scene_files(), pack.scene_files());
    assert_eq!(loaded.assets(), pack.assets());
    assert_eq!(loaded.worlds().len(), 3);
    assert_eq!(loaded.worlds().ticks(), 1);
    assert_eq!(loaded.worlds().body_count(), 2);
    assert_eq!(
        loaded.manifest_text().unwrap(),
        pack.manifest_text().unwrap()
    );
}

#[test]
fn a_package_loads_version_one_scenes_and_upgrades_on_save() {
    let dir = temp_dir("v1");
    write(
        dir.join("level.manifest"),
        "trit-pack 1\nname legacy\nticks 7\nscene scenes/old.trit\nend\n",
    );
    write(
        dir.join("scenes/old.trit"),
        "trit-world 1\ncell_mm 2000\nticks 3\nnext 2 1 1\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0\nend\n",
    );

    let pack = LevelPack::load(&dir).expect("load legacy package");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(pack.worlds().ticks(), 7, "the package owns the game tick");
    let world = pack.worlds().get(0).expect("scene");
    assert_eq!(world.ticks(), 3);
    assert_eq!(world.body_count(), 1);
    let upgraded = world.to_scene_text();
    assert!(upgraded.starts_with("trit-world 10\n"), "{upgraded}");
    assert!(upgraded.contains("zone 1\n"), "{upgraded}");
    assert!(
        upgraded.contains(" 0 box spin:0:0:0 quat:0:0:0:1073741824\n"),
        "{upgraded}"
    );
}

#[test]
fn a_pack_refuses_a_scene_ahead_of_the_manifest_clock() {
    let dir = temp_dir("tick-ahead");
    write(
        dir.join("level.manifest"),
        "trit-pack 1\nname ahead\nticks 2\nscene scenes/old.trit\nend\n",
    );
    write(
        dir.join("scenes/old.trit"),
        "trit-world 1\ncell_mm 2000\nticks 3\nnext 2 1 1\n\
body 1 1 100 100 100 0 100 0 0 100 0 0 0 0 1 1 65535 0\nend\n",
    );

    let error = LevelPack::load(&dir).expect_err("scene ahead of pack");
    std::fs::remove_dir_all(&dir).ok();
    assert!(
        matches!(
            error,
            PackError::TickMismatch {
                manifest: 2,
                scene_ticks: 3,
                ..
            }
        ),
        "{error}"
    );
}

#[test]
fn save_set_refuses_a_scene_ahead_of_the_loop_clock() {
    let mut scenes = WorldSet::new();
    scenes.add(World::new(2_000));
    scenes.get_mut(0).expect("scene").tick(DT);
    assert_eq!(scenes.ticks(), 0, "direct scene ticking bypasses the set");
    let dir = temp_dir("save-tick-ahead");
    let error = LevelPack::save_set(&LevelPack::new("ahead").meta(), &scenes, &dir)
        .expect_err("scene ahead of pack");
    assert!(
        matches!(
            error,
            PackError::TickMismatch {
                manifest: 0,
                scene_ticks: 1,
                ..
            }
        ),
        "{error}"
    );
    assert!(!dir.exists(), "a refused save creates nothing");
}

#[test]
fn manifest_text_refuses_a_scene_ahead_of_the_pack_clock() {
    let mut pack = LevelPack::new("inconsistent");
    pack.add_world(World::new(2_000)).expect("scene");
    pack.worlds_mut().get_mut(0).expect("scene").tick(DT);
    assert_eq!(pack.worlds().ticks(), 0);
    let error = pack.manifest_text().expect_err("scene ahead of pack");
    assert!(
        matches!(
            error,
            PackError::TickMismatch {
                manifest: 0,
                scene_ticks: 1,
                ..
            }
        ),
        "{error}"
    );
}

#[test]
fn adopting_a_simulated_world_raises_the_pack_clock() {
    let mut world = World::new(2_000);
    world.tick(DT);
    let mut scenes = WorldSet::new();
    scenes.add(world);
    assert_eq!(scenes.ticks(), 1);

    let dir = temp_dir("adopted-clock");
    LevelPack::save_set(&LevelPack::new("adopted").meta(), &scenes, &dir).expect("save");
    let manifest = std::fs::read_to_string(dir.join("level.manifest")).expect("manifest");
    assert!(manifest.contains("ticks 1"), "{manifest}");
    let loaded = LevelPack::load(&dir).expect("load");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(loaded.worlds().ticks(), 1);
    assert_eq!(loaded.worlds().get(0).expect("scene").ticks(), 1);
}

#[test]
fn a_manifest_cannot_escape_the_package_or_repeat_names() {
    let dir = temp_dir("bad");
    write(
        dir.join("level.manifest"),
        "trit-pack 1\nname bad\nticks 0\nscene ../outside.trit\nend\n",
    );
    let error = LevelPack::load(&dir).expect_err("escaping path");
    assert!(format!("{error}").contains("relative"), "{error}");

    write(
        dir.join("level.manifest"),
        "trit-pack 1\nname bad\nticks 0\n\
asset crate assets/a.glb\nasset crate assets/b.glb\nend\n",
    );
    let error = LevelPack::load(&dir).expect_err("duplicate asset");
    assert!(
        format!("{error}").contains("duplicate asset name"),
        "{error}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn save_refuses_a_non_empty_directory() {
    let dir = temp_dir("not-empty");
    write(dir.join("keep.txt"), "keep");
    let pack = LevelPack::new("x");
    let error = pack.save(&dir).expect_err("non-empty");
    assert!(matches!(error, PackError::NotEmpty(_)), "{error}");
    assert_eq!(
        std::fs::read_to_string(dir.join("keep.txt")).unwrap(),
        "keep"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn adding_bad_paths_is_rejected_before_they_reach_a_file() {
    let mut pack = LevelPack::new("x");
    assert!(pack.add_asset("crate", "../crate.glb").is_err());
    assert!(pack.add_asset("crate", "assets/crate.glb").is_ok());
    assert!(pack.add_asset("crate", "assets/other.glb").is_err());
    assert!(pack.add_world(World::new(2_000)).is_ok());
    assert!(pack
        .add_scene_file(World::new(2_000), "scenes/../x.trit")
        .is_err());
}

#[test]
fn per_body_asset_ids_survive_the_pack_and_manifest_v2() {
    let mut pack = LevelPack::new("assets");
    let crate_id = pack.add_asset("crate", "assets/crate.glb").expect("asset");
    let lamp_id = pack.add_asset("lamp", "assets/lamp.glb").expect("asset");
    assert_ne!(crate_id, lamp_id);
    let mut world = World::new(2_000);
    let body = world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_asset(1, body, lamp_id));
    pack.add_world(world).expect("scene");

    let dir = temp_dir("assets");
    pack.save(&dir).expect("save");
    let manifest = std::fs::read_to_string(dir.join("level.manifest")).expect("manifest");
    assert!(
        manifest.starts_with("trit-pack 2\n"),
        "manifest writes v2: {manifest}"
    );
    assert!(manifest.contains(&format!("asset {lamp_id} lamp assets/lamp.glb")));

    let loaded = LevelPack::load(&dir).expect("load");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(loaded.assets(), pack.assets());
    assert_eq!(loaded.unknown_asset_refs(), Vec::<u64>::new());
    let body = loaded
        .worlds()
        .get(0)
        .expect("scene")
        .zone(1)
        .expect("zone")
        .body(body)
        .expect("body");
    assert_eq!(body.asset, lamp_id);
    assert!(loaded
        .asset_path_by_id(temp_dir("unused"), lamp_id)
        .is_some());
}

#[test]
fn an_unknown_body_asset_is_refused_before_a_file_is_written() {
    let mut pack = LevelPack::new("unknown");
    let mut world = World::new(2_000);
    let body = world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_asset(1, body, 99));
    pack.add_world(world).expect("scene");

    let dir = temp_dir("unknown");
    let error = pack.save(&dir).expect_err("unknown asset");
    assert!(matches!(error, PackError::UnknownAsset(99)), "{error}");
    assert!(!dir.exists(), "a refused save creates nothing");
}

#[test]
fn an_unknown_static_asset_is_refused_before_a_file_is_written() {
    let mut pack = LevelPack::new("unknown-static");
    let mut world = World::new(2_000);
    world.add_static_asset(1, cube([0, 0, 0], 500), 99);
    pack.add_world(world).expect("scene");

    assert_eq!(pack.unknown_asset_refs(), vec![99]);
    let dir = temp_dir("unknown-static");
    let error = pack.save(&dir).expect_err("unknown static asset");
    assert!(matches!(error, PackError::UnknownAsset(99)), "{error}");
    assert!(!dir.exists(), "a refused save creates nothing");
}

#[test]
fn a_declared_static_asset_resolves_like_a_body_asset() {
    let mut pack = LevelPack::new("static-asset");
    let wall = pack.add_asset("wall", "assets/wall.glb").expect("asset");
    let mut world = World::new(2_000);
    world.add_static_asset(1, cube([0, 0, 0], 500), wall);
    pack.add_world(world).expect("scene");

    assert!(pack.unknown_asset_refs().is_empty());
    let dir = temp_dir("static-asset");
    pack.save(&dir).expect("save");
    let loaded = LevelPack::load(&dir).expect("load");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(loaded.unknown_asset_refs(), Vec::<u64>::new());
}

#[test]
fn save_set_borrows_worlds_and_keeps_the_static_asset_table() {
    let mut pack = LevelPack::new("borrowed");
    let wall = pack.add_asset("wall", "assets/wall.glb").expect("asset");
    let mut world = World::new(2_000);
    world.add_static_asset(1, cube([0, 0, 0], 500), wall);
    pack.add_world(world).expect("scene");
    pack.worlds_mut().tick(DT);

    let meta = pack.meta();
    let dir = temp_dir("save-set");
    LevelPack::save_set(&meta, pack.worlds(), &dir).expect("save set");

    let loaded = LevelPack::load(&dir).expect("load");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(loaded.name(), "borrowed");
    assert_eq!(loaded.assets(), pack.assets());
    assert_eq!(loaded.unknown_asset_refs(), Vec::<u64>::new());
    assert_eq!(loaded.worlds().ticks(), 1);
    assert_eq!(
        loaded.worlds().get(0).expect("scene").static_asset(1),
        Some(wall)
    );
}

#[test]
fn save_set_uses_default_scene_paths_when_the_scene_count_changes() {
    let mut pack = LevelPack::new("changed");
    pack.add_world(World::new(2_000)).expect("one scene");
    let meta = pack.meta();

    let mut scenes = WorldSet::new();
    scenes.add(World::new(2_000));
    scenes.add(World::new(3_000));
    let dir = temp_dir("save-set-paths");
    LevelPack::save_set(&meta, &scenes, &dir).expect("save set");

    let manifest = std::fs::read_to_string(dir.join("level.manifest")).expect("manifest");
    std::fs::remove_dir_all(&dir).ok();
    assert!(
        manifest.contains("scene scenes/scene-000.trit"),
        "{manifest}"
    );
    assert!(
        manifest.contains("scene scenes/scene-001.trit"),
        "{manifest}"
    );
    assert_eq!(scenes.len(), 2);
}

#[test]
fn save_set_refuses_an_unknown_static_asset_before_touching_the_target() {
    let mut pack = LevelPack::new("unknown-set");
    pack.add_world(World::new(2_000)).expect("scene");
    let meta = pack.meta();

    let mut scenes = WorldSet::new();
    let mut world = World::new(2_000);
    world.add_static_asset(1, cube([0, 0, 0], 500), 99);
    scenes.add(world);
    let dir = temp_dir("save-set-unknown");
    let error = LevelPack::save_set(&meta, &scenes, &dir).expect_err("unknown asset");
    assert!(matches!(error, PackError::UnknownAsset(99)), "{error}");
    assert!(!dir.exists(), "a refused save creates nothing");
}

#[test]
fn save_stages_and_leaves_no_temporary_directory() {
    let mut pack = LevelPack::new("staged");
    pack.add_world(World::new(2_000)).expect("scene");
    let dir = temp_dir("staged");
    pack.save(&dir).expect("save");

    let parent = dir.parent().expect("parent");
    let prefix = format!(".{}.tmp-", dir.file_name().unwrap().to_string_lossy());
    let leftovers: Vec<_> = std::fs::read_dir(parent)
        .expect("read parent")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .collect();
    assert!(leftovers.is_empty(), "temporary package left behind");

    // An existing empty directory is a legal target and is replaced atomically.
    std::fs::remove_dir_all(&dir).expect("clear first save");
    std::fs::create_dir_all(&dir).expect("empty target");
    pack.save(&dir).expect("save over empty");
    assert!(dir.join("level.manifest").is_file());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_version_one_manifest_gets_asset_ids_on_load() {
    let dir = temp_dir("manifest-v1");
    write(
        dir.join("level.manifest"),
        "trit-pack 1\nname legacy\nticks 0\nasset crate assets/crate.glb\nscene scenes/a.trit\nend\n",
    );
    write(
        dir.join("scenes/a.trit"),
        "trit-world 1\ncell_mm 2000\nticks 0\nnext 1 1 1\nend\n",
    );
    let pack = LevelPack::load(&dir).expect("load");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(pack.assets()[0].id, 1);
    assert!(pack.manifest_text().unwrap().contains("asset 1 crate"));
}

#[test]
fn a_pack_keeps_a_static_capsule_through_save_and_load() {
    let mut pack = LevelPack::new("capsule-level");
    let mut world = World::new(2_000);
    world.add_static_capsule_asset(1, [0, 0, 0], Capsule::new(150, 300), 0);
    pack.add_world(world).expect("scene");

    let dir = temp_dir("static-capsule");
    pack.save(&dir).expect("save");
    let loaded = LevelPack::load(&dir).expect("load");
    std::fs::remove_dir_all(&dir).ok();

    let world = loaded.worlds().get(0).expect("scene");
    let wall = &world.zones()[0].statics()[0];
    assert_eq!(wall.shape(), Shape::Capsule(Capsule::new(150, 300)));
}
