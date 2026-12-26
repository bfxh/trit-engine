//! `PrefabLibrary`: nested prefab definitions, flattening, embedding and instantiation.
//!
//! Split out of `library.rs` in round 107; same code, own module.

use super::*;

impl PrefabLibrary {
    /// Adds a nested definition, keyed by `def.name`.
    ///
    /// Fails without changing the library when the definition is structurally
    /// invalid (`InvalidPrefab` / `InvalidPrefabName` / `InvalidComponentName`
    /// / value or transform errors), when the name is already used by any
    /// entry, when the library is full, when a referenced prefab is not in the
    /// library, when a reference would create a cycle, or when the expanded
    /// result exceeds nesting, entity, component or hierarchy limits.
    /// `MAX_NESTED_PREFAB_REFS` and `MAX_PREFAB_OVERRIDES_PER_REF` apply per
    /// definition/reference.
    pub fn add_nested_def(&mut self, def: NestedPrefabDef) -> Result<(), SceneError> {
        validate_nested_def_local(&def)?;
        if self.entries.contains_key(&def.name) {
            return Err(SceneError::InvalidPrefab(format!(
                "prefab {:?} is already in the library",
                def.name
            )));
        }
        if self.entries.len() >= MAX_PREFAB_LIBRARY_ENTRIES {
            return Err(SceneError::LimitExceeded {
                what: "prefab library entries",
                limit: MAX_PREFAB_LIBRARY_ENTRIES,
            });
        }
        // Semantic validation: references exist, no cycles, nesting depth,
        // expanded limits and override ranges.
        self.flatten_prefab(&def.name, Some(&def), &mut Vec::new())?;
        self.entries
            .insert(def.name.clone(), LibraryEntry::Nested(def));
        Ok(())
    }

    /// Builds and adds a nested definition under a new name, rejecting a name
    /// that already exists (any entry kind). `base` is renamed to `name`.
    /// See [`NestedPrefabDef::new`] and [`PrefabLibrary::add_nested_def`] for
    /// validation.
    pub fn define_nested(
        &mut self,
        name: &str,
        base: Prefab,
        instances: Vec<NestedPrefabRef>,
    ) -> Result<(), SceneError> {
        let def = NestedPrefabDef::new(name, base, instances)?;
        self.add_nested_def(def)
    }

    /// Inserts or replaces the nested definition `name`, built from `base`
    /// (renamed to `name`) and `instances`.
    ///
    /// Replacing an existing entry (flat or nested) never needs free capacity;
    /// inserting a new name requires free capacity and fails without changing
    /// the library when the definition is invalid, references are missing,
    /// cycles are introduced or expanded limits are exceeded.
    pub fn set_nested(
        &mut self,
        name: &str,
        base: Prefab,
        instances: Vec<NestedPrefabRef>,
    ) -> Result<(), SceneError> {
        let def = NestedPrefabDef::new(name, base, instances)?;
        if !self.entries.contains_key(&def.name) && self.entries.len() >= MAX_PREFAB_LIBRARY_ENTRIES
        {
            return Err(SceneError::LimitExceeded {
                what: "prefab library entries",
                limit: MAX_PREFAB_LIBRARY_ENTRIES,
            });
        }
        self.flatten_prefab(&def.name, Some(&def), &mut Vec::new())?;
        self.entries
            .insert(def.name.clone(), LibraryEntry::Nested(def));
        Ok(())
    }

    /// Resolves any library entry (flat prefab or nested definition) into a
    /// self-contained flat [`Prefab`].
    ///
    /// A flat entry is cloned unchanged. A nested definition is expanded
    /// recursively: base entities keep local ids `0..base.len()`; each
    /// reference's expanded entities are appended in reference order with
    /// contiguous local ids, its root attached under `parent_local`, its
    /// optional root transform override applied, then its component overrides
    /// applied relative to the child's expanded local ids. Reference
    /// definitions are read fresh from the library, so edits to a referenced
    /// prefab are reflected immediately. An unknown name yields
    /// [`SceneError::InvalidPrefab`].
    pub fn expand(&self, name: &str) -> Result<Prefab, SceneError> {
        let mut stack = Vec::new();
        self.flatten_prefab(name, None, &mut stack)
    }

    pub(super) fn flatten_prefab(
        &self,
        name: &str,
        overlay: Option<&NestedPrefabDef>,
        stack: &mut Vec<String>,
    ) -> Result<Prefab, SceneError> {
        if let Some(def) = overlay {
            if def.name == name {
                return self.flatten_nested(def, overlay, stack);
            }
        }
        match self.entries.get(name) {
            Some(LibraryEntry::Flat(prefab)) => Ok(prefab.clone()),
            Some(LibraryEntry::Nested(def)) => self.flatten_nested(def, overlay, stack),
            None => Err(unknown_prefab(name)),
        }
    }

    pub(super) fn flatten_nested(
        &self,
        def: &NestedPrefabDef,
        overlay: Option<&NestedPrefabDef>,
        stack: &mut Vec<String>,
    ) -> Result<Prefab, SceneError> {
        validate_nested_def_local(def)?;
        if stack.iter().any(|current| current == &def.name) {
            return Err(SceneError::InvalidPrefab(format!(
                "prefab nesting cycle detected at {:?}",
                def.name
            )));
        }
        if stack.len() >= MAX_PREFAB_NESTING_DEPTH {
            return Err(SceneError::LimitExceeded {
                what: "prefab nesting depth",
                limit: MAX_PREFAB_NESTING_DEPTH,
            });
        }
        stack.push(def.name.clone());
        let result = self.flatten_nested_inner(def, overlay, stack);
        stack.pop();
        result
    }

    pub(super) fn flatten_nested_inner(
        &self,
        def: &NestedPrefabDef,
        overlay: Option<&NestedPrefabDef>,
        stack: &mut Vec<String>,
    ) -> Result<Prefab, SceneError> {
        let base_len = def.base.entities.len();
        let mut entities = def.base.entities.clone();
        for (index, reference) in def.instances.iter().enumerate() {
            if reference.parent_local as usize >= base_len {
                return Err(SceneError::InvalidPrefab(format!(
                    "nested prefab {:?} instance {index} parent local id {} does not exist in the base prefab",
                    def.name, reference.parent_local
                )));
            }
            let child = self.flatten_prefab(&reference.prefab, overlay, stack)?;
            let child_len = child.entities.len();
            let base_offset = entities.len();
            let total = base_offset
                .checked_add(child_len)
                .ok_or(SceneError::LimitExceeded {
                    what: "prefab entities",
                    limit: MAX_ENTITIES,
                })?;
            if total > MAX_ENTITIES {
                return Err(SceneError::LimitExceeded {
                    what: "prefab entities",
                    limit: MAX_ENTITIES,
                });
            }
            let offset_u32 = u32::try_from(base_offset).map_err(|_| SceneError::LimitExceeded {
                what: "prefab entities",
                limit: MAX_ENTITIES,
            })?;
            let root_override_value = match &reference.root_local_override {
                Some(transform) => {
                    transform.validate()?;
                    Some(transform.to_component_value()?)
                }
                None => None,
            };
            for (child_index, child_entity) in child.entities.into_iter().enumerate() {
                let parent =
                    if child_index == 0 {
                        Some(reference.parent_local)
                    } else {
                        let child_parent = child_entity.parent.ok_or_else(|| {
                            SceneError::InvalidPrefab(format!(
                                "nested prefab {:?} child entity {child_index} has no parent",
                                reference.prefab
                            ))
                        })?;
                        Some(offset_u32.checked_add(child_parent).ok_or(
                            SceneError::LimitExceeded {
                                what: "prefab entities",
                                limit: MAX_ENTITIES,
                            },
                        )?)
                    };
                let mut components = child_entity.components;
                if child_index == 0 {
                    if let Some(value) = &root_override_value {
                        components.insert(COMPONENT_TRANSFORM.to_owned(), value.clone());
                    }
                }
                entities.push(PrefabEntity { parent, components });
            }
            for component_override in &reference.overrides {
                if component_override.local as usize >= child_len {
                    return Err(SceneError::InvalidPrefab(format!(
                        "nested prefab {:?} instance {index} override local id {} is outside prefab {:?} with {child_len} expanded entities",
                        def.name, component_override.local, reference.prefab
                    )));
                }
                let target_index = base_offset
                    .checked_add(component_override.local as usize)
                    .ok_or(SceneError::LimitExceeded {
                        what: "prefab entities",
                        limit: MAX_ENTITIES,
                    })?;
                let Some(target) = entities.get_mut(target_index) else {
                    return Err(SceneError::InvalidPrefab(format!(
                        "nested prefab {:?} instance {index} override target {target_index} is out of range",
                        def.name
                    )));
                };
                target.components.insert(
                    component_override.component.clone(),
                    component_override.value.clone(),
                );
            }
        }
        validate_structure(&entities)?;
        Ok(Prefab {
            name: def.name.clone(),
            entities,
        })
    }

    /// Embeds one resolved library entry (`child_name`) into another resolved
    /// entry (`base_name`) under `parent_local` (optionally overriding the
    /// child root's transform) and returns the combined flat prefab, leaving
    /// the library unchanged.
    ///
    /// Both names are resolved with [`PrefabLibrary::expand`], so flat
    /// prefabs and nested definitions can be mixed. The result keeps
    /// `base_name` as its prefab name; use [`PrefabLibrary::add_nested`] to
    /// store a renamed flat copy. Unknown names (and every error of
    /// [`Prefab::embed`]) fail without changing anything.
    pub fn build_nested(
        &self,
        base_name: &str,
        child_name: &str,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<Prefab, SceneError> {
        let base = self.expand(base_name)?;
        let child = self.expand(child_name)?;
        base.embed(&child, parent_local, root_local_override)
    }

    /// Alias for [`PrefabLibrary::build_nested`]: returns `base_name` with the
    /// resolved `child_name` embedded under `parent_local`.
    pub fn nest(
        &self,
        base_name: &str,
        child_name: &str,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<Prefab, SceneError> {
        self.build_nested(base_name, child_name, parent_local, root_local_override)
    }

    /// Replaces the stored entry `name` with the flat result of embedding the
    /// resolved entry `child_name` into it, and returns the new flat prefab.
    ///
    /// Both prefabs must already be stored; unknown names, invalid parent
    /// locals, overrides and limit violations fail without changing the
    /// library. Embedding a prefab into itself is allowed and duplicates its
    /// hierarchy under the requested parent local. The replaced entry becomes a
    /// flat prefab even when `name` previously held a nested definition.
    pub fn embed_into(
        &mut self,
        name: &str,
        child_name: &str,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<Prefab, SceneError> {
        let nested = self.build_nested(name, child_name, parent_local, root_local_override)?;
        self.entries
            .insert(name.to_owned(), LibraryEntry::Flat(nested.clone()));
        Ok(nested)
    }

    /// Builds the resolved `base_name` with the resolved `child_name` embedded
    /// and stores the flat result under the new name `new_name`, returning the
    /// stored prefab.
    ///
    /// Fails without changing the library when `new_name` is not a valid
    /// prefab name, is already present (any entry kind), when the library is
    /// full, or when nesting fails.
    pub fn add_nested(
        &mut self,
        new_name: &str,
        base_name: &str,
        child_name: &str,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<Prefab, SceneError> {
        validate_prefab_name(new_name)?;
        let nested = self.build_nested(base_name, child_name, parent_local, root_local_override)?;
        let renamed = Prefab {
            name: new_name.to_owned(),
            entities: nested.entities,
        };
        self.add(renamed.clone())?;
        Ok(renamed)
    }

    /// Instantiates the library entry `name` into `scene`, forwarding to
    /// [`Prefab::instantiate_at`] with the same `parent` and `root_override`.
    ///
    /// Flat entries are instantiated directly; nested definitions are expanded
    /// with [`PrefabLibrary::expand`] first, so `PrefabInstance::map` contains
    /// every expanded local id (base entities followed by each reference's
    /// entities in reference order) and all events, atomicity and limit
    /// guarantees of [`Prefab::instantiate_at`] apply. An unknown name is
    /// reported as [`SceneError::InvalidPrefab`] with the name in the message,
    /// and leaves `scene` untouched.
    pub fn instantiate(
        &self,
        name: &str,
        scene: &mut Scene,
        parent: Option<EntityId>,
        root_override: Option<Transform>,
    ) -> Result<PrefabInstance, SceneError> {
        let prefab = self.expand(name)?;
        prefab.instantiate_at(scene, parent, root_override)
    }
}
