//! `AnimationGraph`: state-machine management.
//!
//! Split out of `graph.rs` in round 107; same code, own module.

use super::*;

impl AnimationGraph {
    /// Registers a state machine definition under `name`.
    ///
    /// # Errors
    ///
    /// - [`AnimError::InvalidName`]: the machine name violates the shared name
    ///   rule.
    /// - [`AnimError::InvalidGraph`]: a machine with this name is already
    ///   registered.
    /// - [`AnimError::LimitExceeded`]: more than [`MAX_GRAPH_MACHINES`]
    ///   machines.
    /// - Structural definition errors from
    ///   [`StateMachineDef::validate_structure`].
    pub fn add_state_machine(
        &mut self,
        name: &str,
        definition: StateMachineDef,
    ) -> Result<(), AnimError> {
        validate_name("state machine name", name)?;
        if self.state_machines.contains_key(name) {
            return Err(AnimError::InvalidGraph(format!(
                "state machine {name:?} is already registered"
            )));
        }
        definition.validate_structure()?;
        if self.state_machines.len() >= MAX_GRAPH_MACHINES {
            return Err(AnimError::LimitExceeded {
                what: "graph state machines",
                limit: MAX_GRAPH_MACHINES,
                actual: self.state_machines.len() + 1,
            });
        }
        self.state_machines.insert(name.to_owned(), definition);
        Ok(())
    }

    /// Removes and returns the state machine definition named `name`, if any.
    /// Layers referencing it fail [`Self::validate`] with
    /// [`AnimError::UnknownStateMachine`] until it is added again.
    pub fn remove_state_machine(&mut self, name: &str) -> Option<StateMachineDef> {
        self.state_machines.remove(name)
    }

    /// Looks up a state machine definition by name.
    #[must_use]
    pub fn state_machine(&self, name: &str) -> Option<&StateMachineDef> {
        self.state_machines.get(name)
    }

    /// State machine names in ascending order.
    #[must_use]
    pub fn state_machine_names(&self) -> Vec<&str> {
        self.state_machines.keys().map(String::as_str).collect()
    }

    // ------------------------------------------------------------------
    // Validation
    // ------------------------------------------------------------------
}
