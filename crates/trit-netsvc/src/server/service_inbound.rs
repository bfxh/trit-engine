//! `ServerService`: inbound request handling, join and session resume.
//!
//! Split out of `server.rs` in round 107; same code, own module.

use super::*;

impl ServerService {
    /// Process one decoded link frame received on `conn_id`.
    pub(super) fn handle_inbound(
        &mut self,
        conn_id: ConnId,
        message: Message,
        report: &mut ServiceReport,
    ) -> Result<(), NetServiceError> {
        let Some(connection) = self.connections.get(&conn_id) else {
            // Event from a connection the service already forgot (takeover,
            // backpressure close, local close): ignore.
            return Ok(());
        };
        let identity = connection.identity.clone();
        let joined = connection.joined;
        match message {
            Message::Hello(hello) => match self.authority.hello(&hello) {
                Ok(()) => report.handshakes += 1,
                Err(error) => {
                    let reject = reject_for_error(&error, ClientId::NONE, SessionToken::NONE);
                    self.send_or_drop(conn_id, Message::Reject(reject), report);
                }
            },
            Message::Join(join) => {
                if let Some(client) = joined {
                    if let Some(session) = self.session_token(client) {
                        let reject = Reject {
                            code: RejectCode::UnexpectedMessage,
                            client,
                            session,
                            detail: RejectCode::UnexpectedMessage.message().to_owned(),
                        };
                        self.send_or_drop(conn_id, Message::Reject(reject), report);
                    }
                    return Ok(());
                }
                self.handle_join(conn_id, &identity, join, report);
            }
            Message::Input(input) => {
                let Some(client) = joined else {
                    // Not joined: no session may be driven from this connection.
                    self.reject_unexpected(conn_id, report);
                    return Ok(());
                };
                let Some(session) = self.session_token(client) else {
                    return Ok(());
                };
                if input.client != client || input.session != session {
                    let reject = reject_bad_session(input.client, input.session);
                    self.send_or_drop(conn_id, Message::Reject(reject), report);
                    return Ok(());
                }
                let disconnect_action = input.action == Action::Disconnect;
                report.inputs += 1;
                let replies = self.authority.handle_message(Message::Input(input));
                let rejected = !replies.is_empty();
                self.send_replies(conn_id, replies, report);
                if disconnect_action && !rejected {
                    self.session_left(client, conn_id, report);
                }
            }
            Message::Ack(ack) => {
                let Some(client) = joined else {
                    self.reject_unexpected(conn_id, report);
                    return Ok(());
                };
                let Some(session) = self.session_token(client) else {
                    return Ok(());
                };
                if ack.client != client || ack.session != session {
                    let reject = reject_bad_session(ack.client, ack.session);
                    self.send_or_drop(conn_id, Message::Reject(reject), report);
                    return Ok(());
                }
                report.acks += 1;
                let replies = self.authority.handle_message(Message::Ack(ack));
                self.send_replies(conn_id, replies, report);
            }
            Message::Leave(leave) => {
                let Some(client) = joined else {
                    self.reject_unexpected(conn_id, report);
                    return Ok(());
                };
                let Some(session) = self.session_token(client) else {
                    return Ok(());
                };
                if leave.client != client || leave.session != session {
                    let reject = reject_bad_session(leave.client, leave.session);
                    self.send_or_drop(conn_id, Message::Reject(reject), report);
                    return Ok(());
                }
                let replies = self.authority.handle_message(Message::Leave(leave));
                let rejected = !replies.is_empty();
                self.send_replies(conn_id, replies, report);
                if !rejected {
                    self.session_left(client, conn_id, report);
                }
            }
            other => {
                let replies = self.authority.handle_message(other);
                self.send_replies(conn_id, replies, report);
            }
        }
        Ok(())
    }

    /// Process a `Join` on an unjoined connection: resume a live session of
    /// the same authenticated identity, or create a fresh session through the
    /// authority.
    pub(super) fn handle_join(
        &mut self,
        conn_id: ConnId,
        identity: &str,
        join: Join,
        report: &mut ServiceReport,
    ) {
        // The display name is validated against the same bound the authority
        // applies to Join; a resumed session keeps its original name.
        if let Err(error) = self.authority.hello(&Hello {
            name: join.name.clone(),
        }) {
            let reject = reject_for_error(&error, ClientId::NONE, SessionToken::NONE);
            self.send_or_drop(conn_id, Message::Reject(reject), report);
            return;
        }
        if join.client == ClientId::NONE {
            if let Some(&client) = self.identity_index.get(identity) {
                if self.sessions.contains_key(&client) {
                    self.resume_session(conn_id, client, report);
                    return;
                }
            }
        }
        let name = join.name.clone();
        let replies = self.authority.handle_message(Message::Join(join));
        let welcome = match replies.as_slice() {
            [Message::Welcome(welcome), Message::Snapshot(_)] => Some(welcome.clone()),
            _ => None,
        };
        let Some(welcome) = welcome else {
            self.send_replies(conn_id, replies, report);
            return;
        };
        let client = welcome.client;
        self.sessions.insert(
            client,
            SessionEntry {
                identity: identity.to_owned(),
                name,
                welcome,
                online: Some(conn_id),
            },
        );
        self.identity_index.insert(identity.to_owned(), client);
        if let Some(connection) = self.connections.get_mut(&conn_id) {
            connection.joined = Some(client);
        }
        report.joins += 1;
        for reply in replies {
            if !self.send_or_drop(conn_id, reply, report) {
                return;
            }
        }
    }

    /// Resume an existing session (online or leased) for a new connection of
    /// the same authenticated identity: take over from any previous
    /// connection, clear the lease and send the original `Welcome` plus a
    /// fresh full snapshot.
    pub(super) fn resume_session(
        &mut self,
        conn_id: ConnId,
        client: ClientId,
        report: &mut ServiceReport,
    ) {
        let Some(entry) = self.sessions.get(&client) else {
            return;
        };
        let welcome = entry.welcome.clone();
        let previous = entry.online;
        if let Some(old_conn) = previous {
            if old_conn != conn_id && self.close_worker_without_policy(old_conn).is_some() {
                report.disconnected += 1;
            }
        }
        self.leases.remove(&client);
        if let Some(entry) = self.sessions.get_mut(&client) {
            entry.online = Some(conn_id);
        }
        if let Some(connection) = self.connections.get_mut(&conn_id) {
            connection.joined = Some(client);
        }
        match self.authority.snapshot_for(client) {
            Ok(snapshot) => {
                let ok = self.send_or_drop(conn_id, Message::Welcome(welcome), report)
                    && self.send_or_drop(conn_id, Message::Snapshot(snapshot), report);
                if ok {
                    report.reconnects += 1;
                }
                // On a delivery failure `send_or_drop` already dropped the
                // connection and applied the lease/leave policy to the session.
            }
            Err(error) => {
                // The authority could not build a snapshot for the resumed
                // session: roll the session back and refuse the Join.
                let session = welcome.session;
                self.remove_session(client);
                let reject = reject_for_error(&error, client, session);
                self.send_or_drop(conn_id, Message::Reject(reject), report);
            }
        }
    }
}
