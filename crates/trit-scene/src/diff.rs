//! Deterministic scene diffs and atomic patches.
//!
//! [`diff_scenes`] (also [`Scene::diff`]) compares two scenes and records the
//! operations needed to turn the old scene into the new one. A [`SceneDiff`]
//! stores the canonical `trit-scene 1` text of the base scene (so a patch can
//! be rejected when applied to any other scene) plus a deterministic list of
//! [`SceneOp`] values:
//!
//! 1. `Despawn` for every old entity missing from the new scene (ascending id).
//! 2. `Spawn` for every new entity missing from the old scene (ascending id).
//! 3. For every entity of the new scene (ascending id): `AddComponent` for new
//!    component names, `ModifyComponent` for changed values, then
//!    `RemoveComponent` for removed names (each in ascending name order).
//! 4. `Reparent` for every entity of the new scene whose parent changed
//!    (ascending id; new entities count as having no old parent).
//! 5. `SetChildren` for every entity of the new scene whose child order after
//!    the previous steps differs from the target (ascending id).
//! 6. `SetNextId` when `next_id` changed.
//!
//! Applying the patch to a clone of the old scene reproduces the new scene's
//! canonical text byte for byte, including `next_id`, child order and every
//! component value. An empty diff means the two scenes already have identical
//! canonical text (their event queues are not part of the comparison).
//!
//! [`apply_patch`] (also [`Scene::apply_patch`]) is atomic: it first verifies
//! that the target scene's canonical text equals the diff's base text (else
//! [`SceneError::DiffConflict`]), applies every operation to a private working
//! copy, validates the resulting state against the target scene's limits
//! (entity count, components per entity, hierarchy depth, tree consistency
//! and `next_id > largest id`), and only then commits. Any failure leaves the
//! scene completely unchanged. A successful patch emits no [`crate::SceneEvent`]s
//! and leaves any events already queued on the scene untouched; the queue is
//! not part of the canonical scene state.
//!
//! The canonical text format is `trit-scene-diff 1`:
//!
//! ```text
//! trit-scene-diff 1
//! base
//! <canonical trit-scene 1 text of the base scene>
//! end_base
//! despawn <id>
//! spawn <id>
//! add_component <entity> <name> <value>
//! modify_component <entity> <name> <value>
//! remove_component <entity> <name>
//! reparent <entity> none|<parent>
//! set_children <entity>[ <child> ...]
//! next_id <u64>
//! ```
//!
//! Parsing is strict: the header, the `base` block (which must parse as a
//! canonical scene), every operation line in canonical token spelling, value
//! and name rules, the text size limit and the absence of trailing data are
//! checked, and the parsed operations are dry-run against the base scene
//! before a diff is returned.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::codec::{document_lines, encode_value, parse_canonical_u64_token, parse_value_full};
use crate::id::EntityId;
use crate::limits::MAX_TEXT_BYTES;
use crate::scene::{Entity, Scene, SceneError};
use crate::value::{validate_component_name, ComponentValue};

/// Version number in the scene-diff text header.
pub const SCENE_DIFF_FORMAT_VERSION: u32 = 1;
/// Exact scene-diff header line.
pub const SCENE_DIFF_HEADER: &str = "trit-scene-diff 1";

/// One state-changing operation recorded by a [`SceneDiff`].
///
/// Operations are applied in order by [`apply_patch`]; their exact semantics
/// are documented on each variant and summarized in the module docs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneOp {
    /// Creates an empty entity with the given identifier (no components, no
    /// parent, no children). The identifier must be non-zero and not exist.
    Spawn {
        /// Identifier of the new entity.
        entity: EntityId,
    },
    /// Removes an existing entity: it is taken out of its parent's child list
    /// and its remaining children become roots (`parent = None`).
    Despawn {
        /// Identifier of the removed entity.
        entity: EntityId,
    },
    /// Adds a component that the entity did not have.
    AddComponent {
        /// Owning entity.
        entity: EntityId,
        /// Component name.
        name: String,
        /// Component value.
        value: ComponentValue,
    },
    /// Replaces the value of a component the entity already had.
    ModifyComponent {
        /// Owning entity.
        entity: EntityId,
        /// Component name.
        name: String,
        /// New component value.
        value: ComponentValue,
    },
    /// Removes a component the entity had.
    RemoveComponent {
        /// Owning entity.
        entity: EntityId,
        /// Component name.
        name: String,
    },
    /// Sets the parent of an existing entity. The entity is removed from its
    /// previous parent's child list and appended to the new parent's child
    /// list (if any). Setting the current parent again is a no-op.
    Reparent {
        /// Moved entity.
        entity: EntityId,
        /// New parent, or `None` to make the entity a root.
        parent: Option<EntityId>,
    },
    /// Reorders the direct children of an existing entity. `children` must be
    /// a permutation of the entity's current children.
    SetChildren {
        /// Parent whose child list is reordered.
        entity: EntityId,
        /// New child order.
        children: Vec<EntityId>,
    },
    /// Sets the scene's next fresh identifier.
    SetNextId {
        /// New `next_id`; must be non-zero and greater than every live id.
        next_id: u64,
    },
}

impl SceneOp {
    /// A short operation name matching the text format (`spawn`, `despawn`,
    /// `add_component`, ...).
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Spawn { .. } => "spawn",
            Self::Despawn { .. } => "despawn",
            Self::AddComponent { .. } => "add_component",
            Self::ModifyComponent { .. } => "modify_component",
            Self::RemoveComponent { .. } => "remove_component",
            Self::Reparent { .. } => "reparent",
            Self::SetChildren { .. } => "set_children",
            Self::SetNextId { .. } => "next_id",
        }
    }
}

/// Counts of the operations in a [`SceneDiff`], produced by
/// [`SceneDiff::summary`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneDiffSummary {
    /// Number of `Spawn` operations.
    pub spawned: usize,
    /// Number of `Despawn` operations.
    pub despawned: usize,
    /// Number of `AddComponent` operations.
    pub components_added: usize,
    /// Number of `ModifyComponent` operations.
    pub components_modified: usize,
    /// Number of `RemoveComponent` operations.
    pub components_removed: usize,
    /// Number of `Reparent` operations.
    pub reparented: usize,
    /// Number of `SetChildren` operations.
    pub reordered: usize,
    /// Whether a `SetNextId` operation is present.
    pub next_id_changed: bool,
}

impl SceneDiffSummary {
    /// Total number of operations.
    #[must_use]
    pub fn total_ops(&self) -> usize {
        self.spawned
            + self.despawned
            + self.components_added
            + self.components_modified
            + self.components_removed
            + self.reparented
            + self.reordered
            + usize::from(self.next_id_changed)
    }

    /// Whether no operation is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total_ops() == 0
    }
}

/// A deterministic patch turning one scene into another.
///
/// See the module documentation for what is recorded, how it is applied and
/// the text format. Use [`diff_scenes`] to compute one and [`apply_patch`] to
/// apply it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneDiff {
    base_text: String,
    ops: Vec<SceneOp>,
}

impl SceneDiff {
    /// The canonical `trit-scene 1` text of the base scene this diff was
    /// computed from.
    #[must_use]
    pub fn base_text(&self) -> &str {
        &self.base_text
    }

    /// The operations in application order.
    #[must_use]
    pub fn ops(&self) -> &[SceneOp] {
        &self.ops
    }

    /// Number of recorded operations.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Whether no operation is recorded. An empty diff applies as a no-op to
    /// any scene whose canonical text equals [`SceneDiff::base_text`].
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Counts of each operation kind.
    #[must_use]
    pub fn summary(&self) -> SceneDiffSummary {
        let mut summary = SceneDiffSummary::default();
        for op in &self.ops {
            match op {
                SceneOp::Spawn { .. } => summary.spawned += 1,
                SceneOp::Despawn { .. } => summary.despawned += 1,
                SceneOp::AddComponent { .. } => summary.components_added += 1,
                SceneOp::ModifyComponent { .. } => summary.components_modified += 1,
                SceneOp::RemoveComponent { .. } => summary.components_removed += 1,
                SceneOp::Reparent { .. } => summary.reparented += 1,
                SceneOp::SetChildren { .. } => summary.reordered += 1,
                SceneOp::SetNextId { .. } => summary.next_id_changed = true,
            }
        }
        summary
    }

    /// Serializes this diff deterministically as `trit-scene-diff 1` text.
    ///
    /// The base scene is embedded verbatim in a `base` ... `end_base` block.
    /// This method cannot fail; use [`SceneDiff::try_to_text`] to enforce
    /// [`MAX_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(SCENE_DIFF_HEADER);
        out.push('\n');
        out.push_str("base\n");
        out.push_str(&self.base_text);
        out.push_str("end_base\n");
        for op in &self.ops {
            write_op(op, &mut out);
        }
        out
    }

    /// Like [`SceneDiff::to_text`], but rejects a document above
    /// [`MAX_TEXT_BYTES`].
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

    /// Parses a diff from `trit-scene-diff 1` text and verifies that it
    /// applies cleanly to its embedded base scene.
    ///
    /// Parsing is strict: header, `base` block (a canonical scene), operation
    /// syntax, canonical integers, component names, values, the text limit and
    /// trailing data are all checked; the parsed operations are then dry-run
    /// against the parsed base scene, and any failure is reported as a parse
    /// error before a diff is returned.
    pub fn from_text(text: &str) -> Result<SceneDiff, SceneError> {
        let lines = document_lines(text)?;
        if lines.first().copied() != Some(SCENE_DIFF_HEADER) {
            return Err(parse_error(
                1,
                format!("expected header {SCENE_DIFF_HEADER:?}"),
            ));
        }
        if lines.get(1).copied() != Some("base") {
            return Err(parse_error(2, "expected `base` block"));
        }
        let mut end_base = None;
        for (offset, line) in lines.iter().enumerate().skip(2) {
            if *line == "end_base" {
                end_base = Some(offset);
                break;
            }
        }
        let Some(end_offset) = end_base else {
            return Err(parse_error(
                lines.len() + 1,
                "unterminated base block (missing end_base)",
            ));
        };
        let base_lines = &lines[2..end_offset];
        let base_text = if base_lines.is_empty() {
            String::new()
        } else {
            let mut text = base_lines.join("\n");
            text.push('\n');
            text
        };
        let base_scene = Scene::from_text(&base_text).map_err(|error| match error {
            SceneError::Parse { message, .. } => {
                parse_error(3, format!("invalid base scene: {message}"))
            }
            other => other,
        })?;
        if base_scene.to_text() != base_text {
            return Err(parse_error(
                3,
                "base scene must be written in canonical form",
            ));
        }

        let mut ops = Vec::new();
        for (offset, line) in lines.iter().enumerate().skip(end_offset + 1) {
            ops.push(parse_op(line, offset + 1)?);
        }
        let diff = SceneDiff { base_text, ops };
        let mut check = base_scene;
        apply_patch(&mut check, &diff).map_err(|error| {
            parse_error(
                0,
                format!("patch does not apply to its base scene: {error}"),
            )
        })?;
        Ok(diff)
    }
}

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

fn invalid(message: impl Into<String>) -> SceneError {
    SceneError::InvalidDiff(message.into())
}

fn parse_error(line: usize, message: impl Into<String>) -> SceneError {
    SceneError::Parse {
        line,
        message: message.into(),
    }
}

fn apply_op(scene: &mut Scene, op: &SceneOp) -> Result<(), SceneError> {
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

fn validate_state(scene: &Scene) -> Result<(), SceneError> {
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

fn write_op(op: &SceneOp, out: &mut String) {
    match op {
        SceneOp::Spawn { entity } => {
            let _ = writeln!(out, "spawn {entity}");
        }
        SceneOp::Despawn { entity } => {
            let _ = writeln!(out, "despawn {entity}");
        }
        SceneOp::AddComponent {
            entity,
            name,
            value,
        } => {
            let _ = write!(out, "add_component {entity} {name} ");
            encode_value(value, out);
            out.push('\n');
        }
        SceneOp::ModifyComponent {
            entity,
            name,
            value,
        } => {
            let _ = write!(out, "modify_component {entity} {name} ");
            encode_value(value, out);
            out.push('\n');
        }
        SceneOp::RemoveComponent { entity, name } => {
            let _ = writeln!(out, "remove_component {entity} {name}");
        }
        SceneOp::Reparent { entity, parent } => match parent {
            Some(parent) => {
                let _ = writeln!(out, "reparent {entity} {parent}");
            }
            None => {
                let _ = writeln!(out, "reparent {entity} none");
            }
        },
        SceneOp::SetChildren { entity, children } => {
            let _ = write!(out, "set_children {entity}");
            for child in children {
                let _ = write!(out, " {child}");
            }
            out.push('\n');
        }
        SceneOp::SetNextId { next_id } => {
            let _ = writeln!(out, "next_id {next_id}");
        }
    }
}

fn parse_entity_token(token: &str, line: usize, what: &str) -> Result<EntityId, SceneError> {
    let raw = parse_canonical_u64_token(token, line, what)?;
    EntityId::new(raw).ok_or_else(|| parse_error(line, format!("{what} must be non-zero")))
}

fn check_component_name(name: &str, line: usize) -> Result<(), SceneError> {
    validate_component_name(name)
        .map_err(|_| parse_error(line, format!("invalid component name {name:?}")))
}

fn parse_op(line_text: &str, line: usize) -> Result<SceneOp, SceneError> {
    if let Some(rest) = line_text.strip_prefix("spawn ") {
        if rest.contains(' ') {
            return Err(parse_error(line, "unexpected fields after entity id"));
        }
        let entity = parse_entity_token(rest, line, "spawn entity")?;
        return Ok(SceneOp::Spawn { entity });
    }
    if let Some(rest) = line_text.strip_prefix("despawn ") {
        if rest.contains(' ') {
            return Err(parse_error(line, "unexpected fields after entity id"));
        }
        let entity = parse_entity_token(rest, line, "despawn entity")?;
        return Ok(SceneOp::Despawn { entity });
    }
    if let Some(rest) = line_text.strip_prefix("add_component ") {
        return parse_component_set(rest, line, false);
    }
    if let Some(rest) = line_text.strip_prefix("modify_component ") {
        return parse_component_set(rest, line, true);
    }
    if let Some(rest) = line_text.strip_prefix("remove_component ") {
        let Some((entity_token, name)) = rest.split_once(' ') else {
            return Err(parse_error(
                line,
                "remove_component needs an entity id and a component name",
            ));
        };
        let entity = parse_entity_token(entity_token, line, "component entity")?;
        if name.contains(' ') {
            return Err(parse_error(line, "unexpected fields after component name"));
        }
        check_component_name(name, line)?;
        return Ok(SceneOp::RemoveComponent {
            entity,
            name: name.to_owned(),
        });
    }
    if let Some(rest) = line_text.strip_prefix("reparent ") {
        let Some((entity_token, parent_token)) = rest.split_once(' ') else {
            return Err(parse_error(
                line,
                "reparent needs an entity id and `none` or a parent id",
            ));
        };
        let entity = parse_entity_token(entity_token, line, "reparent entity")?;
        if parent_token.contains(' ') {
            return Err(parse_error(line, "unexpected fields after parent"));
        }
        let parent = if parent_token == "none" {
            None
        } else {
            Some(parse_entity_token(parent_token, line, "reparent parent")?)
        };
        return Ok(SceneOp::Reparent { entity, parent });
    }
    if let Some(rest) = line_text.strip_prefix("set_children ") {
        return parse_set_children(rest, line);
    }
    if let Some(rest) = line_text.strip_prefix("next_id ") {
        if rest.contains(' ') {
            return Err(parse_error(line, "unexpected fields after next_id"));
        }
        let next_id = parse_canonical_u64_token(rest, line, "next_id")?;
        if next_id == 0 {
            return Err(parse_error(line, "next_id must be non-zero"));
        }
        return Ok(SceneOp::SetNextId { next_id });
    }
    Err(parse_error(
        line,
        format!("unknown diff operation {line_text:?}"),
    ))
}

fn parse_component_set(rest: &str, line: usize, modify: bool) -> Result<SceneOp, SceneError> {
    let Some((entity_token, rest)) = rest.split_once(' ') else {
        return Err(parse_error(
            line,
            "component operation needs an entity id, a component name and a value",
        ));
    };
    let entity = parse_entity_token(entity_token, line, "component entity")?;
    let Some((name, value_text)) = rest.split_once(' ') else {
        return Err(parse_error(line, "component line needs a name and a value"));
    };
    check_component_name(name, line)?;
    if value_text.is_empty() {
        return Err(parse_error(line, "missing component value"));
    }
    let value = parse_value_full(value_text, line)?;
    if modify {
        Ok(SceneOp::ModifyComponent {
            entity,
            name: name.to_owned(),
            value,
        })
    } else {
        Ok(SceneOp::AddComponent {
            entity,
            name: name.to_owned(),
            value,
        })
    }
}

fn parse_set_children(rest: &str, line: usize) -> Result<SceneOp, SceneError> {
    let (entity_token, children_text) = match rest.split_once(' ') {
        Some((entity_token, children_text)) => (entity_token, Some(children_text)),
        None => (rest, None),
    };
    let entity = parse_entity_token(entity_token, line, "set_children entity")?;
    let mut children = Vec::new();
    if let Some(children_text) = children_text {
        if children_text.is_empty() {
            return Err(parse_error(
                line,
                "trailing space after set_children entity id",
            ));
        }
        for token in children_text.split(' ') {
            if token.is_empty() {
                return Err(parse_error(line, "empty child id (repeated space?)"));
            }
            let child = parse_entity_token(token, line, "child id")?;
            if children.contains(&child) {
                return Err(parse_error(line, format!("duplicate child id {child}")));
            }
            children.push(child);
        }
    }
    Ok(SceneOp::SetChildren { entity, children })
}
