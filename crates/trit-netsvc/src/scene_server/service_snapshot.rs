//! `SceneServerService`: snapshot encoding, UDP offer polling, recording step, client cleanup.
//!
//! Split out of `scene_server.rs` in round 107; same code, own module.

use super::*;

impl SceneServerService {
    /// Computes the AOI-filtered snapshot for `client` at the tick of
    /// `current`, updating its interest set and per-client history.
    ///
    /// Returns `Ok(None)` when no AOI is configured or the client has no focus
    /// (the client receives the unfiltered `current` snapshot).
    pub(super) fn client_snapshot_for(
        &mut self,
        client: SceneClientId,
        current: &ReplicationSnapshot,
    ) -> Result<Option<ReplicationSnapshot>, SceneNetError> {
        let Some(aoi_config) = self.config.aoi.clone() else {
            return Ok(None);
        };
        let focus = self.aoi_state.focus(client);
        let previous = self.aoi_state.interest(client);
        let Some(interest) =
            scene_aoi::compute_interest(self.runtime.scene(), &aoi_config, focus, &previous)
        else {
            return Ok(None);
        };
        let snapshot = scene_aoi::filter_snapshot_to_interest(current, &interest)?;
        self.aoi_state.set_interest(client, interest);
        self.latest_client_snapshots
            .insert(client, snapshot.clone());
        let capacity = self.config.history_capacity;
        let history = self.client_histories.entry(client).or_default();
        match history.back_mut() {
            Some(back) if back.tick == snapshot.tick => *back = snapshot.clone(),
            _ => {
                history.push_back(snapshot.clone());
                while history.len() > capacity {
                    history.pop_front();
                }
            }
        }
        Ok(Some(snapshot))
    }

    /// Encodes `snapshot` for `client` against `baseline`.
    ///
    /// AOI-filtered clients use their own per-client history; other clients
    /// use the global bounded history (falling back to full when the baseline
    /// was evicted). Returns the encoded bytes and whether it is a delta.
    pub(super) fn encode_snapshot_for_client(
        &self,
        client: SceneClientId,
        snapshot: &ReplicationSnapshot,
        aoi_filtered: bool,
        baseline: Option<u64>,
    ) -> Result<(Vec<u8>, bool), SceneNetError> {
        if aoi_filtered {
            let base = baseline.and_then(|tick| {
                self.client_histories
                    .get(&client)
                    .and_then(|history| history.iter().rev().find(|entry| entry.tick == tick))
            });
            if let Some(base) = base {
                let delta = compute_delta(base, snapshot).map_err(SceneNetError::Netcode)?;
                let bytes = encode_delta(&delta).map_err(SceneNetError::Netcode)?;
                return Ok((bytes, true));
            }
            let bytes = encode_full(snapshot).map_err(SceneNetError::Netcode)?;
            return Ok((bytes, false));
        }
        let encoded = self
            .history
            .encode_for(baseline, snapshot)
            .map_err(SceneNetError::Netcode)?;
        Ok((encoded.bytes, matches!(encoded.kind, SnapshotKind::Delta)))
    }

    /// Drains the UDP data plane (datagrams, reliable state, handshakes) and
    /// feeds decoded client frames into the normal inbound path.
    pub(super) fn poll_udp(&mut self, report: &mut SceneServiceReport) -> bool {
        let Some(udp) = self.udp.as_mut() else {
            return false;
        };
        let events = udp.drain();
        let mut any = !events.messages.is_empty() || !events.failed.is_empty();
        for client in events.failed {
            if let Some(udp) = self.udp.as_mut() {
                udp.note_fallback();
            }
            self.notify_udp_disabled(client, report);
        }
        for (client, frame) in events.messages {
            let Some(entry) = self.sessions.get(&client) else {
                continue;
            };
            let Some(conn_id) = entry.online else {
                continue;
            };
            if let Ok((session, message)) = decode_client_message(&frame) {
                match message {
                    ClientMessage::Input { .. } | ClientMessage::Ack { .. } => {
                        self.handle_inbound(conn_id, session, message, report);
                        any = true;
                    }
                    _ => {}
                }
            }
        }
        any
    }

    /// Sends `ServerMessage::UdpDisable` over TLS to the client's live
    /// connection, if any.
    pub(super) fn notify_udp_disabled(
        &mut self,
        client: SceneClientId,
        report: &mut SceneServiceReport,
    ) {
        let conn_id = self.sessions.get(&client).and_then(|entry| entry.online);
        if let Some(conn_id) = conn_id {
            let _ = self.send_server_message(conn_id, &ServerMessage::UdpDisable, report);
        }
    }

    /// Copies UDP counter deltas since the previous report into `report`.
    pub(super) fn collect_udp_report(&mut self, report: &mut SceneServiceReport) {
        let Some(udp) = self.udp.as_ref() else {
            return;
        };
        let now = udp.stats();
        let previous = self.udp_reported;
        report.udp_enabled = true;
        report.udp_packets_sent = report
            .udp_packets_sent
            .saturating_add(now.packets_sent.saturating_sub(previous.packets_sent));
        report.udp_packets_received = report.udp_packets_received.saturating_add(
            now.packets_received
                .saturating_sub(previous.packets_received),
        );
        report.udp_messages_sent = report
            .udp_messages_sent
            .saturating_add(now.messages_sent.saturating_sub(previous.messages_sent));
        report.udp_messages_received = report.udp_messages_received.saturating_add(
            now.messages_received
                .saturating_sub(previous.messages_received),
        );
        report.udp_fallbacks = report
            .udp_fallbacks
            .saturating_add(now.fallbacks.saturating_sub(previous.fallbacks));
        self.udp_reported = now;
    }

    /// Applies the queued input batch of one recorded tick through the
    /// recorder (which checkpoints, applies, steps and digests the runtime).
    /// Returns `false` when apply or step failed (nothing was recorded and the
    /// runtime was rolled back); command acks are queued in both cases.
    pub(super) fn do_recording_step(&mut self, report: &mut SceneServiceReport) -> bool {
        let mut batch: Vec<PendingInput> = Vec::new();
        while let Some(pending) = self.pending_inputs.pop_front() {
            if self.sessions.contains_key(&pending.client) {
                batch.push(pending);
            }
        }
        let net_inputs: Vec<NetInput> = batch
            .iter()
            .map(|pending| NetInput {
                client: pending.client.get(),
                payload: pending.payload.clone(),
            })
            .collect();
        let result = {
            let SceneServerService {
                recorder,
                runtime,
                handler,
                ..
            } = self;
            let mut index = 0usize;
            recorder.as_mut().expect("recorder active").record_step(
                runtime,
                &net_inputs,
                |runtime, _client, payload| {
                    let Some(pending) = batch.get(index) else {
                        return Err("recorded input batch is shorter than its inputs".to_owned());
                    };
                    index += 1;
                    if pending.payload != *payload {
                        return Err("recorded input payload mismatch".to_owned());
                    }
                    handler.apply(runtime, pending.client, pending.seq, payload)
                },
            )
        };
        match result {
            Ok(_digest) => {
                for pending in &batch {
                    if let Some(entry) = self.sessions.get_mut(&pending.client) {
                        entry.last_input_seq = entry.last_input_seq.max(pending.seq);
                        entry.queued_max_seq = entry.queued_max_seq.max(entry.last_input_seq);
                    }
                    let conn_id = self
                        .sessions
                        .get(&pending.client)
                        .and_then(|entry| entry.online);
                    if let Some(conn_id) = conn_id {
                        let message = ServerMessage::CommandAck(SceneCommandAck {
                            seq: pending.seq,
                            accepted: true,
                            error: None,
                        });
                        if self.send_server_message(conn_id, &message, report) {
                            report.command_acks += 1;
                        }
                    }
                }
                true
            }
            Err(error) => {
                let (is_handler_failure, failure_client, failure_text) = match &error {
                    trit_replay::NetReplayError::ApplyFailed { client, error, .. } => {
                        (true, Some(*client), error.clone())
                    }
                    other => (false, None, other.to_string()),
                };
                if is_handler_failure {
                    report.handler_failures += 1;
                }
                report.tick_failures += 1;
                report.errors += 1;
                self.last_error = Some(format!("recorded tick failed: {error}"));
                let batch_failure = truncate_scene_text(&failure_text);
                for pending in &batch {
                    if let Some(entry) = self.sessions.get_mut(&pending.client) {
                        entry.queued_max_seq = entry.last_input_seq;
                    }
                    let conn_id = self
                        .sessions
                        .get(&pending.client)
                        .and_then(|entry| entry.online);
                    if let Some(conn_id) = conn_id {
                        let message_text = if Some(pending.client.get()) == failure_client {
                            batch_failure.clone()
                        } else {
                            truncate_scene_text(&format!("input batch rolled back: {failure_text}"))
                        };
                        let message = ServerMessage::CommandAck(SceneCommandAck {
                            seq: pending.seq,
                            accepted: false,
                            error: Some(message_text),
                        });
                        if self.send_server_message(conn_id, &message, report) {
                            report.command_acks += 1;
                        }
                    }
                }
                false
            }
        }
    }

    /// Drops per-session AOI, bandwidth, history and UDP bookkeeping.
    pub(super) fn cleanup_client_state(&mut self, client: SceneClientId) {
        self.aoi_state.remove(client);
        self.client_histories.remove(&client);
        self.latest_client_snapshots.remove(&client);
        self.bandwidth_state.remove(client);
        if let Some(udp) = self.udp.as_mut() {
            let _ = udp.remove_client(client);
        }
    }
}
