//! Kinematic entity input handler and payload helpers for the scene service.
//!
//! The payload convention shared by [`KinematicInputHandler`] and the client
//! prediction helper ([`crate::SceneClientService::predict_velocity`]) is a
//! [`ComponentValue::Map`] with exactly one entry:
//! `"velocity_mm_s" => ComponentValue::Vec3i([vx, vy, vz])`. Every axis must
//! be within `-KINEMATIC_MAX_SPEED_MM_S..=KINEMATIC_MAX_SPEED_MM_S` (one
//! kilometre per second); missing fields, unknown fields, wrong value kinds
//! and out-of-range velocities are rejected with an error message.
//!
//! # Kinematics
//!
//! Both the server handler and the client predictor use
//! [`trit_netcode::EntityKinematicState`] and [`trit_netcode::EntityMoveInput`]
//! through the [`trit_netcode::Predictable`] implementation, i.e. the exact
//! same integer integration with half-away-from-zero rounding of
//! `velocity * fixed_dt_ns / 1_000_000_000` per axis. Server side, the
//! handler:
//!
//! 1. reads the entity's current transform from `runtime.scene().transform`,
//! 2. starts from `EntityKinematicState { position_mm: translation,
//!    velocity_mm_s: [0; 3] }`, advances it with `EntityMoveInput { velocity }`
//!    for `fixed_dt_ns`,
//! 3. writes the new translation back with
//!    `runtime.scene_mut().set_transform(entity, Transform::from_trs(new,
//!    rotation, scale))` (rotation and scale are preserved),
//! 4. stores `ComponentValue::Vec3i(velocity)` in the entity's
//!    `"velocity_mm_s"` component.
//!
//! Client side, the predictor starts from the authoritative translation and
//! velocity component of the latest snapshot and applies the same input, so
//! with identical inputs and `fixed_dt_ns` the predicted position equals the
//! authoritative position exactly.

use std::collections::BTreeMap;

use trit_netcode::{EntityKinematicState, EntityMoveInput, Predictable, MAX_FIXED_DT_NS};
use trit_scene::{ComponentValue, EntityId, Transform};
use trit_scene_runtime::SceneRuntime;

use crate::scene_error::SceneNetError;
use crate::scene_server::SceneInputHandler;
use crate::scene_wire::SceneClientId;

/// Name of the kinematic payload field and of the replicated velocity
/// component stored on the entity.
pub const KINEMATIC_VELOCITY_KEY: &str = "velocity_mm_s";
/// Maximum absolute velocity per axis accepted in a kinematic payload
/// (millimetres per second).
pub const KINEMATIC_MAX_SPEED_MM_S: i64 = 1_000_000;

/// Checks that every axis of `velocity_mm_s` is within
/// `-KINEMATIC_MAX_SPEED_MM_S..=KINEMATIC_MAX_SPEED_MM_S`.
///
/// Returns a human-readable error naming the offending axis and value.
pub fn validate_kinematic_velocity(velocity_mm_s: [i64; 3]) -> Result<(), String> {
    for (axis, value) in velocity_mm_s.iter().enumerate() {
        match value.checked_abs() {
            Some(abs) if abs <= KINEMATIC_MAX_SPEED_MM_S => {}
            _ => {
                return Err(format!(
                    "velocity axis {axis} value {value} is outside -{KINEMATIC_MAX_SPEED_MM_S}..={KINEMATIC_MAX_SPEED_MM_S}"
                ));
            }
        }
    }
    Ok(())
}

/// Builds the kinematic input payload `Map { "velocity_mm_s": Vec3i(velocity) }`.
///
/// Returns an error message when the velocity is out of range.
pub fn build_kinematic_payload(velocity_mm_s: [i64; 3]) -> Result<ComponentValue, String> {
    validate_kinematic_velocity(velocity_mm_s)?;
    let mut map = BTreeMap::new();
    map.insert(
        KINEMATIC_VELOCITY_KEY.to_owned(),
        ComponentValue::Vec3i(velocity_mm_s),
    );
    Ok(ComponentValue::Map(map))
}

/// Parses and validates a kinematic input payload.
///
/// The payload must be a `Map` holding exactly the single entry
/// `"velocity_mm_s"` with a `Vec3i` value inside the speed bounds; anything
/// else (non-map, missing field, unknown extra field, wrong value kind,
/// out-of-range velocity) is rejected with an error message.
pub fn parse_kinematic_velocity(payload: &ComponentValue) -> Result<[i64; 3], String> {
    let map = payload
        .as_map()
        .ok_or_else(|| format!("kinematic input must be a map, found {}", payload.kind()))?;
    if map.len() != 1 || !map.contains_key(KINEMATIC_VELOCITY_KEY) {
        return Err(format!(
            "kinematic input must contain exactly the field {KINEMATIC_VELOCITY_KEY:?}"
        ));
    }
    let value = map.get(KINEMATIC_VELOCITY_KEY).ok_or_else(|| {
        format!("kinematic input is missing the field {KINEMATIC_VELOCITY_KEY:?}")
    })?;
    let velocity = value.as_vec3i().ok_or_else(|| {
        format!(
            "kinematic field {KINEMATIC_VELOCITY_KEY:?} must be a Vec3i, found {}",
            value.kind()
        )
    })?;
    validate_kinematic_velocity(velocity)?;
    Ok(velocity)
}

/// Input handler that integrates a kinematic entity for each client.
///
/// For every accepted input the handler maps the scene client to an entity
/// with `client_entity`, advances that entity's translation with the shared
/// integer kinematic step for `fixed_dt_ns`, keeps its rotation and scale and
/// stores the applied velocity in the `"velocity_mm_s"` component. Unknown
/// clients, missing entities, invalid transforms, overflowing positions and
/// malformed payloads return `Err(String)`, which the server reports as
/// `CommandAck { accepted: false, error }` without advancing the session's
/// input sequence or changing the scene.
pub struct KinematicInputHandler {
    fixed_dt_ns: u64,
    client_entity: Box<dyn FnMut(SceneClientId) -> Option<EntityId> + Send + 'static>,
}

impl std::fmt::Debug for KinematicInputHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KinematicInputHandler")
            .field("fixed_dt_ns", &self.fixed_dt_ns)
            .finish_non_exhaustive()
    }
}

impl KinematicInputHandler {
    /// Builds a handler with the given fixed step and client-to-entity map.
    ///
    /// `fixed_dt_ns` must be in `1..=MAX_FIXED_DT_NS`; otherwise
    /// [`SceneNetError::Config`] is returned. Use the same step as the
    /// client prediction configuration (normally the server runtime's
    /// `fixed_dt_ns`) so server integration and client prediction agree
    /// exactly.
    pub fn new(
        fixed_dt_ns: u64,
        client_entity: impl FnMut(SceneClientId) -> Option<EntityId> + Send + 'static,
    ) -> Result<Self, SceneNetError> {
        if fixed_dt_ns == 0 || fixed_dt_ns > MAX_FIXED_DT_NS {
            return Err(SceneNetError::Config(format!(
                "kinematic fixed_dt_ns {fixed_dt_ns} is outside 1..={MAX_FIXED_DT_NS}"
            )));
        }
        Ok(Self {
            fixed_dt_ns,
            client_entity: Box::new(client_entity),
        })
    }

    /// The fixed step used for one input.
    #[must_use]
    pub fn fixed_dt_ns(&self) -> u64 {
        self.fixed_dt_ns
    }
}

impl SceneInputHandler for KinematicInputHandler {
    fn apply(
        &mut self,
        runtime: &mut SceneRuntime,
        client: SceneClientId,
        _seq: u64,
        payload: &ComponentValue,
    ) -> Result<(), String> {
        let velocity = parse_kinematic_velocity(payload)?;
        let Some(entity) = (self.client_entity)(client) else {
            return Err(format!("client {client} has no mapped kinematic entity"));
        };
        let transform = {
            let scene = runtime.scene();
            if !scene.contains(entity) {
                return Err(format!("kinematic entity {entity} does not exist"));
            }
            scene.transform(entity).map_err(|error| {
                format!("kinematic entity {entity} has an invalid transform: {error}")
            })?
        };
        let mut state = EntityKinematicState::new(transform.translation_mm, [0; 3]);
        state
            .advance(&EntityMoveInput::new(velocity), self.fixed_dt_ns)
            .map_err(|error| format!("kinematic step for entity {entity} failed: {error}"))?;
        let updated = Transform::from_trs(
            state.position_mm,
            transform.rotation_q30,
            transform.scale_q16,
        );
        let scene = runtime.scene_mut();
        scene
            .set_transform(entity, updated)
            .map_err(|error| format!("setting transform of entity {entity} failed: {error}"))?;
        scene
            .set_component(
                entity,
                KINEMATIC_VELOCITY_KEY,
                ComponentValue::Vec3i(velocity),
            )
            .map_err(|error| {
                format!("setting velocity component of entity {entity} failed: {error}")
            })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_scene::Scene;

    fn runtime_with_entity() -> (SceneRuntime, EntityId) {
        let mut scene = Scene::new();
        let entity = scene.spawn();
        scene
            .set_transform(
                entity,
                Transform::from_trs(
                    [10, -20, 30],
                    [0, 0, 0, trit_scene::Q30_ONE],
                    [
                        trit_scene::Q16_ONE,
                        trit_scene::Q16_ONE,
                        trit_scene::Q16_ONE,
                    ],
                ),
            )
            .unwrap();
        (SceneRuntime::new(scene, 1_000_000_000).unwrap(), entity)
    }

    #[test]
    fn payload_builder_and_parser_round_trip_and_reject_bad_shapes() {
        let payload = build_kinematic_payload([60_000, -1_000, 0]).unwrap();
        assert_eq!(
            parse_kinematic_velocity(&payload).unwrap(),
            [60_000, -1_000, 0]
        );

        // Out-of-range velocity.
        assert!(build_kinematic_payload([KINEMATIC_MAX_SPEED_MM_S + 1, 0, 0]).is_err());
        assert!(build_kinematic_payload([i64::MIN, 0, 0]).is_err());
        assert!(build_kinematic_payload([KINEMATIC_MAX_SPEED_MM_S, 0, 0]).is_ok());

        // Non-map payload.
        assert!(parse_kinematic_velocity(&ComponentValue::Int(1)).is_err());
        // Missing field.
        assert!(parse_kinematic_velocity(&ComponentValue::Map(BTreeMap::new())).is_err());
        // Unknown extra field.
        let mut extra = build_kinematic_payload([1, 2, 3]).unwrap();
        if let ComponentValue::Map(map) = &mut extra {
            map.insert("other".to_owned(), ComponentValue::Int(1));
        }
        assert!(parse_kinematic_velocity(&extra).is_err());
        // Wrong value kind.
        let mut wrong = BTreeMap::new();
        wrong.insert(KINEMATIC_VELOCITY_KEY.to_owned(), ComponentValue::Int(5));
        assert!(parse_kinematic_velocity(&ComponentValue::Map(wrong)).is_err());
        // Out-of-range field.
        let mut far = BTreeMap::new();
        far.insert(
            KINEMATIC_VELOCITY_KEY.to_owned(),
            ComponentValue::Vec3i([0, i64::MAX, 0]),
        );
        assert!(parse_kinematic_velocity(&ComponentValue::Map(far)).is_err());
    }

    #[test]
    fn handler_matches_kinematic_state_advance_and_preserves_rotation_scale() {
        let (mut runtime, entity) = runtime_with_entity();
        let client = SceneClientId::new(1).unwrap();
        let mut handler =
            KinematicInputHandler::new(1_000_000_000, move |who| (who == client).then_some(entity))
                .unwrap();
        let payload = build_kinematic_payload([500, -250, 3]).unwrap();
        handler.apply(&mut runtime, client, 1, &payload).unwrap();

        let expected = {
            let mut state = EntityKinematicState::new([10, -20, 30], [0; 3]);
            state
                .advance(&EntityMoveInput::new([500, -250, 3]), 1_000_000_000)
                .unwrap();
            state
        };
        let transform = runtime.scene().transform(entity).unwrap();
        assert_eq!(transform.translation_mm, expected.position_mm);
        assert_eq!(transform.rotation_q30, [0, 0, 0, trit_scene::Q30_ONE]);
        assert_eq!(
            transform.scale_q16,
            [
                trit_scene::Q16_ONE,
                trit_scene::Q16_ONE,
                trit_scene::Q16_ONE
            ]
        );
        assert_eq!(
            runtime
                .scene()
                .get_component(entity, KINEMATIC_VELOCITY_KEY)
                .unwrap(),
            Some(&ComponentValue::Vec3i([500, -250, 3]))
        );

        // Unknown client and malformed payload are errors and do not move the
        // entity.
        let before = transform;
        let other = SceneClientId::new(2).unwrap();
        assert!(handler.apply(&mut runtime, other, 2, &payload).is_err());
        assert!(handler
            .apply(&mut runtime, client, 2, &ComponentValue::Int(0))
            .is_err());
        assert_eq!(runtime.scene().transform(entity).unwrap(), before);
    }

    #[test]
    fn handler_reports_missing_entity_and_invalid_fixed_step() {
        let (mut runtime, entity) = runtime_with_entity();
        let client = SceneClientId::new(1).unwrap();
        assert!(matches!(
            KinematicInputHandler::new(0, |_| None),
            Err(SceneNetError::Config(_))
        ));
        assert!(matches!(
            KinematicInputHandler::new(MAX_FIXED_DT_NS + 1, |_| None),
            Err(SceneNetError::Config(_))
        ));
        let mut handler = KinematicInputHandler::new(1_000_000_000, move |_| Some(entity)).unwrap();
        let payload = build_kinematic_payload([1, 0, 0]).unwrap();
        runtime.scene_mut().despawn(entity);
        let error = handler
            .apply(&mut runtime, client, 1, &payload)
            .expect_err("missing entity must fail");
        assert!(error.contains("does not exist"));
    }

    #[test]
    fn handler_multiplies_fractional_steps_with_the_shared_rounding() {
        let mut scene = Scene::new();
        let entity = scene.spawn();
        scene
            .set_transform(entity, Transform::from_translation([0, 0, 0]))
            .unwrap();
        // 60 Hz step: 60_000 mm/s * 16_666_666 ns / 1e9 = 999.99996 -> 1000.
        let mut runtime = SceneRuntime::new(scene, 16_666_666).unwrap();
        let client = SceneClientId::new(1).unwrap();
        let mut handler = KinematicInputHandler::new(16_666_666, move |_| Some(entity)).unwrap();
        let payload = build_kinematic_payload([60_000, -60_000, 30_000]).unwrap();
        for _ in 0..3 {
            handler.apply(&mut runtime, client, 1, &payload).unwrap();
        }
        let mut expected = EntityKinematicState::new([0, 0, 0], [0; 3]);
        for _ in 0..3 {
            expected
                .advance(&EntityMoveInput::new([60_000, -60_000, 30_000]), 16_666_666)
                .unwrap();
        }
        assert_eq!(
            runtime.scene().transform(entity).unwrap().translation_mm,
            expected.position_mm
        );
    }
}
