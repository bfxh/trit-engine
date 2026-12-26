//! `ClientCore`: the transport-independent client state machine and its vector helpers.
//!
//! Split out of `scene_client.rs` in round 107; same code, own module.

use super::*;

/// Client-side state preserved across reconnects.
#[derive(Clone)]
pub(super) struct ClientCore {
    pub(super) replicated: ReplicationSnapshot,
    pub(super) welcome: Option<SceneWelcome>,
    pub(super) predictor: Option<RollbackPredictor<EntityKinematicState>>,
    pub(super) command_predictor: Option<RollbackPredictor<SceneComponentState>>,
    pub(super) correction_mm: [i64; 3],
    pub(super) next_input_seq: u64,
    pub(super) acked_input_seq: u64,
    pub(super) last_ack_sent_tick: Option<u64>,
    pub(super) last_reconcile: Option<RollbackReport>,
    pub(super) last_command_reconcile: Option<RollbackReport>,
    pub(super) last_command_ack: Option<SceneCommandAck>,
    pub(super) last_reject: Option<SceneRejection>,
    pub(super) awaiting_full: bool,
}

impl ClientCore {
    pub(super) fn new() -> Self {
        Self {
            replicated: ReplicationSnapshot::new(0),
            welcome: None,
            predictor: None,
            command_predictor: None,
            correction_mm: [0; 3],
            next_input_seq: 1,
            acked_input_seq: 0,
            last_ack_sent_tick: None,
            last_reconcile: None,
            last_command_reconcile: None,
            last_command_ack: None,
            last_reject: None,
            awaiting_full: false,
        }
    }

    pub(super) fn session(&self) -> Option<SceneSessionToken> {
        self.welcome.as_ref().map(|welcome| welcome.session)
    }

    /// Highest sequence the predictor has issued, if a predictor exists.
    pub(super) fn predictor_sent_seq(&self) -> Option<u64> {
        let predictor = self.predictor.as_ref()?;
        Some(
            predictor
                .pending_seqs()
                .last()
                .copied()
                .unwrap_or_else(|| predictor.last_acked_seq()),
        )
    }

    /// Applies one snapshot message, sends `Ack` (or `RequestFull` on a delta
    /// base mismatch) and reconciles the optional predictor.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_snapshot(
        &mut self,
        connection: &mut SecureConnection,
        udp: &mut Option<ClientUdp>,
        message: SceneSnapshot,
        prediction: Option<&ScenePredictionConfig>,
        command_prediction: Option<&SceneComponentPredictionConfig>,
        require_full: bool,
        report: &mut SceneClientReport,
    ) -> Result<Handled, SceneNetError> {
        let session = self.session().ok_or_else(|| {
            SceneNetError::Protocol("snapshot received before a welcome was bound".to_owned())
        })?;
        let decoded = decode_encoded(&message.encoded).map_err(SceneNetError::Netcode)?;
        match decoded {
            DecodedSnapshot::Full(snapshot) => {
                if snapshot.tick != message.tick {
                    return Err(SceneNetError::Protocol(format!(
                        "snapshot tick {} does not match encoded full tick {}",
                        message.tick, snapshot.tick
                    )));
                }
                self.replicated = snapshot;
                self.awaiting_full = false;
                report.snapshots += 1;
                report.snapshots_full += 1;
            }
            DecodedSnapshot::Delta(delta) => {
                if require_full {
                    return Err(SceneNetError::Protocol(
                        "the first snapshot of a join or reconnect must be full".to_owned(),
                    ));
                }
                if self.replicated.tick != delta.base_tick {
                    report.base_mismatches += 1;
                    if self.awaiting_full {
                        return Ok(Handled::Ok);
                    }
                    match send_client_message(connection, &ClientMessage::RequestFull, session) {
                        Ok(()) => {
                            self.awaiting_full = true;
                            report.full_requests_sent += 1;
                            return Ok(Handled::Ok);
                        }
                        Err(error) => {
                            return Ok(Handled::TransportLost(format!(
                                "sending request full failed: {error}"
                            )));
                        }
                    }
                }
                if delta.tick != message.tick {
                    return Err(SceneNetError::Protocol(format!(
                        "snapshot tick {} does not match encoded delta tick {}",
                        message.tick, delta.tick
                    )));
                }
                let applied = delta
                    .apply(&self.replicated)
                    .map_err(SceneNetError::Netcode)?;
                if applied.tick != message.tick {
                    return Err(SceneNetError::Protocol(format!(
                        "applied delta tick {} does not match snapshot tick {}",
                        applied.tick, message.tick
                    )));
                }
                self.replicated = applied;
                self.awaiting_full = false;
                report.snapshots += 1;
                report.snapshots_delta += 1;
            }
        }
        if message.acked_input_seq > self.acked_input_seq {
            self.acked_input_seq = message.acked_input_seq;
        }
        match send_client_data(
            connection,
            udp,
            session,
            &ClientMessage::Ack { tick: message.tick },
        ) {
            Ok(()) => {
                report.acks_sent += 1;
                self.last_ack_sent_tick = Some(message.tick);
            }
            Err(error) => {
                return Ok(Handled::TransportLost(format!(
                    "sending ack failed: {error}"
                )));
            }
        }
        if let Some(prediction) = prediction {
            self.reconcile_prediction(prediction, message.acked_input_seq, message.tick, report)?;
        }
        if let Some(command_prediction) = command_prediction {
            self.reconcile_command_prediction(
                command_prediction,
                message.acked_input_seq,
                message.tick,
                report,
            )?;
        }
        Ok(Handled::Ok)
    }

    /// Reconciles (or initializes / discards) the predictor from the just
    /// applied snapshot.
    pub(super) fn reconcile_prediction(
        &mut self,
        prediction: &ScenePredictionConfig,
        acked_input_seq: u64,
        snapshot_tick: u64,
        report: &mut SceneClientReport,
    ) -> Result<(), SceneNetError> {
        let Some(components) = self.replicated.get(prediction.entity) else {
            if self.predictor.is_some() {
                self.predictor = None;
                self.correction_mm = [0; 3];
                report.prediction_resets += 1;
            }
            return Ok(());
        };
        let position_mm = match components.get(COMPONENT_TRANSFORM) {
            Some(value) => Transform::from_component_value(value)?.translation_mm,
            None => [0; 3],
        };
        let velocity_mm_s = components
            .get(&prediction.velocity_component)
            .and_then(ComponentValue::as_vec3i)
            .unwrap_or_else(|| {
                self.predictor
                    .as_ref()
                    .map_or([0; 3], |predictor| predictor.state().velocity_mm_s)
            });
        let baseline = EntityKinematicState::new(position_mm, velocity_mm_s);
        let config = RollbackConfig::new(prediction.fixed_dt_ns, prediction.max_pending)
            .map_err(SceneNetError::Rollback)?;
        let Some(predictor) = self.predictor.as_mut() else {
            let predictor = RollbackPredictor::new(baseline, snapshot_tick, config)
                .map_err(SceneNetError::Rollback)?;
            self.predictor = Some(predictor);
            self.correction_mm = [0; 3];
            return Ok(());
        };
        let old_state = predictor.state().clone();
        let old_visual = add3_saturating(old_state.position_mm, self.correction_mm);
        let outcome = predictor.on_authoritative(acked_input_seq, snapshot_tick, baseline.clone());
        match outcome {
            Ok(rollback) => {
                let new_predicted = predictor.state().position_mm;
                self.correction_mm = sub3_saturating(old_visual, new_predicted);
                self.last_reconcile = Some(rollback);
                report.reconcile = Some(rollback);
            }
            Err(RollbackError::AckBeyondSent { .. }) => {
                let previous_tick = predictor.predicted_tick();
                predictor.reset(baseline.clone(), snapshot_tick);
                let mispredicted = old_state != baseline;
                self.correction_mm = sub3_saturating(old_visual, baseline.position_mm);
                let rollback = RollbackReport {
                    acked_seq: acked_input_seq,
                    replayed_inputs: 0,
                    mispredicted,
                    previous_tick,
                    corrected_tick: snapshot_tick,
                };
                self.last_reconcile = Some(rollback);
                report.reconcile = Some(rollback);
                report.prediction_resets += 1;
            }
            Err(other) => return Err(SceneNetError::Rollback(other)),
        }
        Ok(())
    }

    /// Reconciles (or initializes) the component-command predictor from the
    /// just applied snapshot.
    pub(super) fn reconcile_command_prediction(
        &mut self,
        prediction: &SceneComponentPredictionConfig,
        acked_input_seq: u64,
        snapshot_tick: u64,
        report: &mut SceneClientReport,
    ) -> Result<(), SceneNetError> {
        let baseline = SceneComponentState::from_snapshot(&self.replicated);
        let config = RollbackConfig::new(DEFAULT_FIXED_DT_NS, prediction.max_pending)
            .map_err(SceneNetError::Rollback)?;
        let Some(predictor) = self.command_predictor.as_mut() else {
            let predictor = RollbackPredictor::new(baseline, snapshot_tick, config)
                .map_err(SceneNetError::Rollback)?;
            self.command_predictor = Some(predictor);
            return Ok(());
        };
        let old_state = predictor.state().clone();
        let outcome = predictor.on_authoritative(acked_input_seq, snapshot_tick, baseline.clone());
        match outcome {
            Ok(rollback) => {
                self.last_command_reconcile = Some(rollback);
                report.reconcile = Some(rollback);
            }
            Err(RollbackError::AckBeyondSent { .. }) => {
                let previous_tick = predictor.predicted_tick();
                predictor.reset(baseline.clone(), snapshot_tick);
                let mispredicted = old_state != baseline;
                let rollback = RollbackReport {
                    acked_seq: acked_input_seq,
                    replayed_inputs: 0,
                    mispredicted,
                    previous_tick,
                    corrected_tick: snapshot_tick,
                };
                self.last_command_reconcile = Some(rollback);
                report.reconcile = Some(rollback);
                report.prediction_resets += 1;
            }
            Err(other) => return Err(SceneNetError::Rollback(other)),
        }
        Ok(())
    }
}

pub(super) fn add3_saturating(a: [i64; 3], b: [i64; 3]) -> [i64; 3] {
    [
        a[0].saturating_add(b[0]),
        a[1].saturating_add(b[1]),
        a[2].saturating_add(b[2]),
    ]
}

pub(super) fn sub3_saturating(a: [i64; 3], b: [i64; 3]) -> [i64; 3] {
    [
        a[0].saturating_sub(b[0]),
        a[1].saturating_sub(b[1]),
        a[2].saturating_sub(b[2]),
    ]
}

pub(super) fn try_add3(a: [i64; 3], b: [i64; 3]) -> Option<[i64; 3]> {
    Some([
        a[0].checked_add(b[0])?,
        a[1].checked_add(b[1])?,
        a[2].checked_add(b[2])?,
    ])
}
