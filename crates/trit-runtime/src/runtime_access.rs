//! `Runtime`: report, trace, camera and counter accessors.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

impl Runtime {
    /// Report over the frames kept in the ring.
    pub fn report(&self) -> LatencyReport {
        self.ring.report()
    }

    /// The ring itself, for callers that want to render CSV or their own table.
    pub fn traces(&self) -> &TraceRing {
        &self.ring
    }

    /// Camera position the last frame rendered from.
    pub fn camera(&self) -> WorldPos {
        self.camera
    }

    /// The camera drive, for debug overlays that want aim *and* shown pose.
    pub fn drive(&self) -> &CameraDrive {
        &self.drive
    }

    /// Host-axis "now" on the loop's clock.
    ///
    /// Devices that stamp their own samples should read this instead of calling
    /// `Instant::now()` themselves: it is the same axis the trace uses, so a
    /// sample stamped here shows its real age in `input age` / latch age.
    pub fn host_ns_now(&self) -> u64 {
        self.clock.host_ns_now()
    }

    /// Policy this loop runs under.
    pub fn policy(&self) -> PresentPolicy {
        self.policy
    }

    /// Camera position the snapshot is built from: the last step position moved
    /// toward the current one by `alpha`.
    ///
    /// Frames without a step, a disabled interpolation, variable-step mode, or a
    /// frame change between the two positions all fall back to the current
    /// camera — interpolation across a rebase would be meaningless.
    pub(super) fn render_camera(&self, alpha: f32) -> WorldPos {
        if !self.position_interpolation || self.step_ns.is_none() {
            return self.camera;
        }
        if self.camera_extrapolation {
            return extrapolate_world_pos(self.prev_camera, self.camera, alpha);
        }
        lerp_world_pos(self.prev_camera, self.camera, alpha)
    }

    /// Fraction of a step left in the accumulator: the alpha to interpolate
    /// between the last two simulation states. Zero in variable-step mode.
    pub fn alpha(&self) -> f32 {
        match self.step_ns {
            Some(step_ns) if step_ns > 0 => self.accumulator_ns as f32 / step_ns as f32,
            _ => 0.0,
        }
    }

    /// Step length in nanoseconds, or `None` when the loop runs one variable step
    /// per frame.
    pub fn step_ns(&self) -> Option<u64> {
        self.step_ns
    }

    /// Steps thrown away by the spiral guard since construction.
    pub fn dropped_steps(&self) -> u64 {
        self.dropped_steps
    }

    /// Discrete input dropped by the [`MAX_PENDING_EVENTS`] cap.
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    /// Input waiting for the next step, drained but not applied yet.
    pub fn pending_events(&self) -> usize {
        self.pending_events.len()
    }

    /// Keys held by the most recent consumed input frame.
    pub fn held_keys(&self) -> &[u32] {
        &self.held
    }

    /// Steps run so far (equals frames in variable-step mode).
    pub fn tick_count(&self) -> u64 {
        self.next_tick
    }

    /// Frame delta measured on the loop's clock since the previous frame.
    pub(super) fn take_frame_dt(&mut self) -> u64 {
        let now = self.clock.host_ns_now();
        let last = self.last_frame_ns.replace(now);
        match last {
            Some(last) if now > last => now - last,
            _ => self.step_ns.unwrap_or(0),
        }
    }
}
