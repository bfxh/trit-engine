//! Scene component name constants, `SceneError`, `Entity`, `SceneMapping` and the `Scene` struct.
//!
//! Split out of `scene.rs` in round 107; same code, own module.

use super::*;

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

pub(super) fn local_transform_from_components(
    components: &BTreeMap<String, ComponentValue>,
) -> Result<Transform, SceneError> {
    match components.get(COMPONENT_TRANSFORM) {
        None => Ok(Transform::identity()),
        Some(value) => Transform::from_component_value(value),
    }
}

pub(super) fn visible_from_components(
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
