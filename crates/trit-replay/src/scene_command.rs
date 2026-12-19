//! Replayable generic scene commands, their effects and effect counters.
//!
//! [`SceneReplayCommand`] mirrors the operations of [`trit_scene::Scene`] as plain
//! data (`Clone + Debug + PartialEq + Eq`) so command frames can be recorded,
//! compared, serialized and replayed without a physics world. [`apply_scene_command`]
//! applies one command atomically: when validation or the scene API fails, the
//! scene (entities, hierarchy, components, `next_id` and the event queue) is left
//! exactly as it was before the call.

use trit_scene::{
    ComponentValue, EntityId, Prefab, Scene, SceneError, Transform, COMPONENT_NAME,
    COMPONENT_TRANSFORM, COMPONENT_VISIBLE,
};

use crate::scene_replay::SceneReplayError;
use crate::MAX_SIGNAL_BYTES;

/// One generic scene command that can be recorded and replayed.
///
/// The command set covers creation, removal, hierarchy edits, component edits,
/// prefab instancing and a pure gameplay signal:
///
/// - [`SceneReplayCommand::Spawn`] creates a fresh entity (optionally attaching it
///   under an existing parent, naming it and setting its local transform).
/// - [`SceneReplayCommand::Despawn`] removes an entity and its whole subtree.
/// - [`SceneReplayCommand::SetParent`] reparents (or detaches) an entity.
/// - [`SceneReplayCommand::SetTransform`], [`SceneReplayCommand::SetName`],
///   [`SceneReplayCommand::SetVisible`] and [`SceneReplayCommand::SetComponent`]
///   store validated components.
/// - [`SceneReplayCommand::RemoveComponent`] removes a component when present.
/// - [`SceneReplayCommand::InstantiatePrefab`] instantiates a prefab template,
///   optionally under a parent and with a root local transform override.
/// - [`SceneReplayCommand::Signal`] is a pure text event (at most
///   [`MAX_SIGNAL_BYTES`] UTF-8 bytes) that never changes the scene.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneReplayCommand {
    /// Create a new entity and return its fresh id.
    Spawn {
        /// Existing parent to attach the new entity under, or `None` for a root.
        parent: Option<EntityId>,
        /// Optional `name` component stored as text.
        name: Option<String>,
        /// Optional local `transform` component; invalid transforms fail the command.
        transform: Option<Transform>,
    },
    /// Remove an existing entity and every descendant.
    Despawn {
        /// Entity to remove; it must exist.
        entity: EntityId,
    },
    /// Reparent or detach an existing entity.
    SetParent {
        /// Entity to move; it must exist.
        entity: EntityId,
        /// New parent, or `None` to detach the entity into a root.
        parent: Option<EntityId>,
    },
    /// Replace an entity's local `transform` component.
    SetTransform {
        /// Target entity; it must exist.
        entity: EntityId,
        /// New local transform; it must pass transform validation.
        transform: Transform,
    },
    /// Replace an entity's `name` component with text.
    SetName {
        /// Target entity; it must exist.
        entity: EntityId,
        /// New name text (at most the scene string limit).
        name: String,
    },
    /// Replace an entity's `visible` component.
    SetVisible {
        /// Target entity; it must exist.
        entity: EntityId,
        /// New visibility flag.
        visible: bool,
    },
    /// Insert or overwrite an arbitrary component.
    SetComponent {
        /// Target entity; it must exist.
        entity: EntityId,
        /// Component name; validated against the scene component-name rule.
        name: String,
        /// Component value; validated finite floats, nesting and size limits.
        value: ComponentValue,
    },
    /// Remove a component when present.
    RemoveComponent {
        /// Target entity; it must exist.
        entity: EntityId,
        /// Component name; validated against the scene component-name rule.
        name: String,
    },
    /// Instantiate a prefab template into the scene.
    InstantiatePrefab {
        /// Prefab template; its name, structure and components are validated.
        prefab: Prefab,
        /// Existing parent for the prefab root, or `None` to keep it a root.
        parent: Option<EntityId>,
        /// Optional local transform override for the prefab root.
        root_local_override: Option<Transform>,
    },
    /// Emit a gameplay signal. Does not change the scene.
    ///
    /// The payload must be at most [`MAX_SIGNAL_BYTES`] UTF-8 bytes.
    Signal(String),
}

/// What a successful [`apply_scene_command`] produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneReplayEffect {
    /// A new entity was spawned with this id.
    Spawned(EntityId),
    /// A prefab was instantiated: `root` is the prefab root and `entities` lists
    /// every freshly allocated entity in prefab local-id order.
    Instantiated {
        /// Fresh id of the prefab root (local id `0`).
        root: EntityId,
        /// Every freshly allocated entity, root first.
        entities: Vec<EntityId>,
    },
    /// An entity (and possibly its subtree) was despawned.
    Despawned(EntityId),
    /// An entity's parent changed (or was confirmed unchanged).
    Reparented {
        /// The moved entity.
        entity: EntityId,
        /// Parent before the command, or `None` for a root.
        old_parent: Option<EntityId>,
        /// Parent after the command, or `None` when the entity became a root.
        new_parent: Option<EntityId>,
    },
    /// A component was inserted or overwritten.
    ComponentSet {
        /// Owning entity.
        entity: EntityId,
        /// Component name written.
        component: String,
    },
    /// A component was removed.
    ComponentRemoved {
        /// Owning entity.
        entity: EntityId,
        /// Component name removed.
        component: String,
    },
    /// The command succeeded without a dedicated effect (for example removing a
    /// component that was not present).
    Applied,
    /// A signal was emitted; the scene was not changed.
    Signal,
}

/// Counts of successful command effects observed while recording or playing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneReplayEffectCounts {
    /// Entities spawned (`SceneReplayEffect::Spawned`).
    pub spawned: u64,
    /// Entities despawned (`SceneReplayEffect::Despawned`).
    pub despawned: u64,
    /// Component writes (`SceneReplayEffect::ComponentSet`), including name,
    /// transform and visibility helpers.
    pub components_set: u64,
    /// Component removals (`SceneReplayEffect::ComponentRemoved`).
    pub components_removed: u64,
    /// Prefabs instantiated (`SceneReplayEffect::Instantiated`).
    pub prefabs: u64,
    /// Signals emitted (`SceneReplayEffect::Signal`).
    pub signals: u64,
}

impl SceneReplayEffectCounts {
    /// Accumulate one successful command effect into these counters.
    ///
    /// `Reparented` and `Applied` have no dedicated field and leave the counters
    /// unchanged. Counters saturate instead of overflowing.
    pub fn record(&mut self, effect: &SceneReplayEffect) {
        match effect {
            SceneReplayEffect::Spawned(_) => {
                self.spawned = self.spawned.saturating_add(1);
            }
            SceneReplayEffect::Despawned(_) => {
                self.despawned = self.despawned.saturating_add(1);
            }
            SceneReplayEffect::Instantiated { .. } => {
                self.prefabs = self.prefabs.saturating_add(1);
            }
            SceneReplayEffect::ComponentSet { .. } => {
                self.components_set = self.components_set.saturating_add(1);
            }
            SceneReplayEffect::ComponentRemoved { .. } => {
                self.components_removed = self.components_removed.saturating_add(1);
            }
            SceneReplayEffect::Signal => {
                self.signals = self.signals.saturating_add(1);
            }
            SceneReplayEffect::Reparented { .. } | SceneReplayEffect::Applied => {}
        }
    }
}

/// Apply one scene command to `scene`, atomically.
///
/// On `Ok` the returned [`SceneReplayEffect`] names what happened and the scene
/// holds the command's normal lifecycle events. On `Err` the scene is unchanged:
/// entities, components, hierarchy, `next_id` and the event queue (including
/// `dropped_events`) are exactly as before the call.
///
/// Validation failures are reported as [`SceneReplayError::Scene`] carrying the
/// underlying [`SceneError`] (missing entity, self-parent, cycle, hierarchy depth,
/// invalid component name/value/transform, string limits, prefab structure, ...).
/// An oversized [`SceneReplayCommand::Signal`] is
/// [`SceneReplayError::LimitExceeded`] with `what == "signal bytes"` and never
/// touches the scene.
///
/// Single-call scene operations rely on the scene API's own validate-before-mutate
/// guarantee; multi-step [`SceneReplayCommand::Spawn`] snapshots the scene and
/// restores it if a later step (name, transform or parent) fails, so ids and
/// events consumed by a failed spawn do not leak.
pub fn apply_scene_command(
    scene: &mut Scene,
    command: &SceneReplayCommand,
) -> Result<SceneReplayEffect, SceneReplayError> {
    match command {
        SceneReplayCommand::Spawn {
            parent,
            name,
            transform,
        } => {
            let backup = scene.clone();
            let result = apply_spawn(scene, *parent, name.as_deref(), *transform);
            if result.is_err() {
                *scene = backup;
            }
            result
        }
        SceneReplayCommand::Despawn { entity } => {
            if !scene.contains(*entity) {
                return Err(SceneError::EntityNotFound(*entity).into());
            }
            if scene.despawn(*entity) {
                Ok(SceneReplayEffect::Despawned(*entity))
            } else {
                Err(SceneError::EntityNotFound(*entity).into())
            }
        }
        SceneReplayCommand::SetParent { entity, parent } => {
            let old_parent = scene.parent(*entity);
            scene.set_parent(*entity, *parent)?;
            Ok(SceneReplayEffect::Reparented {
                entity: *entity,
                old_parent,
                new_parent: *parent,
            })
        }
        SceneReplayCommand::SetTransform { entity, transform } => {
            scene.set_transform(*entity, *transform)?;
            Ok(SceneReplayEffect::ComponentSet {
                entity: *entity,
                component: COMPONENT_TRANSFORM.to_owned(),
            })
        }
        SceneReplayCommand::SetName { entity, name } => {
            scene.set_name(*entity, name)?;
            Ok(SceneReplayEffect::ComponentSet {
                entity: *entity,
                component: COMPONENT_NAME.to_owned(),
            })
        }
        SceneReplayCommand::SetVisible { entity, visible } => {
            scene.set_visible(*entity, *visible)?;
            Ok(SceneReplayEffect::ComponentSet {
                entity: *entity,
                component: COMPONENT_VISIBLE.to_owned(),
            })
        }
        SceneReplayCommand::SetComponent {
            entity,
            name,
            value,
        } => {
            scene.set_component(*entity, name, value.clone())?;
            Ok(SceneReplayEffect::ComponentSet {
                entity: *entity,
                component: name.clone(),
            })
        }
        SceneReplayCommand::RemoveComponent { entity, name } => {
            let removed = scene.remove_component(*entity, name)?;
            if removed.is_some() {
                Ok(SceneReplayEffect::ComponentRemoved {
                    entity: *entity,
                    component: name.clone(),
                })
            } else {
                Ok(SceneReplayEffect::Applied)
            }
        }
        SceneReplayCommand::InstantiatePrefab {
            prefab,
            parent,
            root_local_override,
        } => {
            let instance = prefab.instantiate_at(scene, *parent, *root_local_override)?;
            let entities: Vec<EntityId> = instance.map.values().copied().collect();
            Ok(SceneReplayEffect::Instantiated {
                root: instance.root,
                entities,
            })
        }
        SceneReplayCommand::Signal(text) => {
            if text.len() > MAX_SIGNAL_BYTES {
                return Err(SceneReplayError::LimitExceeded {
                    what: "signal bytes",
                    value: text.len() as u64,
                    max: MAX_SIGNAL_BYTES as u64,
                });
            }
            Ok(SceneReplayEffect::Signal)
        }
    }
}

fn apply_spawn(
    scene: &mut Scene,
    parent: Option<EntityId>,
    name: Option<&str>,
    transform: Option<Transform>,
) -> Result<SceneReplayEffect, SceneReplayError> {
    if let Some(parent_id) = parent {
        if !scene.contains(parent_id) {
            return Err(SceneError::EntityNotFound(parent_id).into());
        }
    }
    if let Some(name) = name {
        ComponentValue::Text(name.to_owned()).validate()?;
    }
    if let Some(transform) = transform {
        transform.validate()?;
    }
    let id = scene.try_spawn()?;
    if let Some(name) = name {
        scene.set_name(id, name)?;
    }
    if let Some(transform) = transform {
        scene.set_transform(id, transform)?;
    }
    if let Some(parent_id) = parent {
        scene.set_parent(id, Some(parent_id))?;
    }
    Ok(SceneReplayEffect::Spawned(id))
}
