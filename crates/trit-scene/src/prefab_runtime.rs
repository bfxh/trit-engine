//! Runtime tracking of prefab instances instantiated from a [`PrefabLibrary`].
//!
//! A [`PrefabInstanceRegistry`] remembers, for each instance it created, which
//! scene entity corresponds to every expanded prefab local id, the optional
//! root transform override and all component overrides applied through the
//! registry. It builds on the same local-id scheme as [`PrefabLibrary::expand`]
//! and [`Prefab::instantiate_at`]:
//!
//! - **Local addressing**: every entity of the expanded prefab has a
//!   contiguous local id `0..n` (`0` is the root; base prefab entities come
//!   first, then each nested reference's expanded entities in reference
//!   order). Runtime overrides address entities by this *expanded local id*,
//!   so nested entities are overridden through the same flat local key. The
//!   library-level [`crate::NestedPrefabRef`] overrides and root transform
//!   overrides are already baked into the expansion.
//! - **Overrides**: [`PrefabInstanceRegistry::set_override`] writes the value
//!   into the scene immediately and records it; [`PrefabInstanceRegistry::clear_override`]
//!   restores the baseline value from the prefab expansion captured when the
//!   instance was last instantiated or refreshed (or removes an additional
//!   component). Overrides may target existing components or add extra
//!   components; the local id must exist in the instance. Precedence during
//!   instantiation/refresh is: prefab definition components, then the
//!   instantiate-time root transform override (local `0`, `transform`), then
//!   recorded component overrides in ascending `(local, component)` order.
//! - **Refresh**: [`PrefabInstanceRegistry::refresh_instance`] and
//!   [`PrefabInstanceRegistry::refresh_all`] re-resolve the prefab from the
//!   library and update the scene. Entities are matched **by expanded local
//!   id**: a local id present before and after keeps its scene [`EntityId`]
//!   (and its identity); old locals that disappeared are despawned; new locals
//!   get fresh ids. Because local ids are positional, inserting or removing a
//!   prefab entity shifts the local ids of later entities, which are therefore
//!   treated as removed and re-added. Kept entities have their components
//!   updated to the new definition, recorded overrides are re-applied, and
//!   overrides whose local id no longer exists are dropped. The root keeps its
//!   current external parent when the root entity survives; otherwise it is
//!   reattached to the remembered parent. Invalid hierarchies, missing
//!   prefabs, missing parents and limit violations fail atomically: the scene
//!   (including its event queue and subscriptions) and the registry are
//!   restored from backups taken before the refresh started.
//! - **Reports**: [`RefreshReport`] lists the entities added, removed and
//!   updated (sorted ascending by [`EntityId`]) and the instance ids refreshed.
//! - **Limits**: at most [`MAX_PREFAB_INSTANCES`] instances are tracked;
//!   unknown prefab names, missing parents and prefab expansion limits are
//!   reported as [`SceneError`] without changing the scene or the registry.
//!   [`PrefabInstanceRegistry::remove_instance`] only stops tracking an
//!   instance; the scene entities it created are left untouched.

use std::collections::{BTreeMap, BTreeSet};

use crate::events::SceneEvent;
use crate::id::EntityId;
use crate::library::PrefabLibrary;
use crate::limits::MAX_PREFAB_INSTANCES;
use crate::prefab::{Prefab, PrefabInstance};
use crate::scene::{Entity, Scene, SceneError, COMPONENT_TRANSFORM};
use crate::transform::Transform;
use crate::value::{validate_component_name, ComponentValue};

/// Identifies one recorded runtime override: the expanded prefab local entity
/// id and the component name. Keys order by local id first, then component.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PrefabOverrideKey {
    /// Expanded prefab local entity id.
    pub local: u32,
    /// Component name.
    pub component: String,
}

impl PrefabOverrideKey {
    /// Builds an override key.
    #[must_use]
    pub fn new(local: u32, component: impl Into<String>) -> Self {
        Self {
            local,
            component: component.into(),
        }
    }
}

/// One tracked prefab instance owned by a [`PrefabInstanceRegistry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedPrefabInstance {
    /// Registry-allocated instance id (monotonic from `1`, never reused).
    pub instance_id: u64,
    /// Library entry name the instance was instantiated from.
    pub prefab_name: String,
    /// Scene entity of expanded local id `0`.
    pub root: EntityId,
    /// External parent passed when the instance was created or last
    /// refreshed; `None` when the root is a scene root.
    pub parent: Option<EntityId>,
    /// Map from every expanded prefab local id to its scene entity.
    pub mapping: BTreeMap<u32, EntityId>,
    /// Instantiate-time root transform override, re-applied on refresh.
    pub root_transform_override: Option<Transform>,
    /// Component overrides recorded through the registry, applied after the
    /// prefab definition and `root_transform_override` on refresh.
    pub overrides: BTreeMap<PrefabOverrideKey, ComponentValue>,
}

impl TrackedPrefabInstance {
    /// The scene entity created for expanded prefab local id `local`.
    #[must_use]
    pub fn entity(&self, local: u32) -> Option<EntityId> {
        self.mapping.get(&local).copied()
    }

    /// Number of scene entities in the instance.
    #[must_use]
    pub fn len(&self) -> usize {
        self.mapping.len()
    }

    /// Whether the mapping is empty (never true for a created instance).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mapping.is_empty()
    }
}

/// What one or more refresh operations changed in the scene.
///
/// All entity lists are sorted in ascending [`EntityId`] order and contain no
/// duplicates. `added` lists entities spawned during the refresh, `removed`
/// lists previously live instance entities despawned during the refresh, and
/// `updated` lists surviving entities whose components, parent or child list
/// differ from their state before the refresh. `instances` lists the refreshed
/// instance ids in ascending order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefreshReport {
    /// Instance ids refreshed, in ascending order.
    pub instances: Vec<u64>,
    /// Entities spawned by the refresh, ascending by id.
    pub added: Vec<EntityId>,
    /// Entities despawned by the refresh, ascending by id.
    pub removed: Vec<EntityId>,
    /// Kept entities whose state changed, ascending by id.
    pub updated: Vec<EntityId>,
}

impl RefreshReport {
    /// Total number of entity changes (`added + removed + updated`).
    #[must_use]
    pub fn total_changes(&self) -> usize {
        self.added.len() + self.removed.len() + self.updated.len()
    }

    /// Whether no entity was added, removed or updated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total_changes() == 0
    }
}

struct EntitySnapshot {
    components: BTreeMap<String, ComponentValue>,
    parent: Option<EntityId>,
    children: Vec<EntityId>,
}

/// Runtime registry of prefab instances and their overrides.
///
/// See the module documentation for the local-id addressing, override,
/// refresh and rollback rules. The registry is plain value data:
/// `Clone`/`PartialEq` include every tracked instance, baseline expansion and
/// the next instance id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefabInstanceRegistry {
    next_instance_id: u64,
    instances: BTreeMap<u64, TrackedPrefabInstance>,
    baselines: BTreeMap<u64, Prefab>,
}

impl Default for PrefabInstanceRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PrefabInstanceRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_instance_id: 1,
            instances: BTreeMap::new(),
            baselines: BTreeMap::new(),
        }
    }

    /// Number of tracked instances.
    #[must_use]
    pub fn len(&self) -> usize {
        self.instances.len()
    }

    /// Whether no instance is tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.instances.is_empty()
    }

    /// Whether an instance with this id is tracked.
    #[must_use]
    pub fn contains(&self, instance_id: u64) -> bool {
        self.instances.contains_key(&instance_id)
    }

    /// All tracked instances in ascending instance-id order.
    #[must_use]
    pub fn instances(&self) -> Vec<&TrackedPrefabInstance> {
        self.instances.values().collect()
    }

    /// Tracked instance ids in ascending order.
    #[must_use]
    pub fn instance_ids(&self) -> Vec<u64> {
        self.instances.keys().copied().collect()
    }

    /// Borrows one tracked instance.
    #[must_use]
    pub fn get(&self, instance_id: u64) -> Option<&TrackedPrefabInstance> {
        self.instances.get(&instance_id)
    }

    /// The baseline expansion captured for `instance_id` when it was last
    /// instantiated or refreshed, before runtime overrides.
    #[must_use]
    pub fn baseline(&self, instance_id: u64) -> Option<&Prefab> {
        self.baselines.get(&instance_id)
    }

    /// The recorded component overrides of `instance_id`, or `None` for an
    /// unknown instance id.
    #[must_use]
    pub fn overrides(
        &self,
        instance_id: u64,
    ) -> Option<&BTreeMap<PrefabOverrideKey, ComponentValue>> {
        self.instances
            .get(&instance_id)
            .map(|tracked| &tracked.overrides)
    }

    /// Stops tracking `instance_id` and returns the tracked record.
    ///
    /// The scene entities created for the instance are **not** removed; this
    /// only detaches the registry entry and its baseline. The instance id is
    /// retired and never handed out again. Returns `None` for an unknown id.
    pub fn remove_instance(&mut self, instance_id: u64) -> Option<TrackedPrefabInstance> {
        self.baselines.remove(&instance_id);
        self.instances.remove(&instance_id)
    }

    /// Expands the library entry `name`, instantiates it into `scene` and
    /// starts tracking the instance.
    ///
    /// Resolution, instantiation, limits and events are exactly those of
    /// [`PrefabLibrary::instantiate`] (nested definitions are expanded first,
    /// so `mapping` contains every expanded local id). `root_override`
    /// replaces the root's local transform and is remembered for refreshes.
    /// On failure (unknown name, missing parent, invalid override, entity /
    /// component / depth / id / instance limits) neither `scene` nor the
    /// registry changes and no instance id is consumed.
    pub fn instantiate(
        &mut self,
        library: &PrefabLibrary,
        name: &str,
        scene: &mut Scene,
        parent: Option<EntityId>,
        root_override: Option<Transform>,
    ) -> Result<TrackedPrefabInstance, SceneError> {
        if self.instances.len() >= MAX_PREFAB_INSTANCES {
            return Err(SceneError::LimitExceeded {
                what: "prefab instances",
                limit: MAX_PREFAB_INSTANCES,
            });
        }
        let raw = self.next_instance_id;
        let next = raw
            .checked_add(1)
            .filter(|_| raw != 0)
            .ok_or(SceneError::LimitExceeded {
                what: "prefab instance ids",
                limit: usize::MAX,
            })?;
        let expanded = library.expand(name)?;
        let instance: PrefabInstance = expanded.instantiate_at(scene, parent, root_override)?;
        let tracked = TrackedPrefabInstance {
            instance_id: raw,
            prefab_name: name.to_owned(),
            root: instance.root,
            parent,
            mapping: instance.map,
            root_transform_override: root_override,
            overrides: BTreeMap::new(),
        };
        self.next_instance_id = next;
        self.baselines.insert(raw, expanded);
        self.instances.insert(raw, tracked.clone());
        Ok(tracked)
    }

    /// Sets a component override on the instance entity at expanded local id
    /// `local`, writes it into `scene` and records it.
    ///
    /// The local id must exist in the instance, `component` must be a valid
    /// component name and `value` must pass [`ComponentValue::validate`].
    /// Existing prefab components and additional components are both allowed;
    /// scene limits (for example `max_components_per_entity`) are enforced by
    /// the scene write. Every failure leaves the scene, the recorded overrides
    /// and the component events untouched; a successful call emits one
    /// `ComponentSet` event (through [`Scene::set_component`]).
    pub fn set_override(
        &mut self,
        instance_id: u64,
        local: u32,
        component: &str,
        value: ComponentValue,
        scene: &mut Scene,
    ) -> Result<(), SceneError> {
        let tracked = self
            .instances
            .get(&instance_id)
            .ok_or(SceneError::UnknownInstance(instance_id))?;
        let entity = tracked
            .mapping
            .get(&local)
            .copied()
            .ok_or_else(|| unknown_local(instance_id, local))?;
        validate_component_name(component)?;
        value.validate()?;
        scene.set_component(entity, component, value.clone())?;
        if let Some(tracked_mut) = self.instances.get_mut(&instance_id) {
            tracked_mut
                .overrides
                .insert(PrefabOverrideKey::new(local, component), value);
        }
        Ok(())
    }

    /// Clears one recorded override and restores the baseline component in
    /// `scene`, returning whether an override existed.
    ///
    /// The baseline is the prefab expansion captured when the instance was last
    /// instantiated or refreshed, with the instantiate-time root transform
    /// override applied for local `0` / `transform`. If the baseline has the
    /// component it is written back (`ComponentSet`); otherwise the additional
    /// component is removed (`ComponentRemoved` when present). When no override
    /// was recorded for `(local, component)`, the scene is untouched and
    /// `Ok(false)` is returned. Unknown instance ids yield
    /// [`SceneError::UnknownInstance`], locals outside the instance yield
    /// [`SceneError::InvalidPrefab`], invalid component names
    /// [`SceneError::InvalidComponentName`] and a missing scene entity
    /// [`SceneError::EntityNotFound`].
    pub fn clear_override(
        &mut self,
        instance_id: u64,
        local: u32,
        component: &str,
        scene: &mut Scene,
    ) -> Result<bool, SceneError> {
        let Some(tracked) = self.instances.get(&instance_id) else {
            return Err(SceneError::UnknownInstance(instance_id));
        };
        validate_component_name(component)?;
        let entity = tracked
            .mapping
            .get(&local)
            .copied()
            .ok_or_else(|| unknown_local(instance_id, local))?;
        let key = PrefabOverrideKey::new(local, component);
        if !tracked.overrides.contains_key(&key) {
            return Ok(false);
        }
        let baseline = self.baselines.get(&instance_id).ok_or_else(|| {
            SceneError::InvalidPrefab(format!(
                "prefab instance {instance_id} has no baseline expansion"
            ))
        })?;
        let baseline_entity = baseline
            .entity(local)
            .ok_or_else(|| unknown_local(instance_id, local))?;
        let mut restored = baseline_entity.component(component).cloned();
        if local == 0 && component == COMPONENT_TRANSFORM {
            if let Some(transform) = &tracked.root_transform_override {
                restored = Some(transform.to_component_value()?);
            }
        }
        match restored {
            Some(value) => {
                scene.set_component(entity, component, value)?;
            }
            None => {
                scene.remove_component(entity, component)?;
            }
        }
        if let Some(tracked_mut) = self.instances.get_mut(&instance_id) {
            tracked_mut.overrides.remove(&key);
        }
        Ok(true)
    }

    /// Re-resolves the instance's prefab from `library` and updates the scene
    /// atomically, returning what changed.
    ///
    /// Kept local ids reuse their scene entity ids; removed locals are
    /// despawned; added locals get fresh ids; components are updated to the new
    /// definition; recorded overrides (pruning overrides whose local id no
    /// longer exists) and the remembered root transform override are
    /// re-applied; internal hierarchy and sibling order match a fresh
    /// instantiation. The root keeps its current external parent when the root
    /// entity survives. On any failure the scene (text, `next_id`, events and
    /// subscriptions) and the registry are restored from backups and the error
    /// is returned.
    pub fn refresh_instance(
        &mut self,
        library: &PrefabLibrary,
        instance_id: u64,
        scene: &mut Scene,
    ) -> Result<RefreshReport, SceneError> {
        let scene_backup = scene.clone();
        let registry_backup = self.clone();
        let mut report = RefreshReport::default();
        if let Err(error) = self.refresh_one(library, instance_id, scene, &mut report) {
            *scene = scene_backup;
            *self = registry_backup;
            return Err(error);
        }
        sort_report(&mut report);
        Ok(report)
    }

    /// Refreshes every tracked instance in ascending instance-id order,
    /// atomically across all of them.
    ///
    /// The aggregate report lists every refreshed instance id and all added,
    /// removed and updated entities sorted ascending. If any instance fails,
    /// the scene and the registry are restored to their state before the call
    /// started (no instance is partially refreshed) and the error is returned.
    pub fn refresh_all(
        &mut self,
        library: &PrefabLibrary,
        scene: &mut Scene,
    ) -> Result<RefreshReport, SceneError> {
        let scene_backup = scene.clone();
        let registry_backup = self.clone();
        let mut report = RefreshReport::default();
        let ids: Vec<u64> = self.instances.keys().copied().collect();
        for instance_id in ids {
            if let Err(error) = self.refresh_one(library, instance_id, scene, &mut report) {
                *scene = scene_backup;
                *self = registry_backup;
                return Err(error);
            }
        }
        sort_report(&mut report);
        Ok(report)
    }

    fn refresh_one(
        &mut self,
        library: &PrefabLibrary,
        instance_id: u64,
        scene: &mut Scene,
        report: &mut RefreshReport,
    ) -> Result<(), SceneError> {
        let tracked = self
            .instances
            .get(&instance_id)
            .ok_or(SceneError::UnknownInstance(instance_id))?
            .clone();
        let expanded = library.expand(&tracked.prefab_name)?;
        let count = expanded.entities.len();
        if count == 0 {
            return Err(SceneError::InvalidPrefab(format!(
                "prefab {:?} expanded to no entities",
                tracked.prefab_name
            )));
        }
        let limits = scene.limits().clone();

        // Desired final components for every new local id.
        let mut final_components: Vec<BTreeMap<String, ComponentValue>> = Vec::with_capacity(count);
        for (index, entity) in expanded.entities.iter().enumerate() {
            let mut components = entity.components.clone();
            if index == 0 {
                if let Some(transform) = &tracked.root_transform_override {
                    components.insert(
                        COMPONENT_TRANSFORM.to_owned(),
                        transform.to_component_value()?,
                    );
                }
            }
            final_components.push(components);
        }
        let mut kept_overrides: BTreeMap<PrefabOverrideKey, ComponentValue> = BTreeMap::new();
        for (key, value) in &tracked.overrides {
            if (key.local as usize) < count {
                validate_component_name(&key.component)?;
                value.validate()?;
                if let Some(components) = final_components.get_mut(key.local as usize) {
                    components.insert(key.component.clone(), value.clone());
                    kept_overrides.insert(key.clone(), value.clone());
                }
            }
        }
        for components in &final_components {
            if components.len() > limits.max_components_per_entity {
                return Err(SceneError::LimitExceeded {
                    what: "components",
                    limit: limits.max_components_per_entity,
                });
            }
            for (name, value) in components {
                validate_component_name(name)?;
                value.validate()?;
            }
        }

        // Match old locals to live scene entities; plan reused and fresh ids.
        let mut old_existing: BTreeMap<u32, EntityId> = BTreeMap::new();
        for (&local, &old_id) in &tracked.mapping {
            if scene.contains(old_id) {
                old_existing.insert(local, old_id);
            }
        }
        let mut plan: Vec<Option<EntityId>> = vec![None; count];
        let mut kept_ids: BTreeSet<EntityId> = BTreeSet::new();
        for (local, slot) in plan.iter_mut().enumerate() {
            if let Some(&old_id) = old_existing.get(&(local as u32)) {
                *slot = Some(old_id);
                kept_ids.insert(old_id);
            }
        }
        let mut removed_ids: Vec<EntityId> = Vec::new();
        for &old_id in tracked.mapping.values() {
            if scene.contains(old_id) && !kept_ids.contains(&old_id) {
                removed_ids.push(old_id);
            }
        }
        removed_ids.sort_unstable();
        removed_ids.dedup();
        let removed_set: BTreeSet<EntityId> = removed_ids.iter().copied().collect();
        let added_count = plan.iter().filter(|slot| slot.is_none()).count();
        let final_len = scene
            .len()
            .saturating_sub(removed_ids.len())
            .saturating_add(added_count);
        if final_len > limits.max_entities {
            return Err(SceneError::LimitExceeded {
                what: "entities",
                limit: limits.max_entities,
            });
        }

        // External parent: keep the surviving root's current parent, otherwise
        // reattach to the remembered parent when it is still alive.
        let external_parent = match tracked.mapping.get(&0).copied() {
            Some(old_root) if scene.contains(old_root) => match scene.parent(old_root) {
                Some(parent) if removed_set.contains(&parent) => None,
                other => other,
            },
            _ => match tracked.parent {
                Some(parent) => {
                    if !scene.contains(parent) {
                        return Err(SceneError::EntityNotFound(parent));
                    }
                    Some(parent)
                }
                None => None,
            },
        };

        let (fresh_ids, next_id) = scene.preview_ids(added_count)?;
        let mut fresh_iter = fresh_ids.iter().copied();
        let mut new_ids: Vec<EntityId> = Vec::with_capacity(count);
        for slot in &plan {
            match slot {
                Some(id) => new_ids.push(*id),
                None => new_ids.push(fresh_iter.next().ok_or(SceneError::IdExhausted)?),
            }
        }

        // Snapshot surviving entities so the report can list real changes.
        let mut before: BTreeMap<EntityId, EntitySnapshot> = BTreeMap::new();
        for &id in &kept_ids {
            if let Some(entity) = scene.entity(id) {
                before.insert(
                    id,
                    EntitySnapshot {
                        components: entity.components().clone(),
                        parent: entity.parent(),
                        children: entity.children().to_vec(),
                    },
                );
            }
        }

        // Phase 1: detach kept non-root entities so obsolete parents can be
        // despawned safely and sibling order can be rebuilt deterministically.
        for &id in new_ids.iter().skip(1) {
            if kept_ids.contains(&id) && scene.parent(id).is_some() {
                scene.set_parent(id, None)?;
            }
        }

        // Phase 2: create fresh entities with the planned ids.
        for &id in &fresh_ids {
            if scene
                .entities
                .insert(
                    id,
                    Entity {
                        id,
                        parent: None,
                        children: Vec::new(),
                        components: BTreeMap::new(),
                    },
                )
                .is_some()
            {
                return Err(SceneError::InvalidPrefab(format!(
                    "fresh entity id {id} is already live"
                )));
            }
            scene.push_event(SceneEvent::Spawned { entity: id });
        }
        scene.next_id = next_id;

        // Phase 3: despawn entities whose local ids disappeared.
        for &id in &removed_ids {
            if !scene.contains(id) {
                continue;
            }
            if let Some(parent_id) = scene.parent(id) {
                if removed_set.contains(&parent_id) {
                    continue;
                }
            }
            scene.despawn(id);
        }

        // Phase 4: reattach every local in ascending local order. The expanded
        // prefab's parent ids are always strictly smaller than child ids, so
        // this rebuilds the exact hierarchy and sibling order of a fresh
        // instantiation (existing external siblings of the root are kept).
        for local in 0..count {
            let id = new_ids[local];
            let desired_parent = if local == 0 {
                external_parent
            } else {
                let parent_local = expanded.entities[local].parent.ok_or_else(|| {
                    SceneError::InvalidPrefab(format!(
                        "refreshed prefab local id {local} has no parent"
                    ))
                })?;
                let parent_index = parent_local as usize;
                let parent_id = new_ids.get(parent_index).copied().ok_or_else(|| {
                    SceneError::InvalidPrefab(format!(
                        "refreshed prefab local id {local} parent {parent_local} is out of range"
                    ))
                })?;
                Some(parent_id)
            };
            if scene.parent(id) != desired_parent {
                scene.set_parent(id, desired_parent)?;
            }
        }

        // Phase 5: bring kept and fresh components to the desired values.
        for local in 0..count {
            let id = new_ids[local];
            let desired = &final_components[local];
            let current_names: Vec<String> = scene
                .entity(id)
                .map(|entity| entity.components().keys().cloned().collect())
                .unwrap_or_default();
            for name in current_names {
                if !desired.contains_key(&name) {
                    scene.remove_component(id, &name)?;
                }
            }
            for (name, value) in desired {
                let unchanged =
                    scene.entity(id).and_then(|entity| entity.component(name)) == Some(value);
                if !unchanged {
                    scene.set_component(id, name, value.clone())?;
                }
            }
        }

        // Commit registry state.
        let mut new_mapping: BTreeMap<u32, EntityId> = BTreeMap::new();
        for (index, id) in new_ids.iter().enumerate() {
            let local = u32::try_from(index).map_err(|_| SceneError::LimitExceeded {
                what: "prefab entities",
                limit: u32::MAX as usize,
            })?;
            new_mapping.insert(local, *id);
        }
        let new_root = new_mapping
            .get(&0)
            .copied()
            .ok_or_else(|| SceneError::InvalidPrefab("refreshed prefab has no root".to_owned()))?;
        if let Some(tracked_mut) = self.instances.get_mut(&instance_id) {
            tracked_mut.root = new_root;
            tracked_mut.parent = external_parent;
            tracked_mut.mapping = new_mapping;
            tracked_mut.overrides = kept_overrides;
        }
        self.baselines.insert(instance_id, expanded);

        report.instances.push(instance_id);
        report.added.extend(fresh_ids.iter().copied());
        report.removed.extend(removed_ids.iter().copied());
        for (id, snapshot) in &before {
            if let Some(entity) = scene.entity(*id) {
                if entity.components() != &snapshot.components
                    || entity.parent() != snapshot.parent
                    || entity.children() != snapshot.children.as_slice()
                {
                    report.updated.push(*id);
                }
            }
        }
        Ok(())
    }
}

fn unknown_local(instance_id: u64, local: u32) -> SceneError {
    SceneError::InvalidPrefab(format!(
        "prefab instance {instance_id} has no local entity {local}"
    ))
}

fn sort_report(report: &mut RefreshReport) {
    report.instances.sort_unstable();
    report.added.sort_unstable();
    report.removed.sort_unstable();
    report.updated.sort_unstable();
}
