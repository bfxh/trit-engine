use trit_scene::{
    quaternion_to_matrix_q30, AffineTransform, ComponentValue, EntityId, Scene, SceneError,
    SceneEvent, SceneLimits, Transform, Q16_ONE, Q30_ONE,
};

const S: i64 = Q30_ONE as i64;
const S45: i32 = 759_250_125;

fn rz90() -> [i32; 4] {
    [0, 0, S45, S45]
}

fn rx90() -> [i32; 4] {
    [S45, 0, 0, S45]
}

fn scale_q16(x: i32, y: i32, z: i32) -> [i32; 3] {
    [x * Q16_ONE, y * Q16_ONE, z * Q16_ONE]
}

#[test]
fn identity_default_helpers_and_validation() {
    let identity = Transform::identity();
    assert_eq!(Transform::default(), identity);
    assert_eq!(identity.translation_mm, [0, 0, 0]);
    assert_eq!(identity.rotation_q30, [0, 0, 0, Q30_ONE]);
    assert_eq!(identity.scale_q16, [Q16_ONE, Q16_ONE, Q16_ONE]);
    assert_eq!(identity.translation(), [0, 0, 0]);
    identity.validate().unwrap();
    assert_eq!(identity.to_affine().unwrap(), AffineTransform::identity());

    let moved = Transform::from_translation([4, 5, 6]);
    assert_eq!(moved.translation(), [4, 5, 6]);
    assert_eq!(moved.rotation_q30, identity.rotation_q30);
    assert_eq!(moved.scale_q16, identity.scale_q16);
    assert_eq!(moved.with_translation([7, 8, 9]).translation_mm, [7, 8, 9]);
    assert_eq!(
        moved.with_scale_q16(scale_q16(2, 3, 4)).scale_q16,
        scale_q16(2, 3, 4)
    );
    assert_eq!(moved.with_rotation_q30(rz90()).rotation_q30, rz90());
    assert_eq!(
        Transform::from_trs([1, 2, 3], rz90(), scale_q16(1, 1, 1)).translation(),
        [1, 2, 3]
    );

    // Scale must be strictly positive on every axis.
    for bad_scale in [
        [0, Q16_ONE, Q16_ONE],
        [Q16_ONE, -Q16_ONE, Q16_ONE],
        [Q16_ONE, Q16_ONE, 0],
        [-1, -1, -1],
    ] {
        let bad = identity.with_scale_q16(bad_scale);
        assert!(matches!(
            bad.validate(),
            Err(SceneError::InvalidTransform(_))
        ));
        assert!(bad.to_affine().is_err());
    }

    // Quaternion norms outside tolerance are rejected; small rounding is fine.
    for bad_rotation in [[0, 0, 0, 0], [Q30_ONE / 2, 0, 0, 0], [i32::MAX, 0, 0, 0]] {
        let bad = identity.with_rotation_q30(bad_rotation);
        assert!(matches!(
            bad.validate(),
            Err(SceneError::InvalidTransform(_))
        ));
        assert!(quaternion_to_matrix_q30(bad_rotation).is_err());
    }
    assert!(identity
        .with_rotation_q30([Q30_ONE + 1_000, 0, 0, 0])
        .validate()
        .is_ok());
    assert!(identity
        .with_rotation_q30([Q30_ONE + 100_000, 0, 0, 0])
        .validate()
        .is_err());
}

#[test]
fn quaternion_matrix_matches_known_rotations() {
    let identity = quaternion_to_matrix_q30([0, 0, 0, Q30_ONE]).unwrap();
    assert_eq!(identity, [[S, 0, 0], [0, S, 0], [0, 0, S]]);

    // +90 degrees around z maps +X to +Y: [[0,-1,0],[1,0,0],[0,0,1]].
    let rz = quaternion_to_matrix_q30(rz90()).unwrap();
    assert_eq!(rz, [[0, -S, 0], [S, 0, 0], [0, 0, S]]);

    // +90 degrees around x maps +Y to +Z: [[1,0,0],[0,0,-1],[0,1,0]].
    let rx = quaternion_to_matrix_q30(rx90()).unwrap();
    assert_eq!(rx, [[S, 0, 0], [0, 0, -S], [0, S, 0]]);

    // 180 degrees around x: diag(1, -1, -1).
    let rx180 = quaternion_to_matrix_q30([Q30_ONE, 0, 0, 0]).unwrap();
    assert_eq!(rx180, [[S, 0, 0], [0, -S, 0], [0, 0, -S]]);
    // 180 degrees around z: diag(-1, -1, 1).
    let rz180 = quaternion_to_matrix_q30([0, 0, Q30_ONE, 0]).unwrap();
    assert_eq!(rz180, [[-S, 0, 0], [0, -S, 0], [0, 0, S]]);

    // The matrix agrees with the local affine built from the same rotation.
    let t = Transform::identity()
        .with_rotation_q30(rz90())
        .with_scale_q16(scale_q16(2, 3, 4));
    let local = t.to_affine().unwrap();
    // R * diag(2, 3, 4) scales columns.
    assert_eq!(local.linear, [[0, -3 * S, 0], [2 * S, 0, 0], [0, 0, 4 * S]]);
    assert_eq!(local.translation, [0, 0, 0]);
    // R * diag(2, 3, 4) scales columns: [1,2,3] -> [-6, 2, 12].
    assert_eq!(local.apply_point([1, 2, 3]).unwrap(), [-6, 2, 12]);
}

#[test]
fn affine_apply_point_and_overflow_errors() {
    let identity = AffineTransform::identity();
    assert_eq!(identity.apply_point([5, -6, 7]).unwrap(), [5, -6, 7]);
    assert_eq!(identity.compose(&identity).unwrap(), identity);
    assert_eq!(identity.then(&identity).unwrap(), identity);

    let shift = AffineTransform {
        linear: identity.linear,
        translation: [10, 20, 30],
    };
    assert_eq!(shift.apply_point([1, 2, 3]).unwrap(), [11, 22, 33]);

    let huge = AffineTransform {
        linear: identity.linear,
        translation: [i64::MAX, i64::MIN, 0],
    };
    assert_eq!(
        huge.apply_point([1, 2, 3]).unwrap_err(),
        SceneError::TransformOverflow
    );
    assert_eq!(
        shift.compose(&huge).unwrap_err(),
        SceneError::TransformOverflow
    );

    // linear * point overflows the i64 result range after shifting by 30.
    let big_linear = AffineTransform {
        linear: [[i64::MAX, 0, 0], [0, S, 0], [0, 0, S]],
        translation: [0, 0, 0],
    };
    assert_eq!(
        big_linear.apply_point([i64::MAX, 0, 0]).unwrap_err(),
        SceneError::TransformOverflow
    );

    // i128 accumulation itself overflows when composing three i64::MAX products.
    let max_linear = AffineTransform {
        linear: [[i64::MAX; 3]; 3],
        translation: [0, 0, 0],
    };
    assert_eq!(
        max_linear.compose(&max_linear).unwrap_err(),
        SceneError::TransformOverflow
    );
}

#[test]
fn hierarchy_translation_rotation_nonuniform_scale_matches_hand_calculation() {
    let mut scene = Scene::new();
    let root = scene.spawn();
    let child = scene.spawn();

    let root_local = Transform::from_translation([10, 20, 30]).with_scale_q16(scale_q16(2, 3, 4));
    let child_local = Transform::from_translation([5, -6, 7]).with_rotation_q30(rz90());
    scene.set_transform(root, root_local).unwrap();
    scene.set_transform(child, child_local).unwrap();
    scene.set_parent(child, Some(root)).unwrap();

    // Hand calculation:
    //   parent linear = diag(2S, 3S, 4S)
    //   child linear  = Rz90 = [[0,-S,0],[S,0,0],[0,0,S]]
    //   world linear  = parent.linear * Rz90 = [[0,-2S,0],[3S,0,0],[0,0,4S]]
    //   world t       = parent.linear * [5,-6,7]/S + [10,20,30]
    //                 = [10+10, 20-18, 30+28] = [20, 2, 58]
    let world = scene.world_transform(child).unwrap();
    assert_eq!(world.linear, [[0, -2 * S, 0], [3 * S, 0, 0], [0, 0, 4 * S]]);
    assert_eq!(world.translation, [20, 2, 58]);
    // apply [1,2,3]: linear*[1,2,3] = [-4,3,12]; + t = [16,5,70].
    assert_eq!(world.apply_point([1, 2, 3]).unwrap(), [16, 5, 70]);

    // Root world is local.
    assert_eq!(
        scene.world_transform(root).unwrap(),
        root_local.to_affine().unwrap()
    );
    // Local transform reader.
    assert_eq!(scene.transform(child).unwrap(), child_local);
    assert_eq!(
        scene.entity(child).unwrap().transform().unwrap(),
        child_local
    );
    assert_eq!(
        scene.world_transform(EntityId(999)),
        Err(SceneError::EntityNotFound(EntityId(999)))
    );
}

#[test]
fn nested_three_levels_matches_hand_calculation_and_reparent_updates() {
    let mut scene = Scene::new();
    let root = scene.spawn();
    let mid = scene.spawn();
    let leaf = scene.spawn();

    scene
        .set_transform(
            root,
            Transform::from_translation([100, 0, 0]).with_rotation_q30(rz90()),
        )
        .unwrap();
    scene
        .set_transform(
            mid,
            Transform::from_translation([10, 0, 0]).with_scale_q16(scale_q16(2, 1, 1)),
        )
        .unwrap();
    scene
        .set_transform(
            leaf,
            Transform::from_translation([0, 3, 0])
                .with_rotation_q30(rz90())
                .with_scale_q16(scale_q16(2, 2, 2)),
        )
        .unwrap();
    scene.set_parent(mid, Some(root)).unwrap();
    scene.set_parent(leaf, Some(mid)).unwrap();

    let mid_world = scene.world_transform(mid).unwrap();
    assert_eq!(mid_world.linear, [[0, -S, 0], [2 * S, 0, 0], [0, 0, S]]);
    assert_eq!(mid_world.translation, [100, 10, 0]);

    let leaf_world = scene.world_transform(leaf).unwrap();
    assert_eq!(
        leaf_world.linear,
        [[-2 * S, 0, 0], [0, -4 * S, 0], [0, 0, 2 * S]]
    );
    assert_eq!(leaf_world.translation, [97, 10, 0]);
    assert_eq!(leaf_world.apply_point([1, 2, 3]).unwrap(), [95, 2, 6]);

    // Detaching leaf makes its world equal to its local TRS.
    scene.detach(leaf).unwrap();
    let detached = scene.world_transform(leaf).unwrap();
    assert_eq!(detached.translation, [0, 3, 0]);
    assert_eq!(
        detached.linear,
        [[0, -2 * S, 0], [2 * S, 0, 0], [0, 0, 2 * S]]
    );
    assert_eq!(detached.apply_point([1, 2, 3]).unwrap(), [-4, 5, 6]);

    // Re-parenting leaf directly under root recomputes world.
    scene.set_parent(leaf, Some(root)).unwrap();
    let direct = scene.world_transform(leaf).unwrap();
    assert_eq!(
        direct.linear,
        [[-2 * S, 0, 0], [0, -2 * S, 0], [0, 0, 2 * S]]
    );
    assert_eq!(direct.translation, [97, 0, 0]);
    assert_eq!(direct.apply_point([1, 2, 3]).unwrap(), [95, -4, 6]);

    // Generic component edits are reflected immediately (no stale cache).
    let edited = Transform::from_translation([1, 2, 3]);
    let old = scene
        .set_component(leaf, "transform", edited.to_component_value().unwrap())
        .unwrap();
    assert!(old.is_some());
    let world = scene.world_transform(leaf).unwrap();
    // Rz90 * [1,2,3] + [100,0,0] = [-2,1,3] + [100,0,0].
    assert_eq!(world.translation, [98, 1, 3]);
    scene.remove_component(leaf, "transform").unwrap();
    let identity_world = scene.world_transform(leaf).unwrap();
    assert_eq!(identity_world.translation, [100, 0, 0]);
    assert_eq!(identity_world.linear, [[0, -S, 0], [S, 0, 0], [0, 0, S]]);

    // A malformed generic transform is rejected at query time.
    scene
        .set_component(leaf, "transform", ComponentValue::Int(7))
        .unwrap();
    assert!(matches!(
        scene.world_transform(leaf),
        Err(SceneError::InvalidTransform(_))
    ));
}

#[test]
fn set_transform_returns_old_transform_and_validates() {
    let mut scene = Scene::new();
    let id = scene.spawn();
    assert!(scene.transform(id).unwrap() == Transform::identity());
    let first = Transform::from_translation([1, 2, 3]);
    assert_eq!(scene.set_transform(id, first).unwrap(), None);
    let second = Transform::from_translation([4, 5, 6]);
    assert_eq!(scene.set_transform(id, second).unwrap(), Some(first));

    let before = scene.to_text();
    let invalid = Transform::from_translation([9, 9, 9]).with_scale_q16([0, 1, 1]);
    assert!(matches!(
        scene.set_transform(id, invalid),
        Err(SceneError::InvalidTransform(_))
    ));
    assert_eq!(scene.to_text(), before);
    assert_eq!(scene.transform(id).unwrap(), second);
    assert_eq!(
        scene.set_transform(EntityId(99), Transform::identity()),
        Err(SceneError::EntityNotFound(EntityId(99)))
    );

    // The component is an ordinary map value serializable by generic helpers.
    let stored = scene.get_component(id, "transform").unwrap().unwrap();
    let map = stored.as_map().unwrap();
    assert!(matches!(
        map.get("translation_mm"),
        Some(ComponentValue::Vec3i([4, 5, 6]))
    ));
    assert!(
        matches!(map.get("rotation_q30"), Some(ComponentValue::List(items)) if items.len() == 4)
    );
    assert!(matches!(map.get("scale_q16"), Some(ComponentValue::List(items)) if items.len() == 3));
    assert_eq!(Transform::from_component_value(stored).unwrap(), second);
}

#[test]
fn parent_children_order_reparent_detach_and_events() {
    let mut scene = Scene::new();
    let root = scene.spawn();
    let other_root = scene.spawn();
    let a = scene.spawn();
    let b = scene.spawn();
    let c = scene.spawn();
    events(&mut scene);

    // Children keep insertion order, not spawn or id order.
    scene.set_parent(c, Some(root)).unwrap();
    scene.set_parent(a, Some(root)).unwrap();
    scene.set_parent(b, Some(root)).unwrap();
    assert_eq!(scene.parent(a), Some(root));
    assert_eq!(scene.children(root), &[c, a, b]);
    assert_eq!(scene.children(a), &[] as &[EntityId]);
    assert_eq!(scene.children(EntityId(999)), &[] as &[EntityId]);
    assert_eq!(scene.parent(EntityId(999)), None);
    assert_eq!(
        events(&mut scene),
        vec![
            SceneEvent::Reparented {
                entity: c,
                old_parent: None,
                new_parent: Some(root)
            },
            SceneEvent::Reparented {
                entity: a,
                old_parent: None,
                new_parent: Some(root)
            },
            SceneEvent::Reparented {
                entity: b,
                old_parent: None,
                new_parent: Some(root)
            },
        ]
    );

    // Same parent is a no-op without events and without reordering.
    scene.set_parent(a, Some(root)).unwrap();
    assert!(events(&mut scene).is_empty());
    assert_eq!(scene.children(root), &[c, a, b]);

    // Reparent removes from old children and appends to new children.
    scene.set_parent(a, Some(other_root)).unwrap();
    assert_eq!(scene.children(root), &[c, b]);
    assert_eq!(scene.children(other_root), &[a]);
    assert_eq!(
        events(&mut scene),
        vec![SceneEvent::Reparented {
            entity: a,
            old_parent: Some(root),
            new_parent: Some(other_root)
        }]
    );

    // detach == set_parent(None).
    scene.detach(a).unwrap();
    assert_eq!(scene.parent(a), None);
    assert_eq!(scene.children(other_root), &[] as &[EntityId]);
    assert_eq!(
        scene.roots(),
        vec![root, other_root, a],
        "roots are listed in ascending id order; b and c remain under root"
    );
    assert_eq!(
        events(&mut scene),
        vec![SceneEvent::Reparented {
            entity: a,
            old_parent: Some(other_root),
            new_parent: None
        }]
    );
    scene.set_parent(a, None).unwrap();
    scene.detach(a).unwrap();
    assert!(events(&mut scene).is_empty());

    // Rejected reparents do not mutate or emit.
    let snapshot = scene.to_text();
    assert_eq!(scene.set_parent(a, Some(a)), Err(SceneError::SelfParent(a)));
    assert_eq!(
        scene.set_parent(EntityId(999), Some(a)),
        Err(SceneError::EntityNotFound(EntityId(999)))
    );
    assert_eq!(
        scene.set_parent(a, Some(EntityId(999))),
        Err(SceneError::EntityNotFound(EntityId(999)))
    );
    assert_eq!(
        scene.detach(EntityId(999)),
        Err(SceneError::EntityNotFound(EntityId(999)))
    );
    assert_eq!(scene.to_text(), snapshot);
    assert!(events(&mut scene).is_empty());
}

#[test]
fn cycles_are_rejected_atomically() {
    let mut scene = Scene::new();
    let a = scene.spawn();
    let b = scene.spawn();
    let c = scene.spawn();
    scene.set_parent(b, Some(a)).unwrap();
    scene.set_parent(c, Some(b)).unwrap();
    events(&mut scene);
    let snapshot = scene.to_text();

    assert_eq!(scene.set_parent(a, Some(c)), Err(SceneError::Cycle(a)));
    assert_eq!(scene.set_parent(a, Some(b)), Err(SceneError::Cycle(a)));
    assert_eq!(scene.parent(a), None);
    assert_eq!(scene.children(a), &[b]);
    assert_eq!(scene.children(b), &[c]);
    assert_eq!(scene.children(c), &[] as &[EntityId]);
    assert_eq!(scene.to_text(), snapshot);
    assert!(events(&mut scene).is_empty());
}

fn events(scene: &mut Scene) -> Vec<SceneEvent> {
    scene.drain_events().collect()
}

#[test]
fn hierarchy_depth_limits_reject_atomically() {
    let mut scene = Scene::with_limits(SceneLimits {
        max_hierarchy_depth: 2,
        ..SceneLimits::default()
    });
    let root = scene.spawn();
    let a = scene.spawn();
    let b = scene.spawn();
    let c = scene.spawn();
    let extra = scene.spawn();
    scene.set_parent(a, Some(root)).unwrap();
    scene.set_parent(b, Some(a)).unwrap(); // depth 2 allowed
    events(&mut scene);
    let snapshot = scene.to_text();

    // Direct child would be at depth 3.
    assert_eq!(
        scene.set_parent(c, Some(b)),
        Err(SceneError::HierarchyDepthExceeded { limit: 2 })
    );
    assert_eq!(scene.parent(c), None);
    assert_eq!(scene.children(b), &[] as &[EntityId]);
    assert_eq!(scene.to_text(), snapshot);
    assert!(events(&mut scene).is_empty());

    // Moving a subtree whose height pushes descendants past the limit.
    scene.set_parent(c, Some(extra)).unwrap();
    let d = scene.spawn();
    scene.set_parent(d, Some(c)).unwrap(); // extra -> c -> d, depth 2
    events(&mut scene);
    let snapshot = scene.to_text();
    assert_eq!(
        scene.set_parent(extra, Some(a)),
        Err(SceneError::HierarchyDepthExceeded { limit: 2 })
    );
    assert_eq!(scene.parent(extra), None);
    assert_eq!(scene.to_text(), snapshot);
    assert!(events(&mut scene).is_empty());

    // Same-parent no-op is fine even at the limit.
    scene.set_parent(d, Some(c)).unwrap();
    assert!(events(&mut scene).is_empty());

    // Rejected self parent and missing parent keep priority.
    assert_eq!(scene.detach(d).unwrap(), ());
    assert_eq!(scene.parent(d), None);
}

#[test]
fn default_hierarchy_depth_64_edges_is_allowed_and_65_is_rejected() {
    let mut scene = Scene::new();
    let first = scene.spawn();
    let mut previous = first;
    for _ in 0..64 {
        let next = scene.spawn();
        scene.set_parent(next, Some(previous)).unwrap();
        previous = next;
    }
    let deepest = previous;
    events(&mut scene);
    let snapshot = scene.to_text();
    let extra = scene.spawn();
    let child = scene.spawn();
    let snapshot_after_spawns = scene.to_text();
    events(&mut scene);
    assert_eq!(
        scene.set_parent(child, Some(deepest)),
        Err(SceneError::HierarchyDepthExceeded { limit: 64 })
    );
    // Hanging the 65-node chain (root `first`, height 64) under a fresh root
    // would put its deepest leaf at depth 65.
    assert_eq!(
        scene.set_parent(first, Some(extra)),
        Err(SceneError::HierarchyDepthExceeded { limit: 64 })
    );
    assert_eq!(scene.to_text(), snapshot_after_spawns);
    assert_ne!(snapshot, snapshot_after_spawns);
    assert_eq!(scene.parent(first), None);
    assert_eq!(scene.parent(deepest), Some(EntityId(64)));
    assert_eq!(scene.children(deepest), &[] as &[EntityId]);
    assert_eq!(scene.next_id(), 68);
    assert!(events(&mut scene).is_empty());
}

#[test]
fn world_transform_overflow_is_explicit() {
    let mut scene = Scene::new();
    let parent = scene.spawn();
    let child = scene.spawn();
    scene
        .set_transform(parent, Transform::from_translation([i64::MAX, 0, 0]))
        .unwrap();
    scene
        .set_transform(child, Transform::from_translation([1, 0, 0]))
        .unwrap();
    scene.set_parent(child, Some(parent)).unwrap();
    assert_eq!(
        scene.world_transform(child).unwrap_err(),
        SceneError::TransformOverflow
    );
    assert_eq!(
        scene
            .world_transform(parent)
            .unwrap()
            .apply_point([1, 0, 0])
            .unwrap_err(),
        SceneError::TransformOverflow
    );

    // Three uniform scales of 32767 overflow i64 once composed.
    let mut scaled = Scene::new();
    let r = scaled.spawn();
    let m = scaled.spawn();
    let l = scaled.spawn();
    let huge_scale = scale_q16(32_767, 32_767, 32_767);
    let t = Transform::identity().with_scale_q16(huge_scale);
    scaled.set_transform(r, t).unwrap();
    scaled.set_transform(m, t).unwrap();
    scaled.set_transform(l, t).unwrap();
    scaled.set_parent(m, Some(r)).unwrap();
    scaled.set_parent(l, Some(m)).unwrap();
    assert!(scaled.world_transform(m).is_ok());
    assert_eq!(
        scaled.world_transform(l).unwrap_err(),
        SceneError::TransformOverflow
    );
}
