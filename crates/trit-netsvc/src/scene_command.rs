//! Generic component commands: server input handler, client prediction state
//! and strict payload encoding for the scene service.
//!
//! [`SceneComponentCommand`] is the generic command vocabulary used by the
//! data-driven client prediction mode and by [`SceneCommandInputHandler`]:
//!
//! * `SetComponent { entity, name, value }` sets one component on an existing
//!   entity.
//! * `RemoveComponent { entity, name }` removes one component from an existing
//!   entity (removing an absent component is a no-op).
//! * `UpsertEntity { entity, components }` creates an entity in the client's
//!   predicted [`SceneComponentState`] (or replaces its component map). The
//!   authoritative [`SceneCommandInputHandler`] **rejects** upserts for
//!   entities that do not exist in `runtime.scene()`, because the runtime scene
//!   owns entity id allocation; such a prediction is corrected by the next
//!   authoritative snapshot.
//!
//! Unlike the kinematic mode, component commands do not depend on a fixed
//! time step: `Predictable::advance` ignores `dt_ns` and applies the command
//! atomically (the state is only replaced on success). The client keeps a
//! `RollbackPredictor<SceneComponentState>` initialized from the first
//! replicated snapshot and reconciled with `on_authoritative(acked_input_seq,
//! snapshot.tick, SceneComponentState::from_snapshot(&replicated))` on every
//! applied snapshot, so partially acknowledged commands are replayed and
//! mispredictions are corrected. Kinematic prediction and command prediction
//! are mutually exclusive on one client because both share the session input
//! sequence space ([`crate::SceneClientConfig::validate`] rejects enabling
//! both).
//!
//! # Payload encoding
//!
//! [`encode_component_command`] encodes a command as a [`ComponentValue::Map`]
//! that is sent as the `Input::payload`:
//!
//! * `SetComponent`: `{ "op": "set", "entity": Int, "component": Text,
//!   "value": <value> }`
//! * `RemoveComponent`: `{ "op": "remove", "entity": Int, "component": Text }`
//! * `UpsertEntity`: `{ "op": "upsert", "entity": Int,
//!   "components": Map<name, value> }`
//!
//! [`decode_component_command`] is strict: the payload must be a map with
//! exactly the documented keys, `entity` must be a positive integer that fits
//! an [`EntityId`], `component`/component names must be valid component names
//! and every value must pass [`ComponentValue::validate`]. Any other shape is
//! rejected with [`SceneNetError::InvalidInput`].

use std::collections::BTreeMap;

use trit_netcode::{
    Predictable, ReplicationSnapshot, RollbackError, DEFAULT_MAX_PENDING,
    MAX_COMPONENTS_PER_ENTITY, MAX_PENDING_INPUTS, MAX_SNAPSHOT_ENTITIES,
};
use trit_scene::{is_valid_component_name, ComponentValue, EntityId, SceneError};
use trit_scene_runtime::SceneRuntime;

use crate::scene_error::SceneNetError;
use crate::scene_server::SceneInputHandler;

/// Configuration of generic component-command prediction on the client.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneComponentPredictionConfig {
    /// Maximum number of unacknowledged commands kept for replay
    /// (`1..=MAX_PENDING_INPUTS`); defaults to `DEFAULT_MAX_PENDING` (256).
    pub max_pending: usize,
}

impl Default for SceneComponentPredictionConfig {
    fn default() -> Self {
        Self {
            max_pending: DEFAULT_MAX_PENDING,
        }
    }
}

impl SceneComponentPredictionConfig {
    /// Builds a configuration with the given pending capacity.
    pub fn new(max_pending: usize) -> Result<Self, SceneNetError> {
        let config = Self { max_pending };
        config.validate()?;
        Ok(config)
    }

    /// Checks that `max_pending` is in `1..=MAX_PENDING_INPUTS`.
    pub fn validate(&self) -> Result<(), SceneNetError> {
        if self.max_pending == 0 || self.max_pending > MAX_PENDING_INPUTS {
            return Err(SceneNetError::Config(format!(
                "command prediction max_pending {} is outside 1..={MAX_PENDING_INPUTS}",
                self.max_pending
            )));
        }
        Ok(())
    }
}

/// One generic component command (client input / predicted state transition).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneComponentCommand {
    /// Sets `name` to `value` on the existing `entity`.
    SetComponent {
        /// Target entity (non-zero).
        entity: EntityId,
        /// Valid component name.
        name: String,
        /// Valid component value.
        value: ComponentValue,
    },
    /// Removes `name` from the existing `entity` (no-op when absent).
    RemoveComponent {
        /// Target entity (non-zero).
        entity: EntityId,
        /// Valid component name.
        name: String,
    },
    /// Creates or replaces an entity in a predicted [`SceneComponentState`].
    UpsertEntity {
        /// Target entity (non-zero).
        entity: EntityId,
        /// Complete component map for the entity.
        components: BTreeMap<String, ComponentValue>,
    },
}

/// Validates the structure, names, entity id and values of a command.
fn validate_command(command: &SceneComponentCommand) -> Result<(), String> {
    let validate_entry = |name: &str, value: &ComponentValue| -> Result<(), String> {
        if !is_valid_component_name(name) {
            return Err(format!("invalid component name {name:?}"));
        }
        value
            .validate()
            .map_err(|error| format!("invalid value for component {name:?}: {error}"))
    };
    match command {
        SceneComponentCommand::SetComponent {
            entity,
            name,
            value,
        } => {
            if !entity.is_valid() {
                return Err("entity id must be non-zero".to_owned());
            }
            validate_entry(name, value)
        }
        SceneComponentCommand::RemoveComponent { entity, name } => {
            if !entity.is_valid() {
                return Err("entity id must be non-zero".to_owned());
            }
            if !is_valid_component_name(name) {
                return Err(format!("invalid component name {name:?}"));
            }
            Ok(())
        }
        SceneComponentCommand::UpsertEntity { entity, components } => {
            if !entity.is_valid() {
                return Err("entity id must be non-zero".to_owned());
            }
            if components.len() > MAX_COMPONENTS_PER_ENTITY {
                return Err(format!(
                    "entity {entity} has {} components, limit is {MAX_COMPONENTS_PER_ENTITY}",
                    components.len()
                ));
            }
            for (name, value) in components {
                validate_entry(name, value)?;
            }
            Ok(())
        }
    }
}

fn entity_to_payload(entity: EntityId) -> Result<ComponentValue, SceneNetError> {
    let raw = i64::try_from(entity.get()).map_err(|_| {
        SceneNetError::InvalidInput(format!(
            "entity id {} does not fit a command payload",
            entity.get()
        ))
    })?;
    Ok(ComponentValue::Int(raw))
}

/// Encodes a command as the `ComponentValue::Map` input payload.
///
/// Fails with [`SceneNetError::InvalidInput`] for an invalid entity id,
/// component name, component map or value.
pub fn encode_component_command(
    command: &SceneComponentCommand,
) -> Result<ComponentValue, SceneNetError> {
    validate_command(command).map_err(SceneNetError::InvalidInput)?;
    let mut map = BTreeMap::new();
    match command {
        SceneComponentCommand::SetComponent {
            entity,
            name,
            value,
        } => {
            map.insert("op".to_owned(), ComponentValue::Text("set".to_owned()));
            map.insert("entity".to_owned(), entity_to_payload(*entity)?);
            map.insert("component".to_owned(), ComponentValue::Text(name.clone()));
            map.insert("value".to_owned(), value.clone());
        }
        SceneComponentCommand::RemoveComponent { entity, name } => {
            map.insert("op".to_owned(), ComponentValue::Text("remove".to_owned()));
            map.insert("entity".to_owned(), entity_to_payload(*entity)?);
            map.insert("component".to_owned(), ComponentValue::Text(name.clone()));
        }
        SceneComponentCommand::UpsertEntity { entity, components } => {
            map.insert("op".to_owned(), ComponentValue::Text("upsert".to_owned()));
            map.insert("entity".to_owned(), entity_to_payload(*entity)?);
            map.insert(
                "components".to_owned(),
                ComponentValue::Map(components.clone()),
            );
        }
    }
    Ok(ComponentValue::Map(map))
}

fn invalid_command(detail: impl Into<String>) -> SceneNetError {
    SceneNetError::InvalidInput(detail.into())
}

fn exact_keys(
    map: &BTreeMap<String, ComponentValue>,
    expected: &[&str],
) -> Result<(), SceneNetError> {
    if map.len() != expected.len() {
        return Err(invalid_command(format!(
            "component command has {} fields, expected exactly {} ({expected:?})",
            map.len(),
            expected.len()
        )));
    }
    for key in expected {
        if !map.contains_key(*key) {
            return Err(invalid_command(format!(
                "component command is missing field {key:?}"
            )));
        }
    }
    Ok(())
}

fn parse_entity(value: &ComponentValue) -> Result<EntityId, SceneNetError> {
    let raw = value
        .as_i64()
        .ok_or_else(|| invalid_command("component command field \"entity\" must be an Int"))?;
    let raw = u64::try_from(raw)
        .map_err(|_| invalid_command("component command field \"entity\" must be positive"))?;
    EntityId::new(raw)
        .ok_or_else(|| invalid_command("component command entity id must be non-zero"))
}

fn parse_component_name(value: &ComponentValue) -> Result<String, SceneNetError> {
    let name = value
        .as_str()
        .ok_or_else(|| invalid_command("component command field \"component\" must be Text"))?;
    if !is_valid_component_name(name) {
        return Err(invalid_command(format!(
            "component command component name {name:?} is invalid"
        )));
    }
    Ok(name.to_owned())
}

/// Strictly decodes one command payload produced by
/// [`encode_component_command`].
///
/// Rejects non-map payloads, unknown or missing fields, unknown `op` values,
/// non-positive or non-`Int` entity ids, invalid component names, non-map
/// `components` and invalid component values with
/// [`SceneNetError::InvalidInput`].
pub fn decode_component_command(
    payload: &ComponentValue,
) -> Result<SceneComponentCommand, SceneNetError> {
    payload
        .validate()
        .map_err(|error| invalid_command(format!("invalid command payload: {error}")))?;
    let map = payload
        .as_map()
        .ok_or_else(|| invalid_command("component command payload must be a Map"))?;
    let op = map
        .get("op")
        .and_then(ComponentValue::as_str)
        .ok_or_else(|| invalid_command("component command field \"op\" must be Text"))?;
    let command = match op {
        "set" => {
            exact_keys(map, &["op", "entity", "component", "value"])?;
            let entity = parse_entity(map.get("entity").expect("checked key"))?;
            let name = parse_component_name(map.get("component").expect("checked key"))?;
            let value = map.get("value").expect("checked key").clone();
            SceneComponentCommand::SetComponent {
                entity,
                name,
                value,
            }
        }
        "remove" => {
            exact_keys(map, &["op", "entity", "component"])?;
            let entity = parse_entity(map.get("entity").expect("checked key"))?;
            let name = parse_component_name(map.get("component").expect("checked key"))?;
            SceneComponentCommand::RemoveComponent { entity, name }
        }
        "upsert" => {
            exact_keys(map, &["op", "entity", "components"])?;
            let entity = parse_entity(map.get("entity").expect("checked key"))?;
            let raw = map
                .get("components")
                .and_then(ComponentValue::as_map)
                .ok_or_else(|| {
                    invalid_command("component command field \"components\" must be a Map")
                })?;
            SceneComponentCommand::UpsertEntity {
                entity,
                components: raw.clone(),
            }
        }
        other => {
            return Err(invalid_command(format!(
                "unknown component command op {other:?}"
            )));
        }
    };
    validate_command(&command).map_err(invalid_command)?;
    Ok(command)
}

/// Predicted component state: entity id to component map.
///
/// Implements [`Predictable`] with [`SceneComponentCommand`] inputs so it can
/// be driven by `RollbackPredictor<SceneComponentState>`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneComponentState {
    entities: BTreeMap<EntityId, BTreeMap<String, ComponentValue>>,
}

impl SceneComponentState {
    /// Creates an empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a state from a replicated snapshot (entities and components are
    /// cloned; the snapshot tick is not stored).
    #[must_use]
    pub fn from_snapshot(snapshot: &ReplicationSnapshot) -> Self {
        Self {
            entities: snapshot.entities.clone(),
        }
    }

    /// Converts the state into a [`ReplicationSnapshot`] at `tick`.
    #[must_use]
    pub fn to_snapshot(&self, tick: u64) -> ReplicationSnapshot {
        ReplicationSnapshot {
            tick,
            entities: self.entities.clone(),
        }
    }

    /// All entities and their components in ascending id order.
    #[must_use]
    pub fn entities(&self) -> &BTreeMap<EntityId, BTreeMap<String, ComponentValue>> {
        &self.entities
    }

    /// Components of one entity.
    #[must_use]
    pub fn entity_components(&self, entity: EntityId) -> Option<&BTreeMap<String, ComponentValue>> {
        self.entities.get(&entity)
    }

    /// One component of one entity.
    #[must_use]
    pub fn component(&self, entity: EntityId, name: &str) -> Option<&ComponentValue> {
        self.entities.get(&entity)?.get(name)
    }

    /// Number of entities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entities.len()
    }

    /// Whether the state has no entities.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    /// Applies one command atomically: on error the state is unchanged.
    ///
    /// `SetComponent` / `RemoveComponent` require the entity to exist;
    /// removing an absent component is a no-op; `UpsertEntity` creates or
    /// replaces the entity subject to the snapshot entity/component limits.
    pub fn apply_command(&mut self, command: &SceneComponentCommand) -> Result<(), String> {
        validate_command(command)?;
        let mut next = self.clone();
        next.apply_validated(command)?;
        *self = next;
        Ok(())
    }

    fn apply_validated(&mut self, command: &SceneComponentCommand) -> Result<(), String> {
        match command {
            SceneComponentCommand::SetComponent {
                entity,
                name,
                value,
            } => {
                let components = self
                    .entities
                    .get_mut(entity)
                    .ok_or_else(|| format!("entity {entity} does not exist"))?;
                if !components.contains_key(name) && components.len() >= MAX_COMPONENTS_PER_ENTITY {
                    return Err(format!(
                        "entity {entity} already holds {MAX_COMPONENTS_PER_ENTITY} components"
                    ));
                }
                components.insert(name.clone(), value.clone());
                Ok(())
            }
            SceneComponentCommand::RemoveComponent { entity, name } => {
                let components = self
                    .entities
                    .get_mut(entity)
                    .ok_or_else(|| format!("entity {entity} does not exist"))?;
                components.remove(name);
                Ok(())
            }
            SceneComponentCommand::UpsertEntity { entity, components } => {
                if !self.entities.contains_key(entity)
                    && self.entities.len() >= MAX_SNAPSHOT_ENTITIES
                {
                    return Err(format!(
                        "predicted state already holds {MAX_SNAPSHOT_ENTITIES} entities"
                    ));
                }
                self.entities.insert(*entity, components.clone());
                Ok(())
            }
        }
    }
}

impl Predictable for SceneComponentState {
    type Input = SceneComponentCommand;

    /// Applies the command atomically; `dt_ns` is ignored because component
    /// commands are not time-step dependent. Errors become
    /// [`RollbackError::Simulate`] and leave the state unchanged.
    fn advance(&mut self, input: &Self::Input, _dt_ns: u64) -> Result<(), RollbackError> {
        let mut next = self.clone();
        next.apply_validated(input)
            .map_err(RollbackError::Simulate)?;
        *self = next;
        Ok(())
    }
}

/// Server input handler that decodes [`SceneComponentCommand`] payloads and
/// applies them to the authoritative runtime scene.
///
/// `SetComponent` and `RemoveComponent` require the entity to exist;
/// `UpsertEntity` is rejected for entities missing from the scene (the runtime
/// owns id allocation) and replaces the component map of an existing entity
/// atomically. Handler edits are visible in the next tick's replication
/// snapshot. Invalid payloads and failing actions return `Err(String)`, which
/// the server reports as `CommandAck { accepted: false, error }` without
/// advancing the session's `last_input_seq`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneCommandInputHandler;

impl SceneCommandInputHandler {
    /// Creates the handler.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

fn scene_error_to_string(entity: EntityId, action: &str, error: SceneError) -> String {
    format!("{action} on entity {entity} failed: {error}")
}

impl SceneInputHandler for SceneCommandInputHandler {
    fn apply(
        &mut self,
        runtime: &mut SceneRuntime,
        _client: crate::scene_wire::SceneClientId,
        _seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        let command = decode_component_command(payload).map_err(|error| error.to_string())?;
        match command {
            SceneComponentCommand::SetComponent {
                entity,
                name,
                mut value,
            } => {
                let scene = runtime.scene_mut();
                if !scene.contains(entity) {
                    return Err(format!("entity {entity} does not exist"));
                }
                // Move the value out without cloning when possible.
                let owned = std::mem::replace(&mut value, ComponentValue::Null);
                scene
                    .set_component(entity, &name, owned)
                    .map_err(|error| scene_error_to_string(entity, "set_component", error))?;
                Ok(())
            }
            SceneComponentCommand::RemoveComponent { entity, name } => {
                let scene = runtime.scene_mut();
                if !scene.contains(entity) {
                    return Err(format!("entity {entity} does not exist"));
                }
                scene
                    .remove_component(entity, &name)
                    .map_err(|error| scene_error_to_string(entity, "remove_component", error))?;
                Ok(())
            }
            SceneComponentCommand::UpsertEntity { entity, components } => {
                let scene = runtime.scene_mut();
                if !scene.contains(entity) {
                    return Err(format!(
                        "entity {entity} does not exist; the server rejects upserts of missing entities"
                    ));
                }
                let mut updated = scene.clone();
                let existing: Vec<String> = updated
                    .entity(entity)
                    .map(|entry| entry.components().keys().cloned().collect())
                    .unwrap_or_default();
                for name in existing {
                    if !components.contains_key(&name) {
                        updated.remove_component(entity, &name).map_err(|error| {
                            scene_error_to_string(entity, "remove_component", error)
                        })?;
                    }
                }
                for (name, value) in components {
                    updated
                        .set_component(entity, &name, value)
                        .map_err(|error| scene_error_to_string(entity, "set_component", error))?;
                }
                *scene = updated;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_netcode::RollbackPredictor;
    use trit_scene::{Scene, Transform};

    fn entity(raw: u64) -> EntityId {
        EntityId::new(raw).unwrap()
    }

    #[test]
    fn command_payload_roundtrip_and_strict_decode_errors() {
        let mut components = BTreeMap::new();
        components.insert("hp".to_owned(), ComponentValue::Int(10));
        components.insert("name".to_owned(), ComponentValue::Text("hero".to_owned()));
        let commands = [
            SceneComponentCommand::SetComponent {
                entity: entity(1),
                name: "team".to_owned(),
                value: ComponentValue::Vec3i([1, 2, 3]),
            },
            SceneComponentCommand::RemoveComponent {
                entity: entity(2),
                name: "team".to_owned(),
            },
            SceneComponentCommand::UpsertEntity {
                entity: entity(3),
                components,
            },
        ];
        for command in &commands {
            let payload = encode_component_command(command).unwrap();
            payload.validate().unwrap();
            assert_eq!(decode_component_command(&payload).unwrap(), *command);
        }

        // Bad shapes are rejected strictly.
        assert!(decode_component_command(&ComponentValue::Int(1)).is_err());
        let mut map = BTreeMap::new();
        map.insert("op".to_owned(), ComponentValue::Text("set".to_owned()));
        assert!(decode_component_command(&ComponentValue::Map(map.clone())).is_err());
        let mut unknown_op = map.clone();
        unknown_op.insert("op".to_owned(), ComponentValue::Text("nope".to_owned()));
        assert!(decode_component_command(&ComponentValue::Map(unknown_op)).is_err());
        let mut extra = BTreeMap::new();
        extra.insert("op".to_owned(), ComponentValue::Text("remove".to_owned()));
        extra.insert("entity".to_owned(), ComponentValue::Int(1));
        extra.insert(
            "component".to_owned(),
            ComponentValue::Text("team".to_owned()),
        );
        extra.insert("value".to_owned(), ComponentValue::Int(1));
        assert!(decode_component_command(&ComponentValue::Map(extra)).is_err());
        let mut bad_entity = BTreeMap::new();
        bad_entity.insert("op".to_owned(), ComponentValue::Text("remove".to_owned()));
        bad_entity.insert("entity".to_owned(), ComponentValue::Int(0));
        bad_entity.insert(
            "component".to_owned(),
            ComponentValue::Text("team".to_owned()),
        );
        assert!(decode_component_command(&ComponentValue::Map(bad_entity)).is_err());
        let mut bad_name = BTreeMap::new();
        bad_name.insert("op".to_owned(), ComponentValue::Text("remove".to_owned()));
        bad_name.insert("entity".to_owned(), ComponentValue::Int(1));
        bad_name.insert(
            "component".to_owned(),
            ComponentValue::Text("Bad Name".to_owned()),
        );
        assert!(decode_component_command(&ComponentValue::Map(bad_name)).is_err());
        assert!(
            encode_component_command(&SceneComponentCommand::SetComponent {
                entity: entity(1),
                name: "Bad Name".to_owned(),
                value: ComponentValue::Int(1),
            })
            .is_err()
        );
        assert!(
            encode_component_command(&SceneComponentCommand::SetComponent {
                entity: entity(1),
                name: "ok".to_owned(),
                value: ComponentValue::Float(f64::NAN),
            })
            .is_err()
        );
    }

    #[test]
    fn component_state_applies_commands_atomically() {
        let mut snapshot = ReplicationSnapshot::new(4);
        let mut comps = BTreeMap::new();
        comps.insert("hp".to_owned(), ComponentValue::Int(10));
        snapshot.insert(entity(1), comps).unwrap();
        let mut state = SceneComponentState::from_snapshot(&snapshot);
        assert_eq!(state.to_snapshot(4), snapshot);
        assert_eq!(
            state.component(entity(1), "hp"),
            Some(&ComponentValue::Int(10))
        );

        state
            .apply_command(&SceneComponentCommand::SetComponent {
                entity: entity(1),
                name: "hp".to_owned(),
                value: ComponentValue::Int(7),
            })
            .unwrap();
        assert_eq!(
            state.component(entity(1), "hp"),
            Some(&ComponentValue::Int(7))
        );
        state
            .apply_command(&SceneComponentCommand::RemoveComponent {
                entity: entity(1),
                name: "hp".to_owned(),
            })
            .unwrap();
        assert!(state.entity_components(entity(1)).unwrap().is_empty());

        // Missing entity errors leave the state unchanged.
        let before = state.clone();
        assert!(state
            .apply_command(&SceneComponentCommand::SetComponent {
                entity: entity(9),
                name: "hp".to_owned(),
                value: ComponentValue::Int(1),
            })
            .is_err());
        assert_eq!(state, before);

        // Upsert creates and replaces entities in predicted state.
        let mut comps = BTreeMap::new();
        comps.insert("marker".to_owned(), ComponentValue::Bool(true));
        state
            .apply_command(&SceneComponentCommand::UpsertEntity {
                entity: entity(9),
                components: comps.clone(),
            })
            .unwrap();
        assert_eq!(state.entity_components(entity(9)), Some(&comps));
        assert_eq!(state.len(), 2);

        // Predictable advance maps errors to Simulate without mutation.
        let mut predictor = RollbackPredictor::new(
            state.clone(),
            4,
            trit_netcode::RollbackConfig::new(16_666_666, 8).unwrap(),
        )
        .unwrap();
        predictor
            .predict(SceneComponentCommand::SetComponent {
                entity: entity(1),
                name: "x".to_owned(),
                value: ComponentValue::Int(1),
            })
            .unwrap();
        let error = predictor
            .predict(SceneComponentCommand::SetComponent {
                entity: entity(404),
                name: "x".to_owned(),
                value: ComponentValue::Int(1),
            })
            .unwrap_err();
        assert!(matches!(error, RollbackError::Simulate(_)));
        assert_eq!(predictor.pending_len(), 1);
    }

    #[test]
    fn command_handler_applies_set_remove_and_rejects_missing_upsert() {
        let mut scene = Scene::new();
        let first = scene.spawn();
        scene
            .set_transform(first, Transform::from_translation([0, 0, 0]))
            .unwrap();
        let mut runtime = SceneRuntime::new(scene, 16_666_666).unwrap();
        let client = crate::scene_wire::SceneClientId::new(1).unwrap();
        let mut handler = SceneCommandInputHandler::new();

        let set = encode_component_command(&SceneComponentCommand::SetComponent {
            entity: first,
            name: "hp".to_owned(),
            value: ComponentValue::Int(42),
        })
        .unwrap();
        handler.apply(&mut runtime, client, 1, &set).unwrap();
        assert_eq!(
            runtime.scene().get_component(first, "hp").unwrap(),
            Some(&ComponentValue::Int(42))
        );

        let remove = encode_component_command(&SceneComponentCommand::RemoveComponent {
            entity: first,
            name: "hp".to_owned(),
        })
        .unwrap();
        handler.apply(&mut runtime, client, 2, &remove).unwrap();
        assert_eq!(runtime.scene().get_component(first, "hp").unwrap(), None);

        // Upsert of an existing entity replaces its component map, of a missing
        // entity is rejected.
        let mut comps = BTreeMap::new();
        comps.insert("speed".to_owned(), ComponentValue::Int(5));
        let upsert = encode_component_command(&SceneComponentCommand::UpsertEntity {
            entity: first,
            components: comps,
        })
        .unwrap();
        handler.apply(&mut runtime, client, 3, &upsert).unwrap();
        let components = runtime.scene().entity(first).unwrap().components();
        assert_eq!(components.len(), 1);
        assert_eq!(components.get("speed"), Some(&ComponentValue::Int(5)));

        let missing = encode_component_command(&SceneComponentCommand::UpsertEntity {
            entity: entity(99),
            components: BTreeMap::new(),
        })
        .unwrap();
        let error = handler
            .apply(&mut runtime, client, 4, &missing)
            .unwrap_err();
        assert!(error.contains("does not exist"));
        assert!(!runtime.scene().contains(entity(99)));

        // Malformed payloads are rejected.
        assert!(handler
            .apply(&mut runtime, client, 5, &ComponentValue::Int(1))
            .is_err());
    }
}
