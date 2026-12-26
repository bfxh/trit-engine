//! `SceneClientService`: local velocity / command prediction.
//!
//! Split out of `scene_client.rs` in round 107; same code, own module.

use super::*;

impl SceneClientService {
    /// Predicts one local fixed step for `velocity_mm_s`, sends the matching
    /// kinematic input and returns its sequence number.
    ///
    /// Requires [`ScenePredictionConfig`] in the client configuration and an
    /// initialized predictor (at least one applied snapshot contained the
    /// prediction entity); otherwise [`SceneNetError::PredictionNotReady`]
    /// explains which condition is missing. The velocity is validated against
    /// the kinematic bounds ([`SceneNetError::InvalidInput`]); the payload is
    /// `Map { "velocity_mm_s": Vec3i(velocity_mm_s) }`. The predictor is
    /// advanced **before** the transport write: if writing fails, the input
    /// stays pending in the predictor (reconciled by the next snapshot after
    /// reconnect, never retransmitted), the state moves to `Disconnected` and
    /// the transport error is returned.
    pub fn predict_velocity(&mut self, velocity_mm_s: [i64; 3]) -> Result<u64, SceneNetError> {
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(SceneNetError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        if self.config.prediction.is_none() {
            return Err(SceneNetError::PredictionNotReady(
                "prediction is not configured".to_owned(),
            ));
        }
        let payload =
            build_kinematic_payload(velocity_mm_s).map_err(SceneNetError::InvalidInput)?;
        let session = self
            .core
            .session()
            .ok_or_else(|| SceneNetError::Protocol("client has no bound session".to_owned()))?;
        let sent = self.core.predictor_sent_seq().ok_or_else(|| {
            SceneNetError::PredictionNotReady(
                "prediction entity is not present in the latest snapshot".to_owned(),
            )
        })?;
        let expected_seq = sent
            .checked_add(1)
            .ok_or_else(|| SceneNetError::Protocol("input sequence exhausted".to_owned()))?;
        // Encode before touching the predictor so an encoding failure cannot
        // leave a predicted input that was never sent.
        let message = ClientMessage::Input {
            seq: expected_seq,
            payload,
        };
        encode_client_message(&message, session)?;
        let seq = {
            let Some(predictor) = self.core.predictor.as_mut() else {
                return Err(SceneNetError::PredictionNotReady(
                    "prediction entity is not present in the latest snapshot".to_owned(),
                ));
            };
            predictor
                .predict(EntityMoveInput::new(velocity_mm_s))
                .map_err(SceneNetError::Rollback)?
        };
        if seq != expected_seq {
            return Err(SceneNetError::Protocol(format!(
                "prediction sequence mismatch: expected {expected_seq}, got {seq}"
            )));
        }
        match self.connection.as_mut() {
            Some(connection) => {
                match send_client_data(connection, &mut self.udp, session, &message) {
                    Ok(()) => {
                        if seq >= self.core.next_input_seq {
                            self.core.next_input_seq = seq.checked_add(1).unwrap_or(seq);
                        }
                        Ok(seq)
                    }
                    Err(error) => {
                        self.lose_transport(format!("sending predicted input failed: {error}"));
                        Err(error)
                    }
                }
            }
            None => {
                self.lose_transport("connection missing".to_owned());
                Err(SceneNetError::Protocol("connection missing".to_owned()))
            }
        }
    }

    /// Predicts one generic component command locally, sends the matching
    /// input and returns its sequence number.
    ///
    /// Requires [`SceneClientConfig::command_prediction`] and an initialized
    /// command predictor (at least one applied snapshot has been received);
    /// otherwise [`SceneNetError::PredictionNotReady`] explains what is
    /// missing. Invalid commands fail with [`SceneNetError::InvalidInput`]
    /// before the predictor is touched.
    pub fn predict_command(
        &mut self,
        command: SceneComponentCommand,
    ) -> Result<u64, SceneNetError> {
        match self.state {
            ClientState::Closed => return Err(SceneNetError::Closed),
            ClientState::Joined => {}
            ClientState::Connecting | ClientState::Disconnected => {
                return Err(SceneNetError::Protocol(
                    "client is not connected".to_owned(),
                ));
            }
        }
        if self.config.command_prediction.is_none() {
            return Err(SceneNetError::PredictionNotReady(
                "component command prediction is not configured".to_owned(),
            ));
        }
        let payload = encode_component_command(&command)?;
        let session = self
            .core
            .session()
            .ok_or_else(|| SceneNetError::Protocol("client has no bound session".to_owned()))?;
        let sent = match self.core.command_predictor.as_ref() {
            Some(predictor) => predictor
                .pending_seqs()
                .last()
                .copied()
                .unwrap_or_else(|| predictor.last_acked_seq()),
            None => {
                return Err(SceneNetError::PredictionNotReady(
                    "the component command predictor has not been initialized by a snapshot"
                        .to_owned(),
                ));
            }
        };
        let expected_seq = sent
            .checked_add(1)
            .ok_or_else(|| SceneNetError::Protocol("input sequence exhausted".to_owned()))?;
        let message = ClientMessage::Input {
            seq: expected_seq,
            payload,
        };
        encode_client_message(&message, session)?;
        let seq = {
            let predictor = self.core.command_predictor.as_mut().ok_or_else(|| {
                SceneNetError::PredictionNotReady(
                    "the component command predictor has not been initialized by a snapshot"
                        .to_owned(),
                )
            })?;
            predictor
                .predict(command)
                .map_err(SceneNetError::Rollback)?
        };
        if seq != expected_seq {
            return Err(SceneNetError::Protocol(format!(
                "prediction sequence mismatch: expected {expected_seq}, got {seq}"
            )));
        }
        match self.connection.as_mut() {
            Some(connection) => {
                match send_client_data(connection, &mut self.udp, session, &message) {
                    Ok(()) => {
                        if seq >= self.core.next_input_seq {
                            self.core.next_input_seq = seq.checked_add(1).unwrap_or(seq);
                        }
                        Ok(seq)
                    }
                    Err(error) => {
                        self.lose_transport(format!("sending predicted command failed: {error}"));
                        Err(error)
                    }
                }
            }
            None => {
                self.lose_transport("connection missing".to_owned());
                Err(SceneNetError::Protocol("connection missing".to_owned()))
            }
        }
    }
}
