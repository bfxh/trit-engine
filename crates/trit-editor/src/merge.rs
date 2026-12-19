//! Three-way scene merge and structural scene diff.
//!
//! [`merge_scenes`] compares a common `base` scene with two derived scenes
//! (`ours` and `theirs`) entity by entity, component by component and parent by
//! parent, using only the public [`trit_scene::Scene`] API. It never mutates its
//! inputs.
//!
//! # Merge rules
//!
//! Every entity id that appears in any of the three scenes is decided
//! independently, in ascending id order; field decisions are three-way:
//!
//! - **Components** (per component name): if ours and theirs hold the same
//!   value (including both absent) that value wins; otherwise if one side
//!   equals base the other side's value wins; otherwise the two sides changed
//!   the same component differently and it is a
//!   [`MergeConflictKind::Component`] conflict.
//! - **Parent** (per entity present in all three scenes): the same three-way
//!   rule on `Option<EntityId>`; a disagreement is a
//!   [`MergeConflictKind::Parent`] conflict.
//! - **Presence** (per entity id):
//!   - present in all three: parent and components are merged as above;
//!   - present in base, absent on both sides: deleted;
//!   - present in base, absent on one side, present and unchanged on the other:
//!     deleted (the deletion wins);
//!   - present in base, absent on one side, present and modified (parent or
//!     components differ from base) on the other: a
//!     [`MergeConflictKind::EntityPresence`] conflict;
//!   - absent in base, present on one side only: added;
//!   - absent in base, present on both sides with identical parent and
//!     components: added once;
//!   - absent in base, present on both sides with different parent or
//!     components (an id collision): a [`MergeConflictKind::EntityPresence`]
//!     conflict;
//!   - absent in base and on both sides: nothing.
//!
//! `applied_from_ours` and `applied_from_theirs` count the field decisions
//! (components, parent links, entity presences) that came from each side: a
//! change only one side made, a change both sides made identically (counted
//! for both), or a conflict resolved toward that side. Adding or deleting an
//! entity counts once for its presence; the components and parent of an added
//! entity are not counted separately.
//!
//! # Conflict resolution
//!
//! - [`MergePreference::Ours`] takes the ours value for every conflict.
//! - [`MergePreference::Theirs`] takes the theirs value for every conflict.
//! - [`MergePreference::Unresolved`] still returns a merged scene (built as if
//!   every conflict were resolved with [`MergePreference::Ours`], so
//!   conflicted fields keep the ours value) together with the full conflict
//!   list. The command line `merge` subcommand refuses to write a file when
//!   conflicts remain unresolved.
//!
//! After the field decisions the hierarchy is repaired deterministically so the
//! merged scene is always valid:
//!
//! - an entity whose resolved parent is not present in the merged scene
//!   becomes a root (this can only happen when a conflict resolution keeps a
//!   descendant alive while its parent is deleted);
//! - parent cycles that arise from combining both sides' reparentings are
//!   broken by detaching the largest entity id in the cycle, reported as a
//!   [`MergeConflictKind::ParentCycle`] conflict;
//! - children lists are rebuilt from the resolved parents: children already
//!   present in ours keep ours' relative order, children added by theirs follow
//!   in theirs' relative order, and any remaining children follow in ascending
//!   id order. Child order alone never conflicts.
//!
//! The merged `next_id` is `max(base, ours, theirs, largest merged id + 1)`.
//! The merged scene is rebuilt from canonical scene text with
//! [`Scene::from_text_with_limits`] using default limits widened just enough to
//! fit the merged content; its event queue starts empty (no events are
//! replayed). Conflicts are ordered by entity id, then presence, parent,
//! parent-cycle and component conflicts, components by ascending name.
//!
//! # Patch unification
//!
//! The structural [`SceneDiff`] counts and [`merge_scenes`] above are kept for
//! compatibility. The `trit-scene` patch model ([`trit_scene::diff_scenes`] /
//! [`trit_scene::apply_patch`], text format `trit-scene-diff 1`) is exposed as
//! [`ScenePatch`]:
//!
//! - [`scene_patch`] returns the `trit-scene` patch turning one scene into
//!   another; [`apply_scene_patch`] applies it atomically.
//! - [`merge_scenes_via_patch`] runs the same three-way merge as
//!   [`merge_scenes`] and additionally derives the patch from `ours` to the
//!   merged scene with [`trit_scene::diff_scenes`], verifying that
//!   [`trit_scene::apply_patch`] reproduces the merged scene from `ours`. The
//!   CLI `merge --patch-out` writes exactly that patch, and the CLI
//!   `diff --patch-out` writes the [`scene_patch`] of the two diffed scenes.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;

use trit_scene::{
    apply_patch, diff_scenes as diff_scene_patch, ComponentValue, EntityId, Scene, SceneError,
    SceneLimits, SCENE_HEADER,
};

/// A `trit-scene` patch (`trit-scene-diff 1`) produced by [`scene_patch`].
pub type ScenePatch = trit_scene::SceneDiff;

/// How [`merge_scenes`] resolves field conflicts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MergePreference {
    /// Report conflicts and keep the ours value in the returned scene.
    #[default]
    Unresolved,
    /// Resolve every conflict with the ours value.
    Ours,
    /// Resolve every conflict with the theirs value.
    Theirs,
}

/// The kind of one merge conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeConflictKind {
    /// An entity was deleted on one side and modified on the other, or both
    /// sides added the same id with different parent or components.
    EntityPresence {
        /// Entity whose presence conflicts.
        entity: EntityId,
        /// Whether the entity exists in base (`false` for an id collision).
        base_exists: bool,
        /// Whether the entity exists in ours.
        ours_exists: bool,
        /// Whether the entity exists in theirs.
        theirs_exists: bool,
    },
    /// Both sides changed an entity's parent differently.
    Parent {
        /// Entity whose parent conflicts.
        entity: EntityId,
        /// Parent in base.
        base: Option<EntityId>,
        /// Parent in ours.
        ours: Option<EntityId>,
        /// Parent in theirs.
        theirs: Option<EntityId>,
    },
    /// Combining both sides' reparentings produced a cycle; `entity` (the
    /// largest id in the cycle) was detached to a root.
    ParentCycle {
        /// Entity detached to break the cycle.
        entity: EntityId,
        /// Every entity of the cycle in ascending id order.
        cycle: Vec<EntityId>,
    },
    /// Both sides changed the same component differently (including one side
    /// removing it and the other changing or keeping it modified).
    Component {
        /// Entity owning the component.
        entity: EntityId,
        /// Component name.
        component: String,
        /// Value in base (`None` when absent).
        base: Option<ComponentValue>,
        /// Value in ours (`None` when absent).
        ours: Option<ComponentValue>,
        /// Value in theirs (`None` when absent).
        theirs: Option<ComponentValue>,
    },
}

impl MergeConflictKind {
    /// Order of conflict kinds for one entity: presence, parent, cycle, component.
    fn rank(&self) -> u8 {
        match self {
            Self::EntityPresence { .. } => 0,
            Self::Parent { .. } => 1,
            Self::ParentCycle { .. } => 2,
            Self::Component { .. } => 3,
        }
    }

    /// Component name used as the final ordering key (empty for other kinds).
    fn component_name(&self) -> &str {
        match self {
            Self::Component { component, .. } => component.as_str(),
            _ => "",
        }
    }
}

/// One conflicting field reported by [`merge_scenes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeConflict {
    /// Entity the conflict belongs to.
    pub entity: EntityId,
    /// What conflicted and the three values involved.
    pub kind: MergeConflictKind,
}

/// Result of a three-way merge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneMergeResult {
    /// The merged scene (always a valid [`Scene`]).
    pub scene: Scene,
    /// Every conflict detected, ordered by entity id, kind and component name.
    pub conflicts: Vec<MergeConflict>,
    /// Number of field decisions taken from ours (including identical changes
    /// and conflicts resolved toward ours).
    pub applied_from_ours: usize,
    /// Number of field decisions taken from theirs (including identical changes
    /// and conflicts resolved toward theirs).
    pub applied_from_theirs: usize,
}

/// Why a merge could not produce a scene.
#[derive(Debug)]
pub enum MergeError {
    /// The merged scene could not be rebuilt as a valid scene (for example the
    /// merged text exceeds the text-size limit).
    Scene(SceneError),
    /// The merged scene would need a `next_id` above `u64::MAX`.
    NextIdOverflow,
}

impl fmt::Display for MergeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scene(error) => write!(f, "merged scene: {error}"),
            Self::NextIdOverflow => write!(f, "merged scene needs a next_id above u64::MAX"),
        }
    }
}

impl std::error::Error for MergeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Scene(error) => Some(error),
            Self::NextIdOverflow => None,
        }
    }
}

impl From<SceneError> for MergeError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

/// Result of [`merge_scenes_via_patch`]: the merge plus the patch from `ours`
/// to the merged scene.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneMergePatchResult {
    /// The three-way merge result (same fields as [`merge_scenes`]).
    pub merge: SceneMergeResult,
    /// The `trit-scene` patch turning `ours` into `merge.scene`.
    ///
    /// Applying it to `ours` with [`apply_scene_patch`] reproduces the merged
    /// scene's canonical text exactly, even when conflicts were resolved.
    pub patch: ScenePatch,
}

/// Three-way merge via the `trit-scene` patch model.
///
/// Runs [`merge_scenes`] with the same rules, conflicts and counting as
/// documented for [`merge_scenes`], then computes
/// `patch = trit_scene::diff_scenes(ours, &merge.scene)` and verifies that
/// applying it to a clone of `ours` with [`trit_scene::apply_patch`] reproduces
/// the merged scene's canonical text. The returned [`SceneMergePatchResult`]
/// carries both the merge result and that patch.
pub fn merge_scenes_via_patch(
    base: &Scene,
    ours: &Scene,
    theirs: &Scene,
    preference: MergePreference,
) -> Result<SceneMergePatchResult, MergeError> {
    let merge = merge_scenes(base, ours, theirs, preference)?;
    let patch = scene_patch(ours, &merge.scene);
    let mut check = ours.clone();
    apply_patch(&mut check, &patch).map_err(MergeError::Scene)?;
    if check.to_text() != merge.scene.to_text() {
        return Err(MergeError::Scene(SceneError::DiffConflict));
    }
    Ok(SceneMergePatchResult { merge, patch })
}

/// Computes the `trit-scene` patch (`trit-scene-diff 1`) turning `old` into `new`.
///
/// Equivalent to [`trit_scene::diff_scenes`]; applying the result to `old` with
/// [`apply_scene_patch`] reproduces `new`'s canonical text byte for byte. The
/// editor's backward-compatible structural counts remain available as
/// [`diff_scenes`].
#[must_use]
pub fn scene_patch(old: &Scene, new: &Scene) -> ScenePatch {
    diff_scene_patch(old, new)
}

/// Applies a `trit-scene` patch atomically; equivalent to
/// [`trit_scene::apply_patch`].
///
/// Fails without changing `scene` when its canonical text differs from the
/// patch's base ([`SceneError::DiffConflict`]), when an operation is invalid
/// ([`SceneError::InvalidDiff`]) or when a limit would be exceeded. Events
/// already queued on the scene are preserved.
pub fn apply_scene_patch(scene: &mut Scene, patch: &ScenePatch) -> Result<(), SceneError> {
    apply_patch(scene, patch)
}

/// The merged content of one entity: parent and components.
#[derive(Clone, Debug, PartialEq, Eq)]
struct EntityState {
    parent: Option<EntityId>,
    components: BTreeMap<String, ComponentValue>,
}

impl EntityState {
    fn from_scene(scene: &Scene, id: EntityId) -> Option<Self> {
        scene.entity(id).map(|entity| Self {
            parent: entity.parent(),
            components: entity.components().clone(),
        })
    }
}

/// Outcome of one three-way field decision.
struct FieldMerge<T> {
    value: Option<T>,
    ours_counted: bool,
    theirs_counted: bool,
    conflict: bool,
}

/// Three-way decision for one optional field value.
///
/// All three inputs are `Option<&T>` where `None` means "absent". Identical
/// values on both sides win; otherwise the side that differs from base wins;
/// when both sides changed differently the preference resolves it and the
/// decision is marked as a conflict. Unresolved keeps ours.
fn merge_field<T: Clone + PartialEq>(
    base: Option<&T>,
    ours: Option<&T>,
    theirs: Option<&T>,
    preference: MergePreference,
) -> FieldMerge<T> {
    if ours == theirs {
        let changed = ours != base;
        FieldMerge {
            value: ours.cloned(),
            ours_counted: changed,
            theirs_counted: changed,
            conflict: false,
        }
    } else if ours == base {
        FieldMerge {
            value: theirs.cloned(),
            ours_counted: false,
            theirs_counted: true,
            conflict: false,
        }
    } else if theirs == base {
        FieldMerge {
            value: ours.cloned(),
            ours_counted: true,
            theirs_counted: false,
            conflict: false,
        }
    } else {
        match preference {
            MergePreference::Theirs => FieldMerge {
                value: theirs.cloned(),
                ours_counted: false,
                theirs_counted: true,
                conflict: true,
            },
            MergePreference::Ours | MergePreference::Unresolved => FieldMerge {
                value: ours.cloned(),
                ours_counted: true,
                theirs_counted: false,
                conflict: true,
            },
        }
    }
}

/// Three-way merge of `base`, `ours` and `theirs`.
///
/// See the [module documentation](self) for the exact merge, conflict and
/// hierarchy-repair rules. Inputs are only read; the returned scene is built
/// from canonical scene text and validated with [`Scene::from_text_with_limits`].
/// With [`MergePreference::Unresolved`] the call still succeeds when there are
/// conflicts: the merged scene keeps the ours value for every conflicted field
/// and `result.conflicts` lists them all.
pub fn merge_scenes(
    base: &Scene,
    ours: &Scene,
    theirs: &Scene,
    preference: MergePreference,
) -> Result<SceneMergeResult, MergeError> {
    let mut ids: BTreeSet<EntityId> = BTreeSet::new();
    ids.extend(base.entities());
    ids.extend(ours.entities());
    ids.extend(theirs.entities());

    let mut conflicts: Vec<MergeConflict> = Vec::new();
    let mut applied_from_ours = 0usize;
    let mut applied_from_theirs = 0usize;
    let mut merged: BTreeMap<EntityId, EntityState> = BTreeMap::new();

    for id in ids {
        let base_state = EntityState::from_scene(base, id);
        let ours_state = EntityState::from_scene(ours, id);
        let theirs_state = EntityState::from_scene(theirs, id);
        match (&base_state, &ours_state, &theirs_state) {
            (Some(b), Some(o), Some(t)) => {
                let parent_merge = merge_field(
                    Some(&b.parent),
                    Some(&o.parent),
                    Some(&t.parent),
                    preference,
                );
                if parent_merge.ours_counted {
                    applied_from_ours += 1;
                }
                if parent_merge.theirs_counted {
                    applied_from_theirs += 1;
                }
                if parent_merge.conflict {
                    conflicts.push(MergeConflict {
                        entity: id,
                        kind: MergeConflictKind::Parent {
                            entity: id,
                            base: b.parent,
                            ours: o.parent,
                            theirs: t.parent,
                        },
                    });
                }
                let parent = parent_merge
                    .value
                    .expect("a parent field decision always yields a value");

                let mut names: BTreeSet<&str> = BTreeSet::new();
                names.extend(b.components.keys().map(String::as_str));
                names.extend(o.components.keys().map(String::as_str));
                names.extend(t.components.keys().map(String::as_str));
                let mut components = BTreeMap::new();
                for name in names {
                    let base_value = b.components.get(name);
                    let ours_value = o.components.get(name);
                    let theirs_value = t.components.get(name);
                    let field = merge_field(base_value, ours_value, theirs_value, preference);
                    if field.ours_counted {
                        applied_from_ours += 1;
                    }
                    if field.theirs_counted {
                        applied_from_theirs += 1;
                    }
                    if field.conflict {
                        conflicts.push(MergeConflict {
                            entity: id,
                            kind: MergeConflictKind::Component {
                                entity: id,
                                component: name.to_owned(),
                                base: base_value.cloned(),
                                ours: ours_value.cloned(),
                                theirs: theirs_value.cloned(),
                            },
                        });
                    }
                    if let Some(value) = field.value {
                        components.insert(name.to_owned(), value);
                    }
                }
                merged.insert(id, EntityState { parent, components });
            }
            (Some(_), None, None) => {
                // Deleted by both sides; the same presence change on both.
                applied_from_ours += 1;
                applied_from_theirs += 1;
            }
            (Some(b), None, Some(t)) => {
                if t == b {
                    // Ours deleted, theirs left the entity untouched.
                    applied_from_ours += 1;
                } else {
                    conflicts.push(MergeConflict {
                        entity: id,
                        kind: MergeConflictKind::EntityPresence {
                            entity: id,
                            base_exists: true,
                            ours_exists: false,
                            theirs_exists: true,
                        },
                    });
                    match preference {
                        MergePreference::Theirs => {
                            applied_from_theirs += 1;
                            merged.insert(id, t.clone());
                        }
                        MergePreference::Ours | MergePreference::Unresolved => {
                            applied_from_ours += 1;
                        }
                    }
                }
            }
            (Some(b), Some(o), None) => {
                if o == b {
                    // Theirs deleted, ours left the entity untouched.
                    applied_from_theirs += 1;
                } else {
                    conflicts.push(MergeConflict {
                        entity: id,
                        kind: MergeConflictKind::EntityPresence {
                            entity: id,
                            base_exists: true,
                            ours_exists: true,
                            theirs_exists: false,
                        },
                    });
                    match preference {
                        MergePreference::Theirs => {
                            applied_from_theirs += 1;
                        }
                        MergePreference::Ours | MergePreference::Unresolved => {
                            applied_from_ours += 1;
                            merged.insert(id, o.clone());
                        }
                    }
                }
            }
            (None, Some(o), None) => {
                applied_from_ours += 1;
                merged.insert(id, o.clone());
            }
            (None, None, Some(t)) => {
                applied_from_theirs += 1;
                merged.insert(id, t.clone());
            }
            (None, Some(o), Some(t)) => {
                if o == t {
                    // Both sides added the identical entity.
                    applied_from_ours += 1;
                    applied_from_theirs += 1;
                    merged.insert(id, o.clone());
                } else {
                    conflicts.push(MergeConflict {
                        entity: id,
                        kind: MergeConflictKind::EntityPresence {
                            entity: id,
                            base_exists: false,
                            ours_exists: true,
                            theirs_exists: true,
                        },
                    });
                    match preference {
                        MergePreference::Theirs => {
                            applied_from_theirs += 1;
                            merged.insert(id, t.clone());
                        }
                        MergePreference::Ours | MergePreference::Unresolved => {
                            applied_from_ours += 1;
                            merged.insert(id, o.clone());
                        }
                    }
                }
            }
            (None, None, None) => {
                unreachable!("id came from the union of the three scenes")
            }
        }
    }

    // A resolved parent that is not part of the merged scene cannot be linked;
    // the entity becomes a root.
    let present: BTreeSet<EntityId> = merged.keys().copied().collect();
    for state in merged.values_mut() {
        if let Some(parent) = state.parent {
            if !present.contains(&parent) {
                state.parent = None;
            }
        }
    }

    // Break any cycle formed by combining both sides' reparentings. The largest
    // id in each cycle is detached, which is deterministic and always breaks it.
    while let Some(cycle) = find_parent_cycle(&merged) {
        let detached = *cycle.last().expect("a cycle has at least one entity");
        if let Some(state) = merged.get_mut(&detached) {
            state.parent = None;
        }
        conflicts.push(MergeConflict {
            entity: detached,
            kind: MergeConflictKind::ParentCycle {
                entity: detached,
                cycle,
            },
        });
    }

    // Rebuild children lists from the resolved parents: ours' order first, then
    // children only theirs ordered, then any remaining children by ascending id.
    let mut children: BTreeMap<EntityId, Vec<EntityId>> = BTreeMap::new();
    for &parent in merged.keys() {
        let mut order: Vec<EntityId> = Vec::new();
        let mut seen: BTreeSet<EntityId> = BTreeSet::new();
        let is_child =
            |child: EntityId| merged.get(&child).and_then(|state| state.parent) == Some(parent);
        for &child in ours.children(parent) {
            if is_child(child) && seen.insert(child) {
                order.push(child);
            }
        }
        for &child in theirs.children(parent) {
            if is_child(child) && seen.insert(child) {
                order.push(child);
            }
        }
        for (&child, state) in &merged {
            if state.parent == Some(parent) && seen.insert(child) {
                order.push(child);
            }
        }
        children.insert(parent, order);
    }

    let largest_used = merged.keys().next_back().map_or(0, |id| id.0);
    let next_id = base
        .next_id()
        .max(ours.next_id())
        .max(theirs.next_id())
        .max(
            largest_used
                .checked_add(1)
                .ok_or(MergeError::NextIdOverflow)?,
        );

    let max_components = merged
        .values()
        .map(|state| state.components.len())
        .max()
        .unwrap_or(0);
    let max_depth = merged
        .keys()
        .map(|&id| hierarchy_depth(&merged, id))
        .max()
        .unwrap_or(0);
    let defaults = SceneLimits::default();
    let limits = SceneLimits {
        max_entities: defaults.max_entities.max(merged.len()),
        max_components_per_entity: defaults.max_components_per_entity.max(max_components),
        max_hierarchy_depth: defaults.max_hierarchy_depth.max(max_depth),
        event_capacity: defaults.event_capacity,
    };

    let text = merged_scene_text(next_id, &merged, &children);
    let scene = Scene::from_text_with_limits(&text, limits).map_err(MergeError::Scene)?;

    conflicts.sort_by(|left, right| {
        (left.entity, left.kind.rank(), left.kind.component_name()).cmp(&(
            right.entity,
            right.kind.rank(),
            right.kind.component_name(),
        ))
    });

    Ok(SceneMergeResult {
        scene,
        conflicts,
        applied_from_ours,
        applied_from_theirs,
    })
}

/// Depth in edges of `id` after the parent graph has been repaired (acyclic).
fn hierarchy_depth(merged: &BTreeMap<EntityId, EntityState>, id: EntityId) -> usize {
    let mut depth = 0usize;
    let mut cursor = merged.get(&id).and_then(|state| state.parent);
    while let Some(parent) = cursor {
        depth += 1;
        cursor = merged.get(&parent).and_then(|state| state.parent);
    }
    depth
}

/// First parent cycle found in ascending start-id order, as sorted members.
fn find_parent_cycle(merged: &BTreeMap<EntityId, EntityState>) -> Option<Vec<EntityId>> {
    // 0 = unvisited, 1 = on the current walk, 2 = finished.
    let mut state: BTreeMap<EntityId, u8> = BTreeMap::new();
    for &start in merged.keys() {
        if state.get(&start).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut path: Vec<EntityId> = Vec::new();
        let mut cursor = Some(start);
        while let Some(current) = cursor {
            match state.get(&current).copied().unwrap_or(0) {
                0 => {
                    state.insert(current, 1);
                    path.push(current);
                    cursor = merged.get(&current).and_then(|entry| entry.parent);
                }
                1 => {
                    let position = path
                        .iter()
                        .position(|&node| node == current)
                        .expect("a visiting node is on the current walk");
                    let mut cycle = path[position..].to_vec();
                    cycle.sort_unstable();
                    return Some(cycle);
                }
                _ => break,
            }
        }
        for node in path {
            state.insert(node, 2);
        }
    }
    None
}

/// Serialize the merged forest as canonical `trit-scene 1` text.
fn merged_scene_text(
    next_id: u64,
    merged: &BTreeMap<EntityId, EntityState>,
    children: &BTreeMap<EntityId, Vec<EntityId>>,
) -> String {
    let mut out = String::new();
    out.push_str(SCENE_HEADER);
    out.push('\n');
    let _ = writeln!(out, "next_id {next_id}");
    for (&id, state) in merged {
        let _ = writeln!(out, "entity {id}");
        match state.parent {
            Some(parent) => {
                let _ = writeln!(out, "parent {parent}");
            }
            None => out.push_str("parent none\n"),
        }
        out.push_str("children");
        for child in children.get(&id).into_iter().flatten() {
            let _ = write!(out, " {child}");
        }
        out.push('\n');
        for (name, value) in &state.components {
            out.push_str("component ");
            out.push_str(name);
            out.push(' ');
            encode_component_value(value, &mut out);
            out.push('\n');
        }
        out.push_str("end\n");
    }
    out
}

/// Escape a string exactly like the scene text format (`\\`, `\"`, `\n`, `\r`,
/// `\t`, other control characters as `\u{hex}`; everything else raw).
pub(crate) fn encode_escaped_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

/// Encode a component value in the canonical scene text grammar.
pub(crate) fn encode_component_value(value: &ComponentValue, out: &mut String) {
    match value {
        ComponentValue::Null => out.push_str("null"),
        ComponentValue::Bool(true) => out.push_str("true"),
        ComponentValue::Bool(false) => out.push_str("false"),
        ComponentValue::Int(number) => {
            let _ = write!(out, "int:{number}");
        }
        ComponentValue::Float(number) => {
            let _ = write!(out, "float:{number}");
        }
        ComponentValue::Text(text) => {
            out.push_str("text:");
            encode_escaped_string(text, out);
        }
        ComponentValue::Vec3i([x, y, z]) => {
            let _ = write!(out, "vec3i({x},{y},{z})");
        }
        ComponentValue::List(items) => {
            out.push_str("list[");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                encode_component_value(item, out);
            }
            out.push(']');
        }
        ComponentValue::Map(entries) => {
            out.push_str("map{");
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                encode_escaped_string(key, out);
                out.push(':');
                encode_component_value(item, out);
            }
            out.push('}');
        }
    }
}

/// Counts of structural differences between two scenes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SceneDiff {
    /// Entity ids present in `new` but not in `old`.
    pub entities_added: usize,
    /// Entity ids present in `old` but not in `new`.
    pub entities_removed: usize,
    /// Component names present on the same entity in `new` but not in `old`.
    pub components_added: usize,
    /// Component names present on the same entity in both scenes with different values.
    pub components_modified: usize,
    /// Component names present on the same entity in `old` but not in `new`.
    pub components_removed: usize,
    /// Entities present in both scenes whose parent differs.
    pub parent_changes: usize,
}

impl SceneDiff {
    /// Whether the two scenes are structurally identical.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl fmt::Display for SceneDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "entities_added={} entities_removed={} components_added={} components_modified={} components_removed={} parent_changes={}",
            self.entities_added,
            self.entities_removed,
            self.components_added,
            self.components_modified,
            self.components_removed,
            self.parent_changes
        )
    }
}

/// Compare two scenes structurally.
///
/// Components and parent links are compared only for entities present in both
/// scenes; adding or removing an entity is counted under `entities_added` /
/// `entities_removed` only.
#[must_use]
pub fn diff_scenes(old: &Scene, new: &Scene) -> SceneDiff {
    let mut diff = SceneDiff::default();
    for entity in old.iter_entities() {
        let id = entity.id();
        match new.entity(id) {
            None => diff.entities_removed += 1,
            Some(other) => {
                if entity.parent() != other.parent() {
                    diff.parent_changes += 1;
                }
                for (name, value) in entity.components() {
                    match other.component(name) {
                        None => diff.components_removed += 1,
                        Some(new_value) if new_value != value => diff.components_modified += 1,
                        Some(_) => {}
                    }
                }
                for name in other.components().keys() {
                    if !entity.has_component(name) {
                        diff.components_added += 1;
                    }
                }
            }
        }
    }
    for entity in new.iter_entities() {
        if !old.contains(entity.id()) {
            diff.entities_added += 1;
        }
    }
    diff
}
