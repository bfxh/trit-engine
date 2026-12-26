//! `Scene`: parenting, world transforms and pose composition.
//!
//! Split out of `scene.rs` in round 107; same code, own module.

use super::*;

impl Scene {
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
}
