//! `Runtime`: owned-instance frames, input polling and pointer supply.

use super::*;

impl Runtime {
    /// One frame driven by the owned world: tick it, draw its bodies.
    ///
    /// `asset` is the asset id every body is drawn with; a real engine would map
    /// body kinds to assets, which is a game-side table, not a loop concern.
    pub fn frame_owned<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        clear_rgba: [f32; 4],
        asset: u64,
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        let dt_ns = self.take_frame_dt();
        self.frame_owned_dt(backend, clear_rgba, asset, dt_ns, simulate)
    }

    /// [`Runtime::frame_owned`] with an explicit frame delta.
    pub fn frame_owned_dt<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        clear_rgba: [f32; 4],
        asset: u64,
        dt_ns: u64,
        mut simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        self.frame_owned_dt_with(
            backend,
            clear_rgba,
            asset,
            dt_ns,
            |_, _| {},
            move |camera, _, step| simulate(camera, step),
        )
    }

    /// One owned-world frame with a hook on each side of the world tick.
    ///
    /// `before_tick` runs before every fixed step with the scene set still at
    /// the previous tick's positions. That is where gameplay writes velocity
    /// (player input, AI, moving platforms driven by a script); the world tick
    /// then integrates it with collision response. `after_tick` runs after the
    /// tick and can read the moved bodies — a camera follow belongs there.
    ///
    /// [`Runtime::frame_owned_dt`] is this method with an empty `before_tick`
    /// and its `simulate` callback in `after_tick`, so existing callers keep the
    /// exact old order.
    pub fn frame_owned_dt_with<B, Before, After>(
        &mut self,
        backend: &mut B,
        clear_rgba: [f32; 4],
        asset: u64,
        dt_ns: u64,
        mut before_tick: Before,
        mut after_tick: After,
    ) -> Result<Option<FrameOutcome>, RuntimeError>
    where
        B: ViewBackend,
        Before: FnMut(&mut WorldSet, Step<'_>),
        After: FnMut(&mut WorldPos, &WorldSet, Step<'_>),
    {
        if self.scenes.is_empty() {
            return Err(RuntimeError::NoWorld);
        }
        let instances = self.owned_instances(asset);
        let follow = self
            .camera_follow
            .and_then(|follow| self.scene_index(follow.scene).map(|index| (index, follow)));
        let scene_ids = self.scene_ids.clone();
        let mut scenes = std::mem::take(&mut self.scenes);
        let mut cloth = std::mem::take(&mut self.cloth);
        let mut cloth_error = None;
        let result = self.frame_with_dt(backend, &instances, clear_rgba, dt_ns, |camera, step| {
            before_tick(&mut scenes, step);
            scenes.tick(step.dt_ns);
            if cloth_error.is_none() {
                if let Err(error) =
                    Self::step_cloth_layers(&mut cloth, &mut scenes, &scene_ids, step.dt_ns)
                {
                    cloth_error = Some(error.to_string());
                }
            }
            apply_camera_follow(camera, &scenes, follow);
            after_tick(camera, &scenes, step);
        });
        self.scenes = scenes;
        self.cloth = cloth;
        if let Some(error) = cloth_error {
            return Err(RuntimeError::Cloth(error));
        }
        result
    }

    /// Owned-world frame whose input comes from `input` instead of the backend.
    ///
    /// This is the held-key counterpart of [`Runtime::frame_owned_dt_with`]:
    /// [`Step::held`] carries the supplied set to every fixed step.
    #[allow(clippy::too_many_arguments)]
    pub fn frame_owned_with_input_dt<B, Before, After>(
        &mut self,
        backend: &mut B,
        input: InputFrame,
        clear_rgba: [f32; 4],
        asset: u64,
        dt_ns: u64,
        before_tick: Before,
        after_tick: After,
    ) -> Result<Option<FrameOutcome>, RuntimeError>
    where
        B: ViewBackend,
        Before: FnMut(&mut WorldSet, Step<'_>),
        After: FnMut(&mut WorldPos, &WorldSet, Step<'_>),
    {
        self.supply(input);
        self.frame_owned_dt_with(backend, clear_rgba, asset, dt_ns, before_tick, after_tick)
    }

    /// Logic-only frame over the owned world (no submission).
    pub fn advance_owned_dt<B: ViewBackend>(
        &mut self,
        backend: &mut B,
        dt_ns: u64,
    ) -> Result<LogicOutcome, RuntimeError> {
        if self.scenes.is_empty() {
            return Err(RuntimeError::NoWorld);
        }
        let follow = self
            .camera_follow
            .and_then(|follow| self.scene_index(follow.scene).map(|index| (index, follow)));
        let scene_ids = self.scene_ids.clone();
        let mut scenes = std::mem::take(&mut self.scenes);
        let mut cloth = std::mem::take(&mut self.cloth);
        let mut cloth_error = None;
        let outcome = self.advance_with_dt(backend, dt_ns, |camera, step| {
            scenes.tick(step.dt_ns);
            if cloth_error.is_none() {
                if let Err(error) =
                    Self::step_cloth_layers(&mut cloth, &mut scenes, &scene_ids, step.dt_ns)
                {
                    cloth_error = Some(error.to_string());
                }
            }
            apply_camera_follow(camera, &scenes, follow);
        })?;
        self.scenes = scenes;
        self.cloth = cloth;
        if let Some(error) = cloth_error {
            return Err(RuntimeError::Cloth(error));
        }
        Ok(outcome)
    }

    /// One instance per body, then one per static box, in zone order.
    ///
    /// A body or static with a package asset id draws with it; 0 falls back to
    /// the frame's default. Static entity ids are namespaced by
    /// [`static_instance_id`], so a static box cannot alias a body or a static in
    /// another zone. Only moving platforms carry a previous pose; a sphere also
    /// carries its orientation and the previous orientation for interpolation.
    pub(super) fn owned_instances(&self, asset: u64) -> Vec<InstanceSpec> {
        let Some(world) = self
            .scenes
            .get(self.active_scene)
            .or_else(|| self.scenes.get(0))
        else {
            return Vec::new();
        };
        let frame = self.camera.frame;
        let static_count: usize = world.zones().iter().map(|zone| zone.statics().len()).sum();
        let mut instances = Vec::with_capacity(world.body_count() + static_count);
        for body in world.bodies() {
            if crate::runtime_cloth::is_cloth_proxy_body(body) {
                continue;
            }
            let at = Vec3Mm::new(body.center_mm[0], body.center_mm[1], body.center_mm[2]);
            let was = Vec3Mm::new(
                body.prev_center_mm[0],
                body.prev_center_mm[1],
                body.prev_center_mm[2],
            );
            let flags = match body.shape {
                Shape::Box => shape_hint::with_box(0, body.half_mm),
                Shape::Capsule(capsule) => shape_hint::with_capsule(
                    0,
                    u32::try_from(capsule.radius_mm).unwrap_or(u32::MAX),
                    u32::try_from(capsule.half_height_mm).unwrap_or(u32::MAX),
                ),
            };
            let shape = match body.shape {
                Shape::Box => ShapeSpec::Box {
                    half_mm: body.half_mm,
                },
                Shape::Capsule(capsule) => ShapeSpec::Capsule {
                    radius_mm: capsule.radius_mm,
                    half_height_mm: capsule.half_height_mm,
                },
            };
            let rotation = body
                .is_sphere()
                .then_some((body.orientation_q30, body.prev_orientation_q30));
            instances.push(InstanceSpec {
                id: body.id,
                // A body's package asset wins; 0 means the frame default.
                asset: if body.asset == 0 { asset } else { body.asset },
                position: WorldPos::new(frame, at),
                prev_position: Some(WorldPos::new(frame, was)),
                rotation_q30: rotation.map(|rotation| rotation.0),
                prev_rotation_q30: rotation.map(|rotation| rotation.1),
                shape: Some(shape),
                flags,
            });
        }
        for zone in world.zones() {
            for wall in zone.statics() {
                let aabb = wall.aabb();
                let centre = aabb.center();
                let half = [aabb.half(0), aabb.half(1), aabb.half(2)];
                let shape = match wall.shape() {
                    Shape::Box => ShapeSpec::Box { half_mm: half },
                    Shape::Capsule(capsule) => ShapeSpec::Capsule {
                        radius_mm: capsule.radius_mm,
                        half_height_mm: capsule.half_height_mm,
                    },
                };
                let flags = match wall.shape() {
                    Shape::Box => shape_hint::with_box(0, half),
                    Shape::Capsule(capsule) => shape_hint::with_capsule(
                        0,
                        u32::try_from(capsule.radius_mm).unwrap_or(u32::MAX),
                        u32::try_from(capsule.half_height_mm).unwrap_or(u32::MAX),
                    ),
                };
                let previous = world.static_prev_aabb(wall.id());
                let static_asset = world.static_asset(wall.id()).unwrap_or(0);
                instances.push(InstanceSpec {
                    id: static_instance_id(zone.id(), wall.id()),
                    // A static's package asset wins; 0 means the frame default.
                    asset: if static_asset == 0 {
                        asset
                    } else {
                        static_asset
                    },
                    position: WorldPos::new(frame, Vec3Mm::new(centre[0], centre[1], centre[2])),
                    // Moving platforms keep the previous tick's box, so a frame
                    // between ticks can interpolate them like a body. A hand
                    // move has no entry and stays a cut.
                    prev_position: previous.map(|previous| {
                        let centre = previous.center();
                        WorldPos::new(frame, Vec3Mm::new(centre[0], centre[1], centre[2]))
                    }),
                    rotation_q30: None,
                    prev_rotation_q30: None,
                    shape: Some(shape),
                    flags,
                });
            }
        }
        if let Some(&scene_id) = self.scene_ids.get(self.active_scene) {
            if let Some(layer) = self.cloth.get(&scene_id) {
                instances.extend(crate::runtime_cloth::cloth_render_instances(
                    layer, asset, frame,
                ));
            }
        }
        instances
    }

    /// One frame whose input comes from `input` instead of the backend.
    ///
    /// This is the other half of the presentation boundary: a replay, a network
    /// feed or a test can drive the loop without pretending to be a renderer.
    /// The backend is still used for submission, but its `drain_input` and
    /// `latest_pointer` are not consulted for this frame.
    ///
    /// A frame that does not tick (`Paused`, `Boot`, `Shutdown`) drops the input
    /// instead of queueing it: nothing may leak across a pause and come out on
    /// resume.
    pub fn frame_with_input<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        input: InputFrame,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        self.supply(input);
        self.frame_with(backend, instances, clear_rgba, simulate)
    }

    /// [`Runtime::frame_with_input`] with an explicit frame delta.
    pub fn frame_with_input_dt<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        input: InputFrame,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        dt_ns: u64,
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        self.supply(input);
        self.frame_with_dt(backend, instances, clear_rgba, dt_ns, simulate)
    }

    /// Push a frame's input through a source, then run the frame.
    ///
    /// `now_ns` is the loop's own clock axis (see [`Runtime::host_ns_now`]); a
    /// source that keeps its own timestamps filters against it.
    pub fn frame_with_source<B: ViewBackend, I: InputSource, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        input: &mut I,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        let now = self.host_ns_now();
        let frame = input.poll(now);
        self.frame_with_input(backend, frame, instances, clear_rgba, simulate)
    }

    pub(super) fn supply(&mut self, input: InputFrame) {
        if self.state.state().ticks() {
            self.supplied = Some(input);
        }
        // Not ticking: the input is dropped on purpose (see frame_with_input).
    }

    /// Late-latched pointer: the frame's own sample if it carried one, else the
    /// backend's freshest.
    pub(super) fn poll_pointer<B: ViewBackend>(&mut self, backend: &B) -> CameraPoll {
        if let Some(sample) = self.supplied_pointer.take() {
            let applied = self.drive.apply(sample);
            return CameraPoll {
                pose: self.drive.pose(),
                sample: applied.then_some(sample),
            };
        }
        self.adapter.poll_camera(backend, &mut self.drive)
    }
}
