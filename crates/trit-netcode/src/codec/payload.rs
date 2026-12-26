//! Top-level snapshot encode / decode entry points.
//!
//! Split out of `codec.rs` in round 107; same code, own module.

use super::*;

/// Encodes a full snapshot into canonical wire bytes.
///
/// The snapshot is validated first; invalid names or values are rejected. The
/// output is deterministic (same snapshot, same bytes) and must fit in
/// [`MAX_SNAPSHOT_BYTES`], otherwise [`NetcodeError::SnapshotTooLarge`] is
/// returned.
pub fn encode_full(snapshot: &ReplicationSnapshot) -> Result<Vec<u8>, NetcodeError> {
    snapshot.validate()?;
    let mut writer = Writer::new(SnapshotKind::Full);
    writer.put_varint(snapshot.tick);
    writer.put_len(snapshot.entities.len());
    for (entity, components) in &snapshot.entities {
        writer.put_varint(entity.get());
        writer.put_len(components.len());
        for (name, value) in components {
            write_name(&mut writer, name);
            encode_value(&mut writer, value)?;
        }
        writer.check_limit()?;
    }
    writer.finish()
}

/// Encodes a delta into canonical wire bytes.
///
/// The delta structure, component names and component values are validated
/// first (see [`SnapshotDelta::apply`] for the structural rules). The output is
/// deterministic and must fit in [`MAX_SNAPSHOT_BYTES`].
pub fn encode_delta(delta: &SnapshotDelta) -> Result<Vec<u8>, NetcodeError> {
    delta.validate_structure()?;
    let mut writer = Writer::new(SnapshotKind::Delta);
    writer.put_varint(delta.base_tick);
    writer.put_varint(delta.tick);
    writer.put_len(delta.removed_entities.len());
    for entity in &delta.removed_entities {
        writer.put_varint(entity.get());
    }
    writer.put_len(delta.entities.len());
    for (entity, entity_delta) in &delta.entities {
        writer.put_varint(entity.get());
        writer.put_len(entity_delta.added.len());
        for (name, value) in &entity_delta.added {
            write_name(&mut writer, name);
            encode_value(&mut writer, value)?;
        }
        writer.put_len(entity_delta.modified.len());
        for (name, value) in &entity_delta.modified {
            write_name(&mut writer, name);
            encode_value(&mut writer, value)?;
        }
        writer.put_len(entity_delta.removed_components.len());
        for name in &entity_delta.removed_components {
            write_name(&mut writer, name);
        }
        writer.check_limit()?;
    }
    writer.finish()
}

/// Decodes an arbitrary full or delta message.
///
/// Rejects input larger than [`MAX_SNAPSHOT_BYTES`] before parsing, checks the
/// header, strictly decodes the payload and finally rejects trailing bytes.
pub fn decode_encoded(bytes: &[u8]) -> Result<DecodedSnapshot, NetcodeError> {
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(NetcodeError::SnapshotTooLarge {
            bytes: bytes.len(),
            limit: MAX_SNAPSHOT_BYTES,
        });
    }
    let mut reader = Reader::new(bytes);
    let kind = parse_header(&mut reader)?;
    let decoded = match kind {
        SnapshotKind::Full => DecodedSnapshot::Full(decode_full_payload(&mut reader)?),
        SnapshotKind::Delta => DecodedSnapshot::Delta(decode_delta_payload(&mut reader)?),
    };
    if reader.remaining() != 0 {
        return Err(NetcodeError::TrailingBytes(reader.remaining()));
    }
    Ok(decoded)
}

/// Decodes wire bytes that must contain a full snapshot.
///
/// Returns [`NetcodeError::UnexpectedKind`] when the bytes are a well-formed
/// delta.
pub fn decode_full(bytes: &[u8]) -> Result<ReplicationSnapshot, NetcodeError> {
    match decode_encoded(bytes)? {
        DecodedSnapshot::Full(snapshot) => Ok(snapshot),
        DecodedSnapshot::Delta(_) => Err(NetcodeError::UnexpectedKind {
            expected: SnapshotKind::Full,
            got: SnapshotKind::Delta,
        }),
    }
}

/// Decodes wire bytes that must contain a delta.
///
/// Returns [`NetcodeError::UnexpectedKind`] when the bytes are a well-formed
/// full snapshot.
pub fn decode_delta(bytes: &[u8]) -> Result<SnapshotDelta, NetcodeError> {
    match decode_encoded(bytes)? {
        DecodedSnapshot::Delta(delta) => Ok(delta),
        DecodedSnapshot::Full(_) => Err(NetcodeError::UnexpectedKind {
            expected: SnapshotKind::Delta,
            got: SnapshotKind::Full,
        }),
    }
}
