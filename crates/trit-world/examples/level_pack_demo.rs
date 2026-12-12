//! A level package: one manifest, three scene files, one asset reference.
//!
//! Run with `cargo run --release -p trit-world --example level_pack_demo`.

use trit_spatial::Aabb;
use trit_world::{LevelPack, World};

const DT: u64 = 16_666_667;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn main() {
    let mut pack = LevelPack::new("demo");
    let crate_id = pack.add_asset("crate", "assets/crate.glb").expect("asset");
    let lamp_id = pack.add_asset("lamp", "assets/lamp.glb").expect("asset");
    for scene in 0..3 {
        let mut world = World::new(2_000);
        world.add_static(1, cube([2_000, 100, 0], 100));
        for body in 0..4 {
            let id = world.spawn(1, cube([body * 300, 100, scene * 50], 100), [100, 0, 0], 1);
            let asset = if body % 2 == 0 { crate_id } else { lamp_id };
            assert!(world.set_body_asset(1, id, asset));
        }
        pack.add_world(world).expect("scene");
    }
    pack.worlds_mut().tick(DT);

    let dir = std::env::temp_dir().join(format!("trit-pack-demo-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    pack.save(&dir).expect("save");
    let missing = pack.missing_assets(&dir).len();
    std::fs::create_dir_all(dir.join("assets")).expect("assets dir");
    std::fs::write(dir.join("assets/crate.glb"), b"glb").expect("crate");
    std::fs::write(dir.join("assets/lamp.glb"), b"glb").expect("lamp");
    assert_eq!(missing, 2);
    assert!(pack.missing_assets(&dir).is_empty());

    let mut loaded = LevelPack::load(&dir).expect("load");
    let manifest = loaded.manifest_text().expect("manifest");
    println!(
        "{} scenes, {} bodies, {} scene files, {} asset ids, {} bytes of manifest",
        loaded.worlds().len(),
        loaded.worlds().body_count(),
        loaded.scene_files().len(),
        loaded.assets().len(),
        manifest.len()
    );
    println!(
        "asset ids: crate {crate_id} -> {}, lamp {lamp_id} -> {}; missing before writing: {missing}; after: 0",
        loaded.asset_path_by_id(&dir, crate_id).expect("crate path").display(),
        loaded.asset_path_by_id(&dir, lamp_id).expect("lamp path").display()
    );
    assert_eq!(loaded.name(), "demo");
    assert_eq!(loaded.worlds().ticks(), 1);
    assert_eq!(loaded.scene_files().len(), 3);
    assert_eq!(
        loaded.manifest_text().unwrap(),
        pack.manifest_text().unwrap()
    );

    for _ in 0..10 {
        pack.worlds_mut().tick(DT);
        loaded.worlds_mut().tick(DT);
    }
    for index in 0..3 {
        let before: Vec<_> = pack
            .worlds()
            .get(index)
            .expect("scene")
            .bodies()
            .copied()
            .collect();
        let after: Vec<_> = loaded
            .worlds()
            .get(index)
            .expect("scene")
            .bodies()
            .copied()
            .collect();
        assert_eq!(before, after, "scene {index} diverged after package load");
    }
    println!("after load: 3 scenes tick together; 10 more ticks are identical");
    std::fs::remove_dir_all(&dir).ok();
}
