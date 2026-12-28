//! Cloth state owned directly by [`Runtime`].
//!
//! A cloth layer is a `trit_scene::Scene` plus its [`ClothSystem`] attached to
//! one runtime [`SceneId`]. The runtime steps every attached cloth layer after
//! each owned fixed step (the same place `WorldSet::tick` runs), and once per
//! executed fixed step on non-owned [`Runtime::advance_with`] /
//! [`Runtime::advance_with_dt`] / `frame_with*` paths, advancing it by that
//! step's `dt_ns` (the cloth solver substeps to its own `ClothSpec::dt_ns`) and
//! appending analytic SDF colliders derived from the matching world's bodies
//! and statics. Its state is kept in [`Runtime::checkpoint`], and the scene is
//! exposed for spawning entities, reading positions and queuing impulses
//! between frames.

use std::collections::BTreeMap;
use std::fmt;

use trit_cloth::{ClothCollider, ClothError, ClothSystem};
use trit_scene::Scene;
use trit_world::{Shape, World, WorldSet, IDENTITY_ORIENTATION_Q30};

use crate::{Runtime, SceneId};

/// Converts millimetres to the metre-space collider representation.
fn mm_to_m(p: [i64; 3]) -> [f32; 3] {
    [
        p[0] as f32 / 1000.0,
        p[1] as f32 / 1000.0,
        p[2] as f32 / 1000.0,
    ]
}

fn box_collider(center_mm: [i64; 3], half_mm: [i64; 3]) -> Option<ClothCollider> {
    if half_mm.iter().any(|&half| half <= 0) {
        return None;
    }
    Some(ClothCollider::Box {
        center: mm_to_m(center_mm),
        half: mm_to_m(half_mm),
    })
}

fn capsule_collider(
    center_mm: [i64; 3],
    radius_mm: i64,
    half_height_mm: i64,
) -> Option<ClothCollider> {
    if radius_mm <= 0 || half_height_mm < 0 {
        return None;
    }
    let radius = radius_mm as f32 / 1000.0;
    if half_height_mm == 0 {
        return Some(ClothCollider::Sphere {
            center: mm_to_m(center_mm),
            radius,
        });
    }
    let half = half_height_mm;
    Some(ClothCollider::Capsule {
        a: mm_to_m([
            center_mm[0],
            center_mm[1].saturating_sub(half),
            center_mm[2],
        ]),
        b: mm_to_m([
            center_mm[0],
            center_mm[1].saturating_add(half),
            center_mm[2],
        ]),
        radius,
    })
}

fn body_collider(body: &crate::Body) -> Option<ClothCollider> {
    match body.shape {
        Shape::Capsule(capsule) => {
            capsule_collider(body.center_mm, capsule.radius_mm, capsule.half_height_mm)
        }
        Shape::Box => {
            if body.orientation_q30 == IDENTITY_ORIENTATION_Q30 {
                let aabb = body.broad_aabb();
                box_collider(aabb.center(), [aabb.half(0), aabb.half(1), aabb.half(2)])
            } else if body.half_mm.iter().all(|&half| half > 0) {
                let collider = ClothCollider::Obb {
                    center: mm_to_m(body.center_mm),
                    half: mm_to_m(body.half_mm),
                    orientation_q30: body.orientation_q30,
                };
                if collider.validate().is_ok() {
                    Some(collider)
                } else {
                    let aabb = body.broad_aabb();
                    box_collider(aabb.center(), [aabb.half(0), aabb.half(1), aabb.half(2)])
                }
            } else {
                None
            }
        }
    }
}

/// Derives static analytic SDF colliders from every body and static solid of a
/// [`World`].
///
/// - Capsules and zero-length capsules (spheres) map exactly: vertical capsules
///   keep their segment endpoints and radius, spheres use their centre/radius.
/// - Axis-aligned boxes become `Box`. Rotated body boxes become exact `Obb`
///   colliders carrying the body's Q30 orientation; static boxes use `Box`.
/// - Degenerate solids (a zero half extent or non-positive radius) are skipped.
///   A body carrying an invalid orientation falls back to its axis-aligned
///   `broad_aabb` envelope.
/// - Output order is deterministic: all bodies in zone/body order, then all
///   statics in zone/static order. The list is not stored in cloth checkpoints;
///   runtime coupling recomputes it after each world tick.
#[must_use]
pub fn cloth_world_colliders(world: &World) -> Vec<ClothCollider> {
    let mut out = Vec::new();
    for body in world.bodies() {
        if let Some(collider) = body_collider(body) {
            out.push(collider);
        }
    }
    for zone in world.zones() {
        for solid in zone.statics() {
            let collider = match solid.shape() {
                Shape::Capsule(capsule) => capsule_collider(
                    solid.aabb().center(),
                    capsule.radius_mm,
                    capsule.half_height_mm,
                ),
                Shape::Box => {
                    let aabb = solid.aabb();
                    box_collider(aabb.center(), [aabb.half(0), aabb.half(1), aabb.half(2)])
                }
            };
            if let Some(collider) = collider {
                out.push(collider);
            }
        }
    }
    out
}

/// A cloth scene and solver owned by the runtime.
pub(crate) struct RuntimeCloth {
    pub(crate) scene: Scene,
    pub(crate) system: ClothSystem,
}

impl fmt::Debug for RuntimeCloth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeCloth").finish_non_exhaustive()
    }
}

impl RuntimeCloth {
    pub(crate) fn new(scene: Scene, system: ClothSystem) -> Self {
        Self { scene, system }
    }
}

impl Runtime {
    /// Attaches an empty cloth layer to runtime scene `id`, using the default
    /// deterministic negative-gradient cloth network.
    ///
    /// Returns `false` when `id` is not a live runtime scene. Calling this on
    /// a scene that already has a cloth layer leaves the existing layer alone
    /// and returns `true`.
    pub fn attach_cloth(&mut self, id: SceneId) -> bool {
        if self.scene_index(id).is_none() {
            return false;
        }
        self.cloth
            .entry(id)
            .or_insert_with(|| RuntimeCloth::new(Scene::new(), ClothSystem::default()));
        true
    }

    /// Attaches a caller-provided cloth scene and solver to runtime scene `id`.
    ///
    /// Replaces an existing cloth layer for the same scene. Returns `false`
    /// when `id` is not a live runtime scene.
    pub fn attach_cloth_with(&mut self, id: SceneId, scene: Scene, system: ClothSystem) -> bool {
        if self.scene_index(id).is_none() {
            return false;
        }
        self.cloth.insert(id, RuntimeCloth::new(scene, system));
        true
    }

    /// Removes the cloth layer attached to `id`, returning its scene and solver.
    pub fn remove_cloth(&mut self, id: SceneId) -> Option<(Scene, ClothSystem)> {
        self.cloth
            .remove(&id)
            .map(|layer| (layer.scene, layer.system))
    }

    /// Cloth scene attached to runtime scene `id`, if any.
    #[must_use]
    pub fn cloth_scene(&self, id: SceneId) -> Option<&Scene> {
        self.cloth.get(&id).map(|layer| &layer.scene)
    }

    /// Mutable cloth scene attached to runtime scene `id`.
    ///
    /// Use this between frames to spawn cloth entities, edit pin targets,
    /// change colliders or queue a one-shot `cloth.impulse`.
    pub fn cloth_scene_mut(&mut self, id: SceneId) -> Option<&mut Scene> {
        self.cloth.get_mut(&id).map(|layer| &mut layer.scene)
    }

    /// Cloth solver attached to runtime scene `id`, if any.
    #[must_use]
    pub fn cloth_system(&self, id: SceneId) -> Option<&ClothSystem> {
        self.cloth.get(&id).map(|layer| &layer.system)
    }

    /// Mutable cloth solver attached to runtime scene `id`.
    pub fn cloth_system_mut(&mut self, id: SceneId) -> Option<&mut ClothSystem> {
        self.cloth.get_mut(&id).map(|layer| &mut layer.system)
    }

    /// Runtime scene ids that currently have a cloth layer, in ascending order.
    #[must_use]
    pub fn cloth_ids(&self) -> Vec<SceneId> {
        self.cloth.keys().copied().collect()
    }

    /// Steps every attached cloth layer by one owned fixed step.
    ///
    /// Each layer advances by `dt_ns` of simulation time (the cloth system
    /// substeps against each entity's `ClothSpec::dt_ns` and keeps the
    /// remainder in its checkpointed state). Before stepping, colliders are
    /// derived from the runtime world that owns the layer's `SceneId` and added
    /// after the entity's own `cloth.colliders`; layer order is ascending
    /// [`SceneId`].
    ///
    /// Called automatically inside owned fixed steps and after the simulate
    /// callback of every executed non-owned fixed step; exposed to the crate so
    /// both frame paths share one implementation.
    pub(crate) fn step_cloth_layers(
        cloth: &mut BTreeMap<SceneId, RuntimeCloth>,
        scenes: &WorldSet,
        scene_ids: &[SceneId],
        dt_ns: u64,
    ) -> Result<(), ClothError> {
        for (&id, layer) in cloth.iter_mut() {
            let extra = scene_ids
                .iter()
                .position(|scene_id| *scene_id == id)
                .and_then(|index| scenes.get(index))
                .map(cloth_world_colliders)
                .unwrap_or_default();
            layer
                .system
                .step_scene_elapsed_with_colliders(&mut layer.scene, dt_ns, &extra)?;
        }
        Ok(())
    }
}
