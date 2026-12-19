//! Component filtering for scene replication snapshots.
//!
//! [`ReplicationFilter`] selects which components of each scene entity are
//! published in a [`ReplicationSnapshot`]. The server builds one snapshot per
//! authoritative tick from [`trit_scene_runtime::SceneRuntime::scene`] with
//! [`ReplicationFilter::build_snapshot`].
//!
//! # Semantics
//!
//! * Entities are visited in ascending [`trit_scene::EntityId`] order and each
//!   entity's components in ascending name order, so the resulting snapshot is
//!   deterministic and matches `ReplicationSnapshot`'s canonical ordering.
//! * **Entities whose replicated component map is empty are kept**: an entity
//!   with zero matching components (because it has no components yet or all of
//!   its components were filtered out) is still inserted with an empty map, so
//!   entity existence is replicated and clients observe spawns/despawns even
//!   when no component of the entity is replicated.
//! * Component names and values are already validated by the scene; filtered
//!   entries are inserted through [`ReplicationSnapshot::insert`] and the
//!   finished snapshot is checked with [`ReplicationSnapshot::validate`], so
//!   the netcode limits (`MAX_SNAPSHOT_ENTITIES`, `MAX_COMPONENTS_PER_ENTITY`)
//!   are enforced. A scene with more than `MAX_SNAPSHOT_ENTITIES` entities
//!   therefore makes snapshot construction fail with
//!   [`SceneNetError::Netcode`]; the server records the error and skips that
//!   tick's replication instead of panicking or truncating the snapshot.
//! * Filter names are component names (`[a-z0-9_.-]`, 1..=64 bytes). At most
//!   `MAX_COMPONENTS_PER_ENTITY` (64) names are accepted and the total name
//!   bytes must not exceed 4096; invalid or oversized lists are rejected with
//!   [`SceneNetError::Config`].

use std::collections::{BTreeMap, BTreeSet};

use trit_netcode::{ReplicationSnapshot, MAX_COMPONENTS_PER_ENTITY};
use trit_scene::{
    is_valid_component_name, ComponentValue, EntityId, Scene, MAX_COMPONENT_NAME_BYTES,
};

use crate::scene_error::SceneNetError;

/// Maximum number of component names accepted in one filter list.
pub const MAX_REPLICATION_FILTER_NAMES: usize = MAX_COMPONENTS_PER_ENTITY;
/// Maximum total UTF-8 bytes of component names accepted in one filter list.
pub const MAX_REPLICATION_FILTER_BYTES: usize =
    MAX_COMPONENTS_PER_ENTITY * MAX_COMPONENT_NAME_BYTES;

/// Selects which components are replicated from a scene.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ReplicationFilter {
    /// Replicate every component of every entity.
    #[default]
    All,
    /// Replicate only the listed component names.
    Only(BTreeSet<String>),
    /// Replicate every component except the listed names.
    Without(BTreeSet<String>),
}

impl ReplicationFilter {
    /// Replicates every component of every entity.
    #[must_use]
    pub fn all() -> Self {
        Self::All
    }

    /// Replicates only `names`.
    ///
    /// Every name must satisfy the component-name rule, the list may hold at
    /// most [`MAX_REPLICATION_FILTER_NAMES`] names and its total name bytes
    /// may not exceed [`MAX_REPLICATION_FILTER_BYTES`]; otherwise
    /// [`SceneNetError::Config`] is returned. Duplicate names are collapsed.
    pub fn only<I, S>(names: I) -> Result<Self, SceneNetError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Ok(Self::Only(validate_filter_names(names)?))
    }

    /// Replicates every component except `names`.
    ///
    /// Applies the same validation rules as [`ReplicationFilter::only`].
    pub fn without<I, S>(names: I) -> Result<Self, SceneNetError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Ok(Self::Without(validate_filter_names(names)?))
    }

    /// Whether a component with `name` is replicated by this filter.
    #[must_use]
    pub fn allows(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(names) => names.contains(name),
            Self::Without(names) => !names.contains(name),
        }
    }

    /// Builds the replication snapshot of `scene` for `tick`.
    ///
    /// Entities are inserted in ascending id order with their matching
    /// components in ascending name order; entities with no matching
    /// components are kept with an empty component map. All entries go
    /// through [`ReplicationSnapshot::insert`] and the result through
    /// [`ReplicationSnapshot::validate`], mapping any netcode limit violation
    /// (for example more than `MAX_SNAPSHOT_ENTITIES` entities) to
    /// [`SceneNetError::Netcode`].
    pub fn build_snapshot(
        &self,
        scene: &Scene,
        tick: u64,
    ) -> Result<ReplicationSnapshot, SceneNetError> {
        let mut snapshot = ReplicationSnapshot::new(tick);
        for entity_id in scene.entities() {
            let Some(entity) = scene.entity(entity_id) else {
                continue;
            };
            let mut components: BTreeMap<String, ComponentValue> = BTreeMap::new();
            for (name, value) in entity.components() {
                if self.allows(name) {
                    components.insert(name.clone(), value.clone());
                }
            }
            snapshot
                .insert(entity_id, components)
                .map_err(SceneNetError::Netcode)?;
        }
        snapshot.validate().map_err(SceneNetError::Netcode)?;
        Ok(snapshot)
    }

    /// Builds the replication snapshot for one explicit entity/component map,
    /// applying this filter to already collected entity components.
    ///
    /// Used by tests and tools that assemble snapshot input manually; entity
    /// ids must be valid and the result is validated like
    /// [`ReplicationFilter::build_snapshot`].
    pub fn filter_entities(
        &self,
        tick: u64,
        entities: &BTreeMap<EntityId, BTreeMap<String, ComponentValue>>,
    ) -> Result<ReplicationSnapshot, SceneNetError> {
        let mut snapshot = ReplicationSnapshot::new(tick);
        for (entity_id, components) in entities {
            let filtered: BTreeMap<String, ComponentValue> = components
                .iter()
                .filter(|(name, _)| self.allows(name))
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect();
            snapshot
                .insert(*entity_id, filtered)
                .map_err(SceneNetError::Netcode)?;
        }
        snapshot.validate().map_err(SceneNetError::Netcode)?;
        Ok(snapshot)
    }
}

fn validate_filter_names<I, S>(names: I) -> Result<BTreeSet<String>, SceneNetError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut set = BTreeSet::new();
    let mut total_bytes = 0usize;
    for raw in names {
        let name = raw.into();
        if !is_valid_component_name(&name) {
            return Err(SceneNetError::Config(format!(
                "replication filter component name {name:?} is invalid"
            )));
        }
        total_bytes = total_bytes.saturating_add(name.len());
        if total_bytes > MAX_REPLICATION_FILTER_BYTES {
            return Err(SceneNetError::Config(format!(
                "replication filter names exceed {MAX_REPLICATION_FILTER_BYTES} bytes"
            )));
        }
        set.insert(name);
        if set.len() > MAX_REPLICATION_FILTER_NAMES {
            return Err(SceneNetError::Config(format!(
                "replication filter holds more than {MAX_REPLICATION_FILTER_NAMES} names"
            )));
        }
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_scene::{EntityId, Transform};

    fn entity(raw: u64) -> EntityId {
        EntityId::new(raw).expect("valid entity id")
    }

    #[test]
    fn filter_construction_validates_names_and_bounds() {
        assert_eq!(ReplicationFilter::default(), ReplicationFilter::All);
        assert!(ReplicationFilter::only(["transform", "team"]).is_ok());
        assert!(ReplicationFilter::without(["secret"]).is_ok());
        assert!(ReplicationFilter::only(Vec::<String>::new()).is_ok());

        for bad in ["", "Transform", "bad name", "a/b", &"a".repeat(65)] {
            assert!(matches!(
                ReplicationFilter::only([bad]),
                Err(SceneNetError::Config(_))
            ));
            assert!(matches!(
                ReplicationFilter::without([bad]),
                Err(SceneNetError::Config(_))
            ));
        }

        let too_many: Vec<String> = (0..=MAX_REPLICATION_FILTER_NAMES)
            .map(|index| format!("c{index}"))
            .collect();
        assert!(matches!(
            ReplicationFilter::only(too_many),
            Err(SceneNetError::Config(_))
        ));

        let long_names: Vec<String> = (0..=MAX_REPLICATION_FILTER_NAMES)
            .map(|index| format!("c{index:03}{}", "x".repeat(60)))
            .collect();
        assert!(long_names.iter().all(|name| name.len() == 64));
        assert!(matches!(
            ReplicationFilter::without(long_names),
            Err(SceneNetError::Config(_))
        ));
    }

    #[test]
    fn build_snapshot_orders_entities_components_and_keeps_empty_entities() {
        let mut scene = Scene::new();
        let first = scene.spawn();
        let second = scene.spawn();
        let third = scene.spawn();
        scene
            .set_transform(first, Transform::from_translation([1, 2, 3]))
            .unwrap();
        scene
            .set_component(first, "zeta", ComponentValue::Int(1))
            .unwrap();
        scene
            .set_component(first, "alpha", ComponentValue::Text("a".to_owned()))
            .unwrap();
        scene
            .set_component(second, "secret", ComponentValue::Int(5))
            .unwrap();
        scene
            .set_component(third, "other", ComponentValue::Int(7))
            .unwrap();

        let all = ReplicationFilter::all();
        let snapshot = all.build_snapshot(&scene, 9).unwrap();
        assert_eq!(snapshot.tick, 9);
        let ids: Vec<EntityId> = snapshot.entities().keys().copied().collect();
        assert_eq!(ids, vec![first, second, third]);
        let first_names: Vec<&str> = snapshot
            .get(first)
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(first_names, vec!["alpha", "transform", "zeta"]);

        // `without(secret)` drops `secret` but keeps the entity with an empty
        // component map.
        let without = ReplicationFilter::without(["secret"]).unwrap();
        let filtered = without.build_snapshot(&scene, 1).unwrap();
        assert_eq!(filtered.len(), 3);
        assert!(filtered.get(second).unwrap().is_empty());
        assert!(filtered.get(first).unwrap().contains_key("transform"));
        assert!(filtered.get(third).unwrap().contains_key("other"));

        // `only(alpha)` keeps every entity, with only the matching components.
        let only = ReplicationFilter::only(["alpha", "missing"]).unwrap();
        let only_snapshot = only.build_snapshot(&scene, 2).unwrap();
        assert_eq!(only_snapshot.len(), 3);
        assert_eq!(only_snapshot.get(first).unwrap().len(), 1);
        assert!(only_snapshot.get(first).unwrap().contains_key("alpha"));
        assert!(only_snapshot.get(second).unwrap().is_empty());
        assert!(only_snapshot.get(third).unwrap().is_empty());
        assert!(only.allows("alpha"));
        assert!(!only.allows("zeta"));
        assert!(without.allows("transform"));
        assert!(!without.allows("secret"));
        assert!(all.allows("anything"));
    }

    #[test]
    fn filter_entities_matches_build_snapshot_and_validates_entities() {
        let mut entities = BTreeMap::new();
        let mut first = BTreeMap::new();
        first.insert("keep".to_owned(), ComponentValue::Int(1));
        first.insert("drop".to_owned(), ComponentValue::Int(2));
        entities.insert(entity(2), first);
        entities.insert(entity(1), BTreeMap::new());

        let filter = ReplicationFilter::without(["drop"]).unwrap();
        let snapshot = filter.filter_entities(4, &entities).unwrap();
        assert_eq!(snapshot.tick, 4);
        assert_eq!(snapshot.len(), 2);
        assert!(snapshot.get(entity(1)).unwrap().is_empty());
        assert_eq!(
            snapshot.get(entity(2)).unwrap().get("keep"),
            Some(&ComponentValue::Int(1))
        );
        assert!(!snapshot.get(entity(2)).unwrap().contains_key("drop"));

        let mut invalid = BTreeMap::new();
        invalid.insert(EntityId(0), BTreeMap::new());
        assert!(matches!(
            filter.filter_entities(0, &invalid),
            Err(SceneNetError::Netcode(_))
        ));
    }

    #[test]
    fn build_snapshot_fails_when_scene_exceeds_snapshot_entity_limit() {
        let mut scene = Scene::new();
        for _ in 0..=trit_netcode::MAX_SNAPSHOT_ENTITIES {
            let _ = scene.spawn();
        }
        let error = ReplicationFilter::all()
            .build_snapshot(&scene, 0)
            .unwrap_err();
        assert!(matches!(error, SceneNetError::Netcode(_)));
    }
}
