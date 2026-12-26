//! Diff format constants, `SceneOp`, `SceneDiffSummary` and `SceneDiff`.
//!
//! Split out of `diff.rs` in round 107; same code, own module.

use super::*;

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
    pub(super) base_text: String,
    pub(super) ops: Vec<SceneOp>,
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
