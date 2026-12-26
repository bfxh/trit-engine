//! `ClientService`: input submission, poll, disconnect and transport handling.
//!
//! Split out of `client.rs` in round 107; same code, own module.

use super::*;

impl ClientService {
    /// Predict one local tick for `velocity_mm_s` (mm/s, clamped by the
    /// predictor to the configured speed cap), send the resulting `Input` to
    /// the server and return it (including its `seq`).
    ///
    /// Requires [`ClientState::Joined`] and authoritative state from at least
    /// one snapshot; otherwise [`NetServiceError::Predict`] (for example
    /// `NoAuthoritativeState`, `PendingFull`) or [`NetServiceError::Protocol`]
    /// is returned. If writing to the transport fails, the input stays pending
    /// in the predictor, the state moves to `Disconnected` and the transport
    /// error is returned; after a reconnect the pending input is reconciled by
    /// the next snapshot (it is not retransmitted).
    pub fn send_input(&mut self, velocity_mm_s: [i64; 3]) -> Result<Input, NetServiceError> {
        match self.state {
            ClientState::Closed => return Err(NetServiceError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(NetServiceError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        let Some(predictor) = self.predictor.as_mut() else {
            return Err(NetServiceError::Protocol(
                "client has no predictor bound".to_owned(),
            ));
        };
        let input = predictor.predict(velocity_mm_s)?;
        let Some(connection) = self.connection.as_mut() else {
            self.lose_transport("connection missing".to_owned());
            return Err(NetServiceError::Protocol("connection missing".to_owned()));
        };
        if let Err(error) = connection.send_message(&Message::Input(input.clone())) {
            self.lose_transport(format!("sending input failed: {error}"));
            return Err(secure_to_error(error));
        }
        Ok(input)
    }

    /// Read and process server frames until the `timeout` budget is spent,
    /// 64 frames were handled, or the transport is lost.
    ///
    /// A transport loss (EOF, TLS/IO error, failed acknowledgement write) is
    /// reported as `Ok(report)` with `report.disconnected == true` and the
    /// state becomes `Disconnected`; when [`ClientServiceConfig::auto_reconnect`]
    /// is configured the reconnect budget is tried immediately and
    /// `report.reconnected` reports success. Protocol violations (a snapshot
    /// refused by the replica or predictor, a frame for another session, an
    /// unexpected message type) close the transport, move to `Disconnected`
    /// and return `Err`.
    ///
    /// `timeout == Duration::ZERO` returns an empty report without reading.
    /// Otherwise at least one blocking read attempt is made, bounded by the
    /// connector's `SecureConfig::io_timeout`.
    pub fn poll(&mut self, timeout: Duration) -> Result<ClientReport, NetServiceError> {
        let mut report = ClientReport::default();
        match self.state {
            ClientState::Closed => return Err(NetServiceError::Closed),
            ClientState::Connecting | ClientState::Disconnected => return Ok(report),
            ClientState::Joined => {}
        }
        if timeout.is_zero() {
            return Ok(report);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| NetServiceError::Config("poll timeout is too large".to_owned()))?;
        while let Some(connection) = self.connection.as_mut() {
            let received = connection.recv_message();
            match received {
                Ok(Some(message)) => {
                    report.frames += 1;
                    match self.handle_server_message(message, &mut report)? {
                        Handled::Ok => {}
                        Handled::TransportLost(reason) => {
                            self.lose_transport(reason);
                            report.disconnected = true;
                            break;
                        }
                    }
                }
                Ok(None) => {
                    self.lose_transport("server closed the connection".to_owned());
                    report.disconnected = true;
                    break;
                }
                Err(error) if is_timeout_secure(&error) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                Err(error) => {
                    self.lose_transport(format!("transport error: {error}"));
                    report.disconnected = true;
                    break;
                }
            }
            if report.frames >= MAX_FRAMES_PER_POLL as u64 || Instant::now() >= deadline {
                break;
            }
        }
        if report.disconnected {
            self.try_auto_reconnect(&mut report);
        }
        Ok(report)
    }

    /// Explicitly reconnect with the saved connector, credentials, join name
    /// and server address.
    ///
    /// Only valid in [`ClientState::Disconnected`]; returns
    /// [`NetServiceError::Closed`] on a closed client and
    /// [`NetServiceError::Protocol`] while still joined. On success the client
    /// is `Joined` again and `Welcome` plus the first full snapshot of the new
    /// connection have been applied (see the module documentation for the
    /// resumed/new-session rules). On failure the state stays `Disconnected`
    /// and the previous replica/predictor/welcome remain in place, so the call
    /// can be retried.
    pub fn reconnect(&mut self) -> Result<ReconnectReport, NetServiceError> {
        match self.state {
            ClientState::Closed => Err(NetServiceError::Closed),
            ClientState::Connecting | ClientState::Joined => {
                Err(NetServiceError::Protocol("already connected".to_owned()))
            }
            ClientState::Disconnected => self.reconnect_inner(),
        }
    }

    /// Voluntarily disconnect: send `Leave` when joined (best effort), close
    /// the transport and move to [`ClientState::Closed`].
    ///
    /// The server removes the session immediately (no lease). If sending
    /// `Leave` fails the transport error is returned, but the client is closed
    /// regardless; the server then keeps the session under the lease policy
    /// until expiry. Calling `disconnect` on a closed client is a no-op.
    pub fn disconnect(&mut self) -> Result<(), NetServiceError> {
        if self.state == ClientState::Closed {
            return Ok(());
        }
        let mut outcome = Ok(());
        if self.state == ClientState::Joined {
            if let (Some(connection), Some(welcome)) =
                (self.connection.as_mut(), self.welcome.as_ref())
            {
                let leave = Message::Leave(Leave {
                    client: welcome.client,
                    session: welcome.session,
                });
                if let Err(error) = connection.send_message(&leave) {
                    outcome = Err(NetServiceError::Secure(error));
                }
            }
        }
        self.connection = None;
        self.state = ClientState::Closed;
        self.disconnect_info = Some(DisconnectInfo {
            can_reconnect: false,
            reason: "disconnected by client".to_owned(),
        });
        outcome
    }

    /// Drop the transport without sending `Leave`, simulating a network drop.
    ///
    /// From `Joined` the state becomes `Disconnected` with
    /// `can_reconnect = true`; the server keeps the session under its lease
    /// policy so [`ClientService::reconnect`] can resume it. No-op when
    /// already `Disconnected` or `Closed`.
    pub fn drop_transport(&mut self) {
        if self.state == ClientState::Closed {
            return;
        }
        self.connection = None;
        if self.state == ClientState::Joined {
            self.state = ClientState::Disconnected;
            self.disconnect_info = Some(DisconnectInfo {
                can_reconnect: true,
                reason: "transport dropped by client".to_owned(),
            });
        }
    }

    /// Halve the visual correction once toward zero and return the remaining
    /// correction (see [`Predictor::decay_correction`]).
    pub fn decay_correction(&mut self) -> [i64; 3] {
        self.predictor
            .as_mut()
            .map_or([0; 3], Predictor::decay_correction)
    }

    /// Drop the visual correction immediately, snapping the visual centre onto
    /// the predicted centre.
    pub fn clear_correction(&mut self) {
        if let Some(predictor) = self.predictor.as_mut() {
            predictor.clear_correction();
        }
    }

    /// Open the transport, authenticate, send `Hello` + `Join` and wait for
    /// `Welcome` + the first snapshot, installing all state on success.
    pub(super) fn join_fresh(&mut self) -> Result<(), NetServiceError> {
        let mut connection = self.open_connection()?;
        send_join(&mut connection, &self.join_name)?;
        let deadline = join_deadline(self.config.connect_timeout)?;
        let mut replica = Replica::new();
        let mut predictor: Option<Predictor> = None;
        let mut welcome: Option<Welcome> = None;
        let mut reconcile: Option<ReconcileReport> = None;
        loop {
            if welcome.is_some() && reconcile.is_some() {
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
                                "duplicate welcome during join".to_owned(),
                            ));
                        }
                        replica.apply_welcome(&issued)?;
                        predictor = Some(Predictor::new(&issued, self.prediction)?);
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
                    }
                    Message::Reject(reject) => return Err(NetServiceError::Rejected(reject)),
                    other => {
                        return Err(NetServiceError::Protocol(format!(
                            "unexpected message during join: {}",
                            message_name(&other)
                        )));
                    }
                },
                Ok(None) => {
                    return Err(NetServiceError::Protocol(
                        "server closed the connection during join".to_owned(),
                    ));
                }
                Err(error) if is_timeout_secure(&error) => {}
                Err(error) => return Err(secure_to_error(error)),
            }
        }
        self.connection = Some(connection);
        self.replica = replica;
        self.predictor = predictor;
        self.welcome = welcome;
        self.last_reconcile = reconcile;
        self.state = ClientState::Joined;
        self.disconnect_info = None;
        Ok(())
    }
}
