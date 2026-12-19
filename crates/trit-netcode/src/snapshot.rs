//! Replication snapshots, entity deltas and deterministic delta computation.
//!
//! A [`ReplicationSnapshot`] is a tick-stamped map from [`EntityId`] to that
//! entity's components. [`compute_delta`] compares two validated snapshots and
//! classifies every difference per entity into [`EntityDelta`] buckets:
//! `added` (component absent from the base), `modified` (present in both with a
//! different value) and `removed_components` (absent from the new snapshot).
//! Entities that disappeared go into `removed_entities`; newly created entities
//! go into `entities` with all their components in `added` (an entity created
//! with zero components is listed with an empty delta so its existence is not
//! lost). Existing entities without any change are omitted.
//!
//! [`SnapshotDelta::apply`] reverses [`compute_delta`]: given the exact base
//! snapshot (`base.tick == delta.base_tick`) it reproduces the current snapshot
//! byte-for-byte in value and order, refusing inconsistent deltas instead of
//! guessing.

use std::collections::BTreeMap;

use trit_scene::{is_valid_component_name, ComponentValue, EntityId};

use crate::error::NetcodeError;

/// Maximum number of entities in one snapshot.
pub const MAX_SNAPSHOT_ENTITIES: usize = 4096;
/// Maximum number of components on one entity in a snapshot.
pub const MAX_COMPONENTS_PER_ENTITY: usize = 64;
/// Maximum encoded size of one snapshot or delta message, in bytes (4 MiB).
pub const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;

/// Validates one entity identifier, rejecting zero.
pub(crate) fn validate_entity_id(entity: EntityId) -> Result<(), NetcodeError> {
    if entity.is_valid() {
        Ok(())
    } else {
        Err(NetcodeError::InvalidEntityId(entity.get()))
    }
}

/// Validates one component name and value pair.
pub(crate) fn validate_component_entry(
    name: &str,
    value: &ComponentValue,
) -> Result<(), NetcodeError> {
    if !is_valid_component_name(name) {
        return Err(NetcodeError::InvalidComponentName(name.to_owned()));
    }
    value
        .validate()
        .map_err(|error| NetcodeError::InvalidComponentValue {
            component: name.to_owned(),
            message: error.to_string(),
        })
}

fn validate_entity_components(
    entity: EntityId,
    components: &BTreeMap<String, ComponentValue>,
) -> Result<(), NetcodeError> {
    validate_entity_id(entity)?;
    if components.len() > MAX_COMPONENTS_PER_ENTITY {
        return Err(NetcodeError::TooManyComponents {
            entity,
            count: components.len(),
            limit: MAX_COMPONENTS_PER_ENTITY,
        });
    }
    for (name, value) in components {
        validate_component_entry(name, value)?;
    }
    Ok(())
}

/// A complete replication snapshot for one simulation tick.
///
/// Entities are ordered by [`EntityId`] and each entity's components by name,
/// so iteration and encoded bytes are deterministic. The fields are public so
/// callers can build snapshots directly; every operation that consumes a
/// snapshot validates it first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicationSnapshot {
    /// Simulation tick this snapshot describes.
    pub tick: u64,
    /// Entities and their components, ordered by entity id.
    pub entities: BTreeMap<EntityId, BTreeMap<String, ComponentValue>>,
}

impl ReplicationSnapshot {
    /// Creates an empty snapshot for `tick`.
    #[must_use]
    pub fn new(tick: u64) -> Self {
        Self {
            tick,
            entities: BTreeMap::new(),
        }
    }

    /// Inserts or replaces an entity's components, validating everything first.
    ///
    /// The entity id must be non-zero, the component map must hold at most
    /// [`MAX_COMPONENTS_PER_ENTITY`] entries with valid names and values, and
    /// adding a new entity must not exceed [`MAX_SNAPSHOT_ENTITIES`]. On any
    /// error the snapshot is left unchanged. Returns the entity's previous
    /// components, if it already existed.
    pub fn insert(
        &mut self,
        entity: EntityId,
        components: BTreeMap<String, ComponentValue>,
    ) -> Result<Option<BTreeMap<String, ComponentValue>>, NetcodeError> {
        validate_entity_components(entity, &components)?;
        if !self.entities.contains_key(&entity) && self.entities.len() >= MAX_SNAPSHOT_ENTITIES {
            return Err(NetcodeError::TooManyEntities {
                count: self.entities.len() + 1,
                limit: MAX_SNAPSHOT_ENTITIES,
            });
        }
        Ok(self.entities.insert(entity, components))
    }

    /// Removes an entity and returns its components, if it existed.
    pub fn remove(&mut self, entity: EntityId) -> Option<BTreeMap<String, ComponentValue>> {
        self.entities.remove(&entity)
    }

    /// Returns an entity's components, if the entity exists.
    #[must_use]
    pub fn get(&self, entity: EntityId) -> Option<&BTreeMap<String, ComponentValue>> {
        self.entities.get(&entity)
    }

    /// All entities in ascending id order.
    #[must_use]
    pub fn entities(&self) -> &BTreeMap<EntityId, BTreeMap<String, ComponentValue>> {
        &self.entities
    }

    /// Number of entities in the snapshot.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entities.len()
    }

    /// Whether the snapshot holds no entities.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    /// Checks every structural and value invariant of the snapshot.
    ///
    /// Rejects zero entity ids, more than [`MAX_SNAPSHOT_ENTITIES`] entities,
    /// more than [`MAX_COMPONENTS_PER_ENTITY`] components on one entity,
    /// invalid component names and values that fail the `trit-scene`
    /// validation rules (non-finite floats, oversized text or collections,
    /// excessive nesting or node counts).
    pub fn validate(&self) -> Result<(), NetcodeError> {
        if self.entities.len() > MAX_SNAPSHOT_ENTITIES {
            return Err(NetcodeError::TooManyEntities {
                count: self.entities.len(),
                limit: MAX_SNAPSHOT_ENTITIES,
            });
        }
        for (entity, components) in &self.entities {
            validate_entity_components(*entity, components)?;
        }
        Ok(())
    }
}

/// Changes to one entity between a base snapshot and a newer snapshot.
///
/// For a newly created entity every component is in `added` (and `modified`
/// and `removed_components` are empty). For an existing entity `added` holds
/// component names absent from the base, `modified` holds names present in
/// both whose value changed, and `removed_components` holds names absent from
/// the new snapshot, sorted ascending.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntityDelta {
    /// Components present in the new snapshot and absent from the base.
    pub added: BTreeMap<String, ComponentValue>,
    /// Components present in both snapshots whose value changed.
    pub modified: BTreeMap<String, ComponentValue>,
    /// Component names removed from the entity, sorted ascending.
    pub removed_components: Vec<String>,
}

impl EntityDelta {
    /// Whether all three buckets are empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.modified.is_empty() && self.removed_components.is_empty()
    }
}

/// Incremental difference between a base snapshot and a newer snapshot.
///
/// `removed_entities` is sorted ascending and `entities` is keyed by entity id
/// (so iterating it yields ascending ids as well). Entity entries with no
/// changes are omitted by [`compute_delta`], except that a newly created entity
/// is always listed even when it has zero components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotDelta {
    /// Tick of the base snapshot this delta applies to.
    pub base_tick: u64,
    /// Tick of the snapshot produced by applying this delta.
    pub tick: u64,
    /// Entities present in the base and absent from the new snapshot.
    pub removed_entities: Vec<EntityId>,
    /// Per-entity changes, keyed by entity id.
    pub entities: BTreeMap<EntityId, EntityDelta>,
}

/// Computes the delta that turns `base` into `current`.
///
/// Both snapshots are validated first. `base.tick` is recorded in
/// [`SnapshotDelta::base_tick`] and `current.tick` in [`SnapshotDelta::tick`];
/// the ticks are not required to be ordered, so a caller can also reverse a
/// delta or compare arbitrary snapshots. Unchanged existing entities are not
/// stored; the output is deterministic for equal inputs.
pub fn compute_delta(
    base: &ReplicationSnapshot,
    current: &ReplicationSnapshot,
) -> Result<SnapshotDelta, NetcodeError> {
    base.validate()?;
    current.validate()?;

    let mut removed_entities = Vec::new();
    for entity in base.entities.keys() {
        if !current.entities.contains_key(entity) {
            removed_entities.push(*entity);
        }
    }

    let mut entities = BTreeMap::new();
    for (entity, current_components) in &current.entities {
        match base.entities.get(entity) {
            None => {
                // A newly created entity is always listed, even when it has no
                // components, so `apply` can recreate it.
                let delta = EntityDelta {
                    added: current_components.clone(),
                    modified: BTreeMap::new(),
                    removed_components: Vec::new(),
                };
                entities.insert(*entity, delta);
            }
            Some(base_components) => {
                let mut delta = EntityDelta::default();
                for (name, value) in current_components {
                    match base_components.get(name) {
                        None => {
                            delta.added.insert(name.clone(), value.clone());
                        }
                        Some(old) if old != value => {
                            delta.modified.insert(name.clone(), value.clone());
                        }
                        Some(_) => {}
                    }
                }
                for name in base_components.keys() {
                    if !current_components.contains_key(name) {
                        delta.removed_components.push(name.clone());
                    }
                }
                if !delta.is_empty() {
                    entities.insert(*entity, delta);
                }
            }
        }
    }

    Ok(SnapshotDelta {
        base_tick: base.tick,
        tick: current.tick,
        removed_entities,
        entities,
    })
}

impl SnapshotDelta {
    /// Whether the delta changes nothing.
    ///
    /// An empty delta has no removed entities and no entity entries; applying
    /// it to its base yields an equal snapshot with the delta's tick.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.removed_entities.is_empty() && self.entities.is_empty()
    }

    /// Applies the delta to `base` and returns the resulting snapshot.
    ///
    /// `base.tick` must equal [`SnapshotDelta::base_tick`], otherwise
    /// [`NetcodeError::BaseMismatch`] is returned. The delta structure, the
    /// base and the result are validated; inconsistent deltas are rejected with
    /// [`NetcodeError::InvalidDelta`] (removing an entity or component that is
    /// not in the base, adding a component that already exists, modifying a
    /// component that is missing, or putting non-`added` changes in a newly
    /// created entity's entry). The returned snapshot carries `self.tick`, and
    /// entity order and component text match the snapshot the delta was
    /// computed from.
    pub fn apply(&self, base: &ReplicationSnapshot) -> Result<ReplicationSnapshot, NetcodeError> {
        if base.tick != self.base_tick {
            return Err(NetcodeError::BaseMismatch {
                expected: self.base_tick,
                got: base.tick,
            });
        }
        base.validate()?;
        self.validate_structure()?;

        let mut entities = base.entities.clone();
        for entity in &self.removed_entities {
            if entities.remove(entity).is_none() {
                return Err(NetcodeError::InvalidDelta(format!(
                    "removed entity {entity} is not in the base snapshot"
                )));
            }
        }

        for (entity, delta) in &self.entities {
            if let Some(existing) = entities.get_mut(entity) {
                for name in &delta.removed_components {
                    if existing.remove(name).is_none() {
                        return Err(NetcodeError::InvalidDelta(format!(
                            "removed component {name:?} of entity {entity} is not in the base snapshot"
                        )));
                    }
                }
                for (name, value) in &delta.added {
                    if existing.contains_key(name) {
                        return Err(NetcodeError::InvalidDelta(format!(
                            "added component {name:?} already exists on entity {entity}"
                        )));
                    }
                    existing.insert(name.clone(), value.clone());
                }
                for (name, value) in &delta.modified {
                    if !existing.contains_key(name) {
                        return Err(NetcodeError::InvalidDelta(format!(
                            "modified component {name:?} is missing on entity {entity}"
                        )));
                    }
                    existing.insert(name.clone(), value.clone());
                }
                if existing.len() > MAX_COMPONENTS_PER_ENTITY {
                    return Err(NetcodeError::TooManyComponents {
                        entity: *entity,
                        count: existing.len(),
                        limit: MAX_COMPONENTS_PER_ENTITY,
                    });
                }
            } else {
                if !delta.modified.is_empty() || !delta.removed_components.is_empty() {
                    return Err(NetcodeError::InvalidDelta(format!(
                        "new entity {entity} delta may only contain added components"
                    )));
                }
                if entities.len() >= MAX_SNAPSHOT_ENTITIES {
                    return Err(NetcodeError::TooManyEntities {
                        count: entities.len() + 1,
                        limit: MAX_SNAPSHOT_ENTITIES,
                    });
                }
                entities.insert(*entity, delta.added.clone());
            }
        }

        let result = ReplicationSnapshot {
            tick: self.tick,
            entities,
        };
        result.validate()?;
        Ok(result)
    }

    /// Validates the delta's internal structure, names and values.
    ///
    /// Checks ordering and uniqueness of `removed_entities`,
    /// `removed_components` and entity keys, disjointness of removed, added
    /// and modified names, component limits and every component name and
    /// value. Also ensures no entity is both removed and updated.
    pub(crate) fn validate_structure(&self) -> Result<(), NetcodeError> {
        if self.removed_entities.len() > MAX_SNAPSHOT_ENTITIES {
            return Err(NetcodeError::TooManyEntities {
                count: self.removed_entities.len(),
                limit: MAX_SNAPSHOT_ENTITIES,
            });
        }
        if self.entities.len() > MAX_SNAPSHOT_ENTITIES {
            return Err(NetcodeError::TooManyEntities {
                count: self.entities.len(),
                limit: MAX_SNAPSHOT_ENTITIES,
            });
        }
        let mut previous: Option<EntityId> = None;
        for entity in &self.removed_entities {
            validate_entity_id(*entity)?;
            if let Some(prev) = previous {
                if *entity == prev {
                    return Err(NetcodeError::DuplicateEntry("removed entity"));
                }
                if *entity < prev {
                    return Err(NetcodeError::UnsortedEntries("removed entity"));
                }
            }
            previous = Some(*entity);
        }

        for (entity, delta) in &self.entities {
            validate_entity_id(*entity)?;
            if self.removed_entities.binary_search(entity).is_ok() {
                return Err(NetcodeError::InvalidDelta(format!(
                    "entity {entity} is both removed and updated"
                )));
            }
            if delta.added.len() + delta.modified.len() > MAX_COMPONENTS_PER_ENTITY {
                return Err(NetcodeError::TooManyComponents {
                    entity: *entity,
                    count: delta.added.len() + delta.modified.len(),
                    limit: MAX_COMPONENTS_PER_ENTITY,
                });
            }
            if delta.removed_components.len() > MAX_COMPONENTS_PER_ENTITY {
                return Err(NetcodeError::TooManyComponents {
                    entity: *entity,
                    count: delta.removed_components.len(),
                    limit: MAX_COMPONENTS_PER_ENTITY,
                });
            }
            for (name, value) in delta.added.iter().chain(delta.modified.iter()) {
                validate_component_entry(name, value)?;
            }
            let mut previous_name: Option<&str> = None;
            for name in &delta.removed_components {
                if !is_valid_component_name(name) {
                    return Err(NetcodeError::InvalidComponentName(name.clone()));
                }
                if let Some(prev) = previous_name {
                    if name == prev {
                        return Err(NetcodeError::DuplicateEntry("removed component"));
                    }
                    if name.as_str() < prev {
                        return Err(NetcodeError::UnsortedEntries("removed component"));
                    }
                }
                if delta.added.contains_key(name) || delta.modified.contains_key(name) {
                    return Err(NetcodeError::InvalidDelta(format!(
                        "component {name:?} of entity {entity} is both removed and added or modified"
                    )));
                }
                previous_name = Some(name.as_str());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn components(pairs: &[(&str, ComponentValue)]) -> BTreeMap<String, ComponentValue> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect()
    }

    fn entity(raw: u64) -> EntityId {
        EntityId::new(raw).expect("valid entity id")
    }

    #[test]
    fn snapshot_insert_remove_and_validate() {
        let mut snapshot = ReplicationSnapshot::new(7);
        assert!(snapshot.is_empty());
        assert_eq!(snapshot.len(), 0);

        let first = components(&[("pos", ComponentValue::Vec3i([1, 2, 3]))]);
        assert_eq!(snapshot.insert(entity(1), first.clone()), Ok(None));
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot.get(entity(1)), Some(&first));
        assert_eq!(snapshot.entities().len(), 1);

        let replacement = components(&[("name", ComponentValue::Text("hero".to_owned()))]);
        assert_eq!(
            snapshot.insert(entity(1), replacement.clone()),
            Ok(Some(first))
        );
        assert_eq!(snapshot.remove(entity(1)), Some(replacement));
        assert!(snapshot.remove(entity(1)).is_none());
        assert!(snapshot.is_empty());
        snapshot.validate().unwrap();

        // Zero entity ids are rejected everywhere.
        assert_eq!(
            snapshot.insert(EntityId(0), BTreeMap::new()),
            Err(NetcodeError::InvalidEntityId(0))
        );
        // Invalid component names and values are rejected atomically.
        let before = snapshot.clone();
        assert_eq!(
            snapshot.insert(entity(2), components(&[("Bad", ComponentValue::Null)])),
            Err(NetcodeError::InvalidComponentName("Bad".to_owned()))
        );
        assert_eq!(
            snapshot.insert(
                entity(2),
                components(&[("ok", ComponentValue::Float(f64::NAN))])
            ),
            Err(NetcodeError::InvalidComponentValue {
                component: "ok".to_owned(),
                message: "invalid component value: float must be finite".to_owned(),
            })
        );
        assert_eq!(snapshot, before);

        // Component-count limit per entity.
        let mut too_many: BTreeMap<String, ComponentValue> = BTreeMap::new();
        for index in 0..=MAX_COMPONENTS_PER_ENTITY {
            too_many.insert(format!("c{index}"), ComponentValue::Int(index as i64));
        }
        assert_eq!(
            snapshot.insert(entity(2), too_many),
            Err(NetcodeError::TooManyComponents {
                entity: entity(2),
                count: MAX_COMPONENTS_PER_ENTITY + 1,
                limit: MAX_COMPONENTS_PER_ENTITY,
            })
        );

        // Entity-count limit in insert and validate.
        let mut full = ReplicationSnapshot::new(0);
        for raw in 1..=(MAX_SNAPSHOT_ENTITIES as u64) {
            full.insert(entity(raw), BTreeMap::new()).unwrap();
        }
        assert_eq!(
            full.insert(entity(MAX_SNAPSHOT_ENTITIES as u64 + 1), BTreeMap::new()),
            Err(NetcodeError::TooManyEntities {
                count: MAX_SNAPSHOT_ENTITIES + 1,
                limit: MAX_SNAPSHOT_ENTITIES,
            })
        );
        full.validate().unwrap();

        let mut oversized = full;
        oversized
            .entities
            .insert(entity(MAX_SNAPSHOT_ENTITIES as u64 + 1), BTreeMap::new());
        assert_eq!(
            oversized.validate(),
            Err(NetcodeError::TooManyEntities {
                count: MAX_SNAPSHOT_ENTITIES + 1,
                limit: MAX_SNAPSHOT_ENTITIES,
            })
        );
        oversized.entities.clear();
        oversized.entities.insert(EntityId(0), BTreeMap::new());
        assert_eq!(oversized.validate(), Err(NetcodeError::InvalidEntityId(0)));
    }

    #[test]
    fn compute_delta_classifies_changes_and_omits_unchanged_entities() {
        let mut base = ReplicationSnapshot::new(10);
        base.insert(
            entity(1),
            components(&[
                ("keep", ComponentValue::Int(1)),
                ("change", ComponentValue::Int(2)),
                ("drop", ComponentValue::Int(3)),
            ]),
        )
        .unwrap();
        base.insert(
            entity(2),
            components(&[("gone", ComponentValue::Bool(true))]),
        )
        .unwrap();
        base.insert(entity(3), components(&[("same", ComponentValue::Null)]))
            .unwrap();

        let mut current = ReplicationSnapshot::new(4);
        current
            .insert(
                entity(1),
                components(&[
                    ("keep", ComponentValue::Int(1)),
                    ("change", ComponentValue::Int(20)),
                    ("fresh", ComponentValue::Text("新".to_owned())),
                ]),
            )
            .unwrap();
        current
            .insert(entity(3), components(&[("same", ComponentValue::Null)]))
            .unwrap();
        current.insert(entity(4), BTreeMap::new()).unwrap();
        current
            .insert(entity(5), components(&[("a", ComponentValue::Int(-1))]))
            .unwrap();

        let delta = compute_delta(&base, &current).unwrap();
        // Ticks are recorded even though the base tick is newer.
        assert_eq!(delta.base_tick, 10);
        assert_eq!(delta.tick, 4);
        assert!(!delta.is_empty());
        assert_eq!(delta.removed_entities, vec![entity(2)]);
        assert!(!delta.entities.contains_key(&entity(3)));
        assert!(!delta.entities.contains_key(&entity(2)));

        let changed = &delta.entities[&entity(1)];
        assert_eq!(
            changed.added,
            components(&[("fresh", ComponentValue::Text("新".to_owned()))])
        );
        assert_eq!(
            changed.modified,
            components(&[("change", ComponentValue::Int(20))])
        );
        assert_eq!(changed.removed_components, vec!["drop".to_owned()]);

        // Newly created entities keep all components in `added`; an empty new
        // entity is listed with an empty delta so apply can recreate it.
        let empty_new = &delta.entities[&entity(4)];
        assert!(empty_new.is_empty());
        let new_entity = &delta.entities[&entity(5)];
        assert_eq!(
            new_entity.added,
            components(&[("a", ComponentValue::Int(-1))])
        );
        assert!(new_entity.modified.is_empty());
        assert!(new_entity.removed_components.is_empty());

        // Entity ids come out sorted ascending.
        let keys: Vec<u64> = delta.entities.keys().map(|id| id.get()).collect();
        assert_eq!(keys, vec![1, 4, 5]);

        // Applying the delta reproduces `current` exactly.
        assert_eq!(delta.apply(&base).unwrap(), current);
    }

    #[test]
    fn delta_apply_round_trips_and_rejects_base_mismatch() {
        let mut base = ReplicationSnapshot::new(1);
        base.insert(
            entity(1),
            components(&[
                ("pos", ComponentValue::Vec3i([0, 0, 0])),
                ("tag", ComponentValue::Text("base".to_owned())),
            ]),
        )
        .unwrap();
        let mut current = ReplicationSnapshot::new(2);
        current
            .insert(
                entity(1),
                components(&[
                    ("pos", ComponentValue::Vec3i([9, -8, 7])),
                    ("extra", ComponentValue::Float(-0.5)),
                ]),
            )
            .unwrap();
        current
            .insert(
                entity(9),
                components(&[("list", ComponentValue::List(vec![ComponentValue::Int(1)]))]),
            )
            .unwrap();

        let delta = compute_delta(&base, &current).unwrap();
        let applied = delta.apply(&base).unwrap();
        assert_eq!(applied, current);
        assert_eq!(applied.tick, 2);
        let order: Vec<u64> = applied.entities.keys().map(|id| id.get()).collect();
        assert_eq!(order, vec![1, 9]);
        assert!(
            !applied.get(entity(1)).unwrap().contains_key("tag"),
            "removed components do not leak into the result"
        );

        let mut wrong_tick = base.clone();
        wrong_tick.tick = 99;
        assert_eq!(
            delta.apply(&wrong_tick),
            Err(NetcodeError::BaseMismatch {
                expected: 1,
                got: 99,
            })
        );
    }

    #[test]
    fn delta_apply_rejects_inconsistent_deltas() {
        let mut base = ReplicationSnapshot::new(5);
        base.insert(entity(1), components(&[("a", ComponentValue::Int(1))]))
            .unwrap();

        let delta =
            |entities: BTreeMap<EntityId, EntityDelta>, removed: Vec<EntityId>| SnapshotDelta {
                base_tick: 5,
                tick: 6,
                removed_entities: removed,
                entities,
            };

        // Removing an entity that is not in the base.
        let missing_entity = delta(BTreeMap::new(), vec![entity(2)]);
        assert!(matches!(
            missing_entity.apply(&base),
            Err(NetcodeError::InvalidDelta(_))
        ));

        // Adding a component that already exists.
        let mut added_existing = EntityDelta::default();
        added_existing
            .added
            .insert("a".to_owned(), ComponentValue::Int(2));
        let mut entities = BTreeMap::new();
        entities.insert(entity(1), added_existing);
        assert!(matches!(
            delta(entities, Vec::new()).apply(&base),
            Err(NetcodeError::InvalidDelta(_))
        ));

        // Modifying a component that is missing.
        let mut modified_missing = EntityDelta::default();
        modified_missing
            .modified
            .insert("b".to_owned(), ComponentValue::Int(2));
        let mut entities = BTreeMap::new();
        entities.insert(entity(1), modified_missing);
        assert!(matches!(
            delta(entities, Vec::new()).apply(&base),
            Err(NetcodeError::InvalidDelta(_))
        ));

        // Removing a component that is missing.
        let mut removed_missing = EntityDelta::default();
        removed_missing.removed_components.push("b".to_owned());
        let mut entities = BTreeMap::new();
        entities.insert(entity(1), removed_missing);
        assert!(matches!(
            delta(entities, Vec::new()).apply(&base),
            Err(NetcodeError::InvalidDelta(_))
        ));

        // A newly created entity may not carry modified or removed components.
        let mut new_with_modified = EntityDelta::default();
        new_with_modified
            .modified
            .insert("a".to_owned(), ComponentValue::Int(1));
        let mut entities = BTreeMap::new();
        entities.insert(entity(7), new_with_modified);
        assert!(matches!(
            delta(entities, Vec::new()).apply(&base),
            Err(NetcodeError::InvalidDelta(_))
        ));

        // Same entity both removed and updated.
        let mut entities = BTreeMap::new();
        entities.insert(entity(1), EntityDelta::default());
        assert!(matches!(
            delta(entities, vec![entity(1)]).apply(&base),
            Err(NetcodeError::InvalidDelta(_))
        ));

        // A component removed and added at once.
        let mut conflicting = EntityDelta::default();
        conflicting
            .added
            .insert("a".to_owned(), ComponentValue::Int(2));
        conflicting.removed_components.push("a".to_owned());
        let mut entities = BTreeMap::new();
        entities.insert(entity(1), conflicting);
        let conflict_delta = delta(entities, Vec::new());
        assert!(matches!(
            conflict_delta.apply(&base),
            Err(NetcodeError::InvalidDelta(_))
        ));
        // `validate_structure` is also what the encoder calls.
        assert!(matches!(
            conflict_delta.validate_structure(),
            Err(NetcodeError::InvalidDelta(_))
        ));

        // Unsorted and duplicate removed entities are structural errors.
        let mut unsorted = delta(BTreeMap::new(), vec![entity(2), entity(1)]);
        assert_eq!(
            unsorted.validate_structure(),
            Err(NetcodeError::UnsortedEntries("removed entity"))
        );
        unsorted.removed_entities = vec![entity(1), entity(1)];
        assert_eq!(
            unsorted.validate_structure(),
            Err(NetcodeError::DuplicateEntry("removed entity"))
        );
        unsorted.removed_entities = vec![EntityId(0)];
        assert_eq!(
            unsorted.validate_structure(),
            Err(NetcodeError::InvalidEntityId(0))
        );
    }

    #[test]
    fn empty_delta_is_empty_and_applies_identically() {
        let mut base = ReplicationSnapshot::new(3);
        base.insert(entity(1), components(&[("a", ComponentValue::Int(1))]))
            .unwrap();
        let delta = compute_delta(&base, &base.clone()).unwrap();
        assert!(delta.is_empty());
        assert!(delta.entities.is_empty());
        assert!(delta.removed_entities.is_empty());
        assert_eq!(delta.base_tick, 3);
        assert_eq!(delta.tick, 3);
        assert_eq!(delta.apply(&base).unwrap(), base);

        // An empty snapshot has an empty delta and applies back to empty.
        let empty = ReplicationSnapshot::new(0);
        let empty_delta = compute_delta(&empty, &empty).unwrap();
        assert!(empty_delta.is_empty());
        assert_eq!(empty_delta.apply(&empty).unwrap(), empty);
    }
}
