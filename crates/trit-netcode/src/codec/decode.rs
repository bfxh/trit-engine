//! Header parsing and snapshot payload decoding.
//!
//! Split out of `codec.rs` in round 107; same code, own module.

use super::*;

pub(super) fn parse_header(reader: &mut Reader<'_>) -> Result<SnapshotKind, NetcodeError> {
    let magic = reader.read_bytes(MAGIC.len())?;
    if magic != MAGIC.as_slice() {
        return Err(NetcodeError::InvalidMagic);
    }
    let kind = SnapshotKind::from_tag(reader.read_u8()?)?;
    let version = reader.read_u8()?;
    if version != FORMAT_VERSION {
        return Err(NetcodeError::UnsupportedVersion(version));
    }
    Ok(kind)
}

pub(super) fn decode_full_payload(
    reader: &mut Reader<'_>,
) -> Result<ReplicationSnapshot, NetcodeError> {
    let tick = reader.read_varint()?;
    let entity_count = reader.read_count("entities", MAX_SNAPSHOT_ENTITIES)?;
    let mut entities = BTreeMap::new();
    let mut previous: Option<u64> = None;
    for _ in 0..entity_count {
        let raw = decode_entity_id(reader, previous)?;
        previous = Some(raw);
        let entity = EntityId::new(raw).ok_or(NetcodeError::ZeroEntityId)?;
        let component_count = reader.read_count("components", MAX_COMPONENTS_PER_ENTITY)?;
        let components = decode_component_map(reader, component_count)?;
        entities.insert(entity, components);
    }
    let snapshot = ReplicationSnapshot { tick, entities };
    snapshot.validate()?;
    Ok(snapshot)
}

pub(super) fn decode_delta_payload(reader: &mut Reader<'_>) -> Result<SnapshotDelta, NetcodeError> {
    let base_tick = reader.read_varint()?;
    let tick = reader.read_varint()?;

    let removed_count = reader.read_count("removed entities", MAX_SNAPSHOT_ENTITIES)?;
    let mut removed_entities = Vec::with_capacity(removed_count);
    let mut previous: Option<u64> = None;
    for _ in 0..removed_count {
        let raw = reader.read_varint()?;
        if raw == 0 {
            return Err(NetcodeError::ZeroEntityId);
        }
        if let Some(prev) = previous {
            if raw == prev {
                return Err(NetcodeError::DuplicateEntry("removed entity"));
            }
            if raw < prev {
                return Err(NetcodeError::UnsortedEntries("removed entity"));
            }
        }
        previous = Some(raw);
        removed_entities.push(EntityId::new(raw).ok_or(NetcodeError::ZeroEntityId)?);
    }

    let entity_count = reader.read_count("delta entities", MAX_SNAPSHOT_ENTITIES)?;
    let mut entities = BTreeMap::new();
    let mut previous_entity: Option<u64> = None;
    for _ in 0..entity_count {
        let raw = decode_entity_id(reader, previous_entity)?;
        previous_entity = Some(raw);
        let entity = EntityId::new(raw).ok_or(NetcodeError::ZeroEntityId)?;

        let added_count = reader.read_count("added components", MAX_COMPONENTS_PER_ENTITY)?;
        let added = decode_component_map(reader, added_count)?;
        let modified_count = reader.read_count("modified components", MAX_COMPONENTS_PER_ENTITY)?;
        let modified = decode_component_map(reader, modified_count)?;
        let removed_component_count =
            reader.read_count("removed components", MAX_COMPONENTS_PER_ENTITY)?;
        let mut removed_components = Vec::with_capacity(removed_component_count);
        let mut previous_name: Option<String> = None;
        for _ in 0..removed_component_count {
            let name = decode_component_name(reader)?;
            check_ascending(previous_name.as_deref(), &name, "removed component")?;
            previous_name = Some(name.clone());
            removed_components.push(name);
        }
        entities.insert(
            entity,
            EntityDelta {
                added,
                modified,
                removed_components,
            },
        );
    }

    let delta = SnapshotDelta {
        base_tick,
        tick,
        removed_entities,
        entities,
    };
    delta.validate_structure()?;
    Ok(delta)
}
