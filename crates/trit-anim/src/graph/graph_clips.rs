//! `AnimationGraph`: construction, clips and parameters.
//!
//! Split out of `graph.rs` in round 107; same code, own module.

use super::*;

impl AnimationGraph {
    /// Creates an empty graph with no clips, layers, machines or parameters.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    // ------------------------------------------------------------------
    // Clips
    // ------------------------------------------------------------------

    /// Registers a clip under its name, replacing and returning any previous
    /// clip with the same name.
    pub fn add_clip(&mut self, clip: AnimationClip) -> Option<AnimationClip> {
        self.clips.insert(clip.name().to_owned(), clip)
    }

    /// Removes and returns the clip registered under `name`, if any. Layers
    /// or states still referencing the name fail [`Self::validate`] with
    /// [`AnimError::UnknownClip`] until a clip with that name is added again.
    pub fn remove_clip(&mut self, name: &str) -> Option<AnimationClip> {
        self.clips.remove(name)
    }

    /// Looks up a registered clip by name.
    #[must_use]
    pub fn clip(&self, name: &str) -> Option<&AnimationClip> {
        self.clips.get(name)
    }

    /// Registered clip names in ascending order.
    #[must_use]
    pub fn clip_names(&self) -> Vec<&str> {
        self.clips.keys().map(String::as_str).collect()
    }

    // ------------------------------------------------------------------
    // Parameters
    // ------------------------------------------------------------------

    /// Sets a graph parameter (shared by tree layers and used as the default
    /// for every state machine instance).
    ///
    /// # Errors
    ///
    /// Same rules as [`AnimationStateMachine::set_parameter`]: shared name
    /// rule, finite floats, no type changes on an existing name, at most
    /// [`MAX_PARAMETERS`] parameters.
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

    /// Sets a `Bool` graph parameter (see [`Self::set_parameter`]).
    pub fn set_bool(&mut self, name: &str, value: bool) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Bool(value))
    }

    /// Sets a `Float` graph parameter (see [`Self::set_parameter`]).
    pub fn set_float(&mut self, name: &str, value: f64) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Float(value))
    }

    /// Looks up a graph parameter value.
    #[must_use]
    pub fn parameter(&self, name: &str) -> Option<ParameterValue> {
        self.parameters.get(name).copied()
    }

    /// All graph parameters in ascending name order.
    #[must_use]
    pub fn parameters(&self) -> &BTreeMap<String, ParameterValue> {
        &self.parameters
    }

    // ------------------------------------------------------------------
    // Layers
    // ------------------------------------------------------------------
}
