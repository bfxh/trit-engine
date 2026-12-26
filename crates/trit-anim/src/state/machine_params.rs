//! `AnimationStateMachine`: parameters and triggers.
//!
//! Split out of `state.rs` in round 107; same code, own module.

use super::*;

impl AnimationStateMachine {
    /// Sets a parameter from a [`ParameterValue`].
    ///
    /// Parameter names follow the shared name rule (1 to 64 bytes, no control
    /// characters). `Float` values must be finite. Changing a parameter to a
    /// different type is an error ([`AnimError::InvalidParameter`]); setting a
    /// new name beyond [`MAX_PARAMETERS`] returns
    /// [`AnimError::LimitExceeded`].
    pub fn set_parameter(&mut self, name: &str, value: ParameterValue) -> Result<(), AnimError> {
        validate_name("parameter name", name)?;
        let value = validate_parameter_value(name, value)?;
        if let Some(existing) = self.parameters.get(name) {
            if existing.kind() != value.kind() {
                return Err(AnimError::InvalidParameter {
                    name: name.to_owned(),
                    reason: format!(
                        "parameter is {}, cannot set {}",
                        existing.kind(),
                        value.kind()
                    ),
                });
            }
        } else if self.parameters.len() >= MAX_PARAMETERS {
            return Err(AnimError::LimitExceeded {
                what: "parameters",
                limit: MAX_PARAMETERS,
                actual: self.parameters.len() + 1,
            });
        }
        self.parameters.insert(name.to_owned(), value);
        Ok(())
    }

    /// Sets a `Bool` parameter (see [`Self::set_parameter`]).
    pub fn set_bool(&mut self, name: &str, value: bool) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Bool(value))
    }

    /// Sets a `Float` parameter (see [`Self::set_parameter`]); `value` must be
    /// finite.
    pub fn set_float(&mut self, name: &str, value: f64) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Float(value))
    }

    /// Looks up a parameter value.
    #[must_use]
    pub fn parameter(&self, name: &str) -> Option<ParameterValue> {
        self.parameters.get(name).copied()
    }

    /// All parameters in ascending name order.
    #[must_use]
    pub fn parameters(&self) -> &BTreeMap<String, ParameterValue> {
        &self.parameters
    }

    /// Marks the named trigger as pending.
    ///
    /// Trigger names are validated with the shared name rule and live in a
    /// set that is independent of the parameters: a trigger may share a name
    /// with a parameter and does not affect its type. Setting an already
    /// pending trigger is idempotent. At most [`MAX_TRIGGERS`] triggers can
    /// be pending at once.
    pub fn trigger(&mut self, name: &str) -> Result<(), AnimError> {
        validate_name("trigger name", name)?;
        if !self.triggers.contains(name) && self.triggers.len() >= MAX_TRIGGERS {
            return Err(AnimError::LimitExceeded {
                what: "triggers",
                limit: MAX_TRIGGERS,
                actual: self.triggers.len() + 1,
            });
        }
        self.triggers.insert(name.to_owned());
        Ok(())
    }

    /// Whether the named trigger is currently pending.
    #[must_use]
    pub fn is_trigger_set(&self, name: &str) -> bool {
        self.triggers.contains(name)
    }

    /// Pending trigger names in ascending order.
    #[must_use]
    pub fn pending_triggers(&self) -> Vec<&str> {
        self.triggers.iter().map(String::as_str).collect()
    }

    // ------------------------------------------------------------------
    // Playback
    // ------------------------------------------------------------------
}
