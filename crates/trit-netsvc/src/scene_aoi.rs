//! Area-of-interest (spatial interest) filtering for scene replication.
//!
//! [`SceneAoiConfig`] enables per-client interest sets on the scene server.
//! Each client can be bound to a **focus entity** with
//! [`crate::SceneServerService::set_client_focus`]; the server cannot see the
//! client-to-entity mapping owned by a caller's input handler, so a client
//! without an explicit focus receives every replicated entity (no filtering).
//!
//! # Interest rules (deterministic)
//!
//! For every online client at each replication tick:
//!
//! 1. The interest centre is the focus entity's world translation
//!    ([`trit_scene::Scene::world_transform`]). A configured focus entity that
//!    is not (or no longer) present in the scene uses the world origin
//!    `[0, 0, 0]` as the centre and can never be in the interest set.
//! 2. Entity positions are world translations; entities without a transform
//!    component are at `[0, 0, 0]` (the scene's identity transform).
//! 3. An entity not previously in the client's interest set enters when its
//!    distance to the centre is `<= radius_mm`. An entity already in the set
//!    stays while its distance is `<= radius_mm + hysteresis_mm` (saturating),
//!    which prevents flapping at the boundary.
//! 4. If more than `max_entities` candidates remain, the entities are sorted
//!    by `(squared distance ascending, EntityId ascending)` and the nearest
//!    `max_entities` are kept. Squared integer distances order identically to
//!    Euclidean distances and never overflow.
//! 5. The replication snapshot sent to the client contains only its interest
//!    set intersected with the configured [`crate::ReplicationFilter`];
//!    entities with an empty filtered component map are kept. Entities that
//!    leave the interest set appear as `removed_entities` in the next delta,
//!    so the client's replicated snapshot drops them.
//!
//! Without `SceneServerConfig::aoi` the service behaves exactly as before (all
//! entities are replicated to every client). Interest sets and focus mappings
//! belong to a session and survive leases until the session is removed.

use std::collections::{BTreeMap, BTreeSet};

use trit_netcode::{ReplicationSnapshot, MAX_SNAPSHOT_ENTITIES};
use trit_scene::{is_valid_component_name, EntityId, Scene};

use crate::scene_error::SceneNetError;
use crate::scene_wire::SceneClientId;

/// Default interest radius in millimetres (50 m).
pub const DEFAULT_AOI_RADIUS_MM: u64 = 50_000;
/// Default hysteresis added to the radius for entities already in the set.
pub const DEFAULT_AOI_HYSTERESIS_MM: u64 = 5_000;
/// Default maximum number of entities in one client's interest set.
pub const DEFAULT_AOI_MAX_ENTITIES: usize = 64;
/// Default component name used to mark focus entities in the scene.
pub const DEFAULT_AOI_FOCUS_COMPONENT: &str = "aoi.focus";

/// Area-of-interest configuration of the scene server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneAoiConfig {
    /// Radius in millimetres within which entities enter the interest set;
    /// must be non-zero.
    pub radius_mm: u64,
    /// Extra distance kept for entities already in the interest set before
    /// they leave again (`0` disables hysteresis).
    pub hysteresis_mm: u64,
    /// Maximum number of entities in one client's interest set
    /// (`1..=MAX_SNAPSHOT_ENTITIES`, default
    /// [`DEFAULT_AOI_MAX_ENTITIES`]).
    pub max_entities: usize,
    /// Component name marking focus entities (valid component name, default
    /// [`DEFAULT_AOI_FOCUS_COMPONENT`]).
    pub focus_component: String,
}

impl Default for SceneAoiConfig {
    fn default() -> Self {
        Self {
            radius_mm: DEFAULT_AOI_RADIUS_MM,
            hysteresis_mm: DEFAULT_AOI_HYSTERESIS_MM,
            max_entities: DEFAULT_AOI_MAX_ENTITIES,
            focus_component: DEFAULT_AOI_FOCUS_COMPONENT.to_owned(),
        }
    }
}

impl SceneAoiConfig {
    /// Builds a configuration with `radius_mm`, zero hysteresis, the default
    /// `max_entities` and focus component.
    #[must_use]
    pub fn new(radius_mm: u64) -> Self {
        Self {
            radius_mm,
            ..Self::default()
        }
    }

    /// Replaces the hysteresis distance.
    #[must_use]
    pub fn with_hysteresis(mut self, hysteresis_mm: u64) -> Self {
        self.hysteresis_mm = hysteresis_mm;
        self
    }

    /// Replaces the maximum number of interested entities.
    #[must_use]
    pub fn with_max_entities(mut self, max_entities: usize) -> Self {
        self.max_entities = max_entities;
        self
    }

    /// Replaces the focus component name.
    #[must_use]
    pub fn with_focus_component(mut self, focus_component: impl Into<String>) -> Self {
        self.focus_component = focus_component.into();
        self
    }

    /// Checks the configuration: non-zero radius, `max_entities` in
    /// `1..=MAX_SNAPSHOT_ENTITIES` and a valid component name.
    pub fn validate(&self) -> Result<(), SceneNetError> {
        if self.radius_mm == 0 {
            return Err(SceneNetError::Config(
                "aoi radius_mm must be non-zero".to_owned(),
            ));
        }
        if self.max_entities == 0 || self.max_entities > MAX_SNAPSHOT_ENTITIES {
            return Err(SceneNetError::Config(format!(
                "aoi max_entities {} is outside 1..={MAX_SNAPSHOT_ENTITIES}",
                self.max_entities
            )));
        }
        if !is_valid_component_name(&self.focus_component) {
            return Err(SceneNetError::Config(format!(
                "aoi focus_component {:?} is not a valid component name",
                self.focus_component
            )));
        }
        Ok(())
    }
}

/// World-space translation of `entity` in millimetres (identity when the
/// entity has no transform; errors are treated as `[0, 0, 0]`).
pub(crate) fn world_position_mm(scene: &Scene, entity: EntityId) -> [i64; 3] {
    scene
        .world_transform(entity)
        .map(|affine| affine.translation)
        .unwrap_or([0, 0, 0])
}

/// Squared distance between two integer points (never overflows).
pub(crate) fn distance_sq_mm(a: [i64; 3], b: [i64; 3]) -> u128 {
    let mut total = 0u128;
    for axis in 0..3 {
        let delta = i128::from(a[axis]) - i128::from(b[axis]);
        let delta = delta.unsigned_abs();
        total = total.saturating_add(delta.saturating_mul(delta));
    }
    total
}

fn squared_radius(radius_mm: u64) -> u128 {
    let radius = u128::from(radius_mm);
    radius.saturating_mul(radius)
}

/// Computes the next interest set for one client.
///
/// Returns `None` when the client has no focus configured (no filtering).
/// Otherwise returns the entities sorted as a [`BTreeSet`] using the rules
/// documented on the module.
pub(crate) fn compute_interest(
    scene: &Scene,
    config: &SceneAoiConfig,
    focus: Option<EntityId>,
    previous: &BTreeSet<EntityId>,
) -> Option<BTreeSet<EntityId>> {
    let focus = focus?;
    let center = if scene.contains(focus) {
        world_position_mm(scene, focus)
    } else {
        [0, 0, 0]
    };
    let enter_sq = squared_radius(config.radius_mm);
    let keep_sq = squared_radius(config.radius_mm.saturating_add(config.hysteresis_mm));
    let mut candidates: Vec<(u128, EntityId)> = Vec::new();
    for entity_id in scene.entities() {
        let position = world_position_mm(scene, entity_id);
        let dist_sq = distance_sq_mm(center, position);
        let limit = if previous.contains(&entity_id) {
            keep_sq
        } else {
            enter_sq
        };
        if dist_sq <= limit {
            candidates.push((dist_sq, entity_id));
        }
    }
    candidates.sort_by_key(|&(dist_sq, entity_id)| (dist_sq, entity_id.get()));
    candidates.truncate(config.max_entities);
    Some(candidates.into_iter().map(|(_, id)| id).collect())
}

/// Builds a snapshot containing only the entities of `interest` (keeping
/// entities with empty filtered component maps).
pub(crate) fn filter_snapshot_to_interest(
    current: &ReplicationSnapshot,
    interest: &BTreeSet<EntityId>,
) -> Result<ReplicationSnapshot, SceneNetError> {
    let mut filtered = ReplicationSnapshot::new(current.tick);
    for entity in interest {
        if let Some(components) = current.get(*entity) {
            filtered
                .insert(*entity, components.clone())
                .map_err(SceneNetError::Netcode)?;
        }
    }
    filtered.validate().map_err(SceneNetError::Netcode)?;
    Ok(filtered)
}

/// Per-session AOI bookkeeping kept by the scene server.
#[derive(Debug, Default)]
pub(crate) struct AoiState {
    focus: BTreeMap<SceneClientId, EntityId>,
    interest: BTreeMap<SceneClientId, BTreeSet<EntityId>>,
}

impl AoiState {
    /// Sets or clears the focus entity of one client (clears its interest set
    /// when the focus changes or is removed).
    pub(crate) fn set_focus(&mut self, client: SceneClientId, entity: Option<EntityId>) {
        match entity {
            Some(entity) => {
                if self.focus.insert(client, entity) != Some(entity) {
                    self.interest.remove(&client);
                }
            }
            None => {
                self.focus.remove(&client);
                self.interest.remove(&client);
            }
        }
    }

    /// Focus entity of one client, if configured.
    pub(crate) fn focus(&self, client: SceneClientId) -> Option<EntityId> {
        self.focus.get(&client).copied()
    }

    /// Previous interest set of one client (empty when none yet).
    pub(crate) fn interest(&self, client: SceneClientId) -> BTreeSet<EntityId> {
        self.interest.get(&client).cloned().unwrap_or_default()
    }

    /// Stores the computed interest set for one client.
    pub(crate) fn set_interest(&mut self, client: SceneClientId, interest: BTreeSet<EntityId>) {
        self.interest.insert(client, interest);
    }

    /// Drops all state of a removed session.
    pub(crate) fn remove(&mut self, client: SceneClientId) {
        self.focus.remove(&client);
        self.interest.remove(&client);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_scene::{ComponentValue, Scene, Transform};

    fn entity(raw: u64) -> EntityId {
        EntityId::new(raw).unwrap()
    }

    #[test]
    fn config_validation_and_defaults() {
        let config = SceneAoiConfig::default();
        assert_eq!(config.radius_mm, DEFAULT_AOI_RADIUS_MM);
        assert_eq!(config.hysteresis_mm, DEFAULT_AOI_HYSTERESIS_MM);
        assert_eq!(config.max_entities, DEFAULT_AOI_MAX_ENTITIES);
        assert_eq!(config.focus_component, "aoi.focus");
        assert!(config.validate().is_ok());
        assert_eq!(SceneAoiConfig::new(10).with_hysteresis(2).hysteresis_mm, 2);

        for bad in [
            SceneAoiConfig {
                radius_mm: 0,
                ..config.clone()
            },
            SceneAoiConfig {
                max_entities: 0,
                ..config.clone()
            },
            SceneAoiConfig {
                focus_component: "Bad Name".to_owned(),
                ..config
            },
        ] {
            assert!(matches!(bad.validate(), Err(SceneNetError::Config(_))));
        }
    }

    #[test]
    fn interest_enters_holds_with_hysteresis_and_drops() {
        let mut scene = Scene::new();
        let focus = scene.spawn();
        scene
            .set_transform(focus, Transform::from_translation([0, 0, 0]))
            .unwrap();
        let near = scene.spawn();
        scene
            .set_transform(near, Transform::from_translation([80, 0, 0]))
            .unwrap();
        let edge = scene.spawn();
        scene
            .set_transform(edge, Transform::from_translation([95, 0, 0]))
            .unwrap();
        let outside = scene.spawn();
        scene
            .set_transform(outside, Transform::from_translation([110, 0, 0]))
            .unwrap();
        let far = scene.spawn();
        scene
            .set_transform(far, Transform::from_translation([500, 0, 0]))
            .unwrap();
        scene
            .set_component(focus, "aoi.focus", ComponentValue::Bool(true))
            .unwrap();

        let config = SceneAoiConfig {
            radius_mm: 100,
            hysteresis_mm: 20,
            max_entities: 10,
            focus_component: "aoi.focus".to_owned(),
        };
        let first = compute_interest(&scene, &config, Some(focus), &BTreeSet::new()).unwrap();
        assert_eq!(first, BTreeSet::from([focus, near, edge]));
        assert!(
            !first.contains(&outside),
            "edge at 110 is outside radius 100 on entry"
        );

        // Move edge to 115 (outside radius 100, inside radius + hysteresis
        // 120) -> kept because it was already in the interest set.
        scene
            .set_transform(edge, Transform::from_translation([115, 0, 0]))
            .unwrap();
        let second = compute_interest(&scene, &config, Some(focus), &first).unwrap();
        assert!(second.contains(&edge));
        assert!(!second.contains(&outside));
        // Move edge to 125 -> dropped; far never enters.
        scene
            .set_transform(edge, Transform::from_translation([125, 0, 0]))
            .unwrap();
        let third = compute_interest(&scene, &config, Some(focus), &second).unwrap();
        assert!(!third.contains(&edge));
        assert!(!third.contains(&far));
        assert!(third.contains(&focus) && third.contains(&near));

        // No focus -> no filtering.
        assert_eq!(
            compute_interest(&scene, &config, None, &BTreeSet::new()),
            None
        );
    }

    #[test]
    fn interest_limits_to_nearest_entities_deterministically() {
        let mut scene = Scene::new();
        let focus = scene.spawn();
        scene
            .set_transform(focus, Transform::from_translation([0, 0, 0]))
            .unwrap();
        let mut ids = Vec::new();
        for x in [30i64, 10, 20, -10, 20] {
            let id = scene.spawn();
            scene
                .set_transform(id, Transform::from_translation([x, 0, 0]))
                .unwrap();
            ids.push(id);
        }
        let config = SceneAoiConfig {
            radius_mm: 50,
            hysteresis_mm: 0,
            max_entities: 3,
            focus_component: "aoi.focus".to_owned(),
        };
        let chosen = compute_interest(&scene, &config, Some(focus), &BTreeSet::new()).unwrap();
        assert_eq!(chosen.len(), 3);
        // focus (0), id at -10 (distance 10), id at 10 (distance 10; lower id
        // than the other distance-10? there is only one id at 10) ... the two
        // distance-20 entities tie and the lower EntityId wins.
        let ids_vec: Vec<EntityId> = chosen.into_iter().collect();
        // focus is at 0 (distance 0), ids[1] at 10 (distance 10), ids[3] at -10
        // (distance 10, lower id than ids[1]) -> sorted by (distance, id):
        // focus(0), ids[3] (-10, distance 10, id 5), ids[1] (10, distance 10, id 3)
        // Tie at distance 10: ids[1] has smaller id (3) than ids[3] (5).
        assert_eq!(ids_vec, vec![focus, ids[1], ids[3]]);
    }

    #[test]
    fn missing_focus_uses_origin() {
        let mut scene = Scene::new();
        let near = scene.spawn();
        scene
            .set_transform(near, Transform::from_translation([10, 0, 0]))
            .unwrap();
        let far = scene.spawn();
        scene
            .set_transform(far, Transform::from_translation([100, 0, 0]))
            .unwrap();
        let config = SceneAoiConfig {
            radius_mm: 50,
            hysteresis_mm: 0,
            max_entities: 4,
            focus_component: "aoi.focus".to_owned(),
        };
        let chosen =
            compute_interest(&scene, &config, Some(entity(999)), &BTreeSet::new()).unwrap();
        assert_eq!(chosen, BTreeSet::from([near]));
        assert!(!chosen.contains(&far));
    }
}
