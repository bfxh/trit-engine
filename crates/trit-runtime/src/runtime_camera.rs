//! `Runtime`: rendering toggle, world handle and camera follow setup.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

impl Runtime {
    /// Turn rendering on or off for [`Runtime::frame_with`]. Returns whether the
    /// state changed, so a key toggle can decide to log only on a press.
    ///
    /// Cheap enough to call every frame: it flips one bool and nothing waits for
    /// the frame in flight. Ticks, input, pacing and the pointer latch keep
    /// running; only the snapshot/frame/submit path is skipped, so `report()` and
    /// `traces()` see no frame at all for the skipped ones.
    pub fn set_render_enabled(&mut self, enabled: bool) -> bool {
        let changed = self.render_enabled != enabled;
        self.render_enabled = enabled;
        changed
    }

    /// Whether [`Runtime::frame_with`] is currently drawing.
    pub fn render_enabled(&self) -> bool {
        self.render_enabled
    }

    /// Start with rendering off, for headless or benchmark runs.
    pub fn with_rendering(mut self, enabled: bool) -> Self {
        self.render_enabled = enabled;
        self
    }

    /// Give the loop a single world to own (scene 0).
    ///
    /// With a world the loop ticks it once per fixed step and builds the frame's
    /// instances from its bodies, so the caller no longer passes a body list. The
    /// instance pair handed to the renderer is `(prev_center, center)` from before
    /// this frame's steps: one frame of latency, which is exactly the pair the
    /// interpolating renderer wants.
    pub fn with_world(self, world: World) -> Self {
        let mut scenes = WorldSet::new();
        scenes.add(world);
        self.with_scenes(scenes)
    }

    /// Follow a body with the camera after every owned-world tick.
    ///
    /// The loop looks the body up in the scene, keeps the frame of the current
    /// camera, and puts the eye at `body.center + eye_mm - body.half_y`. If the
    /// scene or body disappears the camera simply stays where it was; the next
    /// `after_tick` callback can still override it.
    pub fn with_camera_follow(mut self, follow: CameraFollow) -> Self {
        self.camera_follow = Some(follow);
        self
    }

    /// Replace or clear the built-in camera follow.
    pub fn set_camera_follow(&mut self, follow: Option<CameraFollow>) {
        self.camera_follow = follow;
    }

    /// The built-in follow, if one is set.
    pub fn camera_follow(&self) -> Option<CameraFollow> {
        self.camera_follow
    }
}
