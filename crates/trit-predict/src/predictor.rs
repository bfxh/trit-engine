//! `Predictor`, its impl and fixed-point step helpers.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Client-side predictor and reconciler for one local player session.
///
/// Created from the server's [`Welcome`]; see the [module documentation](self)
/// for the model, calling sequence and non-goals.
#[derive(Clone, Debug)]
pub struct Predictor {
    pub(super) welcome: Welcome,
    pub(super) config: PredictionConfig,
    pub(super) next_seq: u64,
    pub(super) pending: VecDeque<PendingInput>,
    pub(super) predicted_center_mm: Option<[i64; 3]>,
    pub(super) correction_mm: [i64; 3],
    pub(super) authoritative_center_mm: Option<[i64; 3]>,
    pub(super) last_authoritative_tick: Option<u64>,
    pub(super) last_acked_seq: Option<u64>,
}

impl Predictor {
    /// Bind a predictor to a `Welcome` and configuration.
    ///
    /// The welcome must have a non-zero client id, a non-zero body id and a
    /// non-zero session token (the same shape trit-link's authority issues);
    /// otherwise [`PredictionError::InvalidWelcome`] is returned. The
    /// configuration is validated first ([`PredictionError::InvalidConfig`]).
    ///
    /// The predicted centre starts unknown and stays `None` until the first
    /// successful [`Predictor::on_snapshot`].
    pub fn new(welcome: &Welcome, config: PredictionConfig) -> Result<Self, PredictionError> {
        config.validate()?;
        if welcome.client.is_none() || welcome.body == 0 || welcome.session.is_none() {
            return Err(PredictionError::InvalidWelcome);
        }
        Ok(Self {
            welcome: welcome.clone(),
            config,
            next_seq: 1,
            pending: VecDeque::new(),
            predicted_center_mm: None,
            correction_mm: [0; 3],
            authoritative_center_mm: None,
            last_authoritative_tick: None,
            last_acked_seq: None,
        })
    }

    /// The bound `Welcome`.
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// The configuration in force.
    pub fn config(&self) -> &PredictionConfig {
        &self.config
    }

    /// Sequence number the next [`Predictor::predict`] call will use.
    ///
    /// Starts at `1` and increases by one per successful prediction.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Unacknowledged inputs in ascending sequence order, oldest first.
    pub fn pending(&self) -> &VecDeque<PendingInput> {
        &self.pending
    }

    /// Number of unacknowledged inputs held for replay.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Whether an authoritative snapshot has been reconciled yet.
    pub fn has_authoritative(&self) -> bool {
        self.predicted_center_mm.is_some()
    }

    /// Predicted local-player centre, or `None` before the first snapshot.
    ///
    /// This is the authoritative base plus the replayed pending inputs; it
    /// excludes the visual correction.
    pub fn predicted_center_mm(&self) -> Option<[i64; 3]> {
        self.predicted_center_mm
    }

    /// Local-player centre of the most recently reconciled authoritative
    /// snapshot, or `None` before the first snapshot.
    pub fn authoritative_center_mm(&self) -> Option<[i64; 3]> {
        self.authoritative_center_mm
    }

    /// Authority tick of the most recently reconciled snapshot, or `None`
    /// before the first snapshot.
    pub fn last_authoritative_tick(&self) -> Option<u64> {
        self.last_authoritative_tick
    }

    /// Highest acknowledged input sequence seen in a reconciled snapshot (`0`
    /// means the server has applied no input), or `None` before the first
    /// snapshot.
    pub fn acked_seq(&self) -> Option<u64> {
        self.last_acked_seq
    }

    /// Current visual offset added to the predicted centre.
    pub fn correction_mm(&self) -> [i64; 3] {
        self.correction_mm
    }

    /// Visual centre: predicted centre plus the current correction.
    ///
    /// `None` before the first snapshot. Successful [`Predictor::predict`] and
    /// [`Predictor::on_snapshot`] calls keep the sum representable in `i64`, so
    /// `None` after the first snapshot cannot occur in normal operation; use
    /// [`Predictor::try_visual_center_mm`] for an explicit error instead of an
    /// option.
    pub fn visual_center_mm(&self) -> Option<[i64; 3]> {
        self.try_visual_center_mm().ok()
    }

    /// Fallible form of [`Predictor::visual_center_mm`].
    ///
    /// Returns [`PredictionError::NoAuthoritativeState`] before the first
    /// snapshot and [`PredictionError::CoordinateOverflow`] if the sum of
    /// predicted centre and correction does not fit in `i64` (prevented by the
    /// state-update checks, so this is purely defensive).
    pub fn try_visual_center_mm(&self) -> Result<[i64; 3], PredictionError> {
        let predicted = self
            .predicted_center_mm
            .ok_or(PredictionError::NoAuthoritativeState)?;
        center_from_i128(add_center(predicted, self.correction_mm))
    }

    /// Predict one local tick and return the `Input` to send.
    ///
    /// In order, the call:
    ///
    /// 1. Refuses with [`PredictionError::NoAuthoritativeState`] if no snapshot
    ///    has been reconciled yet.
    /// 2. Refuses with [`PredictionError::PendingFull`] if `pending.len() >=
    ///    max_pending`.
    /// 3. Refuses with [`PredictionError::SeqExhausted`] if the sequence
    ///    counter cannot be incremented after this input (`next_seq` is
    ///    `u64::MAX`; that value is never issued).
    /// 4. Clamps each velocity axis to `[-max_speed_mm_s, max_speed_mm_s]` with
    ///    `i64::clamp`, exactly like the authority's command clamp (so
    ///    `i64::MIN` clamps safely to `-max_speed_mm_s` without negation).
    /// 5. Advances the predicted centre by one free-body tick of the clamped
    ///    velocity using the authority's integer formula, and checks that both
    ///    the new predicted centre and `new predicted + current correction`
    ///    fit in `i64` ([`PredictionError::CoordinateOverflow`] otherwise).
    /// 6. Commits the new centre, pushes the input onto the pending queue,
    ///    advances `next_seq`, and returns
    ///    `Input { client, session, seq, velocity_mm_s: clamped, action:
    ///    Action::None }`.
    ///
    /// Every error is atomic: no sequence is consumed, no pending input is
    /// added, the centre and correction are untouched. The predictor performs
    /// no I/O and does not send anything; the caller owns transport, including
    /// resending the same `Input` (same `seq`, without calling `predict` again)
    /// after a drop or a rejection, and dropping it when superseded. One
    /// successful call is exactly one locally simulated tick.
    pub fn predict(&mut self, velocity_mm_s: [i64; 3]) -> Result<Input, PredictionError> {
        let predicted = self
            .predicted_center_mm
            .ok_or(PredictionError::NoAuthoritativeState)?;
        if self.pending.len() >= self.config.max_pending {
            return Err(PredictionError::PendingFull {
                limit: self.config.max_pending,
            });
        }
        let following_seq = self
            .next_seq
            .checked_add(1)
            .ok_or(PredictionError::SeqExhausted)?;

        let clamped = self.config.clamp_velocity(velocity_mm_s);
        let dt_ns = self.config.dt_ns;

        let next_predicted = [
            i128::from(predicted[0]) + step_mm(clamped[0], dt_ns),
            i128::from(predicted[1]) + step_mm(clamped[1], dt_ns),
            i128::from(predicted[2]) + step_mm(clamped[2], dt_ns),
        ];
        let next_predicted_i64 = center_from_i128(next_predicted)?;
        // Keep `predicted + correction` representable at all times so the
        // visual getters can never overflow.
        let next_visual = [
            next_predicted[0] + i128::from(self.correction_mm[0]),
            next_predicted[1] + i128::from(self.correction_mm[1]),
            next_predicted[2] + i128::from(self.correction_mm[2]),
        ];
        center_from_i128(next_visual)?;

        let input = Input {
            client: self.welcome.client,
            session: self.welcome.session,
            seq: self.next_seq,
            velocity_mm_s: clamped,
            action: Action::None,
        };

        self.next_seq = following_seq;
        self.predicted_center_mm = Some(next_predicted_i64);
        self.pending.push_back(PendingInput {
            seq: input.seq,
            velocity_mm_s: clamped,
        });
        Ok(input)
    }

    /// Validate an authoritative snapshot, reconcile the prediction and update
    /// the visual correction.
    ///
    /// # Validation
    ///
    /// In order, the snapshot is refused without changing any state when:
    ///
    /// * `snapshot.client` differs from the welcome client
    ///   ([`PredictionError::WrongClient`]);
    /// * `snapshot.session` differs from the welcome session
    ///   ([`PredictionError::WrongSession`]);
    /// * `snapshot.tick` is lower than the last reconciled tick, or lower than
    ///   the welcome tick before any snapshot was reconciled
    ///   ([`PredictionError::SnapshotRegressed`] with `previous` set to that
    ///   lower bound);
    /// * the player list has no entry for the bound client
    ///   ([`PredictionError::MissingPlayer`]);
    /// * that entry's `body` differs from the welcome body
    ///   ([`PredictionError::BodyMismatch`]);
    /// * that entry has `connected == false` ([`PredictionError::Disconnected`]).
    ///
    /// A snapshot with the same tick as the last reconciled one is accepted:
    /// reconciliation is computed from the snapshot's authoritative centre and
    /// the current pending queue, so replaying an unchanged snapshot leaves the
    /// state unchanged. `snapshot_seq` is reported but not tracked or
    /// validated. Other players in the snapshot are ignored, and the snapshot's
    /// `velocity_mm_s` is not used: the authoritative centre already includes
    /// the tick the server just ran, and each pending input supplies its own
    /// velocity for its future tick.
    ///
    /// # Reconciliation
    ///
    /// 1. `acked_seq = own.last_seq`.
    /// 2. Pending inputs with `seq <= acked_seq` are pruned (counted in
    ///    [`ReconcileReport::pruned`]) and never replayed; those with
    ///    `seq > acked_seq` are kept and replayed in order.
    /// 3. Starting from `own.center_mm`, each kept pending input advances the
    ///    centre by one free-body tick of its clamped velocity, producing
    ///    `new_predicted`.
    /// 4. `old_visual` is the previous predicted centre plus the previous
    ///    correction, or `new_predicted` on the first snapshot.
    /// 5. `new_correction = old_visual - new_predicted`, so
    ///    `new_predicted + new_correction == old_visual`: the visual centre is
    ///    preserved across reconciliation and then decays towards the prediction
    ///    through [`Predictor::decay_correction`].
    /// 6. `divergence = new_predicted - previous_predicted` (`[0, 0, 0]` on the
    ///    first snapshot).
    ///
    /// All arithmetic runs in `i128` first; if any predicted centre, correction,
    /// divergence or visual sum does not fit in `i64` the call returns
    /// [`PredictionError::CoordinateOverflow`] and changes nothing (tick,
    /// pending queue, centre, correction and `acked_seq` all stay as they
    /// were).
    ///
    /// On success the snapshot becomes the authoritative base until the next
    /// snapshot. With no pending inputs left, `predicted_center_mm` equals
    /// `authoritative_center_mm`.
    pub fn on_snapshot(&mut self, snapshot: &Snapshot) -> Result<ReconcileReport, PredictionError> {
        let client = self.welcome.client;
        let session = self.welcome.session;
        let body = self.welcome.body;

        if snapshot.client != client {
            return Err(PredictionError::WrongClient {
                expected: client,
                got: snapshot.client,
            });
        }
        if snapshot.session != session {
            return Err(PredictionError::WrongSession {
                expected: session,
                got: snapshot.session,
            });
        }
        let lowest_tick = self.last_authoritative_tick.unwrap_or(self.welcome.tick);
        if snapshot.tick < lowest_tick {
            return Err(PredictionError::SnapshotRegressed {
                previous: lowest_tick,
                got: snapshot.tick,
            });
        }
        let Some(own) = snapshot
            .players
            .iter()
            .find(|player| player.client == client)
        else {
            return Err(PredictionError::MissingPlayer { client });
        };
        if own.body != body {
            return Err(PredictionError::BodyMismatch {
                expected: body,
                got: own.body,
            });
        }
        if !own.connected {
            return Err(PredictionError::Disconnected { client });
        }

        let acked_seq = own.last_seq;
        let mut kept = VecDeque::with_capacity(self.pending.len());
        let mut pruned = 0usize;
        for pending in &self.pending {
            if pending.seq <= acked_seq {
                pruned += 1;
            } else {
                kept.push_back(*pending);
            }
        }

        // Replay the still-unacknowledged inputs from the authoritative base,
        // one free-body tick each, entirely in i128 before any state change.
        let dt_ns = self.config.dt_ns;
        let mut replayed_center = [
            i128::from(own.center_mm[0]),
            i128::from(own.center_mm[1]),
            i128::from(own.center_mm[2]),
        ];
        for pending in &kept {
            for axis in 0..3 {
                replayed_center[axis] += step_mm(pending.velocity_mm_s[axis], dt_ns);
            }
        }
        let predicted = center_from_i128(replayed_center)?;

        let previous_predicted = self.predicted_center_mm;
        let old_visual = match previous_predicted {
            Some(previous) => center_from_i128(add_center(previous, self.correction_mm))?,
            None => predicted,
        };
        let correction = center_from_i128([
            i128::from(old_visual[0]) - i128::from(predicted[0]),
            i128::from(old_visual[1]) - i128::from(predicted[1]),
            i128::from(old_visual[2]) - i128::from(predicted[2]),
        ])?;
        let visual = center_from_i128(add_center(predicted, correction))?;
        let divergence = match previous_predicted {
            Some(previous) => center_from_i128([
                i128::from(predicted[0]) - i128::from(previous[0]),
                i128::from(predicted[1]) - i128::from(previous[1]),
                i128::from(predicted[2]) - i128::from(previous[2]),
            ])?,
            None => [0; 3],
        };

        let report = ReconcileReport {
            tick: snapshot.tick,
            snapshot_seq: snapshot.snapshot_seq,
            acked_seq,
            pruned,
            replayed: kept.len(),
            authoritative_center_mm: own.center_mm,
            predicted_center_mm: predicted,
            previous_predicted_center_mm: previous_predicted,
            divergence_mm: divergence,
            correction_mm: correction,
            visual_center_mm: visual,
        };

        self.pending = kept;
        self.predicted_center_mm = Some(predicted);
        self.correction_mm = correction;
        self.authoritative_center_mm = Some(own.center_mm);
        self.last_authoritative_tick = Some(snapshot.tick);
        self.last_acked_seq = Some(match self.last_acked_seq {
            Some(previous) => previous.max(acked_seq),
            None => acked_seq,
        });
        Ok(report)
    }

    /// Halve every correction component toward zero once and return the
    /// remaining correction.
    ///
    /// Integer division truncates toward zero, so `1` and `-1` become `0`,
    /// `-3` becomes `-1`, and the correction reaches zero in finitely many
    /// calls. The predicted centre is untouched, so the visual centre moves
    /// toward it. The caller chooses the cadence (once per render frame or per
    /// fixed step); no wall clock is read. Calling it before the first snapshot
    /// is a no-op that returns `[0, 0, 0]`.
    pub fn decay_correction(&mut self) -> [i64; 3] {
        for component in &mut self.correction_mm {
            *component /= 2;
        }
        self.correction_mm
    }

    /// Drop the visual correction immediately, snapping the visual centre onto
    /// the predicted centre.
    pub fn clear_correction(&mut self) {
        self.correction_mm = [0; 3];
    }
}

/// One free-body tick: `velocity_mm_s * dt_ns / 1_000_000_000` rounded to the
/// nearest millimetre, exact halves away from zero, matching the authority's
/// integer integration. Computed in `i128`; the result is in `i128` so the
/// caller decides how overflow is reported.
pub(super) fn step_mm(velocity_mm_s: i64, dt_ns: u64) -> i128 {
    let numerator = i128::from(velocity_mm_s) * i128::from(dt_ns);
    let half = 500_000_000i128;
    if numerator >= 0 {
        (numerator + half) / 1_000_000_000
    } else {
        (numerator - half) / 1_000_000_000
    }
}

/// Componentwise `a + b` in `i128`, so the addition cannot overflow.
pub(super) fn add_center(a: [i64; 3], b: [i64; 3]) -> [i128; 3] {
    [
        i128::from(a[0]) + i128::from(b[0]),
        i128::from(a[1]) + i128::from(b[1]),
        i128::from(a[2]) + i128::from(b[2]),
    ]
}

/// Convert a centre from `i128` to `i64`, reporting
/// [`PredictionError::CoordinateOverflow`] instead of wrapping or saturating.
pub(super) fn center_from_i128(center: [i128; 3]) -> Result<[i64; 3], PredictionError> {
    Ok([
        i64::try_from(center[0]).map_err(|_| PredictionError::CoordinateOverflow)?,
        i64::try_from(center[1]).map_err(|_| PredictionError::CoordinateOverflow)?,
        i64::try_from(center[2]).map_err(|_| PredictionError::CoordinateOverflow)?,
    ])
}
