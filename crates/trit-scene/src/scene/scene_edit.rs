//! `Scene`: spawn/despawn, components, names, visibility and transforms.
//!
//! Split out of `scene.rs` in round 107; same code, own module.

use super::*;

impl Scene {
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

    pub(super) fn despawn_subtree(&mut self, id: EntityId) {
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
}
