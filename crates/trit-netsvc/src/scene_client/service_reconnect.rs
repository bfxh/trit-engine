//! `SceneClientService`: reconnect handshake and inbound server message handling.
//!
//! Split out of `scene_client.rs` in round 107; same code, own module.

use super::*;

impl SceneClientService {
    /// Opens, authenticates and joins a new transport, preserving (or
    /// rebinding) replica, predictor and pending inputs according to the
    /// `Welcome` the server issues.
    pub(super) fn reconnect_inner(&mut self) -> Result<SceneReconnectReport, SceneNetError> {
        if let Some(udp) = self.udp.as_mut() {
            udp.reset_for_reconnect();
        }
        let mut connection = self.open_connection()?;
        self.send_join(&mut connection)?;
        let deadline = join_deadline(self.config.connect_timeout)?;
        let old_welcome = self.core.welcome.clone();
        let mut core = self.core.clone();
        let mut reader = SceneCarrierReader::new();
        let mut welcome: Option<SceneWelcome> = None;
        let mut resumed = false;
        let mut snapshot_applied = false;
        let mut report = SceneClientReport::default();
        loop {
            if welcome.is_some() && snapshot_applied {
                break;
            }
            if Instant::now() >= deadline {
                return Err(SceneNetError::Timeout);
            }
            match read_server_message(&mut reader, &mut connection) {
                Ok(Some(ServerMessage::Welcome(issued))) => {
                    if welcome.is_some() {
                        return Err(SceneNetError::Protocol(
                            "duplicate welcome during reconnect".to_owned(),
                        ));
                    }
                    let same_session = old_welcome.as_ref().is_some_and(|old| {
                        old.client_id == issued.client_id && old.session == issued.session
                    });
                    resumed = issued.resumed && same_session;
                    if !resumed {
                        core.welcome = Some(issued.clone());
                        core.replicated = ReplicationSnapshot::new(0);
                        core.predictor = None;
                        core.command_predictor = None;
                        core.correction_mm = [0; 3];
                        core.next_input_seq = 1;
                        core.acked_input_seq = 0;
                        core.last_ack_sent_tick = None;
                        core.last_reconcile = None;
                        core.last_command_reconcile = None;
                        core.last_command_ack = None;
                        core.last_reject = None;
                        core.awaiting_full = false;
                        report.prediction_resets += 1;
                    } else {
                        core.welcome = Some(issued.clone());
                    }
                    welcome = Some(issued);
                }
                Ok(Some(ServerMessage::Snapshot(snapshot))) => {
                    if welcome.is_none() {
                        return Err(SceneNetError::Protocol(
                            "snapshot before welcome during reconnect".to_owned(),
                        ));
                    }
                    match core.apply_snapshot(
                        &mut connection,
                        &mut self.udp,
                        snapshot,
                        self.config.prediction.as_ref(),
                        self.config.command_prediction.as_ref(),
                        true,
                        &mut report,
                    )? {
                        Handled::Ok => {}
                        Handled::TransportLost(reason) => {
                            return Err(SceneNetError::Protocol(format!(
                                "reconnect exchange lost the transport: {reason}"
                            )));
                        }
                    }
                    snapshot_applied = true;
                }
                Ok(Some(ServerMessage::Reject(rejection))) => {
                    return Err(SceneNetError::Rejected(rejection));
                }
                Ok(Some(ServerMessage::CommandAck(_))) => {
                    return Err(SceneNetError::Protocol(
                        "unexpected command ack during reconnect".to_owned(),
                    ));
                }
                Ok(Some(ServerMessage::UdpAccept { .. })) => {
                    return Err(SceneNetError::Protocol(
                        "unexpected udp accept during reconnect".to_owned(),
                    ));
                }
                Ok(Some(ServerMessage::UdpDisable)) => {
                    return Err(SceneNetError::Protocol(
                        "unexpected udp disable during reconnect".to_owned(),
                    ));
                }
                Ok(None) => {
                    return Err(SceneNetError::Protocol(
                        "server closed the connection during reconnect".to_owned(),
                    ));
                }
                Err(SceneNetError::Timeout) => {
                    if Instant::now() >= deadline {
                        return Err(SceneNetError::Timeout);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        let Some(welcome) = welcome else {
            return Err(SceneNetError::Protocol(
                "reconnect finished without a welcome".to_owned(),
            ));
        };
        let snapshot_tick = Some(core.replicated.tick);
        let reconcile = report.reconcile;
        let prediction_reset = !resumed || report.prediction_resets > 0;
        self.connection = Some(connection);
        self.reader = reader;
        self.core = core;
        self.state = ClientState::Joined;
        self.disconnect_info = None;
        self.reconnect_count += 1;
        if let Err(error) = self.start_udp_offer() {
            self.lose_transport(format!(
                "starting udp offer after reconnect failed: {error}"
            ));
            return Err(error);
        }
        Ok(SceneReconnectReport {
            welcome,
            resumed,
            snapshot_tick,
            reconcile,
            prediction_reset,
        })
    }

    /// Handles one message received on the live connection.
    pub(super) fn handle_server_message(
        &mut self,
        connection: &mut SecureConnection,
        message: ServerMessage,
        report: &mut SceneClientReport,
    ) -> Result<Handled, SceneNetError> {
        match message {
            ServerMessage::Snapshot(snapshot) => self.core.apply_snapshot(
                connection,
                &mut self.udp,
                snapshot,
                self.config.prediction.as_ref(),
                self.config.command_prediction.as_ref(),
                false,
                report,
            ),
            ServerMessage::UdpAccept { conn_id, addr } => {
                let Some(udp) = self.udp.as_mut() else {
                    return Err(SceneNetError::Protocol(
                        "unexpected udp accept: UDP is not configured".to_owned(),
                    ));
                };
                let Some(welcome) = self.core.welcome.as_ref() else {
                    return Err(SceneNetError::Protocol(
                        "udp accept received without a bound session".to_owned(),
                    ));
                };
                udp.on_accept(conn_id, addr, welcome.session, welcome.client_id)?;
                Ok(Handled::Ok)
            }
            ServerMessage::UdpDisable => {
                if let Some(udp) = self.udp.as_mut() {
                    udp.on_server_disable();
                }
                Ok(Handled::Ok)
            }
            ServerMessage::CommandAck(ack) => {
                report.command_acks += 1;
                self.core.last_command_ack = Some(ack);
                Ok(Handled::Ok)
            }
            ServerMessage::Reject(rejection) => {
                report.rejects += 1;
                self.core.last_reject = Some(rejection);
                Ok(Handled::Ok)
            }
            ServerMessage::Welcome(welcome) => {
                let same = self.core.welcome.as_ref().is_some_and(|current| {
                    current.client_id == welcome.client_id && current.session == welcome.session
                });
                if same {
                    Ok(Handled::Ok)
                } else {
                    Err(SceneNetError::Protocol(
                        "unexpected welcome on an established connection".to_owned(),
                    ))
                }
            }
        }
    }
}
