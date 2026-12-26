//! `Scene`: depth/height queries, preview ids and capacity checks.
//!
//! Split out of `scene.rs` in round 107; same code, own module.

use super::*;

impl Scene {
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
