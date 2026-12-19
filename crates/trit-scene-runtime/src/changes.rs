//! Per-step component and entity change detection.

use std::cmp::Ordering;

use trit_scene::{EntityId, Scene};

/// Maximum number of change records kept in one [`SceneChanges`] report.
///
/// When a step produces more records than this limit, the report is truncated
/// deterministically and the number of omitted records is stored in
/// [`SceneChanges::dropped_changes`]. See [`SceneChanges`] for the exact rule.
pub const MAX_CHANGE_RECORDS: usize = 65_536;

/// How a component of an existing entity changed during a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ComponentChangeKind {
    /// The component was absent before the step and present afterwards.
    Added,
    /// The component existed before and after the step with a different value.
    Modified,
    /// The component existed before the step and was removed afterwards.
    Removed,
}

/// One component-level change on an entity that existed both before and after
/// the step.
///
/// Entities spawned during the step are reported only in
/// [`SceneChanges::spawned`]; entities despawned during the step are reported
/// only in [`SceneChanges::despawned`]. Components of spawned or despawned
/// entities are therefore not listed individually.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentChange {
    /// The affected entity (present both before and after the step).
    pub entity: EntityId,
    /// Component name (`[a-z0-9_.-]`, 1..=64 bytes), including built-ins such
    /// as `name`, `visible` and `transform`.
    pub component: String,
    /// What happened to the component.
    pub kind: ComponentChangeKind,
}

/// Deterministic description of how one successful step changed the scene.
///
/// The runtime computes a `SceneChanges` by comparing the scene snapshot taken
/// at the start of the step with the final scene after every system ran and
/// every command queue was flushed. Direct edits through
/// [`crate::SystemContext::scene`], queued [`crate::Commands`] and parallel
/// system commands are all included. The report is stored as
/// [`crate::SceneRuntime::changes`]; systems see the **previous** successful
/// step's report through [`crate::SystemContext::changes`] (an empty report
/// with `tick == 0` on the first step).
///
/// # Ordering
///
/// - `spawned` and `despawned` list entity ids in ascending order.
/// - `components` is sorted by `entity` ascending, then `component` name
///   ascending.
/// - `reparented` lists entities (present both before and after the step)
///   whose parent changed, in ascending entity-id order.
/// - `tick` is the completed tick number after the step (`runtime.time().tick`
///   once the step has committed).
///
/// # Equality
///
/// Component values are compared with [`trit_scene::ComponentValue`]'s exact
/// equality (`PartialEq`), so a value counts as `Modified` only when the old
/// and new values are not equal. In particular, `-0.0` and `+0.0` compare
/// equal, while every other bit-level or structural difference (including a
/// type change such as `Int(1)` to `Float(1.0)`) counts as modified.
///
/// # Truncation
///
/// A report holds at most [`MAX_CHANGE_RECORDS`] records. Records are
/// collected in this fixed deterministic order:
///
/// 1. `spawned` (ascending entity id),
/// 2. `despawned` (ascending entity id),
/// 3. `components` (ascending entity id, then ascending component name),
/// 4. `reparented` (ascending entity id).
///
/// Once the limit is reached, later records of any category are omitted and
/// counted in `dropped_changes`; each omitted record increments the counter by
/// one. Consequently lists are always sorted ascending, and a prefix of the
/// full deterministic sequence is kept.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneChanges {
    /// Completed tick number after the step that produced these changes.
    pub tick: u64,
    /// Entities spawned during the step, ascending.
    pub spawned: Vec<EntityId>,
    /// Entities despawned during the step, ascending.
    pub despawned: Vec<EntityId>,
    /// Component changes on entities that existed before and after the step,
    /// sorted by entity then component name.
    pub components: Vec<ComponentChange>,
    /// Entities whose parent changed during the step, ascending.
    pub reparented: Vec<EntityId>,
    /// Number of change records omitted because [`MAX_CHANGE_RECORDS`] was
    /// reached.
    pub dropped_changes: u64,
}

impl SceneChanges {
    /// An empty report for `tick` (no changes, no dropped records).
    #[must_use]
    pub fn empty(tick: u64) -> Self {
        Self {
            tick,
            spawned: Vec::new(),
            despawned: Vec::new(),
            components: Vec::new(),
            reparented: Vec::new(),
            dropped_changes: 0,
        }
    }

    /// Whether the report contains no change record at all (omitted records
    /// count as changes, so a truncated report is never empty).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.spawned.is_empty()
            && self.despawned.is_empty()
            && self.components.is_empty()
            && self.reparented.is_empty()
            && self.dropped_changes == 0
    }

    /// Whether some records were omitted because [`MAX_CHANGE_RECORDS`] was
    /// reached.
    #[must_use]
    pub fn is_truncated(&self) -> bool {
        self.dropped_changes > 0
    }

    /// Alias for [`SceneChanges::is_truncated`].
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.is_truncated()
    }

    /// Component changes recorded for `entity`, in ascending component-name
    /// order.
    #[must_use]
    pub fn changes_for(&self, entity: EntityId) -> Vec<&ComponentChange> {
        self.components
            .iter()
            .filter(|change| change.entity == entity)
            .collect()
    }

    /// Whether a change record exists for `entity`'s `component`.
    #[must_use]
    pub fn changed(&self, entity: EntityId, component: &str) -> bool {
        self.components
            .iter()
            .any(|change| change.entity == entity && change.component == component)
    }

    /// The recorded change for `entity`'s `component`, if any.
    #[must_use]
    pub fn component_change(&self, entity: EntityId, component: &str) -> Option<&ComponentChange> {
        self.components
            .iter()
            .find(|change| change.entity == entity && change.component == component)
    }

    /// Whether `entity` was spawned during the step.
    #[must_use]
    pub fn was_spawned(&self, entity: EntityId) -> bool {
        self.spawned.binary_search(&entity).is_ok()
    }

    /// Whether `entity` was despawned during the step.
    #[must_use]
    pub fn was_despawned(&self, entity: EntityId) -> bool {
        self.despawned.binary_search(&entity).is_ok()
    }

    /// Whether `entity`'s parent changed during the step.
    #[must_use]
    pub fn was_reparented(&self, entity: EntityId) -> bool {
        self.reparented.binary_search(&entity).is_ok()
    }

    /// Computes the difference between the pre-step and post-step scene.
    pub(crate) fn diff(before: &Scene, after: &Scene, tick: u64) -> Self {
        let mut collector = Collector::new();
        let mut changes = Self::empty(tick);

        for entity in after.iter_entities() {
            if before.entity(entity.id()).is_none() && collector.keep() {
                changes.spawned.push(entity.id());
            }
        }
        for entity in before.iter_entities() {
            if after.entity(entity.id()).is_none() && collector.keep() {
                changes.despawned.push(entity.id());
            }
        }
        for entity in after.iter_entities() {
            let Some(old) = before.entity(entity.id()) else {
                continue;
            };
            let mut old_iter = old.components().iter().peekable();
            let mut new_iter = entity.components().iter().peekable();
            loop {
                match (old_iter.peek(), new_iter.peek()) {
                    (Some((old_name, old_value)), Some((new_name, new_value))) => {
                        match old_name.cmp(new_name) {
                            Ordering::Less => {
                                if collector.keep() {
                                    changes.components.push(ComponentChange {
                                        entity: entity.id(),
                                        component: (*old_name).clone(),
                                        kind: ComponentChangeKind::Removed,
                                    });
                                }
                                old_iter.next();
                            }
                            Ordering::Greater => {
                                if collector.keep() {
                                    changes.components.push(ComponentChange {
                                        entity: entity.id(),
                                        component: (*new_name).clone(),
                                        kind: ComponentChangeKind::Added,
                                    });
                                }
                                new_iter.next();
                            }
                            Ordering::Equal => {
                                if old_value != new_value && collector.keep() {
                                    changes.components.push(ComponentChange {
                                        entity: entity.id(),
                                        component: (*new_name).clone(),
                                        kind: ComponentChangeKind::Modified,
                                    });
                                }
                                old_iter.next();
                                new_iter.next();
                            }
                        }
                    }
                    (Some((old_name, _)), None) => {
                        if collector.keep() {
                            changes.components.push(ComponentChange {
                                entity: entity.id(),
                                component: (*old_name).clone(),
                                kind: ComponentChangeKind::Removed,
                            });
                        }
                        old_iter.next();
                    }
                    (None, Some((new_name, _))) => {
                        if collector.keep() {
                            changes.components.push(ComponentChange {
                                entity: entity.id(),
                                component: (*new_name).clone(),
                                kind: ComponentChangeKind::Added,
                            });
                        }
                        new_iter.next();
                    }
                    (None, None) => break,
                }
            }
        }
        for entity in after.iter_entities() {
            let Some(old) = before.entity(entity.id()) else {
                continue;
            };
            if old.parent() != entity.parent() && collector.keep() {
                changes.reparented.push(entity.id());
            }
        }
        changes.dropped_changes = collector.dropped;
        changes
    }
}

struct Collector {
    remaining: usize,
    dropped: u64,
}

impl Collector {
    fn new() -> Self {
        Self {
            remaining: MAX_CHANGE_RECORDS,
            dropped: 0,
        }
    }

    fn keep(&mut self) -> bool {
        if self.remaining == 0 {
            self.dropped = self.dropped.saturating_add(1);
            false
        } else {
            self.remaining -= 1;
            true
        }
    }
}
