//! `SceneServerService`: broadcast, inbound events and the join handshake.
//!
//! Split out of `scene_server.rs` in round 107; same code, own module.

use super::*;

impl SceneServerService {
    /// Queues a snapshot (full or delta per client baseline) to every online
    /// session, applying AOI filtering and bandwidth budgets when configured.
    pub(super) fn broadcast_snapshot(
        &mut self,
        current: &ReplicationSnapshot,
        report: &mut SceneServiceReport,
    ) {
        let clients: Vec<(SceneClientId, SceneConnId)> = self
            .sessions
            .iter()
            .filter_map(|(client, entry)| entry.online.map(|conn_id| (*client, conn_id)))
            .collect();
        let bandwidth_enabled = self.config.bandwidth.is_some();
        for (client, conn_id) in clients {
            let (baseline, acked_input_seq) = match self.sessions.get(&client) {
                Some(entry) if entry.online == Some(conn_id) => (
                    if entry.force_full {
                        None
                    } else {
                        entry.acked_tick
                    },
                    entry.last_input_seq,
                ),
                _ => continue,
            };
            let client_snapshot = match self.client_snapshot_for(client, current) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    report.errors += 1;
                    self.last_error = Some(format!(
                        "aoi snapshot for {client} failed at tick {}: {error}",
                        current.tick
                    ));
                    continue;
                }
            };
            let aoi_filtered = client_snapshot.is_some();
            let snapshot_ref = client_snapshot.as_ref().unwrap_or(current);
            let (encoded, is_delta) =
                match self.encode_snapshot_for_client(client, snapshot_ref, aoi_filtered, baseline)
                {
                    Ok(encoded) => encoded,
                    Err(error) => {
                        report.errors += 1;
                        self.last_error = Some(format!(
                            "encoding snapshot tick {} for {client} failed: {error}",
                            current.tick
                        ));
                        continue;
                    }
                };
            let cost = encoded.len();
            if bandwidth_enabled && !self.bandwidth_state.try_consume(client, cost) {
                report.snapshots_throttled += 1;
                report.bandwidth_bytes_throttled =
                    report.bandwidth_bytes_throttled.saturating_add(cost as u64);
                continue;
            }
            let message = ServerMessage::Snapshot(SceneSnapshot {
                tick: current.tick,
                acked_input_seq,
                encoded,
            });
            if self.send_server_message(conn_id, &message, report) {
                report.snapshots_sent += 1;
                if is_delta {
                    report.snapshot_delta += 1;
                } else {
                    report.snapshot_full += 1;
                }
                if bandwidth_enabled {
                    report.bandwidth_bytes_sent =
                        report.bandwidth_bytes_sent.saturating_add(cost as u64);
                }
                if let Some(entry) = self.sessions.get_mut(&client) {
                    if entry.online == Some(conn_id) {
                        entry.last_sent_tick = entry.last_sent_tick.max(current.tick);
                    }
                }
            }
        }
    }

    /// Applies one accept/worker event to the service state.
    pub(super) fn handle_event(&mut self, event: SceneEvent, report: &mut SceneServiceReport) {
        match event {
            SceneEvent::Connected {
                conn_id,
                identity,
                commands,
                close,
            } => {
                report.accepted += 1;
                if self.connections.len() >= self.config.max_connections {
                    report.connections_rejected += 1;
                    close.store(true, Ordering::SeqCst);
                    let _ = commands.try_send(SceneConnCommand::Close);
                    return;
                }
                self.connections.insert(
                    conn_id,
                    SceneConnection {
                        identity,
                        commands,
                        close,
                        joined: None,
                    },
                );
            }
            SceneEvent::AcceptFailed => {
                report.auth_failures += 1;
            }
            SceneEvent::Inbound {
                conn_id,
                session,
                message,
            } => {
                self.handle_inbound(conn_id, session, message, report);
            }
            SceneEvent::Closed { conn_id } => {
                self.drop_connection(conn_id, report);
            }
            SceneEvent::Failed { conn_id } => {
                report.connection_errors += 1;
                self.drop_connection(conn_id, report);
            }
            SceneEvent::BadFrame { conn_id } => {
                report.bad_frames += 1;
                self.drop_connection(conn_id, report);
            }
        }
    }

    /// Verifies that a post-join frame came from a joined connection whose
    /// wire session token matches the server-side session still owned by this
    /// connection. On failure sends the appropriate `Reject` and returns
    /// `None`; nothing reaches the handler or session state.
    pub(super) fn bind_session(
        &mut self,
        conn_id: SceneConnId,
        joined: Option<(SceneClientId, SceneSessionToken)>,
        wire_session: SceneSessionToken,
        seq: Option<u64>,
        report: &mut SceneServiceReport,
    ) -> Option<SceneClientId> {
        let Some((client, bound_session)) = joined else {
            self.send_reject(conn_id, seq, SceneRejectCode::UnexpectedMessage, report);
            return None;
        };
        if wire_session != bound_session {
            self.send_reject(conn_id, seq, SceneRejectCode::BadSession, report);
            return None;
        }
        let Some(entry) = self.sessions.get(&client) else {
            self.send_reject(conn_id, seq, SceneRejectCode::BadSession, report);
            return None;
        };
        if entry.session != bound_session || entry.online != Some(conn_id) {
            self.send_reject(conn_id, seq, SceneRejectCode::BadSession, report);
            return None;
        }
        Some(client)
    }

    /// Processes one decoded client frame received on `conn_id`.
    pub(super) fn handle_inbound(
        &mut self,
        conn_id: SceneConnId,
        session: SceneSessionToken,
        message: ClientMessage,
        report: &mut SceneServiceReport,
    ) {
        let Some(connection) = self.connections.get(&conn_id) else {
            // Event from a connection the service already forgot (takeover,
            // backpressure close, local close): ignore.
            return;
        };
        let identity = connection.identity.clone();
        let joined = connection.joined;
        match message {
            ClientMessage::Join { name } => {
                if joined.is_some() {
                    self.send_reject(conn_id, None, SceneRejectCode::UnexpectedMessage, report);
                    return;
                }
                self.handle_join(conn_id, &identity, name, None, report);
            }
            ClientMessage::JoinResume { name, resume_tick } => {
                if joined.is_some() {
                    self.send_reject(conn_id, None, SceneRejectCode::UnexpectedMessage, report);
                    return;
                }
                self.handle_join(conn_id, &identity, name, Some(resume_tick), report);
            }
            ClientMessage::Input { seq, payload } => {
                let Some(client) = self.bind_session(conn_id, joined, session, Some(seq), report)
                else {
                    return;
                };
                self.handle_input(conn_id, client, seq, payload, report);
            }
            ClientMessage::Ack { tick } => {
                let Some(client) = self.bind_session(conn_id, joined, session, None, report) else {
                    return;
                };
                self.handle_ack(client, tick, report);
            }
            ClientMessage::RequestFull => {
                let Some(client) = self.bind_session(conn_id, joined, session, None, report) else {
                    return;
                };
                self.handle_request_full(conn_id, client, report);
            }
            ClientMessage::Leave => {
                let Some(client) = self.bind_session(conn_id, joined, session, None, report) else {
                    return;
                };
                self.handle_leave(conn_id, client, report);
            }
            ClientMessage::UdpOffer { addr } => {
                let Some(client) = self.bind_session(conn_id, joined, session, None, report) else {
                    return;
                };
                self.handle_udp_offer(conn_id, client, addr, report);
            }
            ClientMessage::UdpDisable => {
                let Some(client) = self.bind_session(conn_id, joined, session, None, report) else {
                    return;
                };
                self.handle_udp_disable(client);
            }
        }
    }

    /// Processes `UdpOffer`: allocates a reliable connection id, registers the
    /// peer and answers with `UdpAccept` over TLS.
    pub(super) fn handle_udp_offer(
        &mut self,
        conn_id: SceneConnId,
        client: SceneClientId,
        addr: SocketAddr,
        report: &mut SceneServiceReport,
    ) {
        let Some(session) = self.sessions.get(&client).map(|entry| entry.session) else {
            return;
        };
        let Some(udp) = self.udp.as_mut() else {
            self.send_reject(conn_id, None, SceneRejectCode::UnexpectedMessage, report);
            return;
        };
        match udp.on_offer(client, session, addr) {
            Ok((udp_conn_id, server_addr)) => {
                let message = ServerMessage::UdpAccept {
                    conn_id: udp_conn_id,
                    addr: server_addr,
                };
                let _ = self.send_server_message(conn_id, &message, report);
            }
            Err(code) => self.send_reject(conn_id, None, code, report),
        }
    }

    /// Processes the client's TLS `UdpDisable`: drops the UDP peer and counts
    /// the fallback.
    pub(super) fn handle_udp_disable(&mut self, client: SceneClientId) {
        if let Some(udp) = self.udp.as_mut() {
            if udp.remove_client(client) {
                udp.note_fallback();
            }
        }
    }

    pub(super) fn allocate_client_id(&mut self) -> Option<SceneClientId> {
        let client = SceneClientId::new(self.next_client_id)?;
        self.next_client_id = self.next_client_id.checked_add(1).unwrap_or(0);
        Some(client)
    }

    pub(super) fn allocate_session_token(&mut self) -> Option<SceneSessionToken> {
        let session = SceneSessionToken::new(self.next_session_token)?;
        self.next_session_token = self.next_session_token.checked_add(1).unwrap_or(0);
        Some(session)
    }

    /// Returns the latest replication snapshot, building and remembering the
    /// current scene state at the current tick when no snapshot exists yet.
    pub(super) fn ensure_join_snapshot(&mut self) -> Result<ReplicationSnapshot, SceneNetError> {
        if let Some(snapshot) = &self.last_snapshot {
            return Ok(snapshot.clone());
        }
        let tick = self.runtime.time().tick;
        let snapshot = self
            .config
            .replication
            .build_snapshot(self.runtime.scene(), tick)?;
        self.history.push(snapshot.clone())?;
        self.last_snapshot = Some(snapshot.clone());
        Ok(snapshot)
    }

    /// Processes a `Join` / `JoinResume` on an unjoined connection: resumes
    /// the live session of the same authenticated identity (online takeover or
    /// lease) or creates a fresh session.
    pub(super) fn handle_join(
        &mut self,
        conn_id: SceneConnId,
        identity: &str,
        name: String,
        resume_tick: Option<u64>,
        report: &mut SceneServiceReport,
    ) {
        if name.len() > MAX_SCENE_NAME_BYTES {
            self.send_reject(conn_id, None, SceneRejectCode::NameTooLong, report);
            return;
        }
        let now_tick = self.runtime.time().tick;
        if let Some(&client) = self.identity_index.get(identity) {
            let expired = self
                .leases
                .get(&client)
                .is_some_and(|lease| lease.is_expired(now_tick));
            if expired {
                self.expire_lease(client, report);
            }
        }
        if let Some(&client) = self.identity_index.get(identity) {
            if self.sessions.contains_key(&client) {
                self.resume_session(conn_id, identity, client, resume_tick, report);
                return;
            }
        }
        if self.sessions.len() >= self.config.max_clients {
            self.send_reject(conn_id, None, SceneRejectCode::ServerFull, report);
            return;
        }
        let snapshot = match self.ensure_join_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!("building join snapshot failed: {error}"));
                self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                return;
            }
        };
        let Some(client_id) = self.allocate_client_id() else {
            self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
            return;
        };
        let Some(session) = self.allocate_session_token() else {
            self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
            return;
        };
        self.cleanup_client_state(client_id);
        let join_snapshot = match self.client_snapshot_for(client_id, &snapshot) {
            Ok(Some(filtered)) => filtered,
            Ok(None) => snapshot.clone(),
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!("building filtered join snapshot failed: {error}"));
                self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                return;
            }
        };
        let encoded_full = match encode_full(&join_snapshot) {
            Ok(bytes) => bytes,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!("encoding join snapshot failed: {error}"));
                self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                return;
            }
        };
        if let Some(budget) = self.config.bandwidth {
            self.bandwidth_state
                .add_client(client_id, &budget, self.config.tick_interval_ns);
        }
        let welcome = SceneWelcome {
            client_id,
            session,
            resumed: false,
            tick: now_tick,
        };
        self.sessions.insert(
            client_id,
            SceneSessionEntry {
                identity: identity.to_owned(),
                name,
                session,
                online: Some(conn_id),
                last_input_seq: 0,
                queued_max_seq: 0,
                acked_tick: None,
                last_sent_tick: 0,
                force_full: true,
                force_full_after: None,
            },
        );
        self.identity_index.insert(identity.to_owned(), client_id);
        if let Some(connection) = self.connections.get_mut(&conn_id) {
            connection.joined = Some((client_id, session));
        }
        report.joins += 1;
        if !self.send_server_message(conn_id, &ServerMessage::Welcome(welcome), report) {
            return;
        }
        let message = ServerMessage::Snapshot(SceneSnapshot {
            tick: join_snapshot.tick,
            acked_input_seq: 0,
            encoded: encoded_full,
        });
        if self.send_server_message(conn_id, &message, report) {
            report.snapshots_sent += 1;
            report.snapshot_full += 1;
            if let Some(entry) = self.sessions.get_mut(&client_id) {
                if entry.online == Some(conn_id) {
                    entry.last_sent_tick = entry.last_sent_tick.max(join_snapshot.tick);
                }
            }
        }
    }
}
