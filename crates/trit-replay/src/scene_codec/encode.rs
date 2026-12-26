//! Primitive writers and value / command encoders.
//!
//! Split out of `scene_codec.rs` in round 107; same code, own module.

use super::*;

pub(super) fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn push_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn push_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn push_str(out: &mut Vec<u8>, text: &str) {
    push_u32(out, text.len() as u32);
    out.extend_from_slice(text.as_bytes());
}

pub(super) fn push_opt_entity(out: &mut Vec<u8>, entity: Option<EntityId>) {
    match entity {
        None => out.push(0),
        Some(id) => {
            out.push(1);
            push_u64(out, id.get());
        }
    }
}

pub(super) fn push_transform(out: &mut Vec<u8>, transform: &Transform) {
    for value in transform.translation_mm {
        push_i64(out, value);
    }
    for value in transform.rotation_q30 {
        push_i32(out, value);
    }
    for value in transform.scale_q16 {
        push_i32(out, value);
    }
}

pub(super) fn push_opt_transform(out: &mut Vec<u8>, transform: Option<Transform>) {
    match transform {
        None => out.push(0),
        Some(transform) => {
            out.push(1);
            push_transform(out, &transform);
        }
    }
}

pub(super) fn push_opt_string(out: &mut Vec<u8>, text: Option<&String>) {
    match text {
        None => out.push(0),
        Some(text) => {
            out.push(1);
            push_str(out, text);
        }
    }
}

pub(super) fn encode_value(out: &mut Vec<u8>, value: &ComponentValue) {
    match value {
        ComponentValue::Null => out.push(VALUE_NULL),
        ComponentValue::Bool(false) => out.push(VALUE_BOOL_FALSE),
        ComponentValue::Bool(true) => out.push(VALUE_BOOL_TRUE),
        ComponentValue::Int(number) => {
            out.push(VALUE_INT);
            push_i64(out, *number);
        }
        ComponentValue::Float(number) => {
            out.push(VALUE_FLOAT);
            out.extend_from_slice(&number.to_bits().to_le_bytes());
        }
        ComponentValue::Text(text) => {
            out.push(VALUE_TEXT);
            push_str(out, text);
        }
        ComponentValue::Vec3i(values) => {
            out.push(VALUE_VEC3I);
            for value in *values {
                push_i64(out, value);
            }
        }
        ComponentValue::List(items) => {
            out.push(VALUE_LIST);
            push_u32(out, items.len() as u32);
            for item in items {
                encode_value(out, item);
            }
        }
        ComponentValue::Map(entries) => {
            out.push(VALUE_MAP);
            push_u32(out, entries.len() as u32);
            for (key, item) in entries {
                push_str(out, key);
                encode_value(out, item);
            }
        }
    }
}

pub(super) fn encode_command(out: &mut Vec<u8>, command: &SceneReplayCommand) {
    match command {
        SceneReplayCommand::Spawn {
            parent,
            name,
            transform,
        } => {
            out.push(TAG_SPAWN);
            push_opt_entity(out, *parent);
            push_opt_string(out, name.as_ref());
            push_opt_transform(out, *transform);
        }
        SceneReplayCommand::Despawn { entity } => {
            out.push(TAG_DESPAWN);
            push_u64(out, entity.get());
        }
        SceneReplayCommand::SetParent { entity, parent } => {
            out.push(TAG_SET_PARENT);
            push_u64(out, entity.get());
            push_opt_entity(out, *parent);
        }
        SceneReplayCommand::SetTransform { entity, transform } => {
            out.push(TAG_SET_TRANSFORM);
            push_u64(out, entity.get());
            push_transform(out, transform);
        }
        SceneReplayCommand::SetName { entity, name } => {
            out.push(TAG_SET_NAME);
            push_u64(out, entity.get());
            push_str(out, name);
        }
        SceneReplayCommand::SetVisible { entity, visible } => {
            out.push(TAG_SET_VISIBLE);
            push_u64(out, entity.get());
            out.push(u8::from(*visible));
        }
        SceneReplayCommand::SetComponent {
            entity,
            name,
            value,
        } => {
            out.push(TAG_SET_COMPONENT);
            push_u64(out, entity.get());
            push_str(out, name);
            encode_value(out, value);
        }
        SceneReplayCommand::RemoveComponent { entity, name } => {
            out.push(TAG_REMOVE_COMPONENT);
            push_u64(out, entity.get());
            push_str(out, name);
        }
        SceneReplayCommand::InstantiatePrefab {
            prefab,
            parent,
            root_local_override,
        } => {
            out.push(TAG_INSTANTIATE_PREFAB);
            push_opt_entity(out, *parent);
            push_opt_transform(out, *root_local_override);
            push_str(out, &prefab.to_text());
        }
        SceneReplayCommand::Signal(text) => {
            out.push(TAG_SIGNAL);
            push_str(out, text);
        }
    }
}
