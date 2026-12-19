//! The scene container: entities, components, hierarchy and lifecycle.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use crate::events::{SceneEvent, SceneEventFilter, SceneSubscription, SceneSubscriptionId};
use crate::id::EntityId;
use crate::limits::{SceneLimits, MAX_SCENE_SUBSCRIPTIONS};
use crate::transform::{AffineTransform, Transform};
use crate::value::{is_valid_component_name, validate_component_name, ComponentValue};

/// Component name of the built-in local transform.
pub const COMPONENT_TRANSFORM: &str = "transform";
/// Component name of the built-in entity name.
pub const COMPONENT_NAME: &str = "name";
/// Component name of the built-in visibility flag.
pub const COMPONENT_VISIBLE: &str = "visible";

/// Why a scene or prefab operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneError {
    /// The referenced entity does not exist.
    EntityNotFound(EntityId),
    /// A component name breaks the lowercase `[a-z0-9_.-]` 1..=64 byte rule.
    InvalidComponentName(String),
    /// A component value failed validation (for example a non-finite float).
    InvalidComponentValue(String),
    /// A built-in transform value is malformed or fails transform validation.
    InvalidTransform(String),
    /// Checked transform arithmetic overflowed `i128` or the `i64` result range.
    TransformOverflow,
    /// A count or size limit was exceeded.
    LimitExceeded {
        /// What was being limited (`entities`, `components`, ...).
        what: &'static str,
        /// The configured limit.
        limit: usize,
    },
    /// A value nested deeper than the allowed number of levels.
    ValueTooDeep {
        /// Maximum nesting depth.
        limit: usize,
    },
    /// A list or map has too many entries.
    ValueTooLong {
        /// Actual number of entries.
        len: usize,
        /// Maximum entries.
        limit: usize,
    },
    /// A value has too many nodes.
    ValueTooManyNodes {
        /// Maximum number of nodes.
        limit: usize,
    },
    /// The total text stored in one value is too large.
    ValueTextTooLong {
        /// Maximum total bytes.
        limit: usize,
    },
    /// One string or map key is too long.
    StringTooLong {
        /// Actual byte length.
        bytes: usize,
        /// Maximum byte length.
        limit: usize,
    },
    /// The hierarchy would exceed its maximum depth.
    HierarchyDepthExceeded {
        /// Maximum depth in edges.
        limit: usize,
    },
    /// An entity was made a child of itself.
    SelfParent(EntityId),
    /// The requested parent is the entity itself or one of its descendants.
    Cycle(EntityId),
    /// No further non-zero identifier can be allocated.
    IdExhausted,
    /// A prefab name is empty, too long, or contains control characters.
    InvalidPrefabName(String),
    /// A prefab's structure is invalid.
    InvalidPrefab(String),
    /// A text document is larger than [`crate::MAX_TEXT_BYTES`].
    TextTooLarge {
        /// Actual byte size.
        bytes: usize,
        /// Maximum byte size.
        limit: usize,
    },
    /// Text parsing or structural validation failed.
    Parse {
        /// 1-based line number, or 0 for a document-wide failure.
        line: usize,
        /// Description of the problem.
        message: String,
    },
    /// A scene diff or patch is malformed or cannot be applied consistently.
    InvalidDiff(String),
    /// A patch was applied to a scene whose canonical text differs from the
    /// diff's recorded base.
    DiffConflict,
    /// A filesystem operation while saving or loading failed.
    Io(String),
    /// No live scene subscription has this identifier (it was never issued or
    /// was unsubscribed).
    UnknownSubscription(SceneSubscriptionId),
    /// No tracked prefab instance has this identifier.
    UnknownInstance(u64),
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EntityNotFound(id) => write!(f, "entity {id} does not exist"),
            Self::InvalidComponentName(name) => write!(f, "invalid component name {name:?}"),
            Self::InvalidComponentValue(message) => {
                write!(f, "invalid component value: {message}")
            }
            Self::InvalidTransform(message) => write!(f, "invalid transform: {message}"),
            Self::TransformOverflow => write!(f, "transform arithmetic overflow"),
            Self::LimitExceeded { what, limit } => {
                write!(f, "{what} limit of {limit} exceeded")
            }
            Self::ValueTooDeep { limit } => {
                write!(f, "component value nesting exceeds {limit}")
            }
            Self::ValueTooLong { len, limit } => {
                write!(f, "collection length {len} exceeds {limit}")
            }
            Self::ValueTooManyNodes { limit } => {
                write!(f, "component value has more than {limit} nodes")
            }
            Self::ValueTextTooLong { limit } => {
                write!(f, "component value text exceeds {limit} bytes")
            }
            Self::StringTooLong { bytes, limit } => {
                write!(f, "string of {bytes} bytes exceeds {limit} bytes")
            }
            Self::HierarchyDepthExceeded { limit } => {
                write!(f, "hierarchy depth exceeds {limit}")
            }
            Self::SelfParent(id) => write!(f, "entity {id} cannot be its own parent"),
            Self::Cycle(id) => write!(f, "reparenting {id} would create a cycle"),
            Self::IdExhausted => write!(f, "no further entity identifiers are available"),
            Self::InvalidPrefabName(name) => write!(f, "invalid prefab name {name:?}"),
            Self::InvalidPrefab(message) => write!(f, "invalid prefab: {message}"),
            Self::TextTooLarge { bytes, limit } => {
                write!(f, "text of {bytes} bytes exceeds {limit} bytes")
            }
            Self::Parse { line, message } => write!(f, "line {line}: {message}"),
            Self::InvalidDiff(message) => write!(f, "invalid scene diff: {message}"),
            Self::DiffConflict => write!(f, "scene does not match the base of the diff"),
            Self::Io(message) => write!(f, "i/o error: {message}"),
            Self::UnknownSubscription(id) => write!(f, "unknown scene subscription {id}"),
            Self::UnknownInstance(id) => write!(f, "prefab instance {id} is not tracked"),
        }
    }
}

impl std::error::Error for SceneError {}

/// One live entity: identity, hierarchy links and components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entity {
    pub(crate) id: EntityId,
    pub(crate) parent: Option<EntityId>,
    pub(crate) children: Vec<EntityId>,
    pub(crate) components: BTreeMap<String, ComponentValue>,
}

impl Entity {
    /// The entity's identifier.
    #[must_use]
    pub fn id(&self) -> EntityId {
        self.id
    }

    /// The entity's parent, or `None` for a root.
    #[must_use]
    pub fn parent(&self) -> Option<EntityId> {
        self.parent
    }

    /// Direct children in deterministic insertion order.
    #[must_use]
    pub fn children(&self) -> &[EntityId] {
        &self.children
    }

    /// All components, ordered by component name.
    #[must_use]
    pub fn components(&self) -> &BTreeMap<String, ComponentValue> {
        &self.components
    }

    /// Looks up one component without validating the name.
    #[must_use]
    pub fn component(&self, name: &str) -> Option<&ComponentValue> {
        self.components.get(name)
    }

    /// Whether this entity has a component with that name.
    #[must_use]
    pub fn has_component(&self, name: &str) -> bool {
        self.components.contains_key(name)
    }

    /// The `name` component, when it is stored as text.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.components
            .get(COMPONENT_NAME)
            .and_then(ComponentValue::as_str)
    }

    /// The local transform; identity when no `transform` component is stored.
    pub fn transform(&self) -> Result<Transform, SceneError> {
        local_transform_from_components(&self.components)
    }

    /// Visibility; `true` when no `visible` component is stored.
    pub fn visible(&self) -> Result<bool, SceneError> {
        visible_from_components(&self.components)
    }
}

/// Result of [`Scene::compose`]: old `other` ids mapped to fresh `self` ids.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneMapping {
    /// Every entity copied from `other`, keyed by its original id.
    pub map: BTreeMap<EntityId, EntityId>,
    /// New ids of the copied entities that had no parent in `other`, in
    /// ascending original-id order. If a parent was supplied to `compose`,
    /// these entities are its new direct children.
    pub roots: Vec<EntityId>,
}

impl SceneMapping {
    /// Looks up the new id for an entity from the source scene.
    #[must_use]
    pub fn entity(&self, source: EntityId) -> Option<EntityId> {
        self.map.get(&source).copied()
    }

    /// Number of copied entities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether no entities were copied.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

fn local_transform_from_components(
    components: &BTreeMap<String, ComponentValue>,
) -> Result<Transform, SceneError> {
    match components.get(COMPONENT_TRANSFORM) {
        None => Ok(Transform::identity()),
        Some(value) => Transform::from_component_value(value),
    }
}

fn visible_from_components(
    components: &BTreeMap<String, ComponentValue>,
) -> Result<bool, SceneError> {
    match components.get(COMPONENT_VISIBLE) {
        None => Ok(true),
        Some(ComponentValue::Bool(value)) => Ok(*value),
        Some(other) => Err(SceneError::InvalidComponentValue(format!(
            "visible must be Bool, found {}",
            other.kind()
        ))),
    }
}

/// A scene of entities, ordered components, a hierarchy and lifecycle events.
///
/// World transforms are recomputed deterministically on every query by walking
/// the parent chain; there is no hidden transform cache to invalidate.
///
/// Despawn events are emitted in pre-order depth-first order: the despawned
/// root first, then each child subtree in child insertion order.
///
/// Event subscriptions, their cursors and the internal event sequence are
/// observational state: [`Clone`] copies them, but [`PartialEq`] ignores them
/// (it compares entities, `next_id`, the queued events, the dropped counter and
/// the limits, exactly like the derived equality did before subscriptions
/// existed) and [`Scene::to_text`] never serializes them. A scene parsed from
/// text therefore has no subscriptions and a fresh event sequence.
#[derive(Clone, Debug)]
pub struct Scene {
    pub(crate) entities: BTreeMap<EntityId, Entity>,
    pub(crate) next_id: u64,
    pub(crate) events: VecDeque<SceneEvent>,
    pub(crate) dropped_events: u64,
    pub(crate) limits: SceneLimits,
    pub(crate) event_seq: u64,
    pub(crate) next_subscription_id: u64,
    pub(crate) subscriptions: BTreeMap<SceneSubscriptionId, SceneSubscription>,
}

impl PartialEq for Scene {
    fn eq(&self, other: &Self) -> bool {
        self.entities == other.entities
            && self.next_id == other.next_id
            && self.events == other.events
            && self.dropped_events == other.dropped_events
            && self.limits == other.limits
    }
}

impl Eq for Scene {}

impl Default for Scene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene {
    /// Creates an empty scene with default limits and a 1024-event queue.
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(SceneLimits::default())
    }

    /// Creates an empty scene with explicit limits.
    #[must_use]
    pub fn with_limits(limits: SceneLimits) -> Self {
        Self {
            entities: BTreeMap::new(),
            next_id: 1,
            events: VecDeque::new(),
            dropped_events: 0,
            limits,
            event_seq: 0,
            next_subscription_id: 1,
            subscriptions: BTreeMap::new(),
        }
    }

    /// Creates an empty scene with default limits and a custom event capacity.
    #[must_use]
    pub fn with_event_capacity(event_capacity: usize) -> Self {
        Self::with_limits(SceneLimits {
            event_capacity,
            ..SceneLimits::default()
        })
    }

    /// The limits configured for this scene.
    #[must_use]
    pub fn limits(&self) -> &SceneLimits {
        &self.limits
    }

    /// The next identifier that will be allocated.
    #[must_use]
    pub fn next_id(&self) -> u64 {
        self.next_id
    }

    /// Number of live entities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entities.len()
    }

    /// Whether no entities are live.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    /// Whether `id` is a live entity.
    #[must_use]
    pub fn contains(&self, id: EntityId) -> bool {
        self.entities.contains_key(&id)
    }

    /// Live entity identifiers in strictly ascending order.
    #[must_use]
    pub fn entities(&self) -> Vec<EntityId> {
        self.entities.keys().copied().collect()
    }

    /// Iterates live entities in ascending identifier order.
    pub fn iter_entities(&self) -> impl Iterator<Item = &Entity> {
        self.entities.values()
    }

    /// Root entities (no parent) in ascending identifier order.
    #[must_use]
    pub fn roots(&self) -> Vec<EntityId> {
        self.entities
            .values()
            .filter(|entity| entity.parent.is_none())
            .map(|entity| entity.id)
            .collect()
    }

    /// Borrows one entity, or `None` when it does not exist.
    #[must_use]
    pub fn entity(&self, id: EntityId) -> Option<&Entity> {
        self.entities.get(&id)
    }

    /// Spawns an entity with no components.
    ///
    /// # Panics
    ///
    /// Panics when the entity limit or identifier space is exhausted. Use
    /// [`Scene::try_spawn`] for a fallible version.
    #[must_use]
    pub fn spawn(&mut self) -> EntityId {
        self.try_spawn()
            .expect("scene entity limit or identifier space exhausted")
    }

    /// Fallible [`Scene::spawn`].
    pub fn try_spawn(&mut self) -> Result<EntityId, SceneError> {
        if self.entities.len() >= self.limits.max_entities {
            return Err(SceneError::LimitExceeded {
                what: "entities",
                limit: self.limits.max_entities,
            });
        }
        let raw = self.next_id;
        if raw == 0 {
            return Err(SceneError::IdExhausted);
        }
        let next = raw.checked_add(1).ok_or(SceneError::IdExhausted)?;
        let id = EntityId(raw);
        self.entities.insert(
            id,
            Entity {
                id,
                parent: None,
                children: Vec::new(),
                components: BTreeMap::new(),
            },
        );
        self.next_id = next;
        self.push_event(SceneEvent::Spawned { entity: id });
        Ok(id)
    }

    /// Spawns an entity and stores `name` as its `name` component.
    ///
    /// Emits `Spawned` followed by `ComponentSet { component: "name" }`. Failure
    /// (name too long, component limit, entity limit) leaves the scene untouched.
    pub fn spawn_named(&mut self, name: &str) -> Result<EntityId, SceneError> {
        let value = ComponentValue::Text(name.to_owned());
        value.validate()?;
        if self.limits.max_components_per_entity == 0 {
            return Err(SceneError::LimitExceeded {
                what: "components",
                limit: 0,
            });
        }
        let id = self.try_spawn()?;
        if let Some(entity) = self.entities.get_mut(&id) {
            entity.components.insert(
                COMPONENT_NAME.to_owned(),
                ComponentValue::Text(name.to_owned()),
            );
        }
        self.push_event(SceneEvent::ComponentSet {
            entity: id,
            component: COMPONENT_NAME.to_owned(),
        });
        Ok(id)
    }

    /// Removes an entity and all of its descendants.
    ///
    /// Returns `false` without events when `id` does not exist. On success,
    /// `Despawned` events are emitted in pre-order depth-first order: `id`
    /// first, then each child subtree in children order. Identifiers are never
    /// reused, and every removed identifier becomes invalid for all operations.
    pub fn despawn(&mut self, id: EntityId) -> bool {
        let Some(entity) = self.entities.get(&id) else {
            return false;
        };
        let parent = entity.parent;
        if let Some(parent_id) = parent {
            if let Some(parent_entity) = self.entities.get_mut(&parent_id) {
                parent_entity.children.retain(|&child| child != id);
            }
        }
        self.despawn_subtree(id);
        true
    }

    fn despawn_subtree(&mut self, id: EntityId) {
        let Some(entity) = self.entities.remove(&id) else {
            return;
        };
        self.push_event(SceneEvent::Despawned { entity: id });
        for child in entity.children {
            self.despawn_subtree(child);
        }
    }

    /// Stores a component value, returning the previous value when replaced.
    ///
    /// The name, value and entity are all validated before mutation, so a
    /// failed call changes nothing and emits no event. A successful call always
    /// emits `ComponentSet`.
    pub fn set_component(
        &mut self,
        id: EntityId,
        name: &str,
        value: ComponentValue,
    ) -> Result<Option<ComponentValue>, SceneError> {
        validate_component_name(name)?;
        value.validate()?;
        let limit = self.limits.max_components_per_entity;
        let entity = self
            .entities
            .get_mut(&id)
            .ok_or(SceneError::EntityNotFound(id))?;
        if !entity.components.contains_key(name) && entity.components.len() >= limit {
            return Err(SceneError::LimitExceeded {
                what: "components",
                limit,
            });
        }
        let old = entity.components.insert(name.to_owned(), value);
        self.push_event(SceneEvent::ComponentSet {
            entity: id,
            component: name.to_owned(),
        });
        Ok(old)
    }

    /// Reads a component. An unknown component yields `Ok(None)`; an invalid
    /// name or missing entity yields an error.
    pub fn get_component(
        &self,
        id: EntityId,
        name: &str,
    ) -> Result<Option<&ComponentValue>, SceneError> {
        validate_component_name(name)?;
        let entity = self
            .entities
            .get(&id)
            .ok_or(SceneError::EntityNotFound(id))?;
        Ok(entity.components.get(name))
    }

    /// Removes a component, returning its old value when present.
    ///
    /// Emits `ComponentRemoved` only when a component was actually removed.
    pub fn remove_component(
        &mut self,
        id: EntityId,
        name: &str,
    ) -> Result<Option<ComponentValue>, SceneError> {
        validate_component_name(name)?;
        let entity = self
            .entities
            .get_mut(&id)
            .ok_or(SceneError::EntityNotFound(id))?;
        let old = entity.components.remove(name);
        if old.is_some() {
            self.push_event(SceneEvent::ComponentRemoved {
                entity: id,
                component: name.to_owned(),
            });
        }
        Ok(old)
    }

    /// Returns all entities that have `name`, in ascending identifier order.
    pub fn entities_with_component(&self, name: &str) -> Result<Vec<EntityId>, SceneError> {
        validate_component_name(name)?;
        Ok(self
            .entities
            .values()
            .filter(|entity| entity.components.contains_key(name))
            .map(|entity| entity.id)
            .collect())
    }

    /// Sets the `name` component (stored as ordinary `Text`).
    pub fn set_name(&mut self, id: EntityId, name: &str) -> Result<(), SceneError> {
        if !self.contains(id) {
            return Err(SceneError::EntityNotFound(id));
        }
        let value = ComponentValue::Text(name.to_owned());
        value.validate()?;
        self.set_component(id, COMPONENT_NAME, value)?;
        Ok(())
    }

    /// Reads the `name` component; `None` when absent, the entity is missing, or
    /// the component is not text.
    #[must_use]
    pub fn name(&self, id: EntityId) -> Option<&str> {
        self.entity(id).and_then(Entity::name)
    }

    /// Reads visibility, defaulting to `true` when the component is absent.
    /// A missing entity or a non-boolean stored value is an error.
    pub fn visible(&self, id: EntityId) -> Result<bool, SceneError> {
        let entity = self
            .entities
            .get(&id)
            .ok_or(SceneError::EntityNotFound(id))?;
        visible_from_components(&entity.components)
    }

    /// Stores the `visible` component as a boolean. Emits `ComponentSet`.
    pub fn set_visible(&mut self, id: EntityId, visible: bool) -> Result<(), SceneError> {
        self.set_component(id, COMPONENT_VISIBLE, ComponentValue::Bool(visible))?;
        Ok(())
    }

    /// Stores a validated transform as the ordinary `transform` component.
    ///
    /// Returns the previous transform when the old component was a valid
    /// transform. Accepts owned or borrowed transforms.
    pub fn set_transform(
        &mut self,
        id: EntityId,
        transform: impl Into<Transform>,
    ) -> Result<Option<Transform>, SceneError> {
        let transform = transform.into();
        let value = transform.to_component_value()?;
        let old = self.set_component(id, COMPONENT_TRANSFORM, value)?;
        Ok(old.and_then(|old_value| Transform::from_component_value(&old_value).ok()))
    }

    /// Reads the local transform; identity when the component is absent.
    pub fn transform(&self, id: EntityId) -> Result<Transform, SceneError> {
        let entity = self
            .entities
            .get(&id)
            .ok_or(SceneError::EntityNotFound(id))?;
        entity.transform()
    }

    /// The parent of `id`, or `None` for a root or missing entity.
    #[must_use]
    pub fn parent(&self, id: EntityId) -> Option<EntityId> {
        self.entities.get(&id).and_then(|entity| entity.parent)
    }

    /// Direct children of `id` in insertion order; empty when `id` is missing
    /// or has no children.
    #[must_use]
    pub fn children(&self, id: EntityId) -> &[EntityId] {
        self.entities
            .get(&id)
            .map_or(&[], |entity| entity.children.as_slice())
    }

    /// Changes an entity's parent, or detaches it when `parent` is `None`.
    ///
    /// Rejects a missing child or parent, self-parenting, cycles, and any
    /// reparent that would push the deepest descendant beyond the scene's
    /// hierarchy limit. A no-op (same parent) emits no event. On success the
    /// child is removed from its old parent's children and appended to the new
    /// parent's children, then `Reparented` is emitted.
    pub fn set_parent(
        &mut self,
        child: EntityId,
        parent: Option<EntityId>,
    ) -> Result<(), SceneError> {
        let child_entity = self
            .entities
            .get(&child)
            .ok_or(SceneError::EntityNotFound(child))?;
        if parent == Some(child) {
            return Err(SceneError::SelfParent(child));
        }
        if let Some(parent_id) = parent {
            if !self.entities.contains_key(&parent_id) {
                return Err(SceneError::EntityNotFound(parent_id));
            }
        }
        let old_parent = child_entity.parent;
        if old_parent == parent {
            return Ok(());
        }
        if let Some(parent_id) = parent {
            let mut cursor = Some(parent_id);
            let mut steps = 0usize;
            while let Some(current) = cursor {
                if current == child {
                    return Err(SceneError::Cycle(child));
                }
                cursor = self.entities.get(&current).and_then(|entity| entity.parent);
                steps += 1;
                if steps > self.entities.len() {
                    return Err(SceneError::Cycle(child));
                }
            }
            let parent_depth = self.depth_of(parent_id)?;
            let height = self.subtree_height(child);
            if parent_depth + 1 + height > self.limits.max_hierarchy_depth {
                return Err(SceneError::HierarchyDepthExceeded {
                    limit: self.limits.max_hierarchy_depth,
                });
            }
        }
        if let Some(old_parent_id) = old_parent {
            if let Some(old_entity) = self.entities.get_mut(&old_parent_id) {
                old_entity.children.retain(|&candidate| candidate != child);
            }
        }
        if let Some(parent_id) = parent {
            if let Some(parent_entity) = self.entities.get_mut(&parent_id) {
                parent_entity.children.push(child);
            }
        }
        if let Some(child_entity) = self.entities.get_mut(&child) {
            child_entity.parent = parent;
        }
        self.push_event(SceneEvent::Reparented {
            entity: child,
            old_parent,
            new_parent: parent,
        });
        Ok(())
    }

    /// Detaches an entity from its parent; equivalent to `set_parent(id, None)`.
    pub fn detach(&mut self, id: EntityId) -> Result<(), SceneError> {
        self.set_parent(id, None)
    }

    /// Computes the entity's world transform by composing local TRS transforms
    /// from the root down to `id`.
    ///
    /// Recomputed on every call, so edits through generic `set_component` (for
    /// example changing `transform`) are always reflected. Translation is
    /// millimetres, rotation Q30, scale Q16; non-uniform scale and mirror-free
    /// positive scales are composed as full 3x3 matrices. Arithmetic overflow is
    /// reported as [`SceneError::TransformOverflow`].
    pub fn world_transform(&self, id: EntityId) -> Result<AffineTransform, SceneError> {
        if !self.entities.contains_key(&id) {
            return Err(SceneError::EntityNotFound(id));
        }
        let mut chain = Vec::new();
        let mut cursor = Some(id);
        while let Some(current) = cursor {
            chain.push(current);
            cursor = self.parent(current);
            if chain.len() > self.limits.max_hierarchy_depth.saturating_add(2) {
                return Err(SceneError::Cycle(id));
            }
        }
        let mut world: Option<AffineTransform> = None;
        for entity_id in chain.iter().rev() {
            let local = self.transform(*entity_id)?.to_affine()?;
            world = Some(match world {
                None => local,
                Some(outer) => outer.compose(&local)?,
            });
        }
        Ok(world.unwrap_or_else(AffineTransform::identity))
    }

    /// Copies every entity, component and hierarchy edge of `other` into this
    /// scene, allocating fresh ids in ascending `other` entity-id order.
    ///
    /// Source roots become children of `parent` (which must exist when `Some`)
    /// or stay roots. Internal parent/child links and child order are
    /// preserved. On success, events are emitted per source entity in ascending
    /// source-id order: `Spawned`, then `ComponentSet` per component in name
    /// order, then `Reparented` when the new entity has a parent. `other` is
    /// never modified. All validation (parent, capacity, id space, depth and
    /// component/value limits) happens before mutation, so failure is atomic and
    /// consumes no ids or events.
    pub fn compose(
        &mut self,
        other: &Scene,
        parent: Option<EntityId>,
    ) -> Result<SceneMapping, SceneError> {
        if let Some(parent_id) = parent {
            if !self.contains(parent_id) {
                return Err(SceneError::EntityNotFound(parent_id));
            }
        }
        self.check_entity_capacity(other.len())?;
        let other_height = other.forest_height()?;
        if !other.is_empty() {
            let base_depth = match parent {
                Some(parent_id) => self.depth_of(parent_id)?.saturating_add(1),
                None => 0,
            };
            if base_depth.saturating_add(other_height) > self.limits.max_hierarchy_depth {
                return Err(SceneError::HierarchyDepthExceeded {
                    limit: self.limits.max_hierarchy_depth,
                });
            }
        }
        for entity in other.entities.values() {
            self.check_components_against_limits(&entity.components)?;
        }
        let (ids, next_id) = self.preview_ids(other.len())?;

        let mut map = BTreeMap::new();
        for (source, new_id) in other.entities.keys().zip(ids.iter().copied()) {
            map.insert(*source, new_id);
        }
        let roots: Vec<EntityId> = other
            .entities
            .values()
            .filter(|entity| entity.parent.is_none())
            .map(|entity| map[&entity.id])
            .collect();

        let mut new_parents: BTreeMap<EntityId, Option<EntityId>> = BTreeMap::new();
        for (source, entity) in &other.entities {
            let new_id = map[source];
            let new_parent = match entity.parent {
                None => parent,
                Some(source_parent) => Some(map[&source_parent]),
            };
            let children: Vec<EntityId> = entity.children.iter().map(|child| map[child]).collect();
            self.entities.insert(
                new_id,
                Entity {
                    id: new_id,
                    parent: new_parent,
                    children,
                    components: entity.components.clone(),
                },
            );
            new_parents.insert(new_id, new_parent);
        }
        if let Some(parent_id) = parent {
            if let Some(parent_entity) = self.entities.get_mut(&parent_id) {
                parent_entity.children.extend(roots.iter().copied());
            }
        }
        self.next_id = next_id;

        for (source, entity) in &other.entities {
            let new_id = map[source];
            self.push_event(SceneEvent::Spawned { entity: new_id });
            for component in entity.components.keys() {
                self.push_event(SceneEvent::ComponentSet {
                    entity: new_id,
                    component: component.clone(),
                });
            }
            if let Some(new_parent) = new_parents[&new_id] {
                self.push_event(SceneEvent::Reparented {
                    entity: new_id,
                    old_parent: None,
                    new_parent: Some(new_parent),
                });
            }
        }
        Ok(SceneMapping { map, roots })
    }

    /// Drains queued events oldest-first. `dropped_events` is not reset.
    pub fn drain_events(&mut self) -> std::collections::vec_deque::Drain<'_, SceneEvent> {
        self.events.drain(..)
    }

    /// A cloned snapshot of the queued events, oldest-first.
    #[must_use]
    pub fn events(&self) -> Vec<SceneEvent> {
        self.events.iter().cloned().collect()
    }

    /// Number of events currently queued.
    #[must_use]
    pub fn queued_event_count(&self) -> usize {
        self.events.len()
    }

    /// Total events discarded because the bounded queue was full.
    ///
    /// The oldest queued event is discarded first for every overflow.
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    /// Registers a scene event subscription starting at the current queue tail.
    ///
    /// Only events accepted after this call are delivered by
    /// [`Scene::poll_events`]. A [`SceneEventFilter::Component`] with an invalid
    /// component name fails with [`SceneError::InvalidComponentName`]; when
    /// [`MAX_SCENE_SUBSCRIPTIONS`] live subscriptions already exist the call
    /// fails with [`SceneError::LimitExceeded`] (`what == "scene
    /// subscriptions"`). Failed calls change nothing. Returned ids are
    /// non-zero, strictly increasing and never reused.
    pub fn subscribe(
        &mut self,
        filter: SceneEventFilter,
    ) -> Result<SceneSubscriptionId, SceneError> {
        if let SceneEventFilter::Component(name) = &filter {
            validate_component_name(name)?;
        }
        if self.subscriptions.len() >= MAX_SCENE_SUBSCRIPTIONS {
            return Err(SceneError::LimitExceeded {
                what: "scene subscriptions",
                limit: MAX_SCENE_SUBSCRIPTIONS,
            });
        }
        let raw = self.next_subscription_id;
        let next = raw
            .checked_add(1)
            .filter(|_| raw != 0)
            .ok_or(SceneError::LimitExceeded {
                what: "scene subscription ids",
                limit: usize::MAX,
            })?;
        let id = SceneSubscriptionId(raw);
        self.next_subscription_id = next;
        self.subscriptions.insert(
            id,
            SceneSubscription {
                filter,
                next_seq: self.event_seq,
                missed: 0,
            },
        );
        Ok(id)
    }

    /// Removes a subscription; returns whether it was live.
    ///
    /// The identifier is retired and never handed out again.
    pub fn unsubscribe(&mut self, id: SceneSubscriptionId) -> bool {
        self.subscriptions.remove(&id).is_some()
    }

    /// Returns the unread, still-queued events matching subscription `id`.
    ///
    /// Events are returned oldest-first. Every retained event up to the current
    /// queue tail is consumed for this subscription: non-matching events are
    /// skipped and the cursor ends at the tail, so a later poll never returns
    /// the same event again. Matching events evicted by the bounded queue
    /// before they were read are not returned (they are counted in
    /// [`Scene::missed_events`]). Draining the queue discards unread events
    /// without counting them as missed. An unknown or unsubscribed id yields
    /// [`SceneError::UnknownSubscription`] without changing anything.
    pub fn poll_events(&mut self, id: SceneSubscriptionId) -> Result<Vec<SceneEvent>, SceneError> {
        let Some(subscription) = self.subscriptions.get_mut(&id) else {
            return Err(SceneError::UnknownSubscription(id));
        };
        let first_seq = self.event_seq.saturating_sub(self.events.len() as u64);
        let mut matched = Vec::new();
        for (index, event) in self.events.iter().enumerate() {
            let seq = first_seq.saturating_add(index as u64);
            if seq >= subscription.next_seq && subscription.filter.matches(event) {
                matched.push(event.clone());
            }
        }
        subscription.next_seq = self.event_seq;
        Ok(matched)
    }

    /// Cumulative number of matching events evicted by the bounded queue
    /// before subscription `id` read them, or `None` for an unknown id.
    #[must_use]
    pub fn missed_events(&self, id: SceneSubscriptionId) -> Option<u64> {
        self.subscriptions
            .get(&id)
            .map(|subscription| subscription.missed)
    }

    /// Number of live subscriptions on this scene.
    #[must_use]
    pub fn subscriptions_len(&self) -> usize {
        self.subscriptions.len()
    }

    pub(crate) fn push_event(&mut self, event: SceneEvent) {
        let capacity = self.limits.event_capacity;
        let seq = self.event_seq;
        if capacity == 0 {
            self.dropped_events = self.dropped_events.saturating_add(1);
            self.record_missed(seq, &event);
            self.event_seq = seq.saturating_add(1);
            return;
        }
        while self.events.len() >= capacity {
            let evicted_seq = seq.saturating_sub(self.events.len() as u64);
            if let Some(evicted) = self.events.pop_front() {
                self.dropped_events = self.dropped_events.saturating_add(1);
                self.record_missed(evicted_seq, &evicted);
            }
        }
        self.events.push_back(event);
        self.event_seq = seq.saturating_add(1);
    }

    fn record_missed(&mut self, seq: u64, event: &SceneEvent) {
        for subscription in self.subscriptions.values_mut() {
            if subscription.next_seq <= seq && subscription.filter.matches(event) {
                subscription.missed = subscription.missed.saturating_add(1);
            }
        }
    }

    pub(crate) fn depth_of(&self, id: EntityId) -> Result<usize, SceneError> {
        let mut depth = 0usize;
        let mut cursor = Some(id);
        let mut steps = 0usize;
        while let Some(current) = cursor {
            let entity = self
                .entities
                .get(&current)
                .ok_or(SceneError::EntityNotFound(current))?;
            steps += 1;
            if steps > self.entities.len() + 1 {
                return Err(SceneError::Cycle(id));
            }
            match entity.parent {
                Some(parent) => {
                    depth += 1;
                    cursor = Some(parent);
                }
                None => break,
            }
        }
        Ok(depth)
    }

    /// Maximum depth (in edges) among all trees in this scene.
    pub(crate) fn forest_height(&self) -> Result<usize, SceneError> {
        let mut height = 0usize;
        for entity in self.entities.values() {
            height = height.max(self.depth_of(entity.id)?);
        }
        Ok(height)
    }

    pub(crate) fn subtree_height(&self, id: EntityId) -> usize {
        let Some(entity) = self.entities.get(&id) else {
            return 0;
        };
        let mut height = 0usize;
        for &child in &entity.children {
            height = height.max(1 + self.subtree_height(child));
        }
        height
    }

    /// Returns the next `count` fresh identifiers without mutating the scene.
    /// The returned `next_id` is the value to install after committing.
    pub(crate) fn preview_ids(&self, count: usize) -> Result<(Vec<EntityId>, u64), SceneError> {
        let mut ids = Vec::with_capacity(count);
        let mut next = self.next_id;
        for _ in 0..count {
            if next == 0 {
                return Err(SceneError::IdExhausted);
            }
            ids.push(EntityId(next));
            next = next.checked_add(1).ok_or(SceneError::IdExhausted)?;
        }
        Ok((ids, next))
    }

    pub(crate) fn check_entity_capacity(&self, additional: usize) -> Result<(), SceneError> {
        if self.entities.len().saturating_add(additional) > self.limits.max_entities {
            return Err(SceneError::LimitExceeded {
                what: "entities",
                limit: self.limits.max_entities,
            });
        }
        Ok(())
    }

    pub(crate) fn check_components_against_limits(
        &self,
        components: &BTreeMap<String, ComponentValue>,
    ) -> Result<(), SceneError> {
        if components.len() > self.limits.max_components_per_entity {
            return Err(SceneError::LimitExceeded {
                what: "components",
                limit: self.limits.max_components_per_entity,
            });
        }
        for (name, value) in components {
            validate_component_name(name)?;
            value.validate()?;
        }
        Ok(())
    }
}

impl From<&Transform> for Transform {
    fn from(value: &Transform) -> Self {
        *value
    }
}

/// Whether a string is a valid component name.
#[must_use]
pub fn component_name_is_valid(name: &str) -> bool {
    is_valid_component_name(name)
}
