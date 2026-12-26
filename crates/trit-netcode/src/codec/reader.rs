//! Reader primitive, value budget and value decoding.
//!
//! Split out of `codec.rs` in round 107; same code, own module.

use super::*;

// ---------------------------------------------------------------------------
// Reader and primitive decodings
// ---------------------------------------------------------------------------

pub(super) struct Reader<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) pos: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub(super) fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    pub(super) fn read_u8(&mut self) -> Result<u8, NetcodeError> {
        let byte = *self.bytes.get(self.pos).ok_or(NetcodeError::Truncated)?;
        self.pos += 1;
        Ok(byte)
    }

    pub(super) fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], NetcodeError> {
        let end = self.pos.checked_add(len).ok_or(NetcodeError::Truncated)?;
        if end > self.bytes.len() {
            return Err(NetcodeError::Truncated);
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub(super) fn read_varint(&mut self) -> Result<u64, NetcodeError> {
        let mut value = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.read_u8()?;
            if shift == 63 {
                // Tenth byte: only bit 63 may be set, and it cannot be zero
                // (that would be an overlong encoding).
                if byte != 1 {
                    return Err(NetcodeError::InvalidVarint);
                }
                value |= 1u64 << 63;
                return Ok(value);
            }
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                if byte == 0 && shift > 0 {
                    return Err(NetcodeError::InvalidVarint);
                }
                return Ok(value);
            }
            shift += 7;
        }
    }

    pub(super) fn read_zigzag(&mut self) -> Result<i64, NetcodeError> {
        Ok(zigzag_decode(self.read_varint()?))
    }

    pub(super) fn read_len(
        &mut self,
        what: &'static str,
        hard_limit: usize,
    ) -> Result<usize, NetcodeError> {
        let raw = self.read_varint()?;
        if raw > hard_limit as u64 {
            return Err(NetcodeError::LengthLimit {
                what,
                limit: hard_limit,
            });
        }
        Ok(raw as usize)
    }

    /// Reads a count and rejects it when the remaining input cannot possibly
    /// hold that many entries (every entry takes at least one byte).
    pub(super) fn read_count(
        &mut self,
        what: &'static str,
        hard_limit: usize,
    ) -> Result<usize, NetcodeError> {
        let count = self.read_len(what, hard_limit)?;
        if count > self.remaining() {
            return Err(NetcodeError::Truncated);
        }
        Ok(count)
    }
}

pub(super) fn check_ascending(
    previous: Option<&str>,
    current: &str,
    what: &'static str,
) -> Result<(), NetcodeError> {
    if let Some(prev) = previous {
        match current.as_bytes().cmp(prev.as_bytes()) {
            Ordering::Equal => return Err(NetcodeError::DuplicateEntry(what)),
            Ordering::Less => return Err(NetcodeError::UnsortedEntries(what)),
            Ordering::Greater => {}
        }
    }
    Ok(())
}

pub(super) fn read_text_bytes<'a>(
    reader: &mut Reader<'a>,
    budget: &mut ValueBudget,
    what: &'static str,
) -> Result<&'a [u8], NetcodeError> {
    let len = reader.read_len(what, MAX_STRING_BYTES)?;
    budget.consume_text(len)?;
    reader.read_bytes(len)
}

pub(super) struct ValueBudget {
    pub(super) nodes: usize,
    pub(super) text_bytes: usize,
}

impl ValueBudget {
    pub(super) fn new() -> Self {
        Self {
            nodes: 0,
            text_bytes: 0,
        }
    }

    pub(super) fn consume_node(&mut self) -> Result<(), NetcodeError> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_VALUE_NODES {
            return Err(NetcodeError::LengthLimit {
                what: "value nodes",
                limit: MAX_VALUE_NODES,
            });
        }
        Ok(())
    }

    pub(super) fn consume_text(&mut self, bytes: usize) -> Result<(), NetcodeError> {
        self.text_bytes = self.text_bytes.saturating_add(bytes);
        if self.text_bytes > MAX_VALUE_TEXT_BYTES {
            return Err(NetcodeError::LengthLimit {
                what: "value text bytes",
                limit: MAX_VALUE_TEXT_BYTES,
            });
        }
        Ok(())
    }
}

pub(super) fn decode_value(
    reader: &mut Reader<'_>,
    depth: usize,
    budget: &mut ValueBudget,
) -> Result<ComponentValue, NetcodeError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(NetcodeError::LengthLimit {
            what: "value depth",
            limit: MAX_VALUE_DEPTH,
        });
    }
    budget.consume_node()?;
    let tag = reader.read_u8()?;
    match tag {
        TAG_NULL => Ok(ComponentValue::Null),
        TAG_BOOL => match reader.read_u8()? {
            0 => Ok(ComponentValue::Bool(false)),
            1 => Ok(ComponentValue::Bool(true)),
            other => Err(NetcodeError::InvalidBool(other)),
        },
        TAG_INT => Ok(ComponentValue::Int(reader.read_zigzag()?)),
        TAG_FLOAT => {
            let mut raw = [0u8; 8];
            raw.copy_from_slice(reader.read_bytes(8)?);
            let number = f64::from_bits(u64::from_le_bytes(raw));
            if !number.is_finite() {
                return Err(NetcodeError::NonFiniteFloat);
            }
            Ok(ComponentValue::Float(number))
        }
        TAG_TEXT => {
            let bytes = read_text_bytes(reader, budget, "string bytes")?;
            let text = std::str::from_utf8(bytes).map_err(|_| NetcodeError::InvalidUtf8)?;
            Ok(ComponentValue::Text(text.to_owned()))
        }
        TAG_VEC3I => Ok(ComponentValue::Vec3i([
            reader.read_zigzag()?,
            reader.read_zigzag()?,
            reader.read_zigzag()?,
        ])),
        TAG_LIST => {
            let count = reader.read_count("list items", MAX_COLLECTION_LEN)?;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(decode_value(reader, depth + 1, budget)?);
            }
            Ok(ComponentValue::List(items))
        }
        TAG_MAP => {
            let count = reader.read_count("map entries", MAX_COLLECTION_LEN)?;
            let mut entries = BTreeMap::new();
            let mut previous: Option<String> = None;
            for _ in 0..count {
                let key_bytes = read_text_bytes(reader, budget, "map key bytes")?;
                let key = std::str::from_utf8(key_bytes)
                    .map_err(|_| NetcodeError::InvalidUtf8)?
                    .to_owned();
                check_ascending(previous.as_deref(), &key, "map key")?;
                let value = decode_value(reader, depth + 1, budget)?;
                entries.insert(key.clone(), value);
                previous = Some(key);
            }
            Ok(ComponentValue::Map(entries))
        }
        other => Err(NetcodeError::UnknownValueTag(other)),
    }
}

pub(super) fn decode_component_name(reader: &mut Reader<'_>) -> Result<String, NetcodeError> {
    let len = reader.read_len("component name bytes", MAX_COMPONENT_NAME_BYTES)?;
    let bytes = reader.read_bytes(len)?;
    let name = std::str::from_utf8(bytes)
        .map_err(|_| NetcodeError::InvalidUtf8)?
        .to_owned();
    if !is_valid_component_name(&name) {
        return Err(NetcodeError::InvalidComponentName(name));
    }
    Ok(name)
}

pub(super) fn decode_component_map(
    reader: &mut Reader<'_>,
    count: usize,
) -> Result<BTreeMap<String, ComponentValue>, NetcodeError> {
    let mut map = BTreeMap::new();
    let mut previous: Option<String> = None;
    for _ in 0..count {
        let name = decode_component_name(reader)?;
        check_ascending(previous.as_deref(), &name, "component")?;
        let mut budget = ValueBudget::new();
        let value = decode_value(reader, 0, &mut budget)?;
        map.insert(name.clone(), value);
        previous = Some(name);
    }
    Ok(map)
}

pub(super) fn decode_entity_id(
    reader: &mut Reader<'_>,
    previous: Option<u64>,
) -> Result<u64, NetcodeError> {
    let raw = reader.read_varint()?;
    if raw == 0 {
        return Err(NetcodeError::ZeroEntityId);
    }
    if let Some(prev) = previous {
        if raw == prev {
            return Err(NetcodeError::DuplicateEntry("entity"));
        }
        if raw < prev {
            return Err(NetcodeError::UnsortedEntries("entity"));
        }
    }
    Ok(raw)
}
