//! Generic scene edit commands and their outcome.
//!
//! Commands are plain data. Validation and mutation happen in [`apply`], which
//! delegates to the `trit-scene` API; the document layers whole-scene rollback,
//! history, transactions and selection on top of it.

use std::collections::{BTreeMap, BTreeSet};

use trit_scene::{
    validate_component_name, ComponentValue, EntityId, Prefab, Scene, SceneError, Transform,
};

/// One generic scene editing request.
///
/// Commands name entities by stable [`EntityId`] and never create ids
/// implicitly; `RemoveComponent` rejects an absent component instead of
/// silently doing nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneEditCommand {
    /// Spawn a new entity, optionally named, parented and given a local transform.
    Spawn {
        /// Optional `name` component text.
        name: Option<String>,
        /// Optional existing parent entity.
        parent: Option<EntityId>,
        /// Optional local transform stored as the `transform` component.
        transform: Option<Transform>,
    },
    /// Spawn a new entity with optional name, parent, transform and extra components.
    ///
    /// Components are applied in ascending name order after the name, parent
    /// and transform, so a component named `name`, `transform` or `visible`
    /// overrides the corresponding argument. The first failure rejects the
    /// command and the document restores its backup (no id is consumed, no
    /// event survives).
    SpawnRich {
        /// Optional `name` component text.
        name: Option<String>,
        /// Optional existing parent entity.
        parent: Option<EntityId>,
        /// Optional local transform stored as the `transform` component.
        transform: Option<Transform>,
        /// Additional components stored in ascending name order.
        components: BTreeMap<String, ComponentValue>,
    },
    /// Remove an existing entity together with all of its descendants.
    Despawn {
        /// Root of the subtree to remove; it must exist.
        entity: EntityId,
    },
    /// Change an entity's parent, or detach it when `parent` is `None`.
    SetParent {
        /// Entity to move.
        entity: EntityId,
        /// New parent, or `None` to make the entity a root.
        parent: Option<EntityId>,
    },
    /// Replace an entity's local transform.
    SetTransform {
        /// Target entity.
        entity: EntityId,
        /// New local transform.
        transform: Transform,
    },
    /// Replace an entity's `name` component.
    SetName {
        /// Target entity.
        entity: EntityId,
        /// New name text.
        name: String,
    },
    /// Set an entity's `visible` component.
    SetVisible {
        /// Target entity.
        entity: EntityId,
        /// New visibility flag.
        visible: bool,
    },
    /// Store a component value under `name`, replacing any previous value.
    SetComponent {
        /// Target entity.
        entity: EntityId,
        /// Component name.
        name: String,
        /// Component value.
        value: ComponentValue,
    },
    /// Atomically set several components on one entity.
    ///
    /// The whole map is validated first (entity existence, every component name
    /// and value, and the per-entity component limit) and then applied in
    /// ascending name order, so either every entry is stored or none is. An
    /// empty map is a no-op that still requires the entity to exist. Events are
    /// emitted per applied entry (`ComponentSet`), even when the stored value is
    /// unchanged; a command that leaves the scene text identical records no
    /// undo entry and does not change the dirty flag.
    SetComponents {
        /// Target entity.
        entity: EntityId,
        /// Components to store, applied in ascending name order.
        values: BTreeMap<String, ComponentValue>,
    },
    /// Remove a component that is present on an entity.
    RemoveComponent {
        /// Target entity.
        entity: EntityId,
        /// Component name; it must exist on the entity.
        name: String,
    },
    /// Atomically remove several components from one entity.
    ///
    /// Every name must be valid, unique within the list and present on the
    /// entity; validation completes before the first removal, so a rejected
    /// command removes nothing. An empty list is a no-op that still requires
    /// the entity to exist. Duplicate names are rejected with
    /// [`SceneError::InvalidComponentValue`]. Present components are removed in
    /// list order, each emitting `ComponentRemoved`.
    RemoveComponents {
        /// Target entity.
        entity: EntityId,
        /// Component names to remove, in application order.
        names: Vec<String>,
    },
    /// Instantiate a prefab, optionally under a parent and with a root transform override.
    InstantiatePrefab {
        /// Prefab template to instantiate.
        prefab: Prefab,
        /// Optional parent for the instantiated root.
        parent: Option<EntityId>,
        /// Optional replacement for the root's local `transform` component.
        root_local_override: Option<Transform>,
    },
    /// Compose (copy) an external scene into this one, optionally under a parent.
    ///
    /// Every entity, component and hierarchy edge of `scene` is copied with
    /// fresh ids in ascending source-id order via `Scene::compose`. The source
    /// scene is not modified. `outcome` reports the new root ids and every new
    /// entity id; on failure nothing is copied (the document also restores its
    /// backup).
    ComposeScene {
        /// External scene to copy from.
        scene: Scene,
        /// Optional parent for the copied source roots.
        parent: Option<EntityId>,
    },
    /// Capture an entity subtree as a prefab without modifying the scene.
    ///
    /// Returns [`SceneCommandOutcome::Prefab`]. A missing entity or invalid
    /// prefab name is rejected with the underlying [`SceneError`]. Because the
    /// scene text is unchanged, the command records no undo entry and does not
    /// affect the dirty flag or the redo stack.
    CapturePrefab {
        /// Root of the subtree to capture; it must exist.
        entity: EntityId,
        /// Prefab name: non-empty, at most 64 bytes, no control characters.
        name: String,
    },
}

impl SceneEditCommand {
    /// Short label stored with the undo entry when no explicit label is given.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Spawn { .. } => "spawn",
            Self::SpawnRich { .. } => "spawn-rich",
            Self::Despawn { .. } => "despawn",
            Self::SetParent { .. } => "set-parent",
            Self::SetTransform { .. } => "set-transform",
            Self::SetName { .. } => "set-name",
            Self::SetVisible { .. } => "set-visible",
            Self::SetComponent { .. } => "set-component",
            Self::SetComponents { .. } => "set-components",
            Self::RemoveComponent { .. } => "remove-component",
            Self::RemoveComponents { .. } => "remove-components",
            Self::InstantiatePrefab { .. } => "instantiate-prefab",
            Self::ComposeScene { .. } => "compose-scene",
            Self::CapturePrefab { .. } => "capture-prefab",
        }
    }
}

/// What a successful scene command produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneCommandOutcome {
    /// A new entity was spawned with this id.
    Entity(EntityId),
    /// A prefab was instantiated with this root; `entities` lists every created
    /// entity in prefab local-id order.
    Instantiated {
        /// Scene entity created for prefab local id `0`.
        root: EntityId,
        /// All created entities in prefab local-id order.
        entities: Vec<EntityId>,
    },
    /// An external scene was composed in; `roots` lists the new ids of the
    /// copied source roots and `entities` lists every copied entity in
    /// ascending new-id order.
    Composed {
        /// New ids of the copied entities that were roots of the source scene.
        roots: Vec<EntityId>,
        /// Every copied entity, in ascending new-id order.
        entities: Vec<EntityId>,
    },
    /// A subtree was captured as a prefab without changing the scene.
    Prefab(Prefab),
    /// An existing entity was changed or removed.
    Applied,
}

/// Result of one successful [`crate::SceneDocument::apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneCommandReport {
    /// Id or change marker produced by the command.
    pub outcome: SceneCommandOutcome,
    /// Previously selected entity that this command removed, if any.
    pub selection_cleared: Option<EntityId>,
}

/// Apply `command` to `scene` through the `trit-scene` API.
///
/// On `Err` the scene may have been partially mutated (for example a `Spawn`
/// that stored a name before a missing parent was rejected); callers that need
/// atomicity restore their own backup. `SetComponents`, `RemoveComponents` and
/// `ComposeScene` validate before mutating and are atomic on their own.
pub(crate) fn apply(
    scene: &mut Scene,
    command: &SceneEditCommand,
) -> Result<SceneCommandOutcome, SceneError> {
    match command {
        SceneEditCommand::Spawn {
            name,
            parent,
            transform,
        } => {
            let id = scene.try_spawn()?;
            if let Some(name) = name {
                scene.set_name(id, name)?;
            }
            if let Some(parent) = parent {
                scene.set_parent(id, Some(*parent))?;
            }
            if let Some(transform) = transform {
                scene.set_transform(id, *transform)?;
            }
            Ok(SceneCommandOutcome::Entity(id))
        }
        SceneEditCommand::SpawnRich {
            name,
            parent,
            transform,
            components,
        } => {
            let id = scene.try_spawn()?;
            if let Some(name) = name {
                scene.set_name(id, name)?;
            }
            if let Some(parent) = parent {
                scene.set_parent(id, Some(*parent))?;
            }
            if let Some(transform) = transform {
                scene.set_transform(id, *transform)?;
            }
            for (component, value) in components {
                scene.set_component(id, component, value.clone())?;
            }
            Ok(SceneCommandOutcome::Entity(id))
        }
        SceneEditCommand::Despawn { entity } => {
            if !scene.despawn(*entity) {
                return Err(SceneError::EntityNotFound(*entity));
            }
            Ok(SceneCommandOutcome::Applied)
        }
        SceneEditCommand::SetParent { entity, parent } => {
            scene.set_parent(*entity, *parent)?;
            Ok(SceneCommandOutcome::Applied)
        }
        SceneEditCommand::SetTransform { entity, transform } => {
            scene.set_transform(*entity, *transform)?;
            Ok(SceneCommandOutcome::Applied)
        }
        SceneEditCommand::SetName { entity, name } => {
            scene.set_name(*entity, name)?;
            Ok(SceneCommandOutcome::Applied)
        }
        SceneEditCommand::SetVisible { entity, visible } => {
            scene.set_visible(*entity, *visible)?;
            Ok(SceneCommandOutcome::Applied)
        }
        SceneEditCommand::SetComponent {
            entity,
            name,
            value,
        } => {
            scene.set_component(*entity, name, value.clone())?;
            Ok(SceneCommandOutcome::Applied)
        }
        SceneEditCommand::SetComponents { entity, values } => {
            apply_set_components(scene, *entity, values)?;
            Ok(SceneCommandOutcome::Applied)
        }
        SceneEditCommand::RemoveComponent { entity, name } => {
            // `Scene::remove_component` returns `Ok(None)` for a missing
            // component; the command treats that strictly as a rejection while
            // preserving the scene error for missing entities and invalid names.
            match scene.remove_component(*entity, name)? {
                Some(_) => Ok(SceneCommandOutcome::Applied),
                None => Err(SceneError::InvalidComponentValue(format!(
                    "component {name:?} is not present on entity {entity}"
                ))),
            }
        }
        SceneEditCommand::RemoveComponents { entity, names } => {
            apply_remove_components(scene, *entity, names)?;
            Ok(SceneCommandOutcome::Applied)
        }
        SceneEditCommand::InstantiatePrefab {
            prefab,
            parent,
            root_local_override,
        } => {
            let instance = prefab.instantiate_at(scene, *parent, *root_local_override)?;
            let root = instance.root;
            // `PrefabInstance::map` is keyed by contiguous local id, so the
            // ascending map order is prefab local-id order.
            let entities = instance.map.into_values().collect();
            Ok(SceneCommandOutcome::Instantiated { root, entities })
        }
        SceneEditCommand::ComposeScene {
            scene: other,
            parent,
        } => {
            let mapping = scene.compose(other, *parent)?;
            let roots = mapping.roots;
            // The mapping is keyed by ascending source id and `compose` hands
            // out fresh ids in that same order, so map order is new-id order.
            let entities = mapping.map.into_values().collect();
            Ok(SceneCommandOutcome::Composed { roots, entities })
        }
        SceneEditCommand::CapturePrefab { entity, name } => {
            Prefab::capture(scene, *entity, name).map(SceneCommandOutcome::Prefab)
        }
    }
}

/// Validate the whole batch, then store every entry in ascending name order.
fn apply_set_components(
    scene: &mut Scene,
    entity: EntityId,
    values: &BTreeMap<String, ComponentValue>,
) -> Result<(), SceneError> {
    let target = scene
        .entity(entity)
        .ok_or(SceneError::EntityNotFound(entity))?;
    let limit = scene.limits().max_components_per_entity;
    let existing = target.components().len();
    let mut added = 0usize;
    for (name, value) in values {
        validate_component_name(name)?;
        value.validate()?;
        if !target.has_component(name) {
            added += 1;
        }
    }
    if existing.saturating_add(added) > limit {
        return Err(SceneError::LimitExceeded {
            what: "components",
            limit,
        });
    }
    for (name, value) in values {
        scene.set_component(entity, name, value.clone())?;
    }
    Ok(())
}

/// Validate every name (valid, unique, present), then remove them in list order.
fn apply_remove_components(
    scene: &mut Scene,
    entity: EntityId,
    names: &[String],
) -> Result<(), SceneError> {
    let target = scene
        .entity(entity)
        .ok_or(SceneError::EntityNotFound(entity))?;
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for name in names {
        validate_component_name(name)?;
        if !seen.insert(name.as_str()) {
            return Err(SceneError::InvalidComponentValue(format!(
                "component {name:?} is listed more than once"
            )));
        }
    }
    for name in names {
        if !target.has_component(name) {
            return Err(SceneError::InvalidComponentValue(format!(
                "component {name:?} is not present on entity {entity}"
            )));
        }
    }
    for name in names {
        scene.remove_component(entity, name)?;
    }
    Ok(())
}
