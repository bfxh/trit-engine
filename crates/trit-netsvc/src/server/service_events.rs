//! `ServerService`: event handling, connection teardown and reply delivery.
//!
//! Split out of `server.rs` in round 107; same code, own module.

use super::*;

impl ServerService {
    /// Apply one accept/worker event to the service state.
    pub(super) fn handle_event(
        &mut self,
        event: Event,
        report: &mut ServiceReport,
    ) -> Result<(), NetServiceError> {
        match event {
            Event::Connected {
                conn_id,
                identity,
                commands,
                close,
            } => {
                report.accepted += 1;
                if self.connections.len() >= self.config.max_connections {
                    report.connections_rejected += 1;
                    close.store(true, Ordering::SeqCst);
                    let _ = commands.try_send(ConnCommand::Close);
                    return Ok(());
                }
                self.connections.insert(
                    conn_id,
                    Connection {
                        identity,
                        commands,
                        close,
                        joined: None,
                    },
                );
            }
            Event::AcceptFailed => {
                report.auth_failures += 1;
            }
            Event::Inbound { conn_id, message } => {
                self.handle_inbound(conn_id, message, report)?;
            }
            Event::Closed { conn_id } => {
                self.drop_connection(conn_id, report);
            }
            Event::Failed { conn_id } => {
                report.connection_errors += 1;
                self.drop_connection(conn_id, report);
            }
        }
        Ok(())
    }

    /// Session token of a currently tracked session.
    pub(super) fn session_token(&self, client: ClientId) -> Option<SessionToken> {
        self.sessions
            .get(&client)
            .map(|entry| entry.welcome.session)
    }

    /// Close and forget one connection, applying the lease/leave policy to its
    /// joined session when this connection still owns it.
    pub(super) fn drop_connection(&mut self, conn_id: ConnId, report: &mut ServiceReport) {
        let Some(connection) = self.close_worker_without_policy(conn_id) else {
            return;
        };
        report.disconnected += 1;
        let Some(client) = connection.joined else {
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
        let welcome = entry.welcome.clone();
        if self.config.lease_ticks == 0 {
            report.leaves += 1;
            self.remove_session(client);
        } else {
            let tick = self.authority.current_tick();
            let lease = LeaseRecord {
                identity,
                client,
                session: welcome.session,
                body: welcome.body,
                name,
                disconnected_at_tick: tick,
                expires_at_tick: tick.saturating_add(self.config.lease_ticks),
            };
            if let Some(entry) = self.sessions.get_mut(&client) {
                entry.online = None;
            }
            self.leases.insert(client, lease);
            report.leases_created += 1;
        }
    }

    /// Remove a tracked connection and tell its worker to stop, without
    /// touching session state. Returns the removed connection.
    pub(super) fn close_worker_without_policy(&mut self, conn_id: ConnId) -> Option<Connection> {
        let connection = self.connections.remove(&conn_id)?;
        connection.close.store(true, Ordering::SeqCst);
        let _ = connection.commands.try_send(ConnCommand::Close);
        Some(connection)
    }

    /// Remove a session from the authority (if still present) and forget all
    /// service-side bookkeeping for it.
    pub(super) fn remove_session(&mut self, client: ClientId) {
        self.leases.remove(&client);
        if let Some(entry) = self.sessions.remove(&client) {
            if self.identity_index.get(&entry.identity) == Some(&client) {
                self.identity_index.remove(&entry.identity);
            }
            let _ = self.authority.leave(client, entry.welcome.session);
        }
    }

    /// Handle a voluntary leave that the authority already applied (`Leave`
    /// or `Input` with `Action::Disconnect`): forget the session, close the
    /// connection and count both events.
    pub(super) fn session_left(
        &mut self,
        client: ClientId,
        conn_id: ConnId,
        report: &mut ServiceReport,
    ) {
        report.leaves += 1;
        self.leases.remove(&client);
        if let Some(entry) = self.sessions.remove(&client) {
            if self.identity_index.get(&entry.identity) == Some(&client) {
                self.identity_index.remove(&entry.identity);
            }
        }
        self.drop_connection(conn_id, report);
    }

    /// Try to queue one outbound message to a connection worker.
    pub(super) fn try_deliver(
        &mut self,
        conn_id: ConnId,
        message: Message,
        report: &mut ServiceReport,
    ) -> Delivery {
        let is_reject = matches!(message, Message::Reject(_));
        let Some(connection) = self.connections.get(&conn_id) else {
            return Delivery::Gone;
        };
        match connection.commands.try_send(ConnCommand::Send(message)) {
            Ok(()) => {
                if is_reject {
                    report.rejects += 1;
                }
                Delivery::Sent
            }
            Err(TrySendError::Full(_)) => Delivery::Full,
            Err(TrySendError::Disconnected(_)) => Delivery::Gone,
        }
    }

    /// Queue one outbound message; on failure close the connection through the
    /// normal disconnect policy and return `false`.
    pub(super) fn send_or_drop(
        &mut self,
        conn_id: ConnId,
        message: Message,
        report: &mut ServiceReport,
    ) -> bool {
        match self.try_deliver(conn_id, message, report) {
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

    /// Refuse a session-addressed message (`Input`, `Ack`, `Leave`) received
    /// on a connection that has not joined yet.
    pub(super) fn reject_unexpected(&mut self, conn_id: ConnId, report: &mut ServiceReport) {
        let reject = Reject {
            code: RejectCode::UnexpectedMessage,
            client: ClientId::NONE,
            session: SessionToken::NONE,
            detail: RejectCode::UnexpectedMessage.message().to_owned(),
        };
        self.send_or_drop(conn_id, Message::Reject(reject), report);
    }

    /// Queue every reply of a `handle_message`-style response.
    pub(super) fn send_replies(
        &mut self,
        conn_id: ConnId,
        replies: Vec<Message>,
        report: &mut ServiceReport,
    ) {
        for reply in replies {
            if !self.send_or_drop(conn_id, reply, report) {
                break;
            }
        }
    }
}
