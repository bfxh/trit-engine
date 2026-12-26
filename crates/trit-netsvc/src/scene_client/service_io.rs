//! `SceneClientService`: poll, disconnect, join sending, transport open/loss and auto-reconnect.
//!
//! Split out of `scene_client.rs` in round 107; same code, own module.

use super::*;

impl SceneClientService {
    /// Reads and processes server messages until the `timeout` budget is spent,
    /// 64 frames were handled, or the transport is lost.
    ///
    /// A transport loss (EOF, TLS/IO error, failed ack write) is reported as
    /// `Ok(report)` with `report.disconnected == true` and the state becomes
    /// [`ClientState::Disconnected`]; when
    /// [`SceneClientConfig::auto_reconnect`] is configured the reconnect
    /// budget is tried immediately and `report.reconnected` reports success.
    /// Protocol violations (malformed envelope/wire frame, snapshot decode or
    /// delta failure, tick mismatch, unexpected welcome) close the transport,
    /// move to `Disconnected` and return `Err`. A delta whose base tick does
    /// not match is not a protocol violation: the client sends `RequestFull`
    /// and keeps going.
    ///
    /// `timeout == Duration::ZERO` returns an empty report without reading.
    /// Otherwise at least one blocking read attempt is made, bounded by the
    /// connector's `SecureConfig::io_timeout`.
    pub fn poll(&mut self, timeout: Duration) -> Result<SceneClientReport, SceneNetError> {
        let mut report = SceneClientReport::default();
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Connecting | ClientState::Disconnected => return Ok(report),
            ClientState::Joined => {}
        }
        if timeout.is_zero() {
            return Ok(report);
        }
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| SceneNetError::Config("poll timeout is too large".to_owned()))?;
        let Some(mut connection) = self.connection.take() else {
            self.lose_transport("connection missing".to_owned());
            report.disconnected = true;
            self.try_auto_reconnect(&mut report);
            return Ok(report);
        };
        let mut transport_lost: Option<String> = None;
        let mut fatal: Option<SceneNetError> = None;
        loop {
            // Drain the reliable UDP data plane first: when it is active the
            // server delivers snapshots/command acks/rejects there while TLS
            // only carries control traffic.
            let mut udp_frames: Vec<Vec<u8>> = Vec::new();
            if let Some(udp) = self.udp.as_mut() {
                if let Some(welcome) = self.core.welcome.as_ref() {
                    let _ = udp.drain(welcome.session, welcome.client_id, &mut udp_frames);
                }
            }
            for raw in udp_frames {
                report.frames += 1;
                let message = match decode_server_message(&raw) {
                    Ok(message) => message,
                    Err(error) => {
                        let error = SceneNetError::Wire(error);
                        transport_lost = Some(format!("protocol error: {error}"));
                        fatal = Some(error);
                        break;
                    }
                };
                match self.handle_server_message(&mut connection, message, &mut report) {
                    Ok(Handled::Ok) => {}
                    Ok(Handled::TransportLost(reason)) => {
                        transport_lost = Some(reason);
                        break;
                    }
                    Err(error) => {
                        transport_lost = Some(format!("protocol error: {error}"));
                        fatal = Some(error);
                        break;
                    }
                }
                if report.frames >= MAX_FRAMES_PER_POLL as u64 || Instant::now() >= deadline {
                    break;
                }
            }
            if transport_lost.is_some()
                || report.frames >= MAX_FRAMES_PER_POLL as u64
                || Instant::now() >= deadline
            {
                break;
            }
            match read_server_message(&mut self.reader, &mut connection) {
                Ok(Some(message)) => {
                    report.frames += 1;
                    match self.handle_server_message(&mut connection, message, &mut report) {
                        Ok(Handled::Ok) => {}
                        Ok(Handled::TransportLost(reason)) => {
                            transport_lost = Some(reason);
                            break;
                        }
                        Err(error) => {
                            transport_lost = Some(format!("protocol error: {error}"));
                            fatal = Some(error);
                            break;
                        }
                    }
                }
                Ok(None) => {
                    transport_lost = Some("server closed the connection".to_owned());
                    break;
                }
                Err(SceneNetError::Timeout) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                }
                Err(error) => {
                    let is_protocol =
                        matches!(error, SceneNetError::Wire(_) | SceneNetError::Protocol(_));
                    transport_lost = Some(format!("transport error: {error}"));
                    if is_protocol {
                        fatal = Some(error);
                    }
                    break;
                }
            }
            if report.frames >= MAX_FRAMES_PER_POLL as u64 || Instant::now() >= deadline {
                break;
            }
        }
        if let Some(reason) = transport_lost {
            // Dropping `connection` closes the TLS session best-effort.
            self.lose_transport(reason);
            report.disconnected = true;
            if let Some(error) = fatal {
                return Err(error);
            }
        } else {
            self.connection = Some(connection);
        }
        if report.disconnected {
            self.try_auto_reconnect(&mut report);
        }
        Ok(report)
    }

    /// Explicitly reconnects with the saved connector, credentials, join name,
    /// server address and configuration.
    ///
    /// Only valid in [`ClientState::Disconnected`]; returns
    /// [`SceneNetError::Closed`] on a closed client and
    /// [`SceneNetError::Protocol`] while still joined. On success the client
    /// is `Joined` again and the `Welcome` plus the first full snapshot of the
    /// new connection have been applied (see the module documentation for the
    /// resumed/new-session rules). On failure the state stays `Disconnected`
    /// and the previous replica/predictor/welcome remain in place, so the call
    /// can be retried.
    pub fn reconnect(&mut self) -> Result<SceneReconnectReport, SceneNetError> {
        match self.state {
            ClientState::Closed => Err(SceneNetError::Closed),
            ClientState::Connecting | ClientState::Joined => {
                Err(SceneNetError::Protocol("already connected".to_owned()))
            }
            ClientState::Disconnected => self.reconnect_inner(),
        }
    }

    /// Voluntarily disconnects: sends `Leave` when joined (best effort), drops
    /// the transport and moves to the terminal [`ClientState::Closed`].
    ///
    /// The server removes the session and lease immediately. If sending
    /// `Leave` fails the transport error is returned, but the client is closed
    /// regardless; the server then keeps the session under the lease policy
    /// until expiry. Calling `disconnect` on a closed client is a no-op.
    pub fn disconnect(&mut self) -> Result<(), SceneNetError> {
        if self.state == ClientState::Closed {
            return Ok(());
        }
        let mut outcome = Ok(());
        if self.state == ClientState::Joined {
            if let (Some(connection), Some(session)) =
                (self.connection.as_mut(), self.core.session())
            {
                if let Err(error) = send_client_message(connection, &ClientMessage::Leave, session)
                {
                    outcome = Err(error);
                }
            }
        }
        self.connection = None;
        self.reader = SceneCarrierReader::new();
        if let Some(udp) = self.udp.as_mut() {
            udp.reset_for_reconnect();
        }
        self.state = ClientState::Closed;
        self.disconnect_info = Some(DisconnectInfo {
            can_reconnect: false,
            reason: "disconnected by client".to_owned(),
        });
        outcome
    }

    /// Drops the transport without sending `Leave`, simulating a network drop.
    ///
    /// From `Joined` the state becomes `Disconnected` with `can_reconnect =
    /// true`; the server keeps the session under its lease policy so
    /// [`SceneClientService::reconnect`] can resume it (the replicated
    /// snapshot, predictor, pending inputs and input sequence are kept). No-op
    /// when already `Disconnected` or `Closed`.
    pub fn drop_transport(&mut self) {
        if self.state == ClientState::Closed {
            return;
        }
        self.connection = None;
        self.reader = SceneCarrierReader::new();
        if self.state == ClientState::Joined {
            self.state = ClientState::Disconnected;
            self.disconnect_info = Some(DisconnectInfo {
                can_reconnect: true,
                reason: "transport dropped by client".to_owned(),
            });
        }
    }

    /// Halves each correction component once toward zero (integer truncation:
    /// `-1` becomes `0`, `-3` becomes `-1`) and returns the remaining
    /// correction.
    pub fn decay_correction(&mut self) -> [i64; 3] {
        decay_correction_value(&mut self.core.correction_mm)
    }

    /// Drops the visual correction immediately, snapping the visual centre
    /// onto the predicted centre.
    pub fn clear_correction(&mut self) {
        self.core.correction_mm = [0; 3];
    }

    /// Encodes and sends `Join { name }` on a fresh transport.
    pub(super) fn send_join(&self, connection: &mut SecureConnection) -> Result<(), SceneNetError> {
        let message = ClientMessage::Join {
            name: self.join_name.clone(),
        };
        let frame = encode_client_message(&message, SceneSessionToken::NONE)?;
        send_scene_bytes(connection, &frame)
    }

    /// Starts a UDP offer on the joined TLS connection when UDP is configured
    /// and not already offered/active.
    pub(super) fn start_udp_offer(&mut self) -> Result<(), SceneNetError> {
        let Some(session) = self.core.session() else {
            return Ok(());
        };
        let Some(connection) = self.connection.as_mut() else {
            return Ok(());
        };
        start_udp_offer_inner(&mut self.udp, connection, session)
    }

    /// Opens the TCP/TLS connection and authenticates with the saved
    /// credentials.
    pub(super) fn open_connection(&self) -> Result<SecureConnection, SceneNetError> {
        let credentials = match &self.credentials {
            ClientAuth::Psk(inner) => ClientCredentials::Psk(inner),
            ClientAuth::Password(inner) => ClientCredentials::Password(inner),
        };
        self.connector
            .connect_with(
                self.server_addr,
                &self.config.server_name,
                credentials,
                self.config.connect_timeout,
            )
            .map_err(secure_to_scene_error)
    }

    /// Marks the transport as lost and records why. The [`SecureConnection`]
    /// is dropped (best-effort TLS close).
    pub(super) fn lose_transport(&mut self, reason: String) {
        if self.state == ClientState::Closed {
            return;
        }
        self.connection = None;
        self.reader = SceneCarrierReader::new();
        self.state = ClientState::Disconnected;
        self.disconnect_info = Some(DisconnectInfo {
            can_reconnect: true,
            reason,
        });
    }

    /// Runs the configured automatic reconnect budget after a disconnect.
    pub(super) fn try_auto_reconnect(&mut self, report: &mut SceneClientReport) {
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
}
