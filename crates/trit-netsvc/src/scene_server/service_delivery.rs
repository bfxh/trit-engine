//! `SceneServerService`: connection teardown, lease expiry and outbound message delivery.
//!
//! Split out of `scene_server.rs` in round 107; same code, own module.

use super::*;

impl SceneServerService {
    /// Closes and forgets one connection, applying the lease/leave policy to
    /// its joined session when this connection still owns it.
    pub(super) fn drop_connection(
        &mut self,
        conn_id: SceneConnId,
        report: &mut SceneServiceReport,
    ) {
        let Some(connection) = self.close_worker_without_policy(conn_id) else {
            return;
        };
        report.disconnected += 1;
        let Some((client, session)) = connection.joined else {
            return;
        };
        let Some(entry) = self.sessions.get(&client) else {
            return;
        };
        if entry.online != Some(conn_id) {
            // The session was already resumed by another connection.
            return;
        }
        let identity = entry.identity.clone();
        let name = entry.name.clone();
        if self.config.lease_ticks == 0 {
            report.leaves += 1;
            self.remove_session(client);
        } else {
            let tick = self.runtime.time().tick;
            let lease = SceneLeaseRecord {
                identity,
                client,
                session,
                name,
                disconnected_at_tick: tick,
                expires_at_tick: tick.saturating_add(self.config.lease_ticks),
            };
            if let Some(entry) = self.sessions.get_mut(&client) {
                entry.online = None;
                entry.force_full = true;
                entry.force_full_after = None;
            }
            self.leases.insert(client, lease);
            report.leases_created += 1;
        }
        if let Some(udp) = self.udp.as_mut() {
            let _ = udp.remove_client(client);
        }
    }

    /// Removes a tracked connection and tells its worker to stop, without
    /// touching session state. Returns the removed connection.
    pub(super) fn close_worker_without_policy(
        &mut self,
        conn_id: SceneConnId,
    ) -> Option<SceneConnection> {
        let connection = self.connections.remove(&conn_id)?;
        connection.close.store(true, Ordering::SeqCst);
        let _ = connection.commands.try_send(SceneConnCommand::Close);
        Some(connection)
    }

    /// Removes a session and its lease and forgets all service-side
    /// bookkeeping for it. The runtime scene is not modified.
    pub(super) fn remove_session(&mut self, client: SceneClientId) {
        self.leases.remove(&client);
        if let Some(entry) = self.sessions.remove(&client) {
            if self.identity_index.get(&entry.identity) == Some(&client) {
                self.identity_index.remove(&entry.identity);
            }
        }
        self.cleanup_client_state(client);
    }

    /// Removes an expired lease and its session and counts the expiry.
    pub(super) fn expire_lease(&mut self, client: SceneClientId, report: &mut SceneServiceReport) {
        if self.leases.remove(&client).is_none() {
            return;
        }
        if let Some(entry) = self.sessions.remove(&client) {
            if self.identity_index.get(&entry.identity) == Some(&client) {
                self.identity_index.remove(&entry.identity);
            }
        }
        self.cleanup_client_state(client);
        report.leases_expired += 1;
    }

    /// Tries to queue one already-encoded scene frame to a connection worker.
    pub(super) fn try_deliver(&mut self, conn_id: SceneConnId, frame: Vec<u8>) -> Delivery {
        let Some(connection) = self.connections.get(&conn_id) else {
            return Delivery::Gone;
        };
        match connection.commands.try_send(SceneConnCommand::Send(frame)) {
            Ok(()) => Delivery::Sent,
            Err(TrySendError::Full(_)) => Delivery::Full,
            Err(TrySendError::Disconnected(_)) => Delivery::Gone,
        }
    }

    /// Queues one already-encoded scene frame; on failure closes the
    /// connection through the normal disconnect policy and returns `false`.
    pub(super) fn send_or_drop(
        &mut self,
        conn_id: SceneConnId,
        frame: Vec<u8>,
        report: &mut SceneServiceReport,
    ) -> bool {
        match self.try_deliver(conn_id, frame) {
            Delivery::Sent => true,
            Delivery::Full => {
                report.backpressure_disconnects += 1;
                self.drop_connection(conn_id, report);
                false
            }
            Delivery::Gone => {
                self.drop_connection(conn_id, report);
                false
            }
        }
    }

    /// Encodes and queues one server message. Data-plane-eligible messages
    /// (`Snapshot`, `CommandAck`, `Reject`) travel through the reliable UDP
    /// connection when the client's UDP data plane is active and fall back to
    /// TLS (with `UdpDisable`) on send failure. Encoding failures are recorded
    /// as internal errors.
    pub(super) fn send_server_message(
        &mut self,
        conn_id: SceneConnId,
        message: &ServerMessage,
        report: &mut SceneServiceReport,
    ) -> bool {
        let frame = match encode_server_message(message) {
            Ok(frame) => frame,
            Err(error) => {
                report.errors += 1;
                self.last_error = Some(format!("encoding server message failed: {error}"));
                return false;
            }
        };
        let data_plane_eligible = matches!(
            message,
            ServerMessage::Snapshot(_) | ServerMessage::CommandAck(_) | ServerMessage::Reject(_)
        );
        if data_plane_eligible {
            let client = self
                .connections
                .get(&conn_id)
                .and_then(|connection| connection.joined)
                .map(|(client, _)| client);
            if let Some(client) = client {
                let active = self.udp.as_ref().is_some_and(|udp| udp.is_active(client));
                if active {
                    let sent = self
                        .udp
                        .as_mut()
                        .is_some_and(|udp| udp.send_frame(client, &frame).is_ok());
                    if sent {
                        return true;
                    }
                    if let Some(udp) = self.udp.as_mut() {
                        udp.note_fallback();
                    }
                    if let Ok(disable_frame) = encode_server_message(&ServerMessage::UdpDisable) {
                        let _ = self.send_or_drop(conn_id, disable_frame, report);
                    }
                }
            }
        }
        self.send_or_drop(conn_id, frame, report)
    }

    /// Queues a `Reject` with a static code message and counts it.
    pub(super) fn send_reject(
        &mut self,
        conn_id: SceneConnId,
        seq: Option<u64>,
        code: SceneRejectCode,
        report: &mut SceneServiceReport,
    ) {
        let message = ServerMessage::Reject(SceneRejection {
            seq,
            code,
            message: code.message().to_owned(),
        });
        if self.send_server_message(conn_id, &message, report) {
            report.rejects += 1;
        }
    }
}
