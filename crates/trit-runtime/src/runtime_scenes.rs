//! `Runtime`: multi-scene management, views and level-pack persistence.

use super::*;

impl Runtime {
    /// Give the loop the scenes of a level package, ticked together.
    ///
    /// The package's asset table and name are kept even though the worlds move
    /// into the loop, so [`Runtime::save_level_pack`] can write the scene set
    /// back as a package instead of a lone scene file.
    pub fn with_level_pack(self, pack: LevelPack) -> Self {
        let meta = pack.meta();
        let mut runtime = self.with_scenes(pack.into_worlds());
        runtime.pack = Some(meta);
        runtime
    }

    /// Give the loop several scenes, ticked together.
    ///
    /// Every scene is ticked once per fixed step, in load order, before the frame
    /// is built; only the active scene is drawn. That is the "logic runs, rendering
    /// can be switched off" split at scene level: `advance_owned_dt` ticks all of
    /// them and submits nothing.
    pub fn with_scenes(mut self, scenes: WorldSet) -> Self {
        let previous = self.active_scene();
        for id in self.scene_ids.clone() {
            self.notify(RuntimeEvent::SceneRemoved(id));
        }
        self.camera_follow = None;
        self.cloth.clear();
        self.scenes = scenes;
        self.pack = None;
        self.active_scene = 0;
        self.scene_ids = (0..self.scenes.len())
            .map(|_| self.fresh_scene_id())
            .collect();
        self.views = (0..self.scenes.len())
            .map(|_| SceneView {
                camera: self.camera,
                prev_camera: self.prev_camera,
            })
            .collect();
        for id in self.scene_ids.clone() {
            self.notify(RuntimeEvent::SceneAttached(id));
        }
        let current = self.active_scene();
        if previous != current {
            self.notify(RuntimeEvent::ActiveSceneChanged { previous, current });
        }
        self
    }

    pub(super) fn fresh_scene_id(&mut self) -> SceneId {
        let id = SceneId(self.next_scene_id);
        self.next_scene_id = self
            .next_scene_id
            .checked_add(1)
            .expect("scene id overflow");
        id
    }

    pub(super) fn scene_index(&self, id: SceneId) -> Option<usize> {
        self.scene_ids.iter().position(|candidate| *candidate == id)
    }

    pub(super) fn save_view(&mut self) {
        if let Some(view) = self.views.get_mut(self.active_scene) {
            view.camera = self.camera;
            view.prev_camera = self.prev_camera;
        }
    }

    pub(super) fn load_view(&mut self, index: usize) {
        if let Some(view) = self.views.get(index).copied() {
            self.camera = view.camera;
            self.prev_camera = view.prev_camera;
        }
    }

    /// Adopt one more scene, returning its stable handle. It is not made active.
    pub fn attach_scene(&mut self, world: World) -> SceneId {
        let previous = self.active_scene();
        let index = self.scenes.add(world);
        let id = self.fresh_scene_id();
        self.scene_ids.push(id);
        self.views.push(SceneView {
            camera: self.camera,
            prev_camera: self.prev_camera,
        });
        if index == 0 {
            self.active_scene = 0;
        }
        self.notify(RuntimeEvent::SceneAttached(id));
        let current = self.active_scene();
        if previous != current {
            self.notify(RuntimeEvent::ActiveSceneChanged { previous, current });
        }
        id
    }

    /// Load one scene file and attach it, returning its stable handle.
    ///
    /// The file is the world layer's text format; the loop keeps ownership and
    /// hands back a [`SceneId`] exactly like [`Runtime::attach_scene`]. A parse
    /// error leaves the loop unchanged.
    pub fn attach_scene_file(
        &mut self,
        path: impl AsRef<std::path::Path>,
    ) -> Result<SceneId, SceneError> {
        let world = World::load_scene(path)?;
        Ok(self.attach_scene(world))
    }

    /// The package metadata the loop's scenes came from, if any.
    pub fn pack_meta(&self) -> Option<&PackMeta> {
        self.pack.as_ref()
    }

    /// Write the loop's current scene set back out as a level package.
    ///
    /// The asset table and name come from the package the loop was built with;
    /// a loop built from bare worlds saves under the name `runtime` with no
    /// assets. Scene paths keep the original package's names while the scene
    /// count still matches, otherwise they fall back to
    /// `scenes/scene-NNN.trit`. The write is staged and renamed by
    /// [`LevelPack::save_set`], so a failure leaves `dir` untouched.
    pub fn save_level_pack(&self, dir: impl AsRef<std::path::Path>) -> Result<(), PackError> {
        let meta = self
            .pack
            .clone()
            .unwrap_or_else(|| PackMeta::new("runtime"));
        LevelPack::save_set(&meta, &self.scenes, dir)
    }

    /// Write the loop's current scene set to one text file.
    pub fn save_scenes_file(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<()> {
        self.scenes.save_scenes(path)
    }

    /// Take a scene out by handle, returning its world.
    ///
    /// Handles of the remaining scenes stay valid — only indices shift. If the
    /// removed scene was the active one, the next scene at that slot (or the new
    /// last one) becomes active and its camera position is restored; removing the
    /// last scene leaves the loop with no world ([`RuntimeError::NoWorld`]).
    pub fn remove_scene(&mut self, id: SceneId) -> Option<World> {
        let index = self.scene_index(id)?;
        let previous = self.active_scene();
        let mut world = self.scenes.remove(index)?;
        self.cloth.remove(&id);
        crate::runtime_cloth::clear_cloth_proxies(&mut world);
        self.scene_ids.remove(index);
        self.views.remove(index);
        if self.scenes.is_empty() {
            self.active_scene = 0;
        } else if index < self.active_scene {
            self.active_scene -= 1;
        } else if index == self.active_scene {
            self.active_scene = index.min(self.scenes.len() - 1);
            self.load_view(self.active_scene);
        }
        if self.camera_follow.is_some_and(|follow| follow.scene == id) {
            self.camera_follow = None;
        }
        self.notify(RuntimeEvent::SceneRemoved(id));
        let current = self.active_scene();
        if previous != current {
            self.notify(RuntimeEvent::ActiveSceneChanged { previous, current });
        }
        Some(world)
    }

    /// The scene set the loop owns.
    pub fn scenes(&self) -> &WorldSet {
        &self.scenes
    }

    /// The scene set, mutably. Changing the set directly bypasses handle
    /// bookkeeping; prefer [`Runtime::attach_scene`] / [`Runtime::remove_scene`].
    pub fn scenes_mut(&mut self) -> &mut WorldSet {
        &mut self.scenes
    }

    /// Stable handles, in load order.
    pub fn scene_ids(&self) -> &[SceneId] {
        &self.scene_ids
    }

    /// One scene by handle.
    pub fn scene(&self, id: SceneId) -> Option<&World> {
        self.scene_index(id)
            .and_then(|index| self.scenes.get(index))
    }

    /// One scene by handle, mutably (spawning, statics, velocities).
    pub fn scene_mut(&mut self, id: SceneId) -> Option<&mut World> {
        let index = self.scene_index(id)?;
        self.scenes.get_mut(index)
    }

    /// One scene by load-order index, for iteration.
    pub fn scene_at(&self, index: usize) -> Option<&World> {
        self.scenes.get(index)
    }

    /// Scenes the loop owns.
    pub fn scene_count(&self) -> usize {
        self.scenes.len()
    }

    /// Handle of the scene the render path draws.
    pub fn active_scene(&self) -> Option<SceneId> {
        self.scene_ids.get(self.active_scene).copied()
    }

    /// Choose the scene the render path draws by handle.
    ///
    /// Each scene remembers its camera position, so switching saves the current
    /// one and restores the target's. `false` means the handle is unknown (never
    /// attached, or its scene was removed); the previous choice stays.
    pub fn set_active_scene(&mut self, id: SceneId) -> bool {
        let Some(index) = self.scene_index(id) else {
            return false;
        };
        if index == self.active_scene {
            return true;
        }
        let previous = self.active_scene();
        self.save_view();
        self.active_scene = index;
        self.load_view(index);
        self.notify(RuntimeEvent::ActiveSceneChanged {
            previous,
            current: Some(id),
        });
        true
    }

    /// The active scene, if there is one.
    ///
    /// Kept as the single-world name: a loop built with [`Runtime::with_world`] has
    /// exactly one scene, so this is that world.
    pub fn world(&self) -> Option<&World> {
        self.scenes.get(self.active_scene)
    }

    /// The active scene, mutably.
    pub fn world_mut(&mut self) -> Option<&mut World> {
        let index = self.active_scene;
        self.scenes.get_mut(index)
    }
}
