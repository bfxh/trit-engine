//! `ClientService`: reconnect handshake and inbound server message handling.
//!
//! Split out of `client.rs` in round 107; same code, own module.

use super::*;

impl ClientService {
    /// Open, authenticate and join a new transport, preserving (or rebinding)
    /// replica and predictor according to the `Welcome` the server issues.
    pub(super) fn reconnect_inner(&mut self) -> Result<ReconnectReport, NetServiceError> {
        if self.state == ClientState::Closed {
            return Err(NetServiceError::Closed);
        }
        let mut connection = self.open_connection()?;
        send_join(&mut connection, &self.join_name)?;
        let deadline = join_deadline(self.config.connect_timeout)?;
        let old_welcome = self.welcome.clone();
        let mut replica = self.replica.clone();
        let mut predictor = self.predictor.clone();
        let mut welcome: Option<Welcome> = None;
        let mut resumed = false;
        let mut reconcile: Option<ReconcileReport> = None;
        let mut snapshot_applied = false;
        loop {
            if welcome.is_some() && snapshot_applied {
                break;
            }
            if Instant::now() >= deadline {
                return Err(NetServiceError::Timeout);
            }
            match connection.recv_message() {
                Ok(Some(message)) => match message {
                    Message::Welcome(issued) => {
                        if welcome.is_some() {
                            return Err(NetServiceError::Protocol(
                                "duplicate welcome during reconnect".to_owned(),
                            ));
                        }
                        replica.apply_welcome(&issued)?;
                        let same_session = old_welcome.as_ref().is_some_and(|old| {
                            old.client == issued.client
                                && old.session == issued.session
                                && old.body == issued.body
                        });
                        if !same_session || predictor.is_none() {
                            predictor = Some(Predictor::new(&issued, self.prediction)?);
                        }
                        resumed = same_session;
                        welcome = Some(issued);
                    }
                    Message::Snapshot(snapshot) => {
                        replica.apply_snapshot(&snapshot)?;
                        let Some(bound) = predictor.as_mut() else {
                            return Err(NetServiceError::Protocol(
                                "snapshot before welcome".to_owned(),
                            ));
                        };
                        let report = bound.on_snapshot(&snapshot)?;
                        let ack = replica.ack_latest()?;
                        connection
                            .send_message(&Message::Ack(ack))
                            .map_err(secure_to_error)?;
                        reconcile = Some(report);
                        snapshot_applied = true;
                    }
                    Message::Reject(reject) => return Err(NetServiceError::Rejected(reject)),
                    other => {
                        return Err(NetServiceError::Protocol(format!(
                            "unexpected message during reconnect: {}",
                            message_name(&other)
                        )));
                    }
                },
                Ok(None) => {
                    return Err(NetServiceError::Protocol(
                        "server closed the connection during reconnect".to_owned(),
                    ));
                }
                Err(error) if is_timeout_secure(&error) => {}
                Err(error) => return Err(secure_to_error(error)),
            }
        }
        let Some(welcome) = welcome else {
            return Err(NetServiceError::Protocol(
                "reconnect finished without a welcome".to_owned(),
            ));
        };
        let snapshot_tick = replica.tick();
        self.connection = Some(connection);
        self.replica = replica;
        self.predictor = predictor;
        self.welcome = Some(welcome.clone());
        self.last_reconcile = reconcile.clone();
        self.state = ClientState::Joined;
        self.disconnect_info = None;
        self.reconnect_count += 1;
        Ok(ReconnectReport {
            welcome,
            resumed,
            snapshot_tick,
            reconcile,
        })
    }

    /// Open the TCP/TLS connection and authenticate with the saved
    /// credentials.
    pub(super) fn open_connection(&self) -> Result<SecureConnection, NetServiceError> {
        let credentials = self.credentials.credentials();
        self.connector
            .connect_with(
                self.server_addr,
                &self.config.server_name,
                credentials,
                self.config.connect_timeout,
            )
            .map_err(secure_to_error)
    }

    /// Mark the transport as lost and record why. The [`SecureConnection`] is
    /// dropped (best-effort TLS close).
    pub(super) fn lose_transport(&mut self, reason: String) {
        self.connection = None;
        self.state = ClientState::Disconnected;
        self.disconnect_info = Some(DisconnectInfo {
            can_reconnect: true,
            reason,
        });
    }

    /// Run the configured automatic reconnect budget after a disconnect.
    pub(super) fn try_auto_reconnect(&mut self, report: &mut ClientReport) {
        let Some(auto) = self.config.auto_reconnect.clone() else {
            return;
        };
        let start = Instant::now();
        let mut attempts = 0u32;
        while attempts < auto.max_attempts {
            if start.elapsed() >= auto.max_total {
                break;
            }
            attempts += 1;
            report.reconnect_attempts = report.reconnect_attempts.saturating_add(1);
            match self.reconnect_inner() {
                Ok(result) => {
                    report.reconnected = true;
                    report.reconcile = result.reconcile;
                    return;
                }
                Err(_) => {
                    let elapsed = start.elapsed();
                    if elapsed >= auto.max_total {
                        break;
                    }
                    let remaining = auto.max_total.saturating_sub(elapsed);
                    let nap = auto.backoff.min(remaining);
                    if !nap.is_zero() {
                        std::thread::sleep(nap);
                    }
                }
            }
        }
    }

    /// Handle one message received on the live connection.
    pub(super) fn handle_server_message(
        &mut self,
        message: Message,
        report: &mut ClientReport,
    ) -> Result<Handled, NetServiceError> {
        match message {
            Message::Snapshot(snapshot) => self.apply_snapshot(snapshot, report),
            Message::CommandAck(ack) => {
                if Some(ack.client) != self.replica.client()
                    || Some(ack.session) != self.replica.session()
                {
                    let reason = format!(
                        "command ack for {} {} does not match the bound session",
                        ack.client, ack.session
                    );
                    self.fail_protocol(reason.clone());
                    return Err(NetServiceError::Protocol(reason));
                }
                report.command_acks += 1;
                self.last_command_ack = Some(ack);
                Ok(Handled::Ok)
            }
            Message::Reject(reject) => {
                report.rejects += 1;
                self.last_reject = Some(reject);
                Ok(Handled::Ok)
            }
            Message::Welcome(welcome) => {
                if Some(&welcome) == self.welcome.as_ref() {
                    Ok(Handled::Ok)
                } else {
                    let reason = "unexpected welcome on an established connection".to_owned();
                    self.fail_protocol(reason.clone());
                    Err(NetServiceError::Protocol(reason))
                }
            }
            other => {
                let reason = format!("unexpected server message: {}", message_name(&other));
                self.fail_protocol(reason.clone());
                Err(NetServiceError::Protocol(reason))
            }
        }
    }

    /// Apply one snapshot to replica and predictor, send the `Ack`, and record
    /// the reconciliation report.
    pub(super) fn apply_snapshot(
        &mut self,
        snapshot: Snapshot,
        report: &mut ClientReport,
    ) -> Result<Handled, NetServiceError> {
        if let Err(error) = self.replica.apply_snapshot(&snapshot) {
            self.fail_protocol(format!("replica refused snapshot: {error}"));
            return Err(NetServiceError::Replica(error));
        }
        let Some(predictor) = self.predictor.as_mut() else {
            let reason = "snapshot before welcome".to_owned();
            self.fail_protocol(reason.clone());
            return Err(NetServiceError::Protocol(reason));
        };
        let reconcile = match predictor.on_snapshot(&snapshot) {
            Ok(reconcile) => reconcile,
            Err(error) => {
                self.fail_protocol(format!("predictor refused snapshot: {error}"));
                return Err(NetServiceError::Predict(error));
            }
        };
        let ack = match self.replica.ack_latest() {
            Ok(ack) => ack,
            Err(error) => {
                self.fail_protocol(format!("cannot build ack: {error}"));
                return Err(NetServiceError::Replica(error));
            }
        };
        report.snapshots += 1;
        report.reconcile = Some(reconcile.clone());
        self.last_reconcile = Some(reconcile);
        let Some(connection) = self.connection.as_mut() else {
            return Ok(Handled::TransportLost("connection missing".to_owned()));
        };
        if let Err(error) = connection.send_message(&Message::Ack(ack)) {
            return Ok(Handled::TransportLost(format!(
                "sending ack failed: {error}"
            )));
        }
        report.acks_sent += 1;
        Ok(Handled::Ok)
    }

    /// Close the transport after a protocol violation, leaving the client
    /// disconnected but rechargeable.
    pub(super) fn fail_protocol(&mut self, reason: String) {
        self.lose_transport(reason);
    }
}
