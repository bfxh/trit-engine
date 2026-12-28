//! Derived body table entries: visible to the integer table, hidden from scene files.

use trit_spatial::Aabb;
use trit_world::World;

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

#[test]
fn derived_box_lives_in_body_table_but_not_in_scene_text() {
    let mut world = World::new(2_000);
    let normal = world.spawn(1, cube([0, 0, 0], 50), [0, 0, 0], 1);
    let proxy_id = 1u64 << 63 | 7;
    assert!(world.spawn_derived_box(1, proxy_id, cube([0, 100, 0], 80), 0x8000, 0, 1 << 63));
    assert!(!world.spawn_derived_box(1, proxy_id, cube([0, 0, 0], 10), 0x8000, 0, 1 << 63));
    assert!(world.is_derived_body(proxy_id));
    assert!(!world.is_derived_body(normal));
    assert_eq!(world.body_count(), 2);
    let proxy = world
        .zone(1)
        .expect("zone")
        .bodies()
        .iter()
        .find(|body| body.id == proxy_id)
        .expect("proxy in table");
    assert_eq!(proxy.center_mm, [0, 100, 0]);
    assert_eq!(proxy.mass, 0);
    assert_eq!(proxy.layer, 0x8000);
    assert_eq!(proxy.mask, 0);

    let text = world.to_scene_text();
    assert!(
        !text.contains(&format!("body 1 {proxy_id} ")),
        "scene text hides proxies"
    );
    let loaded = World::from_scene_text(&text).expect("parse");
    assert_eq!(loaded.body_count(), 1);
    assert!(!loaded.is_derived_body(proxy_id));
    assert_eq!(loaded.to_scene_text(), text);

    assert!(world.update_derived_box(1, proxy_id, cube([0, 200, 0], 120)));
    let moved = world
        .zone(1)
        .expect("zone")
        .bodies()
        .iter()
        .find(|body| body.id == proxy_id)
        .expect("proxy");
    assert_eq!(moved.center_mm, [0, 200, 0]);
    assert_eq!(moved.half_mm, [120, 120, 120]);

    world.tick(16_666_667);
    assert_eq!(world.ticks(), 1);

    assert!(world.despawn_derived(1, proxy_id));
    assert!(!world.is_derived_body(proxy_id));
    assert_eq!(world.body_count(), 1);
    assert!(!world.despawn_derived(1, normal));
    assert_eq!(world.body_count(), 1);
}
