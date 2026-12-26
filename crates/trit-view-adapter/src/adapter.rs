//! `ViewAdapter` and `CameraPoll`.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Engine-side adapter. It owns the kernel frame graph and turns authoritative
/// positions into camera-relative `InstanceView`s.
#[derive(Debug)]
pub struct ViewAdapter {
    pub(super) graph: FrameGraph,
    pub(super) next_view_frame_id: u64,
}

impl ViewAdapter {
    pub fn new(graph: FrameGraph) -> Self {
        Self {
            graph,
            next_view_frame_id: 0,
        }
    }

    pub fn graph(&self) -> &FrameGraph {
        &self.graph
    }

    pub fn build_snapshot(
        &self,
        tick: Tick,
        camera: WorldPos,
        pose: CameraPose,
        instances: &[InstanceSpec],
    ) -> Result<ViewSnapshot, AdapterError> {
        if !pose.is_valid() {
            return Err(AdapterError::InvalidPose(pose));
        }
        let mut views = Vec::with_capacity(instances.len());
        for spec in instances {
            let transform_m = self.graph.render_relative(camera, spec.position)?;
            let prev_transform_m = match spec.prev_position {
                Some(previous) => Some(self.graph.render_relative(camera, previous)?),
                None => None,
            };
            let shape = match spec.shape {
                Some(shape) if shape.is_valid() => Some(shape.to_view()),
                Some(shape) => return Err(AdapterError::InvalidShape(shape)),
                None => None,
            };
            let rotation = spec.rotation_q30.map(q30_to_view).transpose()?;
            let prev_rotation = spec.prev_rotation_q30.map(q30_to_view).transpose()?;
            views.push(InstanceView {
                id: EntityId::new(spec.id),
                asset: AssetId::new(spec.asset),
                transform_m,
                prev_transform_m,
                rotation,
                prev_rotation,
                shape,
                flags: spec.flags,
            });
        }

        let view_frame = lssmj_view::FrameId::new(camera.frame.get());
        Ok(ViewSnapshot {
            tick: tick.0,
            frame_id: view_frame,
            camera: CameraState {
                frame: view_frame,
                yaw_deg: pose.yaw_deg,
                pitch_deg: pose.pitch_deg,
                fov_y_deg: pose.fov_y_deg,
                near_m: pose.near_m,
                far_m: pose.far_m,
            },
            instances: views,
        })
    }

    /// Replaces camera rotation and lens right before submission.
    ///
    /// Rotation-only is deliberate: `InstanceView::transform_m` is camera
    /// *position* relative, so moving the camera would invalidate every entry
    /// and needs a rebuild. Rotation and lens are pure view state, so they can
    /// be latched after command recording without touching the instance list.
    ///
    /// Returns whether anything changed.
    pub fn latch_camera_rotation(
        frame: &mut SceneFrame,
        pose: CameraPose,
    ) -> Result<bool, AdapterError> {
        if !pose.is_valid() {
            return Err(AdapterError::InvalidPose(pose));
        }
        let camera = &mut frame.snapshot.camera;
        let changed = camera.yaw_deg != pose.yaw_deg
            || camera.pitch_deg != pose.pitch_deg
            || camera.fov_y_deg != pose.fov_y_deg
            || camera.near_m != pose.near_m
            || camera.far_m != pose.far_m;
        if changed {
            camera.yaw_deg = pose.yaw_deg;
            camera.pitch_deg = pose.pitch_deg;
            camera.fov_y_deg = pose.fov_y_deg;
            camera.near_m = pose.near_m;
            camera.far_m = pose.far_m;
            frame.validate()?;
        }
        Ok(changed)
    }

    pub fn build_frame(
        &mut self,
        snapshot: ViewSnapshot,
        alpha: f32,
        clear_rgba: [f32; 4],
        ui: Vec<UiItem>,
    ) -> Result<SceneFrame, AdapterError> {
        if !alpha.is_finite() || !(0.0..=1.0).contains(&alpha) {
            return Err(AdapterError::View(ViewError::InvalidAlpha(alpha)));
        }
        let frame_id = self.next_view_frame_id;
        self.next_view_frame_id = self
            .next_view_frame_id
            .checked_add(1)
            .ok_or(AdapterError::FrameIdExhausted)?;
        let frame = SceneFrame {
            frame_id,
            snapshot,
            alpha,
            clear_rgba,
            ui,
        };
        frame.validate()?;
        Ok(frame)
    }

    pub fn submit<B: ViewBackend>(
        &self,
        backend: &mut B,
        frame: &SceneFrame,
    ) -> Result<FrameOutput, AdapterError> {
        backend.submit(frame).map_err(AdapterError::View)
    }

    /// Takes the input batch LSSMJ routed for the next tick. The engine turns
    /// these raw `InputEvent`s into commands; the adapter does not interpret UI
    /// semantics or mutate world state.
    pub fn drain_input<B: ViewBackend>(&self, backend: &mut B) -> Vec<InputEvent> {
        backend.drain_input()
    }

    /// Reads the backend's freshest pointer sample and advances `drive`.
    ///
    /// Call after the world tick and immediately before
    /// [`ViewAdapter::latch_camera_rotation`]; waiting for `drain_input` instead
    /// would cost up to a full tick of camera latency.
    ///
    /// [`CameraPoll::sample`] is the sample this frame actually consumed. Pass
    /// its `sample_ns` to `FrameClock::mark_sample(Marker::Input, ..)` before the
    /// remaining markers: the sample carries the timestamp, the loop must not
    /// re-stamp it with "when I noticed it", or `input age` reads zero forever.
    pub fn poll_camera<B: ViewBackend>(&self, backend: &B, drive: &mut CameraDrive) -> CameraPoll {
        let sample = backend
            .latest_pointer()
            .filter(|sample| drive.apply(*sample));
        CameraPoll {
            pose: drive.pose(),
            sample,
        }
    }
}

/// Outcome of one [`ViewAdapter::poll_camera`] call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraPoll {
    /// Pose after consuming whatever the backend had.
    pub pose: CameraPose,
    /// The sample this poll consumed, or `None` when nothing new arrived
    /// (no sample, a replayed `sample_ns`, or a non-finite delta).
    pub sample: Option<PointerSample>,
}
