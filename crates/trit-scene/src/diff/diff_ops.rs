//! Diff computation, patch application, op application and state validation.
//!
//! Split out of `diff.rs` in round 107; same code, own module.

use super::*;

/// Computes the diff that turns `old` into `new`.
///
/// The diff records the canonical text of `old` as its base. Applying the
/// result to `old` (or any clone with identical canonical text) produces a
/// scene whose canonical text equals `new.to_text()`. Event queues are ignored.
/// This function cannot fail.
#[must_use]
pub fn diff_scenes(old: &Scene, new: &Scene) -> SceneDiff {
    let base_text = old.to_text();
    let mut ops = Vec::new();

    for entity in old.entities.keys() {
        if !new.entities.contains_key(entity) {
            ops.push(SceneOp::Despawn { entity: *entity });
        }
    }
    for entity in new.entities.keys() {
        if !old.entities.contains_key(entity) {
            ops.push(SceneOp::Spawn { entity: *entity });
        }
    }
    for (entity, new_entity) in &new.entities {
        let old_entity = old.entities.get(entity);
        for (name, value) in &new_entity.components {
            match old_entity.and_then(|source| source.components.get(name)) {
                Some(old_value) if old_value == value => {}
                Some(_) => ops.push(SceneOp::ModifyComponent {
                    entity: *entity,
                    name: name.clone(),
                    value: value.clone(),
                }),
                None => ops.push(SceneOp::AddComponent {
                    entity: *entity,
                    name: name.clone(),
                    value: value.clone(),
                }),
            }
        }
        if let Some(old_entity) = old_entity {
            for name in old_entity.components.keys() {
                if !new_entity.components.contains_key(name) {
                    ops.push(SceneOp::RemoveComponent {
                        entity: *entity,
                        name: name.clone(),
                    });
                }
            }
        }
    }
    for (entity, new_entity) in &new.entities {
        let old_parent = old.entities.get(entity).and_then(|source| source.parent);
        if old_parent != new_entity.parent {
            ops.push(SceneOp::Reparent {
                entity: *entity,
                parent: new_entity.parent,
            });
        }
    }

    // Simulate the child lists produced by despawns, spawns and reparents.
    let mut children_state: BTreeMap<EntityId, Vec<EntityId>> = BTreeMap::new();
    for (entity, old_entity) in &old.entities {
        if new.entities.contains_key(entity) {
            let kept: Vec<EntityId> = old_entity
                .children
                .iter()
                .copied()
                .filter(|child| new.entities.contains_key(child))
                .collect();
            children_state.insert(*entity, kept);
        }
    }
    for entity in new.entities.keys() {
        children_state.entry(*entity).or_default();
    }
    for op in &ops {
        let SceneOp::Reparent { entity, parent } = op else {
            continue;
        };
        let old_parent = old.entities.get(entity).and_then(|source| source.parent);
        if let Some(old_parent) = old_parent {
            if let Some(list) = children_state.get_mut(&old_parent) {
                list.retain(|child| child != entity);
            }
        }
        if let Some(parent) = parent {
            if let Some(list) = children_state.get_mut(parent) {
                if !list.contains(entity) {
                    list.push(*entity);
                }
            }
        }
    }
    for (entity, new_entity) in &new.entities {
        let current = children_state.get(entity).map_or(&[][..], Vec::as_slice);
        if current != new_entity.children.as_slice() {
            ops.push(SceneOp::SetChildren {
                entity: *entity,
                children: new_entity.children.clone(),
            });
        }
    }
    if old.next_id != new.next_id {
        ops.push(SceneOp::SetNextId {
            next_id: new.next_id,
        });
    }
    SceneDiff { base_text, ops }
}

/// Applies `diff` to `scene` atomically.
///
/// The call fails without changing `scene` (including its event queue) when
/// `scene.to_text()` differs from `diff.base_text()`
/// ([`SceneError::DiffConflict`]), when an operation cannot be applied
/// ([`SceneError::InvalidDiff`]), or when the resulting state violates the
/// scene's limits ([`SceneError::LimitExceeded`] /
/// [`SceneError::HierarchyDepthExceeded`]). On success the scene's canonical
/// text equals the canonical text of the target the diff was computed against;
/// no [`crate::SceneEvent`]s are emitted and queued events are preserved.
pub fn apply_patch(scene: &mut Scene, diff: &SceneDiff) -> Result<(), SceneError> {
    if scene.to_text() != diff.base_text {
        return Err(SceneError::DiffConflict);
    }
    let mut working = scene.clone();
    for (index, op) in diff.ops.iter().enumerate() {
        if let Err(error) = apply_op(&mut working, op) {
            return Err(match error {
                SceneError::InvalidDiff(message) => {
                    SceneError::InvalidDiff(format!("operation {}: {message}", index + 1))
                }
                other => other,
            });
        }
    }
    validate_state(&working)?;
    *scene = working;
    Ok(())
}

impl Scene {
    /// Computes the diff that turns this scene into `new`; equivalent to
    /// [`diff_scenes`].
    #[must_use]
    pub fn diff(&self, new: &Scene) -> SceneDiff {
        diff_scenes(self, new)
    }

    /// Applies `diff` to this scene atomically; equivalent to [`apply_patch`].
    pub fn apply_patch(&mut self, diff: &SceneDiff) -> Result<(), SceneError> {
        apply_patch(self, diff)
    }
}

pub(super) fn invalid(message: impl Into<String>) -> SceneError {
    SceneError::InvalidDiff(message.into())
}

pub(super) fn parse_error(line: usize, message: impl Into<String>) -> SceneError {
    SceneError::Parse {
        line,
        message: message.into(),
    }
}

pub(super) fn apply_op(scene: &mut Scene, op: &SceneOp) -> Result<(), SceneError> {
    match op {
        SceneOp::Spawn { entity } => {
            if !entity.is_valid() {
                return Err(invalid("spawn entity id must be non-zero"));
            }
            if scene.entities.contains_key(entity) {
                return Err(invalid(format!("spawn entity {entity} already exists")));
            }
            scene.entities.insert(
                *entity,
                Entity {
                    id: *entity,
                    parent: None,
                    children: Vec::new(),
                    components: BTreeMap::new(),
                },
            );
            Ok(())
        }
        SceneOp::Despawn { entity } => {
            let Some(removed) = scene.entities.remove(entity) else {
                return Err(invalid(format!("despawn entity {entity} does not exist")));
            };
            if let Some(parent) = removed.parent {
                if let Some(parent_entity) = scene.entities.get_mut(&parent) {
                    parent_entity.children.retain(|child| child != entity);
                }
            }
            for child in removed.children {
                if let Some(child_entity) = scene.entities.get_mut(&child) {
                    if child_entity.parent == Some(*entity) {
                        child_entity.parent = None;
                    }
                }
            }
            Ok(())
        }
        SceneOp::AddComponent {
            entity,
            name,
            value,
        } => {
            validate_component_name(name)?;
            value.validate()?;
            let Some(entity_data) = scene.entities.get_mut(entity) else {
                return Err(invalid(format!(
                    "add_component entity {entity} does not exist"
                )));
            };
            if entity_data.components.contains_key(name) {
                return Err(invalid(format!(
                    "add_component entity {entity} already has component {name:?}"
                )));
            }
            entity_data.components.insert(name.clone(), value.clone());
            Ok(())
        }
        SceneOp::ModifyComponent {
            entity,
            name,
            value,
        } => {
            validate_component_name(name)?;
            value.validate()?;
            let Some(entity_data) = scene.entities.get_mut(entity) else {
                return Err(invalid(format!(
                    "modify_component entity {entity} does not exist"
                )));
            };
            if !entity_data.components.contains_key(name) {
                return Err(invalid(format!(
                    "modify_component entity {entity} has no component {name:?}"
                )));
            }
            entity_data.components.insert(name.clone(), value.clone());
            Ok(())
        }
        SceneOp::RemoveComponent { entity, name } => {
            validate_component_name(name)?;
            let Some(entity_data) = scene.entities.get_mut(entity) else {
                return Err(invalid(format!(
                    "remove_component entity {entity} does not exist"
                )));
            };
            if entity_data.components.remove(name).is_none() {
                return Err(invalid(format!(
                    "remove_component entity {entity} has no component {name:?}"
                )));
            }
            Ok(())
        }
        SceneOp::Reparent { entity, parent } => {
            let Some(current_parent) = scene.entities.get(entity).map(|data| data.parent) else {
                return Err(invalid(format!("reparent entity {entity} does not exist")));
            };
            if let Some(new_parent) = parent {
                if new_parent == entity {
                    return Err(invalid(format!("reparent entity {entity} under itself")));
                }
                if !scene.entities.contains_key(new_parent) {
                    return Err(invalid(format!(
                        "reparent parent {new_parent} does not exist"
                    )));
                }
            }
            if current_parent == *parent {
                return Ok(());
            }
            if let Some(old_parent) = current_parent {
                if let Some(old_parent_entity) = scene.entities.get_mut(&old_parent) {
                    old_parent_entity.children.retain(|child| child != entity);
                }
            }
            if let Some(new_parent) = parent {
                if let Some(new_parent_entity) = scene.entities.get_mut(new_parent) {
                    new_parent_entity.children.push(*entity);
                }
            }
            if let Some(entity_data) = scene.entities.get_mut(entity) {
                entity_data.parent = *parent;
            }
            Ok(())
        }
        SceneOp::SetChildren { entity, children } => {
            let Some(entity_data) = scene.entities.get(entity) else {
                return Err(invalid(format!(
                    "set_children entity {entity} does not exist"
                )));
            };
            let mut current = entity_data.children.clone();
            let mut requested = children.clone();
            current.sort_unstable();
            requested.sort_unstable();
            if current != requested {
                return Err(invalid(format!(
                    "set_children children of entity {entity} must be a permutation of its current children"
                )));
            }
            if let Some(entity_data) = scene.entities.get_mut(entity) {
                entity_data.children = children.clone();
            }
            Ok(())
        }
        SceneOp::SetNextId { next_id } => {
            scene.next_id = *next_id;
            Ok(())
        }
    }
}

pub(super) fn validate_state(scene: &Scene) -> Result<(), SceneError> {
    let limits = &scene.limits;
    if scene.entities.len() > limits.max_entities {
        return Err(SceneError::LimitExceeded {
            what: "entities",
            limit: limits.max_entities,
        });
    }
    if scene.next_id == 0 {
        return Err(invalid("next_id must be non-zero"));
    }
    if let Some((max_id, _)) = scene.entities.iter().next_back() {
        if scene.next_id <= max_id.get() {
            return Err(invalid(format!(
                "next_id {} must be greater than the largest entity id {max_id}",
                scene.next_id
            )));
        }
    }
    for (id, entity) in &scene.entities {
        if entity.id != *id {
            return Err(invalid(format!(
                "entity stored under {id} carries mismatched id {}",
                entity.id
            )));
        }
        if entity.components.len() > limits.max_components_per_entity {
            return Err(SceneError::LimitExceeded {
                what: "components",
                limit: limits.max_components_per_entity,
            });
        }
        if let Some(parent) = entity.parent {
            if parent == *id {
                return Err(invalid(format!("entity {id} is its own parent")));
            }
            let Some(parent_entity) = scene.entities.get(&parent) else {
                return Err(invalid(format!(
                    "entity {id} references missing parent {parent}"
                )));
            };
            if !parent_entity.children.contains(id) {
                return Err(invalid(format!(
                    "entity {id} is not listed in the children of its parent {parent}"
                )));
            }
        }
        let mut seen: BTreeSet<EntityId> = BTreeSet::new();
        for child in &entity.children {
            if child == id {
                return Err(invalid(format!("entity {id} lists itself as a child")));
            }
            if !seen.insert(*child) {
                return Err(invalid(format!(
                    "entity {id} lists child {child} more than once"
                )));
            }
            let Some(child_entity) = scene.entities.get(child) else {
                return Err(invalid(format!(
                    "entity {id} references missing child {child}"
                )));
            };
            if child_entity.parent != Some(*id) {
                return Err(invalid(format!(
                    "child {child} of entity {id} does not name it as parent"
                )));
            }
        }
    }
    let count = scene.entities.len();
    for id in scene.entities.keys() {
        let mut depth = 0usize;
        let mut cursor = scene.entities.get(id).and_then(|entity| entity.parent);
        while let Some(parent) = cursor {
            depth += 1;
            if depth > count {
                return Err(invalid(format!(
                    "hierarchy contains a cycle through entity {id}"
                )));
            }
            cursor = scene.entities.get(&parent).and_then(|entity| entity.parent);
        }
        if depth > limits.max_hierarchy_depth {
            return Err(SceneError::HierarchyDepthExceeded {
                limit: limits.max_hierarchy_depth,
            });
        }
    }
    Ok(())
}
