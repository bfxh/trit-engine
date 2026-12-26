//! Value and command decoders.
//!
//! Split out of `scene_codec.rs` in round 107; same code, own module.

use super::*;

pub(super) fn decode_value(
    cursor: &mut Cursor<'_>,
    depth: usize,
    budget: &mut ValueBudget,
) -> Result<ComponentValue, SceneReplayError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(SceneReplayError::LimitExceeded {
            what: "value depth",
            value: depth as u64,
            max: MAX_VALUE_DEPTH as u64,
        });
    }
    budget.nodes = budget.nodes.saturating_add(1);
    if budget.nodes > MAX_VALUE_NODES {
        return Err(SceneReplayError::LimitExceeded {
            what: "value nodes",
            value: budget.nodes as u64,
            max: MAX_VALUE_NODES as u64,
        });
    }
    let tag = cursor.u8()?;
    match tag {
        VALUE_NULL => Ok(ComponentValue::Null),
        VALUE_BOOL_FALSE => Ok(ComponentValue::Bool(false)),
        VALUE_BOOL_TRUE => Ok(ComponentValue::Bool(true)),
        VALUE_INT => Ok(ComponentValue::Int(cursor.i64()?)),
        VALUE_FLOAT => {
            let value = f64::from_bits(cursor.u64()?);
            if value.is_finite() {
                Ok(ComponentValue::Float(value))
            } else {
                Err(SceneReplayError::Scene(SceneError::InvalidComponentValue(
                    "float must be finite".to_owned(),
                )))
            }
        }
        VALUE_TEXT => {
            let text = read_value_string(cursor, budget)?;
            Ok(ComponentValue::Text(text))
        }
        VALUE_VEC3I => Ok(ComponentValue::Vec3i([
            cursor.i64()?,
            cursor.i64()?,
            cursor.i64()?,
        ])),
        VALUE_LIST => {
            let count = cursor.u32()? as usize;
            if count > MAX_COLLECTION_LEN {
                return Err(SceneReplayError::LimitExceeded {
                    what: "collection entries",
                    value: count as u64,
                    max: MAX_COLLECTION_LEN as u64,
                });
            }
            // Every item needs at least its one-byte tag.
            if count > cursor.remaining() {
                return Err(SceneReplayError::Truncated);
            }
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(decode_value(cursor, depth + 1, budget)?);
            }
            Ok(ComponentValue::List(items))
        }
        VALUE_MAP => {
            let count = cursor.u32()? as usize;
            if count > MAX_COLLECTION_LEN {
                return Err(SceneReplayError::LimitExceeded {
                    what: "collection entries",
                    value: count as u64,
                    max: MAX_COLLECTION_LEN as u64,
                });
            }
            if count > cursor.remaining() {
                return Err(SceneReplayError::Truncated);
            }
            let mut entries = BTreeMap::new();
            for _ in 0..count {
                let key = read_value_string(cursor, budget)?;
                let value = decode_value(cursor, depth + 1, budget)?;
                if entries.insert(key.clone(), value).is_some() {
                    return Err(SceneReplayError::Scene(SceneError::InvalidComponentValue(
                        format!("duplicate map key {key:?}"),
                    )));
                }
            }
            Ok(ComponentValue::Map(entries))
        }
        other => Err(SceneReplayError::UnknownValueTag(other)),
    }
}

pub(super) fn decode_command(
    cursor: &mut Cursor<'_>,
) -> Result<SceneReplayCommand, SceneReplayError> {
    let tag = cursor.u8()?;
    match tag {
        TAG_SPAWN => {
            let parent = read_opt_entity(cursor)?;
            let name = read_opt_string(cursor, MAX_STRING_BYTES, "name bytes")?;
            let transform = read_opt_transform(cursor)?;
            Ok(SceneReplayCommand::Spawn {
                parent,
                name,
                transform,
            })
        }
        TAG_DESPAWN => Ok(SceneReplayCommand::Despawn {
            entity: EntityId(cursor.u64()?),
        }),
        TAG_SET_PARENT => {
            let entity = EntityId(cursor.u64()?);
            let parent = read_opt_entity(cursor)?;
            Ok(SceneReplayCommand::SetParent { entity, parent })
        }
        TAG_SET_TRANSFORM => {
            let entity = EntityId(cursor.u64()?);
            let transform = read_transform(cursor)?;
            Ok(SceneReplayCommand::SetTransform { entity, transform })
        }
        TAG_SET_NAME => {
            let entity = EntityId(cursor.u64()?);
            let name = read_string_limited(cursor, MAX_STRING_BYTES, "name bytes")?;
            Ok(SceneReplayCommand::SetName { entity, name })
        }
        TAG_SET_VISIBLE => {
            let entity = EntityId(cursor.u64()?);
            let visible = match cursor.u8()? {
                0 => false,
                1 => true,
                other => return Err(SceneReplayError::InvalidBool(other)),
            };
            Ok(SceneReplayCommand::SetVisible { entity, visible })
        }
        TAG_SET_COMPONENT => {
            let entity = EntityId(cursor.u64()?);
            let name = read_string_limited(cursor, MAX_STRING_BYTES, "component name bytes")?;
            let mut budget = ValueBudget {
                nodes: 0,
                text_bytes: 0,
            };
            let value = decode_value(cursor, 0, &mut budget)?;
            Ok(SceneReplayCommand::SetComponent {
                entity,
                name,
                value,
            })
        }
        TAG_REMOVE_COMPONENT => {
            let entity = EntityId(cursor.u64()?);
            let name = read_string_limited(cursor, MAX_STRING_BYTES, "component name bytes")?;
            Ok(SceneReplayCommand::RemoveComponent { entity, name })
        }
        TAG_INSTANTIATE_PREFAB => {
            let parent = read_opt_entity(cursor)?;
            let root_local_override = read_opt_transform(cursor)?;
            let text = read_string_limited(cursor, MAX_TEXT_BYTES, "prefab text bytes")?;
            let prefab = Prefab::from_text(&text)?;
            Ok(SceneReplayCommand::InstantiatePrefab {
                prefab,
                parent,
                root_local_override,
            })
        }
        TAG_SIGNAL => {
            let text = read_string_limited(cursor, MAX_SIGNAL_BYTES, "signal bytes")?;
            Ok(SceneReplayCommand::Signal(text))
        }
        other => Err(SceneReplayError::UnknownCommandTag(other)),
    }
}
