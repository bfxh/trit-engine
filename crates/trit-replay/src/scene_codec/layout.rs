//! Scene-replay wire constants and encoded-size helpers.
//!
//! Split out of `scene_codec.rs` in round 107; same code, own module.

use super::*;

/// File magic: `TRITSCENEREPLAY` (15 bytes).
pub(crate) const SCENE_MAGIC: &[u8; 15] = b"TRITSCENEREPLAY";

/// The only scene replay format version this crate writes and reads.
pub(crate) const SCENE_FORMAT_VERSION: u32 = 1;

/// Magic (15) + version (4) + checksum (8).
pub(crate) const SCENE_HEADER_LEN: usize = 15 + 4 + 8;

/// Frame index (8) + digest (16) + command count (4).
pub(crate) const SCENE_FRAME_OVERHEAD: usize = 8 + 16 + 4;

pub(super) const DIGEST_LEN: usize = 16;

pub(super) const TRANSFORM_LEN: usize = 24 + 16 + 12;

pub(super) const TAG_SPAWN: u8 = 1;

pub(super) const TAG_DESPAWN: u8 = 2;

pub(super) const TAG_SET_PARENT: u8 = 3;

pub(super) const TAG_SET_TRANSFORM: u8 = 4;

pub(super) const TAG_SET_NAME: u8 = 5;

pub(super) const TAG_SET_VISIBLE: u8 = 6;

pub(super) const TAG_SET_COMPONENT: u8 = 7;

pub(super) const TAG_REMOVE_COMPONENT: u8 = 8;

pub(super) const TAG_INSTANTIATE_PREFAB: u8 = 9;

pub(super) const TAG_SIGNAL: u8 = 10;

pub(super) const VALUE_NULL: u8 = 0;

pub(super) const VALUE_BOOL_FALSE: u8 = 1;

pub(super) const VALUE_BOOL_TRUE: u8 = 2;

pub(super) const VALUE_INT: u8 = 3;

pub(super) const VALUE_FLOAT: u8 = 4;

pub(super) const VALUE_TEXT: u8 = 5;

pub(super) const VALUE_VEC3I: u8 = 6;

pub(super) const VALUE_LIST: u8 = 7;

pub(super) const VALUE_MAP: u8 = 8;

/// Encoded byte length of the payload fields that precede the frames.
pub(crate) fn scene_initial_payload_len(text_len: usize) -> usize {
    8 + 4 + text_len + DIGEST_LEN + 4
}

pub(super) fn opt_entity_encoded_len(parent: Option<EntityId>) -> usize {
    1 + if parent.is_some() { 8 } else { 0 }
}

pub(super) fn opt_transform_encoded_len(transform: Option<Transform>) -> usize {
    1 + if transform.is_some() {
        TRANSFORM_LEN
    } else {
        0
    }
}

pub(super) fn opt_string_encoded_len(name: Option<&String>) -> usize {
    1 + match name {
        Some(text) => 4 + text.len(),
        None => 0,
    }
}

pub(super) fn component_value_encoded_len(value: &ComponentValue) -> usize {
    match value {
        ComponentValue::Null | ComponentValue::Bool(_) => 1,
        ComponentValue::Int(_) | ComponentValue::Float(_) => 1 + 8,
        ComponentValue::Text(text) => 1 + 4 + text.len(),
        ComponentValue::Vec3i(_) => 1 + 24,
        ComponentValue::List(items) => {
            let mut len: usize = 1 + 4;
            for item in items {
                len = len.saturating_add(component_value_encoded_len(item));
            }
            len
        }
        ComponentValue::Map(entries) => {
            let mut len: usize = 1 + 4;
            for (key, item) in entries {
                len = len
                    .saturating_add(4)
                    .saturating_add(key.len())
                    .saturating_add(component_value_encoded_len(item));
            }
            len
        }
    }
}

/// Exact encoded byte length of one scene command (tag included).
pub(crate) fn scene_command_encoded_len(command: &SceneReplayCommand) -> usize {
    match command {
        SceneReplayCommand::Spawn {
            parent,
            name,
            transform,
        } => {
            1 + opt_entity_encoded_len(*parent)
                + opt_string_encoded_len(name.as_ref())
                + opt_transform_encoded_len(*transform)
        }
        SceneReplayCommand::Despawn { .. } => 1 + 8,
        SceneReplayCommand::SetParent { parent, .. } => 1 + 8 + opt_entity_encoded_len(*parent),
        SceneReplayCommand::SetTransform { .. } => 1 + 8 + TRANSFORM_LEN,
        SceneReplayCommand::SetName { name, .. } => 1 + 8 + 4 + name.len(),
        SceneReplayCommand::SetVisible { .. } => 1 + 8 + 1,
        SceneReplayCommand::SetComponent { name, value, .. } => {
            1 + 8 + 4 + name.len() + component_value_encoded_len(value)
        }
        SceneReplayCommand::RemoveComponent { name, .. } => 1 + 8 + 4 + name.len(),
        SceneReplayCommand::InstantiatePrefab {
            prefab,
            parent,
            root_local_override,
        } => {
            1 + opt_entity_encoded_len(*parent)
                + opt_transform_encoded_len(*root_local_override)
                + 4
                + prefab.to_text().len()
        }
        SceneReplayCommand::Signal(text) => 1 + 4 + text.len(),
    }
}
