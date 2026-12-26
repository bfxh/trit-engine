//! `ServerService`: poll loop, tick stepping, worker reaping and event draining.
//!
//! Split out of `server.rs` in round 107; same code, own module.

use super::*;

impl ServerService {
    /// Event-driven pump with a wait budget.
    ///
    /// Processes all queued connection/accept events, performs every scheduled
    /// authority tick that is due (`Instant::now() >= next_tick`) with its
    /// `CommandAck` and `Snapshot` broadcasts and lease expiry, and returns as
    /// soon as any event was handled or any tick ran. If there is nothing to
    /// do it waits up to `timeout` for an event or for the next scheduled tick,
    /// whichever comes first (`timeout == 0` returns immediately after
    /// processing whatever is already queued and due).
    ///
    /// Errors are fatal service errors only (for example an authority tick or
    /// snapshot failure); per-connection failures are counted in the report.
    /// Returns [`NetServiceError::Closed`] after shutdown.
    pub fn poll(&mut self, timeout: Duration) -> Result<ServiceReport, NetServiceError> {
        if self.closed {
            return Err(NetServiceError::Closed);
        }
        let mut report = ServiceReport::default();
        let outcome = self.poll_inner(timeout, &mut report);
        self.stats.record(&report);
        outcome.map(|()| report)
    }

    /// Non-blocking event pump followed by exactly one authority tick.
    ///
    /// Drains every queued event, performs one `AuthoritativeServer::tick`,
    /// queues the resulting `CommandAck`s, expires due leases, broadcasts
    /// snapshots to all online clients and re-anchors the poll schedule to
    /// `now + tick_interval`. Returns the report of this call (`ticks == 1`).
    pub fn step_once(&mut self) -> Result<ServiceReport, NetServiceError> {
        if self.closed {
            return Err(NetServiceError::Closed);
        }
        let mut report = ServiceReport::default();
        let outcome = self.step_inner(&mut report);
        self.stats.record(&report);
        outcome.map(|()| report)
    }

    /// Blocking service loop: calls [`ServerService::poll`] in short slices
    /// until `shutdown` becomes `true`, then shuts the service down and
    /// returns the cumulative statistics.
    ///
    /// The poll slice is `min(tick_interval, 10 ms)` (at least 1 ms), which
    /// bounds how long a shutdown flag takes to be noticed.
    pub fn run(&mut self, shutdown: &AtomicBool) -> Result<ServiceStats, NetServiceError> {
        if self.closed {
            return Err(NetServiceError::Closed);
        }
        let slice = self
            .config
            .tick_interval
            .min(Duration::from_millis(10))
            .max(Duration::from_millis(1));
        while !shutdown.load(Ordering::Relaxed) {
            self.poll(slice)?;
        }
        self.shutdown()?;
        Ok(self.stats)
    }

    /// Close every tracked connection using the normal disconnect policy:
    /// joined sessions enter the lease (`lease_ticks > 0`) or leave
    /// immediately (`lease_ticks == 0`). Returns the number of connections
    /// closed. Sessions and leases that remain are removed by
    /// [`ServerService::shutdown`].
    pub fn disconnect_all(&mut self) -> Result<usize, NetServiceError> {
        if self.closed {
            return Err(NetServiceError::Closed);
        }
        self.reap_workers();
        let mut report = ServiceReport::default();
        let ids: Vec<ConnId> = self.connections.keys().copied().collect();
        let count = ids.len();
        for conn_id in ids {
            self.drop_connection(conn_id, &mut report);
        }
        self.stats.record(&report);
        Ok(count)
    }

    /// Stop the service: wake and join the accept thread, close every
    /// connection, join all workers, remove every remaining session (online
    /// and leased) from the authority and clear all tables. Idempotent;
    /// returns the cumulative statistics.
    ///
    /// Blocking is bounded by the secure layer's `io_timeout` (workers finish
    /// their current read) and `handshake_timeout` (a handshake in progress on
    /// the accept thread).
    pub fn shutdown(&mut self) -> Result<ServiceStats, NetServiceError> {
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
            let _ = connection.commands.try_send(ConnCommand::Close);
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
        let sessions: Vec<(ClientId, SessionToken)> = self
            .sessions
            .values()
            .map(|entry| (entry.welcome.client, entry.welcome.session))
            .collect();
        for (client, session) in sessions {
            let _ = self.authority.leave(client, session);
        }
        self.sessions.clear();
        self.identity_index.clear();
        self.leases.clear();
        Ok(self.stats)
    }

    /// Internal poll driver: fills `report`, leaves statistics accounting to
    /// the caller.
    pub(super) fn poll_inner(
        &mut self,
        timeout: Duration,
        report: &mut ServiceReport,
    ) -> Result<(), NetServiceError> {
        self.reap_workers();
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| NetServiceError::Config("poll timeout is too large".to_owned()))?;
        loop {
            let mut progressed = self.drain_events(report)?;
            if self.run_due_ticks(report)? {
                progressed = true;
            }
            if progressed {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(());
            }
            let mut wait = deadline.saturating_duration_since(now);
            if let Some(until_tick) = self.next_tick.checked_duration_since(now) {
                if until_tick < wait {
                    wait = until_tick;
                }
            }
            if wait.is_zero() {
                thread::yield_now();
                continue;
            }
            match self.events_rx.recv_timeout(wait) {
                Ok(event) => self.handle_event(event, report)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => thread::sleep(wait),
            }
        }
    }

    /// Internal step driver: fills `report`, leaves statistics accounting to
    /// the caller.
    pub(super) fn step_inner(&mut self, report: &mut ServiceReport) -> Result<(), NetServiceError> {
        self.reap_workers();
        self.drain_events(report)?;
        self.do_tick(report)?;
        self.next_tick = Instant::now()
            .checked_add(self.config.tick_interval)
            .ok_or_else(|| NetServiceError::Config("tick_interval is too large".to_owned()))?;
        Ok(())
    }

    /// Join finished workers and pick up handles delivered by the accept
    /// thread.
    pub(super) fn reap_workers(&mut self) {
        while let Ok((conn_id, handle)) = self.worker_handles_rx.try_recv() {
            self.pending_handles.insert(conn_id, handle);
        }
        let finished: Vec<ConnId> = self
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

    /// Handle every event that is immediately available; returns whether any
    /// was handled.
    pub(super) fn drain_events(
        &mut self,
        report: &mut ServiceReport,
    ) -> Result<bool, NetServiceError> {
        let mut any = false;
        loop {
            match self.events_rx.try_recv() {
                Ok(event) => {
                    any = true;
                    self.handle_event(event, report)?;
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => return Ok(any),
            }
        }
    }

    /// Perform every scheduled tick that is due; returns whether one ran.
    pub(super) fn run_due_ticks(
        &mut self,
        report: &mut ServiceReport,
    ) -> Result<bool, NetServiceError> {
        let mut done = 0u64;
        while Instant::now() >= self.next_tick {
            self.do_tick(report)?;
            done += 1;
            if done >= MAX_CATCH_UP_TICKS {
                self.next_tick = Instant::now()
                    .checked_add(self.config.tick_interval)
                    .ok_or_else(|| {
                        NetServiceError::Config("tick_interval is too large".to_owned())
                    })?;
                break;
            }
            self.next_tick = self
                .next_tick
                .checked_add(self.config.tick_interval)
                .ok_or_else(|| NetServiceError::Config("tick_interval is too large".to_owned()))?;
        }
        Ok(done > 0)
    }

    /// One authority tick plus its outputs: `CommandAck`s, lease expiry and
    /// snapshot broadcast.
    pub(super) fn do_tick(&mut self, report: &mut ServiceReport) -> Result<(), NetServiceError> {
        let tick_report = self.authority.tick()?;
        report.ticks += 1;

        // 1. CommandAck for every applied command, addressed to its session.
        for ack in tick_report.acks {
            let client = ack.client;
            let Some(conn_id) = self.sessions.get(&client).and_then(|entry| entry.online) else {
                continue;
            };
            if self.send_or_drop(conn_id, Message::CommandAck(ack), report) {
                report.command_acks += 1;
            }
        }

        // 2. Expire leases against the tick that just completed.
        let tick = self.authority.current_tick();
        let expired: Vec<ClientId> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.is_expired(tick))
            .map(|(client, _)| *client)
            .collect();
        for client in expired {
            self.leases.remove(&client);
            if let Some(entry) = self.sessions.remove(&client) {
                if self.identity_index.get(&entry.identity) == Some(&client) {
                    self.identity_index.remove(&entry.identity);
                }
                let _ = self.authority.leave(client, entry.welcome.session);
            }
            report.leases_expired += 1;
        }

        // 3. One full snapshot per online session from the authority.
        let snapshots = self.authority.snapshots()?;
        for (client, snapshot) in snapshots {
            let Some(conn_id) = self.sessions.get(&client).and_then(|entry| entry.online) else {
                continue;
            };
            if self.send_or_drop(conn_id, Message::Snapshot(snapshot), report) {
                report.snapshots_sent += 1;
            }
        }
        Ok(())
    }
}
