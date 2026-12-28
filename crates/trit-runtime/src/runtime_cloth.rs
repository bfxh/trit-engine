//! Cloth state owned directly by [`Runtime`].
//!
//! A cloth layer is a `trit_scene::Scene` plus its [`ClothSystem`] attached to
//! one runtime [`SceneId`]. The runtime steps every attached cloth layer once
//! after each owned fixed step (the same place `WorldSet::tick` runs), keeps
//! its state in [`Runtime::checkpoint`], and exposes the scene for spawning
//! entities, reading positions and queuing impulses between frames.

use std::collections::BTreeMap;
use std::fmt;

use trit_cloth::{ClothError, ClothSystem};
use trit_scene::Scene;

use crate::{Runtime, SceneId};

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

    /// Steps every attached cloth layer once.
    ///
    /// Called automatically inside owned fixed steps; exposed to the crate so
    /// frame paths share one implementation.
    pub(crate) fn step_cloth_layers(
        cloth: &mut BTreeMap<SceneId, RuntimeCloth>,
    ) -> Result<(), ClothError> {
        for layer in cloth.values_mut() {
            layer.system.step_scene(&mut layer.scene)?;
        }
        Ok(())
    }
}
