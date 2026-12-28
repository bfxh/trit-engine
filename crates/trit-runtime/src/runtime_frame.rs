//! `Runtime`: frame stepping entry points.

use super::*;

impl Runtime {
    /// Runs one frame.
    ///
    /// `instances` is the visible set for this tick, in world space; the adapter
    /// makes them camera-relative. The loop marks `sim start/end` around the
    /// snapshot build, samples the pointer *after* the tick, then builds and
    /// latches the frame before submitting it.
    pub fn run_frame<B: ViewBackend>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
    ) -> Result<FrameOutcome, RuntimeError> {
        self.run_frame_with(backend, instances, clear_rgba, |_, _| {})
    }

    /// One frame with the game's own tick run inside it.
    ///
    /// # Pointer contract
    ///
    /// `backend.latest_pointer()` must return the newest sample the loop has not
    /// consumed yet, and its `dx_px`/`dy_px` are applied in full. A device that
    /// reports faster than the frame rate (1 kHz mice on a 120 Hz loop) therefore
    /// has to coalesce: sum the deltas of every report since the last frame and
    /// keep the newest timestamp. Handing over only the last report's delta
    /// silently drops the rest of the motion. [`coalesce_pointer`] does the fold;
    /// the timestamp stays the newest because that is when the summed motion was
    /// complete.
    ///
    /// `simulate` is called between `sim start` and `sim end`, before the
    /// snapshot is built, and owns the camera position for the duration: moving
    /// the player, physics, scripted camera motion, animation-driven offsets all
    /// belong there. Doing that work *after* `run_frame` returns would put it
    /// outside the `sim` stage and, worse, after the snapshot was taken, so the
    /// frame would render last tick's camera.
    pub fn run_frame_with<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        simulate: S,
    ) -> Result<FrameOutcome, RuntimeError> {
        let dt_ns = self.take_frame_dt();
        self.run_frame_with_dt(backend, instances, clear_rgba, dt_ns, simulate)
    }

    /// One frame with an explicit frame delta.
    ///
    /// Use this when the game already owns its time source (a replay, a
    /// deterministic test, a server tick); `run_frame_with` measures the delta on
    /// the loop's own clock instead. The delta only decides how many fixed steps
    /// this frame owes; it never changes the step length.
    pub fn run_frame_with_dt<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        dt_ns: u64,
        mut simulate: S,
    ) -> Result<FrameOutcome, RuntimeError> {
        if !self.state.state().ticks() {
            return Err(RuntimeError::State(self.state.state()));
        }
        let frame_id = self.next_frame;
        self.next_frame += 1;
        self.clock.frame(frame_id);

        self.clock.mark(Marker::SimStart);
        let tick = self.advance_world(backend, dt_ns, &mut simulate)?;
        let snapshot = self.adapter.build_snapshot(
            tick.snapshot_tick,
            tick.render_camera,
            self.last_pose,
            instances,
        )?;
        self.clock.mark(Marker::SimEnd);

        // Late latch: the freshest sample is read after the tick and only then
        // latched into the frame. Mark the sample with its own timestamp.
        let poll = self.poll_pointer(backend);
        if let Some(sample) = poll.sample {
            // The sample keeps its own timestamp, but a sub-100 us overshoot from
            // clock skew between the device axis and the loop axis is clamped to
            // "now" (see `MAX_SAMPLE_SKEW_NS`).
            let now = self.clock.host_ns_now();
            let stamp = if sample.sample_ns > now && sample.sample_ns - now <= MAX_SAMPLE_SKEW_NS {
                now
            } else {
                sample.sample_ns
            };
            self.clock.mark_sample(Marker::Input, stamp);
        }

        self.clock.mark(Marker::SubmitStart);
        // In fixed-step mode the accumulator fraction is the interpolation alpha;
        // anything else would render a state the world never had.
        let interpolation = if self.step_ns.is_some() {
            tick.alpha
        } else {
            self.interpolation_alpha
        };
        let mut frame =
            self.adapter
                .build_frame(snapshot, interpolation, clear_rgba, Vec::new())?;
        paste_pose(&mut frame, poll.pose)?;
        self.clock.mark(Marker::SubmitEnd);

        self.clock.mark(Marker::PresentStart);
        let output = self.adapter.submit(backend, &frame)?;
        self.clock.mark(Marker::PresentEnd);

        let trace = self.clock.finish()?;
        self.ring.push(trace);
        self.last_pose = poll.pose;
        self.rendered_frames = self.rendered_frames.saturating_add(1);

        Ok(FrameOutcome {
            output,
            pose: poll.pose,
            sample: poll.sample,
            trace,
            steps: tick.steps,
            alpha: tick.alpha,
            render_camera: tick.render_camera,
        })
    }

    /// One frame of logic only: same ticks, same input, same camera — no
    /// snapshot, no frame, no trace, and the backend is never asked to draw.
    ///
    /// This is what [`Runtime::frame_with`] runs when rendering is off. Written
    /// out separately for a server or a test loop that has no renderer at all:
    /// `instances` and `clear_rgba` are not even arguments here. Attached cloth
    /// layers step once per executed fixed step and solver failures surface as
    /// [`RuntimeError::Cloth`].
    pub fn advance_with<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        simulate: S,
    ) -> Result<LogicOutcome, RuntimeError> {
        let dt_ns = self.take_frame_dt();
        self.advance_with_dt(backend, dt_ns, simulate)
    }

    /// [`Runtime::advance_with`] with an explicit frame delta, for replays and
    /// deterministic tests.
    pub fn advance_with_dt<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        dt_ns: u64,
        mut simulate: S,
    ) -> Result<LogicOutcome, RuntimeError> {
        let frame_id = self.next_frame;
        self.next_frame += 1;
        let tick = self.advance_world(backend, dt_ns, &mut simulate)?;
        // Still late-latch: with rendering off the camera must keep following the
        // mouse, or the first frame after re-enabling would jump by every pixel
        // the player moved in between.
        let poll = self.poll_pointer(backend);
        self.last_pose = poll.pose;
        self.skipped_frames = self.skipped_frames.saturating_add(1);

        Ok(LogicOutcome {
            frame_id,
            tick: tick.snapshot_tick,
            steps: tick.steps,
            alpha: tick.alpha,
            pose: poll.pose,
            render_camera: tick.render_camera,
        })
    }

    /// The frame entry a game loop should call: renders when rendering is on and
    /// runs logic only when it is off, without changing anything else about the
    /// frame (same tick rate, same input, same pacing).
    ///
    /// `None` means the frame was not drawn; `Some` is the frame as usual.
    pub fn frame_with<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        match self.idle_frame() {
            Ok(true) => return Ok(None),
            Ok(false) => {}
            Err(state) => return Err(RuntimeError::State(state)),
        }
        if self.render_enabled {
            Ok(Some(self.run_frame_with(
                backend, instances, clear_rgba, simulate,
            )?))
        } else {
            self.advance_with(backend, simulate)?;
            Ok(None)
        }
    }

    /// [`Runtime::frame_with`] with an explicit frame delta.
    pub fn frame_with_dt<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        instances: &[InstanceSpec],
        clear_rgba: [f32; 4],
        dt_ns: u64,
        simulate: S,
    ) -> Result<Option<FrameOutcome>, RuntimeError> {
        match self.idle_frame() {
            Ok(true) => return Ok(None),
            Ok(false) => {}
            Err(state) => return Err(RuntimeError::State(state)),
        }
        if self.render_enabled {
            Ok(Some(self.run_frame_with_dt(
                backend, instances, clear_rgba, dt_ns, simulate,
            )?))
        } else {
            self.advance_with_dt(backend, dt_ns, simulate)?;
            Ok(None)
        }
    }

    /// Refuse to run a frame if the loop is over, or note a frame that legally
    /// does nothing.
    ///
    /// `Ok(true)` means "this frame was consumed without ticking" (boot, paused);
    /// `Ok(false)` means the frame may run; `Err` means the loop is shut down.
    pub(super) fn idle_frame(&mut self) -> Result<bool, GameState> {
        let state = self.state.state();
        if state.is_terminal() {
            return Err(state);
        }
        if state.ticks() {
            return Ok(false);
        }
        // No tick, no present, no trace — but the frame id still moves, so ids
        // stay unique across a pause and a trace gap always means "not drawn".
        self.next_frame += 1;
        self.skipped_frames = self.skipped_frames.saturating_add(1);
        Ok(true)
    }
}
