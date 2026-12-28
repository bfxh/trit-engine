//! `Runtime`: state accessors, world advance, timers, events and tick finish.

use super::*;

impl Runtime {
    /// What the game is doing right now.
    pub fn state(&self) -> GameState {
        self.state.state()
    }

    /// Move the game to `next`, or report the transition the table refused.
    ///
    /// The render switch follows the state: entering [`GameState::Headless`]
    /// turns [`Runtime::frame_with`] into a logic-only frame, leaving it turns the
    /// frame back on. [`Runtime::set_render_enabled`] still exists for toggles
    /// *inside* `Running` (the M1.54 key binding); this is the layer above it.
    pub fn set_state(&mut self, next: GameState) -> Result<GameState, TransitionError> {
        let from = self.state.state();
        let now = self.state.try_transition(next)?;
        self.render_enabled = now.presents();
        self.last_frame_ns = None;
        if !now.ticks() {
            self.reset_input();
            self.accumulator_ns = 0;
        }
        self.notify(RuntimeEvent::StateChanged { from, to: now });
        Ok(now)
    }

    /// Start the loop in `start` instead of [`GameState::Running`].
    ///
    /// Uses the replay path, so a host can start a paused or headless loop
    /// directly; leaving `Shutdown` is still refused.
    pub fn with_state(mut self, start: GameState) -> Self {
        if self.state.replay_to(start).is_ok() {
            self.render_enabled = start.presents();
        }
        self
    }

    /// Frames drawn so far.
    pub fn rendered_frames(&self) -> u64 {
        self.rendered_frames
    }

    /// Frames that ran logic only since construction.
    pub fn skipped_frames(&self) -> u64 {
        self.skipped_frames
    }

    /// One tick: drain input, run the fixed-step accumulator, move the render
    /// camera. Everything a frame does before it would touch a renderer.
    ///
    /// Returns the state the render path needs, so both paths run exactly the
    /// same tick code and cannot drift apart.
    pub(super) fn advance_world<B: ViewBackend, S: FnMut(&mut WorldPos, Step<'_>)>(
        &mut self,
        backend: &mut B,
        dt_ns: u64,
        simulate: &mut S,
    ) -> Result<TickState, RuntimeError> {
        // Discrete input is drained once per frame and handed to the first step:        // it is part of the tick, so its cost belongs to `sim`, and a key press
        // must not be replayed by every step of a multi-step frame.
        // Input can only be *applied* by a step, and above the step rate many
        // frames run none. Queue instead of dropping: a key press pulled off the
        // backend on a 0-step frame would otherwise vanish.
        let drained = match self.supplied.take() {
            Some(frame) => {
                self.supplied_pointer = frame.pointer;
                self.held = frame.held;
                self.held.sort_unstable();
                self.held.dedup();
                frame.events
            }
            None => {
                self.held.clear();
                self.adapter.drain_input(backend)
            }
        };
        if !drained.is_empty() {
            self.pending_events.extend(drained);
            if self.pending_events.len() > MAX_PENDING_EVENTS {
                let excess = self.pending_events.len() - MAX_PENDING_EVENTS;
                self.pending_events.drain(..excess);
                self.dropped_events = self.dropped_events.saturating_add(excess as u64);
            }
        }
        let mut steps = 0u32;
        let mut cloth_error: Option<String> = None;
        // Position before the last step this frame runs: the previous end of the
        // render interpolation. Frames that run no step keep the old one.
        let mut prev_camera = self.prev_camera;
        match self.step_ns {
            None => {
                let tick = self.next_tick;
                self.next_tick += 1;
                prev_camera = self.camera;
                simulate(
                    &mut self.camera,
                    Step {
                        tick: Tick(tick),
                        dt_ns,
                        events: &self.pending_events,
                        held: &self.held,
                    },
                );
                self.step_non_owned_cloth(dt_ns, &mut cloth_error);
                self.finish_tick(Tick(tick));
                steps = 1;
            }
            Some(step_ns) => {
                self.accumulator_ns = self.accumulator_ns.saturating_add(dt_ns);
                while self.accumulator_ns >= step_ns && steps < self.max_steps {
                    self.accumulator_ns -= step_ns;
                    let tick = self.next_tick;
                    self.next_tick += 1;
                    prev_camera = self.camera;
                    simulate(
                        &mut self.camera,
                        Step {
                            tick: Tick(tick),
                            dt_ns: step_ns,
                            events: if steps == 0 {
                                &self.pending_events
                            } else {
                                &[]
                            },
                            held: &self.held,
                        },
                    );
                    self.step_non_owned_cloth(step_ns, &mut cloth_error);
                    self.finish_tick(Tick(tick));
                    steps += 1;
                }
                if self.accumulator_ns >= step_ns {
                    // Spiral guard: drop the backlog rather than run it later.
                    let dropped = self.accumulator_ns / step_ns;
                    self.dropped_steps = self.dropped_steps.saturating_add(dropped);
                    self.accumulator_ns %= step_ns;
                }
            }
        }
        if steps > 0 {
            self.prev_camera = prev_camera;
            self.pending_events.clear();
        }

        if let Some(error) = cloth_error {
            return Err(RuntimeError::Cloth(error));
        }
        let alpha = self.alpha();
        Ok(TickState {
            steps,
            alpha,
            render_camera: self.render_camera(alpha),
            snapshot_tick: Tick(self.next_tick.saturating_sub(1)),
        })
    }

    /// Steps attached cloth layers in non-owned frame paths.
    ///
    /// Owned frames take `self.cloth` out before calling `advance_world` and
    /// advance layers with `WorldSet::tick` themselves, so this is a no-op for
    /// them. Non-owned frames leave the layers in place and advance them once
    /// per executed fixed step here.
    fn step_non_owned_cloth(&mut self, dt_ns: u64, cloth_error: &mut Option<String>) {
        if cloth_error.is_some() || self.cloth.is_empty() {
            return;
        }
        if let Err(error) =
            Self::step_cloth_layers(&mut self.cloth, &mut self.scenes, &self.scene_ids, dt_ns)
        {
            *cloth_error = Some(error.to_string());
        }
    }

    /// Schedule a one-shot or repeating timer in completed simulation ticks.
    pub fn schedule_timer(
        &mut self,
        delay_ticks: u64,
        repeat_ticks: Option<u64>,
    ) -> Result<TimerId, TimerError> {
        self.timers.schedule(delay_ticks, repeat_ticks)
    }

    /// Cancel a timer; already queued firing notifications remain observable.
    pub fn cancel_timer(&mut self, id: TimerId) -> bool {
        self.timers.cancel(id)
    }

    /// Whether a timer is still scheduled.
    pub fn timer_pending(&self, id: TimerId) -> bool {
        self.timers.contains(id)
    }

    /// Number of scheduled timers.
    pub fn timer_count(&self) -> usize {
        self.timers.len()
    }

    /// Consume lifecycle and timer notifications in occurrence order.
    pub fn drain_events(&mut self) -> impl Iterator<Item = RuntimeEvent> + '_ {
        self.notifications.drain(..)
    }

    /// Notifications dropped because the consumer did not drain the bounded queue.
    pub fn dropped_notifications(&self) -> u64 {
        self.dropped_notifications
    }

    pub(super) fn notify(&mut self, event: RuntimeEvent) {
        if self.notifications.len() == MAX_RUNTIME_EVENTS {
            self.notifications.pop_front();
            self.dropped_notifications = self.dropped_notifications.saturating_add(1);
        }
        self.notifications.push_back(event);
    }

    pub(super) fn finish_tick(&mut self, tick: Tick) {
        for id in self.timers.advance() {
            self.notify(RuntimeEvent::TimerFired { id, tick });
        }
    }

    /// Clear sampled and queued input after device focus is lost.
    pub fn reset_input(&mut self) {
        self.pending_events.clear();
        self.supplied = None;
        self.supplied_pointer = None;
        self.held.clear();
    }
}
