//! `SceneServerService`: poll loop, tick driving, worker reaping and event draining.
//!
//! Split out of `scene_server.rs` in round 107; same code, own module.

use super::*;

impl SceneServerService {
    /// Event-driven pump with a wait budget.
    ///
    /// Processes all queued connection/accept events (including input
    /// handling and acks), performs every scheduled tick that is due
    /// (`Instant::now() >= next_tick`) with its snapshot broadcast and lease
    /// expiry, and returns as soon as any event was handled or any tick ran.
    /// If there is nothing to do it waits up to `timeout` for an event or for
    /// the next scheduled tick, whichever comes first (`timeout == 0` returns
    /// immediately after processing whatever is already queued and due).
    ///
    /// Runtime step failures, replication failures and per-connection
    /// failures are recorded in the returned report and the statistics; they
    /// do not abort the loop. Returns [`SceneNetError::Closed`] after
    /// shutdown.
    pub fn poll(&mut self, timeout: Duration) -> Result<SceneServiceReport, SceneNetError> {
        if self.closed {
            return Err(SceneNetError::Closed);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| SceneNetError::Config("poll timeout is too large".to_owned()))?;
        let mut report = SceneServiceReport::default();
        self.poll_inner(deadline, &mut report);
        self.collect_udp_report(&mut report);
        self.stats.record(&report);
        Ok(report)
    }

    /// Non-blocking event pump followed by exactly one runtime step.
    ///
    /// Drains every queued event (accepts, disconnects, joins, inputs, acks,
    /// request-full, leaves), performs one `SceneRuntime::step`, expires due
    /// leases, builds the replication snapshot, broadcasts per-client full or
    /// delta snapshots and re-anchors the poll schedule to `now +
    /// tick_interval_ns`. Returns the report of this call (`ticks == 1` on a
    /// successful runtime step, `tick_failures == 1` when the step failed).
    pub fn step_once(&mut self) -> Result<SceneServiceReport, SceneNetError> {
        if self.closed {
            return Err(SceneNetError::Closed);
        }
        let mut report = SceneServiceReport::default();
        self.reap_workers();
        self.poll_udp(&mut report);
        self.drain_events(&mut report);
        self.do_tick(&mut report);
        self.poll_udp(&mut report);
        self.next_tick = Instant::now()
            .checked_add(Duration::from_nanos(self.config.tick_interval_ns))
            .ok_or_else(|| SceneNetError::Config("tick_interval_ns is too large".to_owned()))?;
        self.collect_udp_report(&mut report);
        self.stats.record(&report);
        Ok(report)
    }

    /// Blocking service loop: calls [`SceneServerService::poll`] in short
    /// slices until `shutdown` becomes `true`, then shuts the service down and
    /// returns the cumulative statistics.
    ///
    /// The poll slice is `min(tick_interval, 10 ms)` (at least 1 ms), which
    /// bounds how long a shutdown flag takes to be noticed.
    pub fn run(&mut self, shutdown: &AtomicBool) -> Result<SceneServiceStats, SceneNetError> {
        if self.closed {
            return Err(SceneNetError::Closed);
        }
        let interval = Duration::from_nanos(self.config.tick_interval_ns);
        let slice = interval
            .min(Duration::from_millis(10))
            .max(Duration::from_millis(1));
        while !shutdown.load(Ordering::Relaxed) {
            self.poll(slice)?;
        }
        self.shutdown()?;
        Ok(self.stats)
    }

    /// Closes every tracked connection using the normal disconnect policy:
    /// joined sessions enter the lease (`lease_ticks > 0`) or leave
    /// immediately (`lease_ticks == 0`). Returns the number of connections
    /// closed. Sessions and leases that remain are removed by
    /// [`SceneServerService::shutdown`].
    pub fn disconnect_all(&mut self) -> Result<usize, SceneNetError> {
        if self.closed {
            return Err(SceneNetError::Closed);
        }
        self.reap_workers();
        let mut report = SceneServiceReport::default();
        let ids: Vec<SceneConnId> = self.connections.keys().copied().collect();
        let count = ids.len();
        for conn_id in ids {
            self.drop_connection(conn_id, &mut report);
        }
        self.poll_udp(&mut report);
        self.collect_udp_report(&mut report);
        self.stats.record(&report);
        Ok(count)
    }

    /// Stops the service: wakes and joins the accept thread, closes every
    /// connection, joins all workers, clears every session, lease and
    /// identity binding and marks the service closed. The runtime keeps its
    /// scene state. Idempotent; returns the cumulative statistics.
    ///
    /// Blocking is bounded by the secure layer's `io_timeout` (workers finish
    /// their current read) and `handshake_timeout` (a handshake in progress on
    /// the accept thread).
    pub fn shutdown(&mut self) -> Result<SceneServiceStats, SceneNetError> {
        if self.closed {
            return Ok(self.stats);
        }
        self.closed = true;
        self.accept_stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept thread with one dummy loopback connection
        // that is closed immediately, so its handshake fails fast.
        if let Ok(addr) = self.secure.local_addr() {
            let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
        }
        for (_, connection) in std::mem::take(&mut self.connections) {
            connection.close.store(true, Ordering::SeqCst);
            let _ = connection.commands.try_send(SceneConnCommand::Close);
        }
        // Replace and drop the event receiver: workers blocked on a full event
        // queue fail fast instead of waiting for space that is never freed.
        let (placeholder_tx, placeholder_rx) = mpsc::sync_channel(1);
        drop(std::mem::replace(&mut self.events_rx, placeholder_rx));
        drop(placeholder_tx);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        while let Ok((conn_id, handle)) = self.worker_handles_rx.try_recv() {
            self.pending_handles.insert(conn_id, handle);
        }
        for (_, handle) in std::mem::take(&mut self.pending_handles) {
            let _ = handle.join();
        }
        self.sessions.clear();
        self.identity_index.clear();
        self.leases.clear();
        self.aoi_state = AoiState::default();
        self.client_histories.clear();
        self.latest_client_snapshots.clear();
        self.bandwidth_state = BandwidthState::default();
        self.pending_inputs.clear();
        let mut report = SceneServiceReport::default();
        self.collect_udp_report(&mut report);
        self.stats.record(&report);
        Ok(self.stats)
    }

    /// Internal poll driver.
    pub(super) fn poll_inner(&mut self, deadline: Instant, report: &mut SceneServiceReport) {
        self.reap_workers();
        loop {
            let mut progressed = self.poll_udp(report);
            if self.drain_events(report) {
                progressed = true;
            }
            if self.run_due_ticks(report) {
                progressed = true;
            }
            if progressed {
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                return;
            }
            let mut wait = deadline.saturating_duration_since(now);
            if let Some(until_tick) = self.next_tick.checked_duration_since(now) {
                if until_tick < wait {
                    wait = until_tick;
                }
            }
            if self.udp.is_some() {
                wait = wait.min(Duration::from_millis(2));
            }
            if wait.is_zero() {
                thread::yield_now();
                continue;
            }
            match self.events_rx.recv_timeout(wait) {
                Ok(event) => self.handle_event(event, report),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => thread::sleep(wait),
            }
        }
    }

    /// Joins finished workers and picks up handles delivered by the accept
    /// thread.
    pub(super) fn reap_workers(&mut self) {
        while let Ok((conn_id, handle)) = self.worker_handles_rx.try_recv() {
            self.pending_handles.insert(conn_id, handle);
        }
        let finished: Vec<SceneConnId> = self
            .pending_handles
            .iter()
            .filter(|(_, handle)| handle.is_finished())
            .map(|(conn_id, _)| *conn_id)
            .collect();
        for conn_id in finished {
            if let Some(handle) = self.pending_handles.remove(&conn_id) {
                let _ = handle.join();
            }
        }
    }

    /// Handles every event that is immediately available; returns whether any
    /// was handled.
    pub(super) fn drain_events(&mut self, report: &mut SceneServiceReport) -> bool {
        let mut any = false;
        loop {
            match self.events_rx.try_recv() {
                Ok(event) => {
                    any = true;
                    self.handle_event(event, report);
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => return any,
            }
        }
    }

    /// Performs every scheduled tick that is due; returns whether one ran.
    pub(super) fn run_due_ticks(&mut self, report: &mut SceneServiceReport) -> bool {
        let interval = Duration::from_nanos(self.config.tick_interval_ns);
        let mut done = 0u64;
        while Instant::now() >= self.next_tick {
            self.do_tick(report);
            done += 1;
            if done >= MAX_CATCH_UP_TICKS {
                if let Some(next) = Instant::now().checked_add(interval) {
                    self.next_tick = next;
                }
                break;
            }
            match self.next_tick.checked_add(interval) {
                Some(next) => self.next_tick = next,
                None => break,
            }
        }
        done > 0
    }

    /// One runtime step plus its outputs: lease expiry, replication snapshot
    /// build and per-client snapshot broadcast.
    pub(super) fn do_tick(&mut self, report: &mut SceneServiceReport) {
        if self.config.bandwidth.is_some() {
            self.bandwidth_state.refill_all();
        }
        if self.recorder.is_some() {
            if !self.do_recording_step(report) {
                return;
            }
        } else if let Err(error) = self.runtime.step() {
            report.tick_failures += 1;
            report.errors += 1;
            self.last_error = Some(format!("runtime step failed: {error}"));
            return;
        }
        report.ticks += 1;
        let tick = self.runtime.time().tick;

        // 1. Expire leases against the tick that just completed.
        let expired: Vec<SceneClientId> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.is_expired(tick))
            .map(|(client, _)| *client)
            .collect();
        for client in expired {
            self.expire_lease(client, report);
        }

        // 2. Build and remember the replication snapshot for this tick.
        let current = match self
            .config
            .replication
            .build_snapshot(self.runtime.scene(), tick)
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!(
                    "replication snapshot failed at tick {tick}: {error}"
                ));
                return;
            }
        };
        if let Err(error) = self.history.push(current.clone()) {
            report.errors += 1;
            self.last_error = Some(format!("snapshot history rejected tick {tick}: {error}"));
            return;
        }
        self.push_history_tick(tick);
        self.last_snapshot = Some(current.clone());

        // 3. One encoded snapshot or delta per online joined client.
        self.broadcast_snapshot(&current, report);
    }

    /// Mirrors the global history's retained ticks so the service can report
    /// the oldest baseline tick without touching `trit-netcode` internals.
    pub(super) fn push_history_tick(&mut self, tick: u64) {
        if let Some(position) = self.history_ticks.iter().position(|&value| value == tick) {
            self.history_ticks.remove(position);
        }
        self.history_ticks.push_back(tick);
        let capacity = self.history.capacity();
        while self.history_ticks.len() > capacity {
            self.history_ticks.pop_front();
        }
    }
}
