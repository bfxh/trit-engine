//! Argument readers and `Command` / scene command builders.
//!
//! Split out of `script.rs` in round 107; same code, own module.

use super::*;

/// One command emitted by the interpreter before it is routed to its dialect's result type.
pub(super) enum Emitted {
    World(Command),
    Scene(SceneModCommand),
}

pub(super) fn pop_command_args(
    stack: &mut Vec<Value>,
    count: usize,
) -> Result<Vec<Value>, RuntimeError> {
    if stack.len() < count {
        return Err(RuntimeError::StackUnderflow);
    }
    let start = stack.len() - count;
    Ok(stack.drain(start..).collect())
}

pub(super) fn push(
    stack: &mut Vec<Value>,
    value: Value,
    budgets: &Budgets,
) -> Result<(), RuntimeError> {
    if stack.len() as u64 >= u64::from(budgets.max_stack_depth) {
        return Err(RuntimeError::StackOverflow {
            limit: budgets.max_stack_depth,
        });
    }
    stack.push(value);
    Ok(())
}

pub(super) fn pop(stack: &mut Vec<Value>) -> Result<Value, RuntimeError> {
    stack.pop().ok_or(RuntimeError::StackUnderflow)
}

pub(super) fn int_of(value: &Value, op: &'static str) -> Result<i64, RuntimeError> {
    match value {
        Value::Int(number) => Ok(*number),
        other => Err(RuntimeError::TypeMismatch {
            op,
            expected: "int",
            found: other.type_name(),
        }),
    }
}

pub(super) fn pop_ints(
    stack: &mut Vec<Value>,
    op: &'static str,
) -> Result<(i64, i64), RuntimeError> {
    let rhs = pop(stack)?;
    let lhs = pop(stack)?;
    Ok((int_of(&lhs, op)?, int_of(&rhs, op)?))
}

pub(super) fn non_negative_u64(
    value: &Value,
    command: &str,
    field: &str,
) -> Result<u64, RuntimeError> {
    let Value::Int(number) = value else {
        return Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be an int, found {}",
            value.type_name()
        )));
    };
    if *number < 0 {
        return Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be non-negative, found {number}"
        )));
    }
    Ok(*number as u64)
}

pub(super) fn int_arg(value: &Value, command: &str, field: &str) -> Result<i64, RuntimeError> {
    match value {
        Value::Int(number) => Ok(*number),
        other => Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be an int, found {}",
            other.type_name()
        ))),
    }
}

pub(super) fn vec3_arg(
    args: &[Value],
    command: &str,
    field: &str,
) -> Result<[i64; 3], RuntimeError> {
    let Some(slice) = args.first_chunk::<3>() else {
        return Err(RuntimeError::Corrupt(format!(
            "{command}: missing vector arguments for {field}"
        )));
    };
    Ok([
        int_arg(&slice[0], command, field)?,
        int_arg(&slice[1], command, field)?,
        int_arg(&slice[2], command, field)?,
    ])
}

pub(super) fn build_command(
    kind: CommandKind,
    args: &[Value],
    budgets: &Budgets,
) -> Result<Command, RuntimeError> {
    if args.len() != kind.arg_count() {
        return Err(RuntimeError::Corrupt(format!(
            "{kind}: expected {} arguments, found {}",
            kind.arg_count(),
            args.len()
        )));
    }
    match kind {
        CommandKind::SpawnBox => {
            let Some(rest) = args.get(1..) else {
                return Err(RuntimeError::StackUnderflow);
            };
            let zone = non_negative_u64(&args[0], "spawn_box", "zone")?;
            let center = vec3_arg(rest, "spawn_box", "center")?;
            let half = vec3_arg(&rest[3..], "spawn_box", "half")?;
            if half.iter().any(|extent| *extent < 0) {
                return Err(RuntimeError::InvalidArgument(
                    "spawn_box: half extents must be non-negative".to_owned(),
                ));
            }
            let velocity = vec3_arg(&rest[6..], "spawn_box", "velocity")?;
            let mass_raw = non_negative_u64(&args[10], "spawn_box", "mass")?;
            let mass = u32::try_from(mass_raw).map_err(|_| {
                RuntimeError::InvalidArgument(format!(
                    "spawn_box: mass {mass_raw} does not fit u32"
                ))
            })?;
            Ok(Command::SpawnBox {
                zone,
                center_mm: center,
                half_mm: half,
                velocity_mm_s: velocity,
                mass,
            })
        }
        CommandKind::Despawn => Ok(Command::Despawn {
            zone: non_negative_u64(&args[0], "despawn", "zone")?,
            body: non_negative_u64(&args[1], "despawn", "body")?,
        }),
        CommandKind::Teleport => {
            let zone = non_negative_u64(&args[0], "teleport", "zone")?;
            let body = non_negative_u64(&args[1], "teleport", "body")?;
            let center = vec3_arg(&args[2..], "teleport", "center")?;
            Ok(Command::Teleport {
                zone,
                body,
                center_mm: center,
            })
        }
        CommandKind::SetVelocity => {
            let zone = non_negative_u64(&args[0], "set_velocity", "zone")?;
            let body = non_negative_u64(&args[1], "set_velocity", "body")?;
            let velocity = vec3_arg(&args[2..], "set_velocity", "velocity")?;
            Ok(Command::SetVelocity {
                zone,
                body,
                velocity_mm_s: velocity,
            })
        }
        CommandKind::Signal => match &args[0] {
            Value::Str(text) => {
                if text.len() as u64 > u64::from(budgets.max_value_len) {
                    return Err(RuntimeError::InvalidArgument(format!(
                        "signal: text is {} bytes, limit is {}",
                        text.len(),
                        budgets.max_value_len
                    )));
                }
                Ok(Command::EmitSignal(text.clone()))
            }
            other => Err(RuntimeError::InvalidArgument(format!(
                "signal: text must be a string, found {}",
                other.type_name()
            ))),
        },
    }
}

pub(super) fn string_arg(
    value: &Value,
    command: &str,
    field: &str,
) -> Result<String, RuntimeError> {
    match value {
        Value::Str(text) => Ok(text.clone()),
        other => Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be a string, found {}",
            other.type_name()
        ))),
    }
}

pub(super) fn bool_arg(value: &Value, command: &str, field: &str) -> Result<bool, RuntimeError> {
    match value {
        Value::Bool(flag) => Ok(*flag),
        other => Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be a bool, found {}",
            other.type_name()
        ))),
    }
}

pub(super) fn entity_arg(
    value: &Value,
    command: &str,
    field: &str,
) -> Result<EntityId, RuntimeError> {
    let raw = int_arg(value, command, field)?;
    if raw < 1 {
        return Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be an entity id >= 1, found {raw}"
        )));
    }
    u64::try_from(raw)
        .ok()
        .and_then(EntityId::new)
        .ok_or_else(|| {
            RuntimeError::InvalidArgument(format!(
                "{command}: {field} entity id {raw} is out of range"
            ))
        })
}

pub(super) fn optional_parent_arg(
    value: &Value,
    command: &str,
    field: &str,
) -> Result<Option<EntityId>, RuntimeError> {
    let raw = int_arg(value, command, field)?;
    if raw < 0 {
        return Err(RuntimeError::InvalidArgument(format!(
            "{command}: {field} must be 0 (none) or a positive entity id, found {raw}"
        )));
    }
    if raw == 0 {
        return Ok(None);
    }
    u64::try_from(raw)
        .ok()
        .and_then(EntityId::new)
        .map(Some)
        .ok_or_else(|| {
            RuntimeError::InvalidArgument(format!(
                "{command}: {field} entity id {raw} is out of range"
            ))
        })
}

pub(super) fn build_scene_command(
    kind: SceneCommandKind,
    args: &[Value],
    budgets: &Budgets,
) -> Result<SceneModCommand, RuntimeError> {
    if args.len() != kind.arg_count() {
        return Err(RuntimeError::Corrupt(format!(
            "{kind}: expected {} arguments, found {}",
            kind.arg_count(),
            args.len()
        )));
    }
    let command = match kind {
        SceneCommandKind::Spawn => {
            let name = string_arg(&args[0], "spawn", "name")?;
            let parent = optional_parent_arg(&args[1], "spawn", "parent")?;
            let x = int_arg(&args[2], "spawn", "x")?;
            let y = int_arg(&args[3], "spawn", "y")?;
            let z = int_arg(&args[4], "spawn", "z")?;
            SceneModCommand::Spawn {
                name: Some(name),
                parent,
                transform: Some(Transform::from_translation([x, y, z])),
                components: BTreeMap::new(),
            }
        }
        SceneCommandKind::Despawn => SceneModCommand::Despawn {
            entity: entity_arg(&args[0], "despawn", "entity")?,
        },
        SceneCommandKind::SetComponent => {
            let entity = entity_arg(&args[0], "set_component", "entity")?;
            let name = string_arg(&args[1], "set_component", "name")?;
            let value = match &args[2] {
                Value::Int(number) => ComponentValue::Int(*number),
                Value::Bool(flag) => ComponentValue::Bool(*flag),
                Value::Str(text) => {
                    if text.len() as u64 > u64::from(budgets.max_value_len) {
                        return Err(RuntimeError::InvalidArgument(format!(
                            "set_component: value is {} bytes, limit is {}",
                            text.len(),
                            budgets.max_value_len
                        )));
                    }
                    ComponentValue::Text(text.clone())
                }
            };
            SceneModCommand::SetComponent {
                entity,
                name,
                value,
            }
        }
        SceneCommandKind::SetComponentVec3 => {
            let entity = entity_arg(&args[0], "set_component_vec3", "entity")?;
            let name = string_arg(&args[1], "set_component_vec3", "name")?;
            let x = int_arg(&args[2], "set_component_vec3", "x")?;
            let y = int_arg(&args[3], "set_component_vec3", "y")?;
            let z = int_arg(&args[4], "set_component_vec3", "z")?;
            SceneModCommand::SetComponent {
                entity,
                name,
                value: ComponentValue::Vec3i([x, y, z]),
            }
        }
        SceneCommandKind::RemoveComponent => SceneModCommand::RemoveComponent {
            entity: entity_arg(&args[0], "remove_component", "entity")?,
            name: string_arg(&args[1], "remove_component", "name")?,
        },
        SceneCommandKind::SetParent => SceneModCommand::SetParent {
            entity: entity_arg(&args[0], "set_parent", "entity")?,
            parent: optional_parent_arg(&args[1], "set_parent", "parent")?,
        },
        SceneCommandKind::SetTransform => {
            let entity = entity_arg(&args[0], "set_transform", "entity")?;
            let x = int_arg(&args[1], "set_transform", "x")?;
            let y = int_arg(&args[2], "set_transform", "y")?;
            let z = int_arg(&args[3], "set_transform", "z")?;
            SceneModCommand::SetTransform {
                entity,
                transform: Transform::from_translation([x, y, z]),
            }
        }
        SceneCommandKind::SetName => SceneModCommand::SetName {
            entity: entity_arg(&args[0], "set_name", "entity")?,
            name: string_arg(&args[1], "set_name", "name")?,
        },
        SceneCommandKind::SetVisible => SceneModCommand::SetVisible {
            entity: entity_arg(&args[0], "set_visible", "entity")?,
            visible: bool_arg(&args[1], "set_visible", "visible")?,
        },
        SceneCommandKind::Signal => {
            SceneModCommand::Signal(string_arg(&args[0], "signal", "text")?)
        }
    };
    validate_command(&command, None)
        .map_err(|error| RuntimeError::InvalidArgument(format!("{}: {error}", kind.name())))?;
    Ok(command)
}
