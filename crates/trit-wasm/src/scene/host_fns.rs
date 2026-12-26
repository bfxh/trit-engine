//! Host import implementations: memory reads, argument helpers and command staging.
//!
//! Split out of `scene.rs` in round 107; same code, own module.

use super::*;

/// Reads a bounded UTF-8 string from the exported linear memory `memory`.
pub(super) fn read_memory_string(
    caller: &mut Caller<'_, HostState>,
    ptr: i32,
    len: i32,
) -> Result<String, WasmError> {
    let memory = match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => memory,
        _ => {
            return Err(WasmError::InvalidArgument(
                "scene host imports with byte ranges require an exported linear memory named `memory`"
                    .to_owned(),
            ));
        }
    };
    let max_signal_bytes = caller.data().max_signal_bytes;
    let memory_size = memory.data(&caller).len();
    let out_of_bounds = || WasmError::SignalOutOfBounds {
        ptr,
        len,
        memory_size,
    };
    if ptr < 0 || len < 0 {
        return Err(out_of_bounds());
    }
    let len_usize = usize::try_from(len).map_err(|_| out_of_bounds())?;
    if len_usize > max_signal_bytes {
        return Err(WasmError::SignalTooLarge {
            len: len_usize,
            max: max_signal_bytes,
        });
    }
    let start = usize::try_from(ptr).map_err(|_| out_of_bounds())?;
    let end = start.checked_add(len_usize).ok_or_else(out_of_bounds)?;
    if end > memory_size {
        return Err(out_of_bounds());
    }
    let data = memory.data(&caller);
    let bytes = data.get(start..end).ok_or_else(out_of_bounds)?;
    std::str::from_utf8(bytes)
        .map_err(|_| WasmError::InvalidUtf8)
        .map(str::to_owned)
}

pub(super) fn entity_arg(entity: i64) -> Result<EntityId, WasmError> {
    if entity < 1 {
        return Err(WasmError::InvalidArgument(format!(
            "entity id must be >= 1, got {entity}"
        )));
    }
    EntityId::new(entity as u64)
        .ok_or_else(|| WasmError::InvalidArgument(format!("invalid entity id {entity}")))
}

pub(super) fn parent_arg(parent: i64) -> Result<Option<EntityId>, WasmError> {
    if parent < 0 {
        return Err(WasmError::InvalidArgument(format!(
            "parent must be 0 (none) or an entity id >= 1, got {parent}"
        )));
    }
    if parent == 0 {
        return Ok(None);
    }
    EntityId::new(parent as u64)
        .map(Some)
        .ok_or_else(|| WasmError::InvalidArgument(format!("invalid parent id {parent}")))
}

pub(super) fn bool_arg(value: i32, what: &str) -> Result<bool, WasmError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(WasmError::InvalidArgument(format!(
            "{what} must be 0 or 1, got {other}"
        ))),
    }
}

pub(super) fn stage_command(
    state: &mut HostState,
    command: SceneModCommand,
) -> Result<(), WasmError> {
    validate_command_with_limits(&command, None, &state.bridge_limits).map_err(|error| {
        WasmError::InvalidArgument(bounded(&error.to_string(), MAX_DETAIL_BYTES))
    })?;
    if state.commands.len() as u64 >= u64::from(state.max_commands) {
        return Err(WasmError::CommandLimit {
            limit: state.max_commands,
        });
    }
    state.commands.push(command);
    Ok(())
}

pub(super) fn host_spawn_entity(
    caller: &mut Caller<'_, HostState>,
    name_ptr: i32,
    name_len: i32,
    parent: i64,
    tx: i64,
    ty: i64,
    tz: i64,
) -> Result<(), WasmError> {
    let name = read_memory_string(caller, name_ptr, name_len)?;
    let name = if name.is_empty() { None } else { Some(name) };
    let parent = parent_arg(parent)?;
    let command = SceneModCommand::Spawn {
        name,
        parent,
        transform: Some(Transform::from_translation([tx, ty, tz])),
        components: BTreeMap::new(),
    };
    stage_command(caller.data_mut(), command)
}

pub(super) fn host_despawn_entity(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    stage_command(caller.data_mut(), SceneModCommand::Despawn { entity })
}

pub(super) fn host_set_component_int(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    name_ptr: i32,
    name_len: i32,
    value: i64,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, name_ptr, name_len)?;
    let command = SceneModCommand::SetComponent {
        entity,
        name,
        value: ComponentValue::Int(value),
    };
    stage_command(caller.data_mut(), command)
}

pub(super) fn host_set_component_vec3i(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    name_ptr: i32,
    name_len: i32,
    x: i64,
    y: i64,
    z: i64,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, name_ptr, name_len)?;
    let command = SceneModCommand::SetComponent {
        entity,
        name,
        value: ComponentValue::Vec3i([x, y, z]),
    };
    stage_command(caller.data_mut(), command)
}

pub(super) fn host_set_component_text(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    name_ptr: i32,
    name_len: i32,
    ptr: i32,
    len: i32,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, name_ptr, name_len)?;
    let text = read_memory_string(caller, ptr, len)?;
    let command = SceneModCommand::SetComponent {
        entity,
        name,
        value: ComponentValue::Text(text),
    };
    stage_command(caller.data_mut(), command)
}

pub(super) fn host_set_component_bool(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    name_ptr: i32,
    name_len: i32,
    value: i32,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, name_ptr, name_len)?;
    let visible = bool_arg(value, "component bool value")?;
    let command = SceneModCommand::SetComponent {
        entity,
        name,
        value: ComponentValue::Bool(visible),
    };
    stage_command(caller.data_mut(), command)
}

pub(super) fn host_remove_component(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    name_ptr: i32,
    name_len: i32,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, name_ptr, name_len)?;
    stage_command(
        caller.data_mut(),
        SceneModCommand::RemoveComponent { entity, name },
    )
}

pub(super) fn host_set_parent(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    parent: i64,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let parent = parent_arg(parent)?;
    stage_command(
        caller.data_mut(),
        SceneModCommand::SetParent { entity, parent },
    )
}

pub(super) fn host_set_transform(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    tx: i64,
    ty: i64,
    tz: i64,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let command = SceneModCommand::SetTransform {
        entity,
        transform: Transform::from_translation([tx, ty, tz]),
    };
    stage_command(caller.data_mut(), command)
}

pub(super) fn host_set_name(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    ptr: i32,
    len: i32,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let name = read_memory_string(caller, ptr, len)?;
    stage_command(caller.data_mut(), SceneModCommand::SetName { entity, name })
}

pub(super) fn host_set_visible(
    caller: &mut Caller<'_, HostState>,
    entity: i64,
    visible: i32,
) -> Result<(), WasmError> {
    let entity = entity_arg(entity)?;
    let visible = bool_arg(visible, "visible")?;
    stage_command(
        caller.data_mut(),
        SceneModCommand::SetVisible { entity, visible },
    )
}

pub(super) fn host_emit_signal(
    caller: &mut Caller<'_, HostState>,
    ptr: i32,
    len: i32,
) -> Result<(), WasmError> {
    let text = read_memory_string(caller, ptr, len)?;
    stage_command(caller.data_mut(), SceneModCommand::Signal(text))
}
