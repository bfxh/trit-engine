//! Input validation / anti-cheat hooks for the scene server.
//!
//! A [`SceneInputValidator`] runs on the service thread after the session
//! binding, sequence and payload checks and **before** the configured
//! [`crate::SceneInputHandler`]. When it returns `Err(message)` the server
//! answers with `Reject { seq: Some(seq), code: PolicyRejected, message }`
//! (truncated to [`crate::MAX_SCENE_TEXT_BYTES`]), increments
//! `policy_rejects`, does not advance `last_input_seq`, does not call the
//! handler and leaves the runtime unchanged.
//!
//! Built-in validators:
//!
//! * [`VelocityLimitValidator`] — rejects kinematic payloads whose
//!   `"velocity_mm_s"` map entry is not a `Vec3i` or has an axis whose
//!   magnitude exceeds `max_speed_mm_s`.
//! * [`InputRateValidator`] — per-client per-tick input count and sequence
//!   jump limit (counts reset when the runtime tick changes).
//! * [`ValidatorChain`] — runs several validators in insertion order; the
//!   first error is returned.
//!
//! Validators are installed with
//! [`crate::SceneServerService::set_input_validator`] or
//! [`crate::SceneServerService::with_validator`]; closures with the same
//! signature implement the trait through a blanket implementation.

use std::collections::BTreeMap;

use trit_scene::ComponentValue;
use trit_scene_runtime::SceneRuntime;

use crate::scene_error::SceneNetError;
use crate::scene_kinematic::KINEMATIC_VELOCITY_KEY;
use crate::scene_wire::SceneClientId;

/// Hook that validates one session-bound input before it reaches the handler.
///
/// The service calls `validate` once per input that passed the sequence and
/// payload checks, in arrival order, on the service thread.
pub trait SceneInputValidator {
    /// Returns `Ok(())` to let the input through, or `Err(message)` to reject
    /// it with [`crate::SceneRejectCode::PolicyRejected`].
    fn validate(
        &mut self,
        runtime: &SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String>;
}

impl<F> SceneInputValidator for F
where
    F: FnMut(&SceneRuntime, SceneClientId, u64, &ComponentValue) -> Result<(), String>,
{
    fn validate(
        &mut self,
        runtime: &SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        self(runtime, client, seq, payload)
    }
}

impl SceneInputValidator for Box<dyn SceneInputValidator> {
    fn validate(
        &mut self,
        runtime: &SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        (**self).validate(runtime, client, seq, payload)
    }
}

/// Rejects kinematic payloads whose speed exceeds `max_speed_mm_s`.
///
/// When the payload is a `Map` containing `"velocity_mm_s"`, the value must
/// be a `Vec3i` and every axis must satisfy `|axis| <= max_speed_mm_s`;
/// payloads without that key (non-map payloads or other fields) pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VelocityLimitValidator {
    /// Largest absolute velocity accepted per axis, in millimetres per second.
    pub max_speed_mm_s: u64,
}

impl VelocityLimitValidator {
    /// Builds a validator for `max_speed_mm_s`.
    #[must_use]
    pub fn new(max_speed_mm_s: u64) -> Self {
        Self { max_speed_mm_s }
    }
}

impl SceneInputValidator for VelocityLimitValidator {
    fn validate(
        &mut self,
        _runtime: &SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        let Some(map) = payload.as_map() else {
            return Ok(());
        };
        let Some(value) = map.get(KINEMATIC_VELOCITY_KEY) else {
            return Ok(());
        };
        let Some(velocity) = value.as_vec3i() else {
            return Err(format!(
                "input {seq} from {client}: {KINEMATIC_VELOCITY_KEY:?} must be a Vec3i"
            ));
        };
        for (axis, component) in velocity.iter().enumerate() {
            if component.unsigned_abs() > self.max_speed_mm_s {
                return Err(format!(
                    "input {seq} from {client}: velocity axis {axis} value {component} exceeds limit {}",
                    self.max_speed_mm_s
                ));
            }
        }
        Ok(())
    }
}

/// Per-client input rate and sequence-jump limiter.
///
/// Counts inputs per client within one runtime tick (`max_inputs_per_tick`
/// must be non-zero) and rejects a sequence that jumps more than
/// `max_seq_jump` above the previous validated sequence of that client. The
/// first input of a client has no previous sequence and is never refused by
/// the jump rule (only by the rate limit); `max_seq_jump == 0` therefore
/// requires every later input to be exactly `previous + 1`. Rejected inputs do
/// not consume rate budget and do not update the previous sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputRateValidator {
    /// Maximum validated inputs per client per runtime tick.
    pub max_inputs_per_tick: u32,
    /// Maximum allowed sequence gap above the previous validated sequence.
    pub max_seq_jump: u64,
    windows: BTreeMap<SceneClientId, RateWindow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RateWindow {
    tick: u64,
    count: u32,
    last_seq: Option<u64>,
}

impl InputRateValidator {
    /// Builds a validator; `max_inputs_per_tick` must be non-zero.
    pub fn new(max_inputs_per_tick: u32, max_seq_jump: u64) -> Result<Self, SceneNetError> {
        if max_inputs_per_tick == 0 {
            return Err(SceneNetError::Config(
                "InputRateValidator max_inputs_per_tick must be non-zero".to_owned(),
            ));
        }
        Ok(Self {
            max_inputs_per_tick,
            max_seq_jump,
            windows: BTreeMap::new(),
        })
    }

    /// Clears all per-client counters.
    pub fn reset(&mut self) {
        self.windows.clear();
    }
}

impl SceneInputValidator for InputRateValidator {
    fn validate(
        &mut self,
        runtime: &SceneRuntime,
        client: SceneClientId,
        seq: u64,
        _payload: &ComponentValue,
    ) -> Result<(), String> {
        let tick = runtime.time().tick;
        let window = self.windows.entry(client).or_insert(RateWindow {
            tick,
            count: 0,
            last_seq: None,
        });
        if window.tick != tick {
            window.tick = tick;
            window.count = 0;
        }
        if window.count >= self.max_inputs_per_tick {
            return Err(format!(
                "input {seq} from {client}: rate limit of {} inputs per tick exceeded",
                self.max_inputs_per_tick
            ));
        }
        if let Some(previous) = window.last_seq {
            if seq > previous.saturating_add(self.max_seq_jump) {
                return Err(format!(
                    "input {seq} from {client}: sequence jump from {previous} exceeds {}",
                    self.max_seq_jump
                ));
            }
        }
        window.count += 1;
        window.last_seq = Some(match window.last_seq {
            Some(previous) => previous.max(seq),
            None => seq,
        });
        Ok(())
    }
}

/// Runs several validators in insertion order; all must pass and the first
/// error is returned unchanged.
#[derive(Default)]
pub struct ValidatorChain {
    validators: Vec<Box<dyn SceneInputValidator>>,
}

impl std::fmt::Debug for ValidatorChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValidatorChain")
            .field("validators", &self.validators.len())
            .finish()
    }
}

impl ValidatorChain {
    /// Creates an empty chain (accepts everything until validators are added).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends one validator.
    pub fn push(&mut self, validator: impl SceneInputValidator + 'static) -> &mut Self {
        self.validators.push(Box::new(validator));
        self
    }

    /// Builder-style append.
    #[must_use]
    pub fn with(mut self, validator: impl SceneInputValidator + 'static) -> Self {
        self.push(validator);
        self
    }

    /// Number of validators in the chain.
    pub fn len(&self) -> usize {
        self.validators.len()
    }

    /// Whether the chain has no validators.
    pub fn is_empty(&self) -> bool {
        self.validators.is_empty()
    }
}

impl SceneInputValidator for ValidatorChain {
    fn validate(
        &mut self,
        runtime: &SceneRuntime,
        client: SceneClientId,
        seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        for validator in &mut self.validators {
            validator.validate(runtime, client, seq, payload)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use trit_scene::{Scene, Transform};

    fn runtime(tick: u64) -> SceneRuntime {
        let mut scene = Scene::new();
        let entity = scene.spawn();
        scene
            .set_transform(entity, Transform::from_translation([0, 0, 0]))
            .unwrap();
        let runtime = SceneRuntime::new(scene, 16_666_666).unwrap();
        let mut runtime = runtime;
        runtime
            .set_time(trit_scene_runtime::SimTime {
                tick,
                elapsed_ns: tick * 16_666_666,
                delta_ns: 16_666_666,
                fixed_dt_ns: 16_666_666,
            })
            .unwrap();
        runtime
    }

    fn velocity(v: [i64; 3]) -> ComponentValue {
        let mut map = BTreeMap::new();
        map.insert("velocity_mm_s".to_owned(), ComponentValue::Vec3i(v));
        ComponentValue::Map(map)
    }

    #[test]
    fn velocity_limit_validator_checks_map_entries() {
        let runtime = runtime(0);
        let client = SceneClientId::new(1).unwrap();
        let mut validator = VelocityLimitValidator::new(1_000);
        assert!(validator
            .validate(&runtime, client, 1, &velocity([1000, -1000, 0]))
            .is_ok());
        assert!(validator
            .validate(&runtime, client, 2, &velocity([1001, 0, 0]))
            .is_err());
        assert!(validator
            .validate(&runtime, client, 3, &velocity([0, i64::MIN, 0]))
            .is_err());
        // Other payloads pass through.
        assert!(validator
            .validate(&runtime, client, 4, &ComponentValue::Int(5))
            .is_ok());
        let mut other = BTreeMap::new();
        other.insert("velocity_mm_s".to_owned(), ComponentValue::Int(1));
        assert!(validator
            .validate(&runtime, client, 5, &ComponentValue::Map(other))
            .is_err());
    }

    #[test]
    fn input_rate_validator_limits_count_and_sequence_jumps() {
        let rt = runtime(3);
        let client = SceneClientId::new(1).unwrap();
        let other = SceneClientId::new(2).unwrap();
        let mut validator = InputRateValidator::new(2, 3).unwrap();
        let payload = ComponentValue::Int(1);
        // seq 10 first input allowed, jump to 13 allowed (3), jump to 17 rejected.
        assert!(validator.validate(&rt, client, 10, &payload).is_ok());
        assert!(validator.validate(&rt, client, 13, &payload).is_ok());
        assert!(validator.validate(&rt, client, 17, &payload).is_err());
        // Third input in the same tick is rate limited even for a close seq.
        assert!(validator.validate(&rt, client, 14, &payload).is_err());
        // Other client has its own budget.
        assert!(validator.validate(&rt, other, 1, &payload).is_ok());
        // Next tick resets the count; the previous seq is still remembered.
        let next = runtime(4);
        assert!(validator.validate(&next, client, 14, &payload).is_ok());
        assert!(matches!(
            InputRateValidator::new(0, 1),
            Err(SceneNetError::Config(_))
        ));
    }

    #[test]
    fn validator_chain_runs_in_order_and_stops_at_first_error() {
        let runtime = runtime(0);
        let client = SceneClientId::new(1).unwrap();
        let mut chain = ValidatorChain::new()
            .with(VelocityLimitValidator::new(100))
            .with(InputRateValidator::new(1, 10).unwrap());
        assert_eq!(chain.len(), 2);
        assert!(!chain.is_empty());
        assert!(chain
            .validate(&runtime, client, 1, &velocity([50, 0, 0]))
            .is_ok());
        // Velocity is fine but the rate limit rejects the second input.
        let error = chain
            .validate(&runtime, client, 2, &velocity([50, 0, 0]))
            .unwrap_err();
        assert!(error.contains("rate limit"));
        // Velocity error comes first.
        let error = chain
            .validate(&runtime, client, 3, &velocity([500, 0, 0]))
            .unwrap_err();
        assert!(error.contains("exceeds limit"));
        // Closures implement the trait directly.
        let mut closure = |_rt: &SceneRuntime, _c: SceneClientId, seq: u64, _p: &ComponentValue| {
            if seq == 7 {
                Err("seven".to_owned())
            } else {
                Ok(())
            }
        };
        assert!(closure
            .validate(&runtime, client, 1, &ComponentValue::Null)
            .is_ok());
        assert!(closure
            .validate(&runtime, client, 7, &ComponentValue::Null)
            .is_err());
    }
}
