//! Lifecycle events, the bounded event queue and sequence-based subscriptions.
//!
//! # Event sequence and subscriptions
//!
//! Every accepted [`SceneEvent`] receives the next event sequence number,
//! starting at `0` and increasing by one. The scene's bounded queue always
//! holds a contiguous suffix of accepted events, so the event at index `i` of
//! `len` queued events has sequence number `next_seq - len + i`.
//!
//! [`crate::Scene::subscribe`] registers a [`SceneEventFilter`] with a cursor at
//! the current queue tail, so a new subscription only receives events accepted
//! after it was created. [`crate::Scene::poll_events`] returns the matching
//! events still queued that the subscription has not read yet, oldest-first,
//! and advances its cursor to the tail. Because the cursor is sequence based:
//!
//! - Polling twice never returns an event twice.
//! - Events evicted by the bounded queue before they were read are never
//!   returned, but every matching evicted event increments that subscription's
//!   missed counter ([`crate::Scene::missed_events`]).
//! - Draining the queue ([`crate::Scene::drain_events`]) discards queued events
//!   without counting them as missed; the next poll simply skips to the tail.
//!
//! Subscription state, cursors and sequence numbers are part of [`crate::Scene`]
//! values: they are captured by `Clone`, but they are not serialized in
//! `trit-scene 1` text (a scene parsed from text has no subscriptions and a
//! fresh sequence) and are not part of scene equality.

use std::fmt;

use crate::id::EntityId;
use crate::scene::SceneError;
use crate::value::validate_component_name;

/// One successful scene mutation.
///
/// Failed operations never emit events. Component events name the component
/// with an owned `String` exactly as it was stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneEvent {
    /// A new entity was created.
    Spawned {
        /// The new entity.
        entity: EntityId,
    },
    /// An entity was removed (directly or as a descendant of a despawned root).
    Despawned {
        /// The removed entity.
        entity: EntityId,
    },
    /// An entity's parent changed.
    Reparented {
        /// The moved entity.
        entity: EntityId,
        /// Previous parent, or `None` for a root.
        old_parent: Option<EntityId>,
        /// New parent, or `None` when the entity became a root.
        new_parent: Option<EntityId>,
    },
    /// A component was inserted or overwritten.
    ComponentSet {
        /// The owning entity.
        entity: EntityId,
        /// The component name.
        component: String,
    },
    /// A component was removed.
    ComponentRemoved {
        /// The owning entity.
        entity: EntityId,
        /// The component name.
        component: String,
    },
}

/// The kind of a [`SceneEvent`], without its payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SceneEventKind {
    /// [`SceneEvent::Spawned`].
    Spawned,
    /// [`SceneEvent::Despawned`].
    Despawned,
    /// [`SceneEvent::Reparented`].
    Reparented,
    /// [`SceneEvent::ComponentSet`].
    ComponentSet,
    /// [`SceneEvent::ComponentRemoved`].
    ComponentRemoved,
}

impl SceneEventKind {
    /// Short lowercase name used in diagnostics (`spawned`, `despawned`,
    /// `reparented`, `component_set`, `component_removed`).
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Spawned => "spawned",
            Self::Despawned => "despawned",
            Self::Reparented => "reparented",
            Self::ComponentSet => "component_set",
            Self::ComponentRemoved => "component_removed",
        }
    }
}

impl SceneEvent {
    /// The kind of this event.
    #[must_use]
    pub const fn kind(&self) -> SceneEventKind {
        match self {
            Self::Spawned { .. } => SceneEventKind::Spawned,
            Self::Despawned { .. } => SceneEventKind::Despawned,
            Self::Reparented { .. } => SceneEventKind::Reparented,
            Self::ComponentSet { .. } => SceneEventKind::ComponentSet,
            Self::ComponentRemoved { .. } => SceneEventKind::ComponentRemoved,
        }
    }

    /// The entity this event is about.
    #[must_use]
    pub const fn entity(&self) -> EntityId {
        match self {
            Self::Spawned { entity }
            | Self::Despawned { entity }
            | Self::Reparented { entity, .. }
            | Self::ComponentSet { entity, .. }
            | Self::ComponentRemoved { entity, .. } => *entity,
        }
    }

    /// The component name for `ComponentSet` / `ComponentRemoved` events, and
    /// `None` for every other kind.
    #[must_use]
    pub fn component(&self) -> Option<&str> {
        match self {
            Self::ComponentSet { component, .. } | Self::ComponentRemoved { component, .. } => {
                Some(component.as_str())
            }
            Self::Spawned { .. } | Self::Despawned { .. } | Self::Reparented { .. } => None,
        }
    }
}

/// A non-zero, monotonically allocated scene subscription identifier.
///
/// Identifiers are never reused: unsubscribing retires an id forever. The
/// wrapped value is public for diagnostics and test construction; `0` is never
/// issued and never names a live subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SceneSubscriptionId(pub u64);

impl SceneSubscriptionId {
    /// Wraps a raw non-zero identifier (`None` for `0`).
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 {
            None
        } else {
            Some(Self(raw))
        }
    }

    /// Returns the raw numeric value (always non-zero for issued ids).
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for SceneSubscriptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Which scene events a subscription receives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneEventFilter {
    /// Every event.
    All,
    /// Only events about one entity (any kind).
    Entity(EntityId),
    /// Only component events (`ComponentSet` and `ComponentRemoved`) naming
    /// this component.
    Component(String),
    /// Only events of one kind.
    Kind(SceneEventKind),
}

impl SceneEventFilter {
    /// Creates an [`SceneEventFilter::All`] filter.
    #[must_use]
    pub fn all() -> Self {
        Self::All
    }

    /// Creates an entity filter.
    #[must_use]
    pub const fn entity(entity: EntityId) -> Self {
        Self::Entity(entity)
    }

    /// Creates a component filter, validating the component name immediately.
    ///
    /// An invalid name returns [`SceneError::InvalidComponentName`].
    pub fn component(name: impl Into<String>) -> Result<Self, SceneError> {
        let name = name.into();
        validate_component_name(&name)?;
        Ok(Self::Component(name))
    }

    /// Creates a kind filter.
    #[must_use]
    pub const fn kind(kind: SceneEventKind) -> Self {
        Self::Kind(kind)
    }

    /// Whether `event` passes this filter.
    ///
    /// `Entity` matches every event carrying that entity (including
    /// `Reparented` events where the entity is the moved child).
    /// `Component` matches only `ComponentSet` / `ComponentRemoved` with that
    /// exact component name. A `Component` filter whose name is not a valid
    /// component name never matches (direct enum construction is allowed).
    #[must_use]
    pub fn matches(&self, event: &SceneEvent) -> bool {
        match self {
            Self::All => true,
            Self::Entity(entity) => event.entity() == *entity,
            Self::Component(name) => match event.component() {
                Some(component) => component == name && validate_component_name(name).is_ok(),
                None => false,
            },
            Self::Kind(kind) => event.kind() == *kind,
        }
    }
}

/// Live subscription bookkeeping stored inside a scene.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SceneSubscription {
    pub(crate) filter: SceneEventFilter,
    /// Next event sequence number this subscription has not read yet.
    pub(crate) next_seq: u64,
    /// Cumulative matching events evicted before this subscription read them.
    pub(crate) missed: u64,
}
