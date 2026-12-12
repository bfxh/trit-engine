//! A running loop can save its scenes back out under the package header it
//! loaded, so a ticked level is still a level and not a loose scene file.

use std::path::{Path, PathBuf};

use trit_kernel::prelude::*;
use trit_runtime::{LevelPack, Runtime, World};
use trit_spatial::Aabb;

const DT: u64 = 16_666_667;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("trit-runtime-pack-{}-{tag}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    dir
}

fn runtime() -> Runtime {
    let mut frames = FrameGraph::new();
    let root = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let world = frames
        .add_child(
            root,
            "World",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("world");
    Runtime::new(frames, WorldPos::new(world, Vec3Mm::ZERO), 0.022, 89.0).with_fixed_step_hz(120.0)
}

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn write_asset(dir: &Path, relative: &str) {
    let path = dir.join(relative);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, "glb").expect("asset");
}

#[test]
fn a_running_loop_saves_the_package_header_and_static_assets() {
    let mut pack = LevelPack::new("ticked-level");
    let wall = pack.add_asset("wall", "assets/wall.glb").expect("asset");
    let crate_asset = pack.add_asset("crate", "assets/crate.glb").expect("asset");
    let mut world = World::new(2_000);
    world.add_static_asset(1, cube([0, 0, 0], 500), wall);
    let body = world.spawn(1, cube([0, 100, 0], 100), [0, 0, 0], 1);
    assert!(world.set_body_asset(1, body, crate_asset));
    pack.add_world(world).expect("scene");

    let mut rt = runtime().with_level_pack(pack);
    assert_eq!(
        rt.pack_meta().expect("pack header").name(),
        "ticked-level",
        "the loop keeps the package identity"
    );
    rt.scenes_mut().tick(DT);
    rt.scenes_mut().tick(DT);

    let dir = temp_dir("roundtrip");
    rt.save_level_pack(&dir).expect("save package");
    write_asset(&dir, "assets/wall.glb");
    write_asset(&dir, "assets/crate.glb");

    let loaded = LevelPack::load(&dir).expect("load package");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(loaded.name(), "ticked-level");
    assert_eq!(loaded.assets().len(), 2);
    assert_eq!(loaded.worlds().ticks(), 2);
    assert_eq!(loaded.unknown_asset_refs(), Vec::<u64>::new());
    let scene = loaded.worlds().get(0).expect("scene");
    assert_eq!(scene.static_asset(1), Some(wall));
    assert_eq!(
        scene.zone(1).expect("zone").body(body).expect("body").asset,
        crate_asset
    );
}

#[test]
fn a_loop_without_a_package_saves_under_a_default_header() {
    let mut rt = runtime().with_world(World::new(2_000));
    rt.scenes_mut().tick(DT);
    let dir = temp_dir("bare");
    rt.save_level_pack(&dir).expect("save package");

    let loaded = LevelPack::load(&dir).expect("load");
    std::fs::remove_dir_all(&dir).ok();
    assert_eq!(loaded.name(), "runtime");
    assert!(loaded.assets().is_empty());
    assert_eq!(loaded.worlds().len(), 1);
    assert_eq!(loaded.worlds().ticks(), 1);
}
