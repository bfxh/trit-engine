//! `Scene`: construction, limits and entity lookup.
//!
//! Split out of `scene.rs` in round 107; same code, own module.

use super::*;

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
}
