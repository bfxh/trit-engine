//! `SceneServerService`: session resume, input, ack, full-state request, leave.
//!
//! Split out of `scene_server.rs` in round 107; same code, own module.

use super::*;

impl SceneServerService {
    /// Resumes an existing session (online or leased) for a new connection of
    /// the same authenticated identity: takes over from any previous
    /// connection, clears the lease, keeps client id, session, display name,
    /// `last_input_seq` and `acked_tick`.
    ///
    /// When `resume_tick` is given, `resume_tick <= last_sent_tick`, the latest
    /// snapshot is newer than `resume_tick` and the baseline snapshot at
    /// `resume_tick` is still retained (global history for unfiltered clients,
    /// per-client history for AOI-filtered clients), the client receives an
    /// immediate **delta** against that baseline; otherwise it receives a full
    /// snapshot. `force_full` stays set so subsequent snapshots are full until
    /// the client acknowledges the resume snapshot.
    pub(super) fn resume_session(
        &mut self,
        conn_id: SceneConnId,
        identity: &str,
        client_id: SceneClientId,
        resume_tick: Option<u64>,
        report: &mut SceneServiceReport,
    ) {
        let (session, last_input_seq, previous, last_sent_tick) =
            match self.sessions.get(&client_id) {
                Some(entry) => (
                    entry.session,
                    entry.last_input_seq,
                    entry.online,
                    entry.last_sent_tick,
                ),
                None => return,
            };
        let snapshot = match self.ensure_join_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!("building resume snapshot failed: {error}"));
                self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                return;
            }
        };
        let client_filtered = match self.client_snapshot_for(client_id, &snapshot) {
            Ok(filtered) => filtered,
            Err(error) => {
                report.errors += 1;
                self.last_error =
                    Some(format!("building filtered resume snapshot failed: {error}"));
                self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                return;
            }
        };
        let aoi_filtered = client_filtered.is_some();
        let target_snapshot = client_filtered.as_ref().unwrap_or(&snapshot);
        let mut delta_bytes: Option<Vec<u8>> = None;
        if let Some(rt) = resume_tick {
            if rt <= last_sent_tick && target_snapshot.tick > rt {
                let base = if aoi_filtered {
                    self.client_histories
                        .get(&client_id)
                        .and_then(|history| history.iter().rev().find(|entry| entry.tick == rt))
                } else {
                    self.history.get(rt)
                };
                if let Some(base) = base {
                    if let Ok(delta) = compute_delta(base, target_snapshot) {
                        if let Ok(bytes) = encode_delta(&delta) {
                            delta_bytes = Some(bytes);
                        }
                    }
                }
            }
        }
        let (encoded, is_delta) = match delta_bytes {
            Some(bytes) => (bytes, true),
            None => match encode_full(target_snapshot) {
                Ok(bytes) => (bytes, false),
                Err(error) => {
                    report.errors += 1;
                    self.last_error = Some(format!("encoding resume snapshot failed: {error}"));
                    self.send_reject(conn_id, None, SceneRejectCode::Unavailable, report);
                    return;
                }
            },
        };
        if let Some(old_conn) = previous {
            if old_conn != conn_id && self.close_worker_without_policy(old_conn).is_some() {
                report.disconnected += 1;
            }
        }
        self.leases.remove(&client_id);
        if let Some(udp) = self.udp.as_mut() {
            let _ = udp.remove_client(client_id);
        }
        let welcome = SceneWelcome {
            client_id,
            session,
            resumed: true,
            tick: self.runtime.time().tick,
        };
        if let Some(entry) = self.sessions.get_mut(&client_id) {
            entry.online = Some(conn_id);
            entry.force_full = true;
            entry.force_full_after = None;
        }
        if let Some(connection) = self.connections.get_mut(&conn_id) {
            connection.joined = Some((client_id, session));
        }
        self.identity_index.insert(identity.to_owned(), client_id);
        report.reconnects += 1;
        if !self.send_server_message(conn_id, &ServerMessage::Welcome(welcome), report) {
            return;
        }
        let message = ServerMessage::Snapshot(SceneSnapshot {
            tick: target_snapshot.tick,
            acked_input_seq: last_input_seq,
            encoded,
        });
        if self.send_server_message(conn_id, &message, report) {
            report.snapshots_sent += 1;
            if is_delta {
                report.snapshot_delta += 1;
            } else {
                report.snapshot_full += 1;
            }
            if let Some(entry) = self.sessions.get_mut(&client_id) {
                if entry.online == Some(conn_id) {
                    entry.last_sent_tick = entry.last_sent_tick.max(target_snapshot.tick);
                }
            }
        }
    }

    /// Applies one session-bound input: sequence check, payload validation,
    /// input validator hook, optional recording queue and handler invocation
    /// with `CommandAck`.
    pub(super) fn handle_input(
        &mut self,
        conn_id: SceneConnId,
        client: SceneClientId,
        seq: u64,
        payload: ComponentValue,
        report: &mut SceneServiceReport,
    ) {
        report.inputs += 1;
        let last = self
            .sessions
            .get(&client)
            .map_or(0, |entry| entry.last_input_seq.max(entry.queued_max_seq));
        if seq <= last {
            self.send_reject(conn_id, Some(seq), SceneRejectCode::StaleSequence, report);
            return;
        }
        if payload.validate().is_err() {
            self.send_reject(conn_id, Some(seq), SceneRejectCode::InvalidPayload, report);
            return;
        }
        if let Some(validator) = self.validator.as_mut() {
            if let Err(message) = validator.validate(&self.runtime, client, seq, &payload) {
                report.policy_rejects += 1;
                let text = if message.is_empty() {
                    SceneRejectCode::PolicyRejected.message().to_owned()
                } else {
                    truncate_scene_text(&message)
                };
                let rejection = ServerMessage::Reject(SceneRejection {
                    seq: Some(seq),
                    code: SceneRejectCode::PolicyRejected,
                    message: text,
                });
                if self.send_server_message(conn_id, &rejection, report) {
                    report.rejects += 1;
                }
                return;
            }
        }
        if self.recorder.is_some() {
            if let Some(entry) = self.sessions.get_mut(&client) {
                if entry.online == Some(conn_id) {
                    entry.queued_max_seq = entry.queued_max_seq.max(seq);
                }
            }
            self.pending_inputs.push_back(PendingInput {
                client,
                seq,
                payload,
            });
            return;
        }
        let outcome = self.handler.apply(&mut self.runtime, client, seq, &payload);
        match outcome {
            Ok(()) => {
                if let Some(entry) = self.sessions.get_mut(&client) {
                    if entry.online == Some(conn_id) {
                        entry.last_input_seq = seq;
                        entry.queued_max_seq = entry.queued_max_seq.max(seq);
                    }
                }
                let message = ServerMessage::CommandAck(SceneCommandAck {
                    seq,
                    accepted: true,
                    error: None,
                });
                if self.send_server_message(conn_id, &message, report) {
                    report.command_acks += 1;
                }
            }
            Err(error) => {
                report.handler_failures += 1;
                let message = ServerMessage::CommandAck(SceneCommandAck {
                    seq,
                    accepted: false,
                    error: Some(truncate_scene_text(&error)),
                });
                if self.send_server_message(conn_id, &message, report) {
                    report.command_acks += 1;
                }
            }
        }
    }

    /// Applies one session-bound ack: monotonic, bounded by `last_sent_tick`.
    pub(super) fn handle_ack(
        &mut self,
        client: SceneClientId,
        tick: u64,
        report: &mut SceneServiceReport,
    ) {
        report.acks += 1;
        let Some(entry) = self.sessions.get_mut(&client) else {
            return;
        };
        if tick > entry.last_sent_tick {
            return;
        }
        entry.acked_tick = Some(entry.acked_tick.map_or(tick, |previous| previous.max(tick)));
        if entry.force_full_after.is_none_or(|minimum| tick >= minimum) {
            entry.force_full = false;
            entry.force_full_after = None;
        }
    }

    /// Handles `RequestFull`: forces full snapshots and immediately queues a
    /// full snapshot of the latest snapshot (AOI-filtered for focused clients).
    /// The reply bypasses bandwidth budgets.
    pub(super) fn handle_request_full(
        &mut self,
        conn_id: SceneConnId,
        client: SceneClientId,
        report: &mut SceneServiceReport,
    ) {
        report.request_full += 1;
        if let Some(entry) = self.sessions.get_mut(&client) {
            entry.force_full = true;
            entry.force_full_after = None;
        }
        let Some(snapshot) = self.last_snapshot.clone() else {
            return;
        };
        let client_snapshot = match self.client_snapshot_for(client, &snapshot) {
            Ok(Some(filtered)) => filtered,
            Ok(None) => snapshot.clone(),
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!(
                    "building full snapshot for {client} failed: {error}"
                ));
                return;
            }
        };
        let acked_input_seq = self
            .sessions
            .get(&client)
            .map_or(0, |entry| entry.last_input_seq);
        let encoded = match encode_full(&client_snapshot) {
            Ok(bytes) => bytes,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!(
                    "encoding full snapshot tick {} for {client} failed: {error}",
                    client_snapshot.tick
                ));
                return;
            }
        };
        let message = ServerMessage::Snapshot(SceneSnapshot {
            tick: client_snapshot.tick,
            acked_input_seq,
            encoded,
        });
        if self.send_server_message(conn_id, &message, report) {
            report.snapshots_sent += 1;
            report.snapshot_full += 1;
            if let Some(entry) = self.sessions.get_mut(&client) {
                if entry.online == Some(conn_id) {
                    entry.last_sent_tick = entry.last_sent_tick.max(client_snapshot.tick);
                }
            }
        }
    }

    /// Handles `Leave`: removes the session and lease immediately and closes
    /// the connection.
    pub(super) fn handle_leave(
        &mut self,
        conn_id: SceneConnId,
        client: SceneClientId,
        report: &mut SceneServiceReport,
    ) {
        report.leaves += 1;
        self.remove_session(client);
        self.drop_connection(conn_id, report);
    }
}
