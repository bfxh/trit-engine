//! Deterministic, immutable query index over a [`Scene`].
//!
//! [`SceneIndex`] is a point-in-time snapshot built by [`SceneIndex::build`]
//! (alias [`SceneIndex::from_scene`]). It owns copies of everything it stores,
//! so later mutations of the scene never change an existing index. Every
//! lookup is deterministic and independent of `HashMap` iteration order:
//!
//! - `entities_with_component`, `entities_without_component`,
//!   `entities_with_component_matching`, `entities_with_all`,
//!   `entities_with_any`, `entities_named`, `visible_entities`,
//!   `hidden_entities`, `roots` and `entities` return identifiers in ascending
//!   [`EntityId`] order.
//! - `children` mirrors the scene's stored child list (the deterministic
//!   sibling insertion order), and `parent` mirrors the parent links.
//! - `descendants` / `subtree` walk the hierarchy in depth-first pre-order
//!   following the stored child order (root first for `subtree`, excluding the
//!   queried entity for `descendants`); `ancestors` / `entity_path` return the
//!   chain from the root down to the entity.
//! - `by_component` and `by_name` are keyed by `BTreeMap`s, so `component_counts`
//!   is ordered by component name.
//!
//! Building the index with [`SceneIndex::build`] only groups entities by their
//! component names, the text of their `name` component (when it is stored as
//! `Text`), their hierarchy links and their visibility flag. Component values
//! are not validated while indexing, so even a value that a typed accessor
//! would reject (for example a non-boolean `visible`) does not prevent building
//! or querying the index. Visibility grouping treats a missing `visible`
//! component as visible (`true`), `Bool(false)` as hidden, and a malformed
//! non-boolean `visible` value as neither visible nor hidden (it is excluded
//! from both lists). [`SceneIndex::try_build`] performs the same index after
//! validating every component value, `visible` and `transform` on every entity
//! and returning the first [`SceneError`] instead.

use std::collections::{BTreeMap, BTreeSet};

use crate::id::EntityId;
use crate::scene::{Scene, SceneError, COMPONENT_VISIBLE};
use crate::value::ComponentValue;

/// An immutable, deterministic snapshot index of a scene.
///
/// Two indexes built from scenes with the same canonical text are equal,
/// regardless of the order in which components or hierarchy links were
/// inserted into those scenes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneIndex {
    entities: Vec<EntityId>,
    by_component: BTreeMap<String, Vec<EntityId>>,
    component_counts: BTreeMap<String, usize>,
    by_name: BTreeMap<String, Vec<EntityId>>,
    roots: Vec<EntityId>,
    parents: BTreeMap<EntityId, EntityId>,
    children: BTreeMap<EntityId, Vec<EntityId>>,
    visible: Vec<EntityId>,
    hidden: Vec<EntityId>,
}

fn validate_scene_for_index(scene: &Scene) -> Result<(), SceneError> {
    for entity in scene.iter_entities() {
        let id = entity.id();
        for value in entity.components().values() {
            value.validate()?;
        }
        if let Err(error) = entity.visible() {
            return Err(match error {
                SceneError::InvalidComponentValue(message) => {
                    SceneError::InvalidComponentValue(format!("entity {id}: {message}"))
                }
                other => other,
            });
        }
        entity.transform()?;
    }
    Ok(())
}

impl SceneIndex {
    /// Builds a snapshot index from `scene`.
    ///
    /// Entities are visited in ascending identifier order, so every per-key
    /// list is built in strictly ascending [`EntityId`] order. Component values
    /// are not validated; use [`SceneIndex::try_build`] when malformed
    /// `visible` / `transform` values must be rejected.
    #[must_use]
    pub fn build(scene: &Scene) -> SceneIndex {
        let mut entities = Vec::with_capacity(scene.len());
        let mut by_component: BTreeMap<String, Vec<EntityId>> = BTreeMap::new();
        let mut component_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut by_name: BTreeMap<String, Vec<EntityId>> = BTreeMap::new();
        let mut roots = Vec::new();
        let mut parents = BTreeMap::new();
        let mut children = BTreeMap::new();
        let mut visible = Vec::new();
        let mut hidden = Vec::new();
        for entity in scene.iter_entities() {
            let id = entity.id();
            entities.push(id);
            match entity.parent() {
                Some(parent) => {
                    parents.insert(id, parent);
                }
                None => roots.push(id),
            }
            children.insert(id, entity.children().to_vec());
            for name in entity.components().keys() {
                by_component.entry(name.clone()).or_default().push(id);
                *component_counts.entry(name.clone()).or_insert(0) += 1;
            }
            if let Some(name) = entity.name() {
                by_name.entry(name.to_owned()).or_default().push(id);
            }
            match entity.components().get(COMPONENT_VISIBLE) {
                None | Some(ComponentValue::Bool(true)) => visible.push(id),
                Some(ComponentValue::Bool(false)) => hidden.push(id),
                Some(_) => {}
            }
        }
        SceneIndex {
            entities,
            by_component,
            component_counts,
            by_name,
            roots,
            parents,
            children,
            visible,
            hidden,
        }
    }

    /// Alias for [`SceneIndex::build`].
    #[must_use]
    pub fn from_scene(scene: &Scene) -> SceneIndex {
        Self::build(scene)
    }

    /// Validates `scene` and then builds the same snapshot as
    /// [`SceneIndex::build`].
    ///
    /// Every stored component value must pass [`ComponentValue::validate`],
    /// every `visible` component must be a `Bool` (or absent) and every
    /// `transform` component must parse as a [`crate::Transform`] (or be
    /// absent). Entities are checked in ascending identifier order and the
    /// first failure is returned as a [`SceneError`]; nothing is built on
    /// failure.
    pub fn try_build(scene: &Scene) -> Result<SceneIndex, SceneError> {
        validate_scene_for_index(scene)?;
        Ok(Self::build(scene))
    }

    /// Number of indexed entities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entities.len()
    }

    /// Whether the indexed scene had no entities.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    /// Whether `id` was a live entity when the snapshot was built.
    #[must_use]
    pub fn contains(&self, id: EntityId) -> bool {
        self.entities.binary_search(&id).is_ok()
    }

    /// Every indexed entity in ascending identifier order.
    #[must_use]
    pub fn entities(&self) -> &[EntityId] {
        &self.entities
    }

    /// Entities that had the component `name`, in ascending identifier order.
    ///
    /// An unknown (or syntactically invalid) component name yields an empty
    /// slice.
    #[must_use]
    pub fn entities_with_component(&self, name: &str) -> &[EntityId] {
        self.by_component.get(name).map_or(&[], Vec::as_slice)
    }

    /// Entities that did not have the component `name`, in ascending
    /// identifier order.
    ///
    /// An unknown (or syntactically invalid) component name matches no entity,
    /// so every indexed entity is returned.
    #[must_use]
    pub fn entities_without_component(&self, name: &str) -> Vec<EntityId> {
        self.entities
            .iter()
            .copied()
            .filter(|id| !self.has_component(*id, name))
            .collect()
    }

    /// Entities matching a combined component filter, in ascending identifier
    /// order.
    ///
    /// An entity matches when it has every component in `all` and, unless
    /// `any` is empty, at least one component from `any`. An empty `all` and an
    /// empty `any` therefore return every entity. Unknown or invalid component
    /// names never match.
    #[must_use]
    pub fn entities_with_component_matching(&self, any: &[&str], all: &[&str]) -> Vec<EntityId> {
        self.entities
            .iter()
            .copied()
            .filter(|id| {
                let any_ok = any.is_empty() || any.iter().any(|name| self.has_component(*id, name));
                let all_ok = all.iter().all(|name| self.has_component(*id, name));
                any_ok && all_ok
            })
            .collect()
    }

    /// Entities that had every component in `names`, in ascending identifier
    /// order.
    ///
    /// An empty `names` slice yields every indexed entity. Duplicate names are
    /// harmless; an unknown name yields an empty result.
    #[must_use]
    pub fn entities_with_all(&self, names: &[&str]) -> Vec<EntityId> {
        if names.is_empty() {
            return self.entities.clone();
        }
        let mut lists: Vec<&[EntityId]> = Vec::with_capacity(names.len());
        for name in names {
            match self.by_component.get(*name) {
                Some(list) => lists.push(list.as_slice()),
                None => return Vec::new(),
            }
        }
        let Some(smallest) = lists.iter().min_by_key(|list| list.len()).copied() else {
            return Vec::new();
        };
        smallest
            .iter()
            .copied()
            .filter(|id| lists.iter().all(|list| list.binary_search(id).is_ok()))
            .collect()
    }

    /// Entities that had at least one component from `names`, in ascending
    /// identifier order.
    ///
    /// An empty `names` slice (or only unknown names) yields an empty result.
    #[must_use]
    pub fn entities_with_any(&self, names: &[&str]) -> Vec<EntityId> {
        let mut union: BTreeSet<EntityId> = BTreeSet::new();
        for name in names {
            if let Some(list) = self.by_component.get(*name) {
                union.extend(list.iter().copied());
            }
        }
        union.into_iter().collect()
    }

    /// Entities whose `name` component was stored as text equal to `name`, in
    /// ascending identifier order.
    ///
    /// Entities without a textual `name` component (absent or non-text) are
    /// never returned.
    #[must_use]
    pub fn entities_named(&self, name: &str) -> &[EntityId] {
        self.by_name.get(name).map_or(&[], Vec::as_slice)
    }

    /// Root entities (no parent) in ascending identifier order.
    #[must_use]
    pub fn roots(&self) -> &[EntityId] {
        &self.roots
    }

    /// Direct children of `id` in the scene's stored sibling order; empty when
    /// `id` was not indexed or had no children.
    #[must_use]
    pub fn children(&self, id: EntityId) -> &[EntityId] {
        self.children.get(&id).map_or(&[], Vec::as_slice)
    }

    /// The parent of `id`, or `None` when `id` was a root or was not indexed.
    #[must_use]
    pub fn parent(&self, id: EntityId) -> Option<EntityId> {
        self.parents.get(&id).copied()
    }

    /// Whether the indexed entity `id` had the component `name`.
    ///
    /// Returns `false` for unknown entities, unknown component names and
    /// invalid component names.
    #[must_use]
    pub fn has_component(&self, id: EntityId, name: &str) -> bool {
        self.by_component
            .get(name)
            .is_some_and(|list| list.binary_search(&id).is_ok())
    }

    /// Number of entities carrying each component name, ordered by name.
    #[must_use]
    pub fn component_counts(&self) -> &BTreeMap<String, usize> {
        &self.component_counts
    }

    /// Entities whose effective visibility resolved to `true`, in ascending
    /// identifier order.
    ///
    /// An absent `visible` component counts as visible; an entity whose
    /// `visible` component is stored with a non-boolean value is excluded from
    /// both `visible_entities` and `hidden_entities` (use
    /// [`SceneIndex::try_build`] to reject such scenes).
    #[must_use]
    pub fn visible_entities(&self) -> &[EntityId] {
        &self.visible
    }

    /// Entities whose `visible` component was `Bool(false)`, in ascending
    /// identifier order.
    #[must_use]
    pub fn hidden_entities(&self) -> &[EntityId] {
        &self.hidden
    }

    /// Resolved visibility of `id`: `Some(true)` for visible, `Some(false)` for
    /// hidden, and `None` when `id` was not indexed or carried a malformed
    /// (non-boolean) `visible` component.
    #[must_use]
    pub fn visibility(&self, id: EntityId) -> Option<bool> {
        if self.visible.binary_search(&id).is_ok() {
            Some(true)
        } else if self.hidden.binary_search(&id).is_ok() {
            Some(false)
        } else {
            None
        }
    }

    /// Descendants of `id` in depth-first pre-order following the stored child
    /// order, excluding `id` itself.
    ///
    /// Returns an empty vector when `id` was not indexed or has no children.
    /// The order is deterministic (root's first child subtree first, then the
    /// next sibling subtree) and is not sorted by identifier.
    #[must_use]
    pub fn descendants(&self, id: EntityId) -> Vec<EntityId> {
        let mut out = Vec::new();
        if self.contains(id) {
            self.collect_descendants(id, &mut out);
        }
        out
    }

    /// The subtree rooted at `id` in depth-first pre-order: `id` first, then
    /// its [`SceneIndex::descendants`].
    ///
    /// Returns an empty vector when `id` was not indexed.
    #[must_use]
    pub fn subtree(&self, id: EntityId) -> Vec<EntityId> {
        if !self.contains(id) {
            return Vec::new();
        }
        let mut out = vec![id];
        self.collect_descendants(id, &mut out);
        out
    }

    /// Ancestors of `id` ordered from the root down to the direct parent.
    ///
    /// Returns an empty vector for a root or an entity that was not indexed.
    #[must_use]
    pub fn ancestors(&self, id: EntityId) -> Vec<EntityId> {
        if !self.contains(id) {
            return Vec::new();
        }
        let mut chain = Vec::new();
        let mut cursor = self.parents.get(&id).copied();
        while let Some(parent) = cursor {
            if chain.len() >= self.entities.len() {
                break;
            }
            chain.push(parent);
            cursor = self.parents.get(&parent).copied();
        }
        chain.reverse();
        chain
    }

    /// The full root-to-entity path ending with `id` itself; empty when `id`
    /// was not indexed.
    #[must_use]
    pub fn entity_path(&self, id: EntityId) -> Vec<EntityId> {
        let mut path = self.ancestors(id);
        if self.contains(id) {
            path.push(id);
        }
        path
    }

    /// Depth of `id` in edges (a root has depth 0), or `None` when `id` was
    /// not indexed.
    #[must_use]
    pub fn depth(&self, id: EntityId) -> Option<usize> {
        if self.contains(id) {
            Some(self.ancestors(id).len())
        } else {
            None
        }
    }

    fn collect_descendants(&self, id: EntityId, out: &mut Vec<EntityId>) {
        let Some(children) = self.children.get(&id) else {
            return;
        };
        for &child in children {
            if out.len() >= self.entities.len() {
                return;
            }
            out.push(child);
            self.collect_descendants(child, out);
        }
    }
}
