//! **L3 · predict** — client-side movement prediction, authoritative
//! reconciliation and visual smoothing offsets for [`trit_link`] sessions.
//!
//! [`Predictor`] binds to the [`Welcome`] issued by a trit-link authority and
//! consumes that authority's full [`Snapshot`] messages. It predicts only the
//! local player's free translational motion for upcoming ticks and reconciles
//! each authoritative snapshot against that prediction. It never modifies the
//! authority, never writes to the network and never invents authoritative
//! state.
//!
//! # Prediction model
//!
//! The authoritative server moves a player body once per tick: it writes the
//! clamp of the latest applied command velocity into the body (or `[0, 0, 0]`
//! when no command is applied and the idle policy zeroes it), advances the
//! world by the fixed `dt_ns`, and copies the resulting box centre back to the
//! body. For an unobstructed body that step is, per axis:
//!
//! ```text
//! n = velocity_mm_s * dt_ns                    (exact integer, i128)
//! step_mm = (n + 500_000_000) / 1_000_000_000  if n >= 0
//!         = (n - 500_000_000) / 1_000_000_000  if n < 0
//! center_mm += step_mm
//! ```
//!
//! Integer division truncates toward zero, so `step_mm` is
//! `velocity_mm_s * dt_ns / 1_000_000_000` rounded to the nearest millimetre
//! with exact halves rounded away from zero. No residual is carried between
//! ticks: every tick rounds its own displacement. [`Predictor`] reproduces this
//! formula exactly using integer arithmetic only (no floating point), with
//! `i128` intermediates so no intermediate wraps.
//!
//! Each call to [`Predictor::predict`] is one local tick: it clamps the
//! velocity per axis to `[-max_speed_mm_s, max_speed_mm_s]` (the same clamp the
//! authority applies to submitted commands), advances the predicted centre by
//! one step, records the input as pending and returns the [`Input`] for the
//! caller to send. Prediction starts only after the first authoritative
//! snapshot; before that the centre is unknown.
//!
//! # Reconciliation
//!
//! [`Predictor::on_snapshot`] validates the snapshot, takes the local player's
//! authoritative centre from it as the new base and replays every still
//! unacknowledged pending input (`seq > own.last_seq`), one tick per input, in
//! sequence order. Pending inputs with `seq <= own.last_seq` are removed
//! without replay: an acknowledged input is already inside the authoritative
//! centre, and an input the server skipped (superseded by a newer sequence or
//! dropped) can never be applied later, so replaying it would be wrong.
//!
//! The resulting centre is the new `predicted_center_mm`. Because snapshots
//! arrive asynchronously the corrected prediction can jump. To keep rendering
//! continuous, the predictor stores a visual offset:
//!
//! ```text
//! old_visual = previous predicted centre + previous correction
//! correction = old_visual - new predicted centre
//! visual     = new predicted centre + correction      (= old_visual)
//! ```
//!
//! [`Predictor::decay_correction`] halves each correction component toward zero
//! (integer truncation: `-1` becomes `0`, `-3` becomes `-1`) once per call, so
//! the caller chooses the cadence (per render frame or per fixed step) with no
//! wall clock; the visual centre then converges on the predicted centre.
//! [`Predictor::clear_correction`] snaps it immediately.
//!
//! # Scope and non-goals
//!
//! * Only the local player's own body is predicted. Other players in a snapshot
//!   are ignored; there is no remote-player prediction, interpolation or
//!   rollback.
//! * Only free translational movement is predicted. Static geometry, moving
//!   platforms, blocks by other bodies, rotation and any other solver response
//!   are not simulated here; the authoritative snapshot overrides the
//!   prediction and the difference becomes visual correction. With an
//!   obstructed body the prediction is optimistic until the next snapshot
//!   corrects it.
//! * A pending input is modelled as one future tick in which the server applies
//!   that command. If the server instead supersedes or drops the command
//!   (several commands queued before one tick, per-tick command budget
//!   exhausted, a transport loss followed by a newer input, or an idle tick
//!   before the command arrives), the next snapshot disagrees and
//!   reconciliation fixes the predicted centre and visual offset.
//! * No other entity is rolled back, no world or physics state is owned, and no
//!   network I/O is performed. The caller sends the returned [`Input`] and feeds
//!   the resulting snapshots back.
//!
//! # Calling sequence and retransmission
//!
//! 1. Build a [`Predictor`] from the `Welcome` and a [`PredictionConfig`] built
//!    from the server's `dt_ns` and `max_speed_mm_s` (for example with
//!    [`PredictionConfig::from_server_config`]).
//! 2. Feed the first snapshot to [`Predictor::on_snapshot`] to establish the
//!    authoritative centre.
//! 3. Once per fixed client tick call [`Predictor::predict`] with the desired
//!    velocity and send the returned [`Input`] unchanged. `predict` performs no
//!    network I/O. If the transport drops the frame, resend that same `Input`
//!    (same `seq`) without calling `predict` again; calling `predict` again
//!    would consume a new sequence and advance the prediction by another tick.
//!    If the server rejects an input (for example its queue is full), do not
//!    predict a second time for the same tick: retry the same frame once the
//!    server can accept it, or let the next snapshot reconcile.
//! 4. Feed every snapshot addressed to this session to
//!    [`Predictor::on_snapshot`], inspect the returned [`ReconcileReport`], and
//!    call [`Predictor::decay_correction`] once per render frame or fixed step.
//! 5. Render at [`Predictor::visual_center_mm`] (predicted centre plus the
//!    decaying correction); read [`Predictor::predicted_center_mm`] for the
//!    unsmoothed prediction.
//!
//! All state-changing calls validate and compute first and commit last: on any
//! error the predictor is exactly as it was before the call.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::VecDeque;
use std::fmt;

use trit_link::{
    Action, ClientId, Input, ServerConfig, SessionToken, Snapshot, Welcome, DEFAULT_DT_NS,
    DEFAULT_MAX_SPEED_MM_S,
};

mod predictor;
mod types;

pub use self::predictor::Predictor;
pub use self::types::{
    PendingInput, PredictionConfig, PredictionError, ReconcileReport, DEFAULT_MAX_PENDING,
    MAX_CONFIG_DT_NS, MAX_CONFIG_PENDING, MAX_CONFIG_SPEED_MM_S,
};

#[cfg(test)]
mod tests;
