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

mod diff_codec;
mod diff_ops;
mod types;

use self::diff_codec::*;
use self::diff_ops::*;
pub use self::diff_ops::{apply_patch, diff_scenes};
pub use self::types::{
    SceneDiff, SceneDiffSummary, SceneOp, SCENE_DIFF_FORMAT_VERSION, SCENE_DIFF_HEADER,
};
