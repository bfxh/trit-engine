//! Prefabs: capturable, serializable subtrees that instantiate into fresh ids.
//!
//! Prefab local ids are contiguous `u32` indices `0..n`: local `0` is always
//! the root, and every other local id's parent is a smaller index. Capturing
//! stores entities in pre-order (root, then each child subtree in sibling
//! order), keeping the root's components and all descendants with their
//! components and sibling order, and drops any parent outside the subtree.
//! [`Prefab::embed`] appends an entire child prefab after the existing
//! entities and renumbers it, so an embedded prefab keeps contiguous local ids
//! with every parent smaller than its children but is not necessarily in
//! depth-first pre-order. Prefabs are self-contained value templates: every
//! instantiation clones components and allocates fresh entity ids, so
//! instances never share mutable state.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::codec::{
    document_lines, encode_escaped_string, encode_value, parse_canonical_u64_token,
    parse_quoted_string_full, parse_value_full, PREFAB_HEADER,
};
use crate::id::EntityId;
use crate::limits::{
    MAX_COMPONENTS_PER_ENTITY, MAX_ENTITIES, MAX_HIERARCHY_DEPTH, MAX_PREFAB_NAME_BYTES,
    MAX_TEXT_BYTES,
};
use crate::scene::{Entity, Scene, SceneError, COMPONENT_TRANSFORM};
use crate::transform::Transform;
use crate::value::{validate_component_name, ComponentValue};

/// One entity inside a [`Prefab`], addressed by its vector index (local id).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefabEntity {
    /// Local parent index, or `None` for the prefab root.
    pub parent: Option<u32>,
    /// Components in name order.
    pub components: BTreeMap<String, ComponentValue>,
}

impl PrefabEntity {
    /// Local parent index, or `None` for the prefab root.
    #[must_use]
    pub fn parent(&self) -> Option<u32> {
        self.parent
    }

    /// Components in name order.
    #[must_use]
    pub fn components(&self) -> &BTreeMap<String, ComponentValue> {
        &self.components
    }

    /// Looks up one component by name.
    #[must_use]
    pub fn component(&self, name: &str) -> Option<&ComponentValue> {
        self.components.get(name)
    }
}

/// Result of instantiating a prefab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefabInstance {
    /// The newly created entity corresponding to prefab root local id `0`.
    pub root: EntityId,
    /// Map from prefab local id to the freshly allocated scene entity.
    pub map: BTreeMap<u32, EntityId>,
}

impl PrefabInstance {
    /// Looks up the scene entity created for a prefab local id.
    #[must_use]
    pub fn entity(&self, local_id: u32) -> Option<EntityId> {
        self.map.get(&local_id).copied()
    }

    /// Number of instantiated entities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether no entities were instantiated (never true for valid prefabs).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// A subtree template.
///
/// Capture and text parsing always produce a valid prefab; the fields are
/// public for inspection and construction. Methods such as
/// [`Prefab::instantiate_at`] validate the name and structure before mutating
/// a scene.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefab {
    /// Prefab name (non-empty, at most 64 bytes, no control characters).
    pub name: String,
    /// Entities in preorder; vector index is the local id, root at `0`.
    pub entities: Vec<PrefabEntity>,
}

pub(crate) fn validate_prefab_name(name: &str) -> Result<(), SceneError> {
    if name.is_empty() || name.len() > MAX_PREFAB_NAME_BYTES || name.chars().any(char::is_control) {
        return Err(SceneError::InvalidPrefabName(name.to_owned()));
    }
    Ok(())
}

pub(crate) fn validate_structure(entities: &[PrefabEntity]) -> Result<(), SceneError> {
    if entities.is_empty() {
        return Err(SceneError::InvalidPrefab(
            "prefab has no root entity".to_owned(),
        ));
    }
    if entities.len() > MAX_ENTITIES {
        return Err(SceneError::LimitExceeded {
            what: "prefab entities",
            limit: MAX_ENTITIES,
        });
    }
    if entities[0].parent.is_some() {
        return Err(SceneError::InvalidPrefab(
            "prefab root must have no parent".to_owned(),
        ));
    }
    let mut depths = vec![0usize; entities.len()];
    for (index, entity) in entities.iter().enumerate().skip(1) {
        let Some(parent) = entity.parent else {
            return Err(SceneError::InvalidPrefab(format!(
                "non-root prefab entity {index} has no parent"
            )));
        };
        let parent_index = parent as usize;
        if parent_index >= index {
            return Err(SceneError::InvalidPrefab(format!(
                "prefab entity {index} parent {parent} must be a smaller local id"
            )));
        }
        depths[index] = depths[parent_index] + 1;
        if depths[index] > MAX_HIERARCHY_DEPTH {
            return Err(SceneError::HierarchyDepthExceeded {
                limit: MAX_HIERARCHY_DEPTH,
            });
        }
    }
    for entity in entities {
        if entity.components.len() > MAX_COMPONENTS_PER_ENTITY {
            return Err(SceneError::LimitExceeded {
                what: "components",
                limit: MAX_COMPONENTS_PER_ENTITY,
            });
        }
        for (name, value) in &entity.components {
            validate_component_name(name)?;
            value.validate()?;
        }
    }
    Ok(())
}

fn height_edges(entities: &[PrefabEntity]) -> usize {
    let mut depths = vec![0usize; entities.len()];
    let mut height = 0usize;
    for index in 1..entities.len() {
        if let Some(parent) = entities[index].parent {
            let parent_depth = depths.get(parent as usize).copied().unwrap_or(0);
            depths[index] = parent_depth.saturating_add(1);
            height = height.max(depths[index]);
        }
    }
    height
}

/// Depth (in edges, root at 0) of a validated prefab local id.
fn local_depth(entities: &[PrefabEntity], local: usize) -> usize {
    let mut depth = 0usize;
    let mut cursor = entities.get(local).and_then(PrefabEntity::parent);
    let mut steps = 0usize;
    while let Some(parent) = cursor {
        depth += 1;
        steps += 1;
        if steps > entities.len() {
            break;
        }
        cursor = entities.get(parent as usize).and_then(PrefabEntity::parent);
    }
    depth
}

impl Prefab {
    /// Captures `root` and every descendant from `scene` as a new prefab.
    ///
    /// Entities are stored in pre-order (root local id `0`, then each child
    /// subtree in child insertion order), keeping components and internal
    /// hierarchy. The root's external parent is not included. Fails without
    /// changing anything when `root` is missing, `name` is invalid, or the
    /// subtree exceeds prefab limits.
    pub fn capture(scene: &Scene, root: EntityId, name: &str) -> Result<Prefab, SceneError> {
        validate_prefab_name(name)?;
        if !scene.contains(root) {
            return Err(SceneError::EntityNotFound(root));
        }
        let mut entities = Vec::new();
        capture_node(scene, root, None, &mut entities)?;
        validate_structure(&entities)?;
        Ok(Prefab {
            name: name.to_owned(),
            entities,
        })
    }

    /// The prefab name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Number of entities in the prefab (including the root).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entities.len()
    }

    /// Whether the prefab has no entities (never true for valid prefabs).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    /// All prefab entities in pre-order; vector index is the local id.
    #[must_use]
    pub fn entities(&self) -> &[PrefabEntity] {
        &self.entities
    }

    /// The root template entity (local id `0`).
    #[must_use]
    pub fn root(&self) -> &PrefabEntity {
        &self.entities[0]
    }

    /// Looks up a template entity by local id.
    #[must_use]
    pub fn entity(&self, local_id: u32) -> Option<&PrefabEntity> {
        self.entities.get(local_id as usize)
    }

    /// Instantiates the prefab at the scene root.
    pub fn instantiate(&self, scene: &mut Scene) -> Result<PrefabInstance, SceneError> {
        self.instantiate_at(scene, None, None)
    }

    /// Instantiates the prefab, optionally attaching its root under `parent`
    /// and optionally overriding the root's local `transform` component.
    ///
    /// Every validation (parent existence, override transform, capacity, id
    /// space, hierarchy depth, target-scene component/value limits) happens
    /// before any mutation, so failure is atomic. On success, entities are
    /// inserted in prefab local-id order with fresh ascending ids, and events
    /// are emitted per local entity in order:
    /// `Spawned`, then one `ComponentSet` per final component in name order,
    /// then `Reparented` when the entity has a parent (the external parent for
    /// the root, or the mapped internal parent). Instances share no mutable
    /// state.
    pub fn instantiate_at(
        &self,
        scene: &mut Scene,
        parent: Option<EntityId>,
        root_local_override: Option<Transform>,
    ) -> Result<PrefabInstance, SceneError> {
        validate_prefab_name(&self.name)?;
        validate_structure(&self.entities)?;
        if let Some(parent_id) = parent {
            if !scene.contains(parent_id) {
                return Err(SceneError::EntityNotFound(parent_id));
            }
        }
        if let Some(transform) = &root_local_override {
            transform.validate()?;
        }
        let count = self.entities.len();
        scene.check_entity_capacity(count)?;
        let (ids, next_id) = scene.preview_ids(count)?;
        let root_base_depth = match parent {
            Some(parent_id) => scene.depth_of(parent_id)?.saturating_add(1),
            None => 0,
        };
        if root_base_depth.saturating_add(height_edges(&self.entities))
            > scene.limits.max_hierarchy_depth
        {
            return Err(SceneError::HierarchyDepthExceeded {
                limit: scene.limits.max_hierarchy_depth,
            });
        }

        let mut final_components: Vec<BTreeMap<String, ComponentValue>> = Vec::with_capacity(count);
        for (index, entity) in self.entities.iter().enumerate() {
            let mut components = entity.components.clone();
            if index == 0 {
                if let Some(transform) = &root_local_override {
                    let value = transform.to_component_value()?;
                    components.insert(COMPONENT_TRANSFORM.to_owned(), value);
                }
            }
            scene.check_components_against_limits(&components)?;
            final_components.push(components);
        }

        let mut map = BTreeMap::new();
        for (index, id) in ids.iter().enumerate() {
            if let Ok(local) = u32::try_from(index) {
                map.insert(local, *id);
            }
        }
        let mut new_parents: Vec<Option<EntityId>> = Vec::with_capacity(count);
        for (index, entity) in self.entities.iter().enumerate() {
            if index == 0 {
                new_parents.push(parent);
            } else {
                let local_parent = entity.parent.ok_or_else(|| {
                    SceneError::InvalidPrefab(format!(
                        "non-root prefab entity {index} has no parent"
                    ))
                })?;
                let mapped = map.get(&local_parent).copied().ok_or_else(|| {
                    SceneError::InvalidPrefab(format!(
                        "prefab entity {index} parent {local_parent} does not exist"
                    ))
                })?;
                new_parents.push(Some(mapped));
            }
        }
        let mut children_lists: Vec<Vec<EntityId>> = vec![Vec::new(); count];
        for (index, entity) in self.entities.iter().enumerate().skip(1) {
            if let Some(local_parent) = entity.parent {
                if let Some(list) = children_lists.get_mut(local_parent as usize) {
                    list.push(ids[index]);
                }
            }
        }
        let root_id = ids[0];
        if let Some(parent_id) = parent {
            if let Some(parent_entity) = scene.entities.get_mut(&parent_id) {
                parent_entity.children.push(root_id);
            }
        }
        for index in 0..count {
            let id = ids[index];
            scene.entities.insert(
                id,
                Entity {
                    id,
                    parent: new_parents[index],
                    children: std::mem::take(&mut children_lists[index]),
                    components: std::mem::take(&mut final_components[index]),
                },
            );
        }
        scene.next_id = next_id;

        for index in 0..count {
            let id = ids[index];
            scene.push_event(crate::events::SceneEvent::Spawned { entity: id });
            let component_names: Vec<String> = scene
                .entities
                .get(&id)
                .map(|entity| entity.components.keys().cloned().collect())
                .unwrap_or_default();
            for component in component_names {
                scene.push_event(crate::events::SceneEvent::ComponentSet {
                    entity: id,
                    component,
                });
            }
            if let Some(new_parent) = new_parents[index] {
                scene.push_event(crate::events::SceneEvent::Reparented {
                    entity: id,
                    old_parent: None,
                    new_parent: Some(new_parent),
                });
            }
        }
        Ok(PrefabInstance { root: root_id, map })
    }

    /// Flattens `child` into this prefab under the existing local entity
    /// `parent_local` and returns the merged prefab.
    ///
    /// The child's entities are appended after this prefab's entities with
    /// fresh contiguous local ids `self.len()..self.len() + child.len()`;
    /// existing local ids of `self` are unchanged, so child local id `k` maps
    /// to `self.len() as u32 + k` (see [`Prefab::embed_with_map`]). The child
    /// root becomes a child of `parent_local` (after its existing children),
    /// and every child-internal parent link, sibling order and component is
    /// preserved. When `root_local_override` is `Some`, the child root's
    /// `transform` component is replaced (or inserted).
    ///
    /// Embedding is transitive: a prefab that already contains embedded
    /// children can be embedded again, so grandchildren and deeper levels work.
    /// The merged prefab keeps this prefab's name. Both names, both
    /// structures, the entity count, hierarchy depth, per-entity component
    /// limits and the override transform are validated before the result is
    /// built; failure leaves both inputs untouched.
    pub fn embed(
        &self,
        child: &Prefab,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<Prefab, SceneError> {
        let (prefab, _) = self.embed_with_map(child, parent_local, root_local_override)?;
        Ok(prefab)
    }

    /// Alias for [`Prefab::embed`].
    pub fn compose(
        &self,
        child: &Prefab,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<Prefab, SceneError> {
        self.embed(child, parent_local, root_local_override)
    }

    /// Like [`Prefab::embed`], but also returns the child local-id mapping:
    /// each key is a local id in `child` and its value is the renumbered local
    /// id in the merged prefab.
    ///
    /// Because merged local ids are contiguous and ordered like the entity
    /// vector, instantiating the merged prefab produces a [`PrefabInstance`]
    /// whose `map` contains every merged local id, and
    /// `instance.map[&merged_map[&child_local]]` is the scene entity created
    /// for that child entity.
    pub fn embed_with_map(
        &self,
        child: &Prefab,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<(Prefab, BTreeMap<u32, u32>), SceneError> {
        validate_prefab_name(&self.name)?;
        validate_prefab_name(&child.name)?;
        validate_structure(&self.entities)?;
        validate_structure(&child.entities)?;
        let parent_index = parent_local as usize;
        if parent_index >= self.entities.len() {
            return Err(SceneError::InvalidPrefab(format!(
                "embed parent local id {parent_local} does not exist"
            )));
        }
        if let Some(transform) = &root_local_override {
            transform.validate()?;
        }
        let total = self
            .entities
            .len()
            .checked_add(child.entities.len())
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
        let deepest = local_depth(&self.entities, parent_index)
            .saturating_add(1)
            .saturating_add(height_edges(&child.entities));
        if deepest > MAX_HIERARCHY_DEPTH {
            return Err(SceneError::HierarchyDepthExceeded {
                limit: MAX_HIERARCHY_DEPTH,
            });
        }
        let base = u32::try_from(self.entities.len()).map_err(|_| SceneError::LimitExceeded {
            what: "prefab entities",
            limit: MAX_ENTITIES,
        })?;
        let override_value = match &root_local_override {
            Some(transform) => Some(transform.to_component_value()?),
            None => None,
        };
        let mut entities = self.entities.clone();
        let mut child_map = BTreeMap::new();
        for (index, child_entity) in child.entities.iter().enumerate() {
            let child_local = u32::try_from(index).map_err(|_| SceneError::LimitExceeded {
                what: "prefab entities",
                limit: MAX_ENTITIES,
            })?;
            let merged_local = base
                .checked_add(child_local)
                .ok_or(SceneError::LimitExceeded {
                    what: "prefab entities",
                    limit: MAX_ENTITIES,
                })?;
            child_map.insert(child_local, merged_local);
            let parent = if index == 0 {
                Some(parent_local)
            } else {
                let local_parent = child_entity.parent.ok_or_else(|| {
                    SceneError::InvalidPrefab(format!(
                        "non-root prefab entity {index} has no parent"
                    ))
                })?;
                Some(
                    base.checked_add(local_parent)
                        .ok_or(SceneError::LimitExceeded {
                            what: "prefab entities",
                            limit: MAX_ENTITIES,
                        })?,
                )
            };
            let mut components = child_entity.components.clone();
            if index == 0 {
                if let Some(value) = &override_value {
                    components.insert(COMPONENT_TRANSFORM.to_owned(), value.clone());
                }
            }
            if components.len() > MAX_COMPONENTS_PER_ENTITY {
                return Err(SceneError::LimitExceeded {
                    what: "components",
                    limit: MAX_COMPONENTS_PER_ENTITY,
                });
            }
            entities.push(PrefabEntity { parent, components });
        }
        validate_structure(&entities)?;
        Ok((
            Prefab {
                name: self.name.clone(),
                entities,
            },
            child_map,
        ))
    }

    /// Serializes this prefab deterministically as version 1 text.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(PREFAB_HEADER);
        out.push('\n');
        self.encode_prefab_body(&mut out);
        out
    }

    /// Writes the `name` line and every `entity` block (without the
    /// `trit-prefab 1` header line).
    pub(crate) fn encode_prefab_body(&self, out: &mut String) {
        out.push_str("name ");
        encode_escaped_string(&self.name, out);
        out.push('\n');
        for (local_id, entity) in self.entities.iter().enumerate() {
            let _ = writeln!(out, "entity {local_id}");
            match entity.parent {
                Some(parent) => {
                    let _ = writeln!(out, "parent {parent}");
                }
                None => out.push_str("parent none\n"),
            }
            for (name, value) in &entity.components {
                out.push_str("component ");
                out.push_str(name);
                out.push(' ');
                encode_value(value, out);
                out.push('\n');
            }
            out.push_str("end\n");
        }
    }

    /// Like [`Prefab::to_text`], but rejects a document above [`MAX_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, SceneError> {
        let text = self.to_text();
        if text.len() > MAX_TEXT_BYTES {
            return Err(SceneError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a prefab from version 1 text, validating every limit before
    /// constructing the result.
    pub fn from_text(text: &str) -> Result<Prefab, SceneError> {
        let lines = document_lines(text)?;
        if lines.first().copied() != Some(PREFAB_HEADER) {
            return Err(SceneError::Parse {
                line: 1,
                message: format!("expected header {PREFAB_HEADER:?}"),
            });
        }
        let (name, entities, _) = parse_prefab_body(&lines, 1, false)?;
        Ok(Prefab { name, entities })
    }
}

/// Parses a prefab body (`name` line followed by entity blocks) starting at
/// `lines[start]`.
///
/// When `terminated_by_end` is `true`, the body ends at a top-level `end` line
/// (which is consumed), as used by prefab library entries; otherwise it runs
/// to the end of `lines`. Returns the name, entities and the index of the
/// first line after the body.
pub(crate) fn parse_prefab_body(
    lines: &[&str],
    start: usize,
    terminated_by_end: bool,
) -> Result<(String, Vec<PrefabEntity>, usize), SceneError> {
    let name_line_no = start + 1;
    let Some(name_line) = lines.get(start).copied() else {
        return Err(SceneError::Parse {
            line: name_line_no,
            message: "missing name line".to_owned(),
        });
    };
    let name_text = name_line
        .strip_prefix("name ")
        .ok_or_else(|| SceneError::Parse {
            line: name_line_no,
            message: "expected `name \"...\"`".to_owned(),
        })?;
    let name = parse_quoted_string_full(name_text, name_line_no)?;
    validate_prefab_name(&name)?;

    let mut entities: Vec<PrefabEntity> = Vec::new();
    let mut index = start + 1;
    loop {
        if index >= lines.len() {
            if terminated_by_end {
                return Err(SceneError::Parse {
                    line: lines.len() + 1,
                    message: "unterminated prefab block (missing end)".to_owned(),
                });
            }
            break;
        }
        if terminated_by_end && lines[index] == "end" {
            index += 1;
            break;
        }
        let line_no = index + 1;
        let line = lines[index];
        let id_token = line
            .strip_prefix("entity ")
            .ok_or_else(|| SceneError::Parse {
                line: line_no,
                message: format!("unknown field {line:?}"),
            })?;
        if id_token.contains(' ') {
            return Err(SceneError::Parse {
                line: line_no,
                message: "unexpected fields after entity id".to_owned(),
            });
        }
        let local = parse_canonical_u64_token(id_token, line_no, "local entity id")?;
        let expected = entities.len() as u64;
        if local != expected {
            return Err(SceneError::Parse {
                    line: line_no,
                    message: format!(
                        "entity local id {local} is out of order or non-contiguous; expected {expected}"
                    ),
                });
        }
        if entities.len() >= MAX_ENTITIES {
            return Err(SceneError::Parse {
                line: line_no,
                message: format!("entity count exceeds the limit of {MAX_ENTITIES}"),
            });
        }
        index += 1;

        if index >= lines.len() {
            return Err(SceneError::Parse {
                line: line_no,
                message: "missing parent line".to_owned(),
            });
        }
        let parent_line = lines[index];
        let parent_line_no = index + 1;
        let parent = if parent_line == "parent none" {
            None
        } else if let Some(token) = parent_line.strip_prefix("parent ") {
            if token.contains(' ') {
                return Err(SceneError::Parse {
                    line: parent_line_no,
                    message: "unexpected fields after parent id".to_owned(),
                });
            }
            let raw = parse_canonical_u64_token(token, parent_line_no, "prefab parent id")?;
            let raw = u32::try_from(raw).map_err(|_| SceneError::Parse {
                line: parent_line_no,
                message: format!("prefab parent id {raw} is outside u32 range"),
            })?;
            Some(raw)
        } else {
            return Err(SceneError::Parse {
                line: parent_line_no,
                message: format!("expected `parent none` or `parent <id>`, found {parent_line:?}"),
            });
        };
        if expected == 0 {
            if parent.is_some() {
                return Err(SceneError::Parse {
                    line: parent_line_no,
                    message: "prefab root must have parent none".to_owned(),
                });
            }
        } else {
            let Some(local_parent) = parent else {
                return Err(SceneError::Parse {
                    line: parent_line_no,
                    message: "non-root prefab entity must have a parent".to_owned(),
                });
            };
            if u64::from(local_parent) >= expected {
                return Err(SceneError::Parse {
                    line: parent_line_no,
                    message: format!(
                        "prefab parent {local_parent} must be smaller than local id {expected}"
                    ),
                });
            }
        }
        index += 1;

        let mut components = BTreeMap::new();
        loop {
            if index >= lines.len() {
                return Err(SceneError::Parse {
                    line: line_no,
                    message: "unterminated prefab entity block (missing end)".to_owned(),
                });
            }
            let block_line = lines[index];
            let block_line_no = index + 1;
            if block_line == "end" {
                index += 1;
                break;
            }
            let Some(rest) = block_line.strip_prefix("component ") else {
                return Err(SceneError::Parse {
                    line: block_line_no,
                    message: format!("unknown field {block_line:?} in prefab entity block"),
                });
            };
            let Some((component_name, value_text)) = rest.split_once(' ') else {
                return Err(SceneError::Parse {
                    line: block_line_no,
                    message: "component line needs a name and a value".to_owned(),
                });
            };
            validate_component_name(component_name).map_err(|_| SceneError::Parse {
                line: block_line_no,
                message: format!("invalid component name {component_name:?}"),
            })?;
            if components.contains_key(component_name) {
                return Err(SceneError::Parse {
                    line: block_line_no,
                    message: format!("duplicate component {component_name:?}"),
                });
            }
            if components.len() >= MAX_COMPONENTS_PER_ENTITY {
                return Err(SceneError::Parse {
                    line: block_line_no,
                    message: format!(
                        "component count exceeds the limit of {MAX_COMPONENTS_PER_ENTITY}"
                    ),
                });
            }
            if value_text.is_empty() {
                return Err(SceneError::Parse {
                    line: block_line_no,
                    message: "missing component value".to_owned(),
                });
            }
            let value = parse_value_full(value_text, block_line_no)?;
            components.insert(component_name.to_owned(), value);
            index += 1;
        }
        entities.push(PrefabEntity { parent, components });
    }

    validate_structure(&entities)?;
    Ok((name, entities, index))
}

fn capture_node(
    scene: &Scene,
    id: EntityId,
    parent_local: Option<u32>,
    out: &mut Vec<PrefabEntity>,
) -> Result<(), SceneError> {
    let entity = scene.entity(id).ok_or(SceneError::EntityNotFound(id))?;
    if out.len() >= MAX_ENTITIES {
        return Err(SceneError::LimitExceeded {
            what: "prefab entities",
            limit: MAX_ENTITIES,
        });
    }
    let local = u32::try_from(out.len()).map_err(|_| SceneError::LimitExceeded {
        what: "prefab entities",
        limit: MAX_ENTITIES,
    })?;
    out.push(PrefabEntity {
        parent: parent_local,
        components: entity.components.clone(),
    });
    for &child in &entity.children {
        capture_node(scene, child, Some(local), out)?;
    }
    Ok(())
}
