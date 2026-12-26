//! `Writer`, `Reader` and `ValueDecoder` primitives of the scene wire format.
//!
//! Split out of `scene_wire.rs` in round 107; same code, own module.

use super::*;

pub(super) struct Writer {
    pub(super) bytes: Vec<u8>,
}

impl Writer {
    pub(super) fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    pub(super) fn put_u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    pub(super) fn put_bool(&mut self, value: bool) {
        self.bytes.push(u8::from(value));
    }

    pub(super) fn put_u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn put_u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn put_i64(&mut self, value: i64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn put_bytes(&mut self, bytes: &[u8]) -> Result<(), SceneWireError> {
        let len = u32::try_from(bytes.len()).map_err(|_| SceneWireError::FieldTooLarge {
            field: "bytes",
            len: bytes.len(),
            limit: u32::MAX as usize,
        })?;
        self.put_u32(len);
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    pub(super) fn put_str(
        &mut self,
        field: &'static str,
        value: &str,
        max: usize,
    ) -> Result<(), SceneWireError> {
        if value.len() > max {
            return Err(SceneWireError::StringTooLong {
                field,
                len: value.len(),
                limit: max,
            });
        }
        self.put_bytes(value.as_bytes())
    }

    pub(super) fn put_u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn put_socket_addr(&mut self, addr: &SocketAddr) {
        match addr.ip() {
            IpAddr::V4(ip) => {
                self.put_u8(4);
                self.bytes.extend_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                self.put_u8(6);
                self.bytes.extend_from_slice(&ip.octets());
            }
        }
        self.put_u16(addr.port());
    }

    pub(super) fn put_opt_u64(&mut self, value: Option<u64>) {
        match value {
            None => self.put_u8(0),
            Some(value) => {
                self.put_u8(1);
                self.put_u64(value);
            }
        }
    }

    pub(super) fn put_opt_str(
        &mut self,
        field: &'static str,
        value: Option<&str>,
        max: usize,
    ) -> Result<(), SceneWireError> {
        match value {
            None => {
                self.put_u8(0);
                Ok(())
            }
            Some(text) => {
                if text.len() > max {
                    return Err(SceneWireError::StringTooLong {
                        field,
                        len: text.len(),
                        limit: max,
                    });
                }
                self.put_u8(1);
                self.put_str(field, text, max)
            }
        }
    }

    pub(super) fn write_value(&mut self, value: &ComponentValue) -> Result<(), SceneWireError> {
        match value {
            ComponentValue::Null => self.put_u8(0),
            ComponentValue::Bool(flag) => {
                self.put_u8(1);
                self.put_bool(*flag);
            }
            ComponentValue::Int(number) => {
                self.put_u8(2);
                self.put_i64(*number);
            }
            ComponentValue::Float(number) => {
                if !number.is_finite() {
                    return Err(SceneWireError::InvalidValue(
                        "float must be finite".to_owned(),
                    ));
                }
                self.put_u8(3);
                self.put_u64(number.to_bits());
            }
            ComponentValue::Text(text) => {
                self.put_u8(4);
                self.put_str("value.text", text, MAX_STRING_BYTES)?;
            }
            ComponentValue::Vec3i(vector) => {
                self.put_u8(5);
                for axis in vector {
                    self.put_i64(*axis);
                }
            }
            ComponentValue::List(items) => {
                if items.len() > MAX_COLLECTION_LEN {
                    return Err(SceneWireError::InvalidValue(format!(
                        "list has {} items, limit is {MAX_COLLECTION_LEN}",
                        items.len()
                    )));
                }
                self.put_u8(6);
                self.put_u32(items.len() as u32);
                for item in items {
                    self.write_value(item)?;
                }
            }
            ComponentValue::Map(entries) => {
                if entries.len() > MAX_COLLECTION_LEN {
                    return Err(SceneWireError::InvalidValue(format!(
                        "map has {} entries, limit is {MAX_COLLECTION_LEN}",
                        entries.len()
                    )));
                }
                self.put_u8(7);
                self.put_u32(entries.len() as u32);
                for (key, item) in entries {
                    self.put_str("value.key", key, MAX_STRING_BYTES)?;
                    self.write_value(item)?;
                }
            }
        }
        Ok(())
    }
}

pub(super) struct Reader<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) pos: usize,
}

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub(super) fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    pub(super) fn take(&mut self, len: usize) -> Result<&'a [u8], SceneWireError> {
        let end = self.pos.checked_add(len).ok_or(SceneWireError::Truncated)?;
        if end > self.bytes.len() {
            return Err(SceneWireError::Truncated);
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub(super) fn array<const N: usize>(&mut self) -> Result<[u8; N], SceneWireError> {
        let raw = self.take(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(raw);
        Ok(out)
    }

    pub(super) fn u8(&mut self) -> Result<u8, SceneWireError> {
        Ok(self.take(1)?[0])
    }

    pub(super) fn bool(&mut self, field: &'static str) -> Result<bool, SceneWireError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(SceneWireError::InvalidBool {
                field,
                value: other,
            }),
        }
    }

    pub(super) fn u32(&mut self) -> Result<u32, SceneWireError> {
        Ok(u32::from_le_bytes(self.array::<4>()?))
    }

    pub(super) fn u64(&mut self) -> Result<u64, SceneWireError> {
        Ok(u64::from_le_bytes(self.array::<8>()?))
    }

    pub(super) fn i64(&mut self) -> Result<i64, SceneWireError> {
        Ok(i64::from_le_bytes(self.array::<8>()?))
    }

    pub(super) fn string(
        &mut self,
        field: &'static str,
        max: usize,
    ) -> Result<String, SceneWireError> {
        let len = self.u32()? as usize;
        if len > max {
            return Err(SceneWireError::StringTooLong {
                field,
                len,
                limit: max,
            });
        }
        let raw = self.take(len)?;
        let text = std::str::from_utf8(raw).map_err(|_| SceneWireError::InvalidUtf8 { field })?;
        Ok(text.to_owned())
    }

    pub(super) fn opt_u64(&mut self) -> Result<Option<u64>, SceneWireError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.u64()?)),
            other => Err(SceneWireError::InvalidBool {
                field: "optional.seq",
                value: other,
            }),
        }
    }

    pub(super) fn opt_string(
        &mut self,
        field: &'static str,
        max: usize,
    ) -> Result<Option<String>, SceneWireError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.string(field, max)?)),
            other => Err(SceneWireError::InvalidBool {
                field,
                value: other,
            }),
        }
    }

    pub(super) fn u16(&mut self) -> Result<u16, SceneWireError> {
        Ok(u16::from_le_bytes(self.array::<2>()?))
    }

    pub(super) fn socket_addr(
        &mut self,
        field: &'static str,
    ) -> Result<SocketAddr, SceneWireError> {
        let family = self.u8()?;
        let ip = match family {
            4 => {
                let raw = self.array::<4>()?;
                IpAddr::V4(Ipv4Addr::from(raw))
            }
            6 => {
                let raw = self.array::<16>()?;
                IpAddr::V6(Ipv6Addr::from(raw))
            }
            other => {
                return Err(SceneWireError::InvalidField {
                    field,
                    detail: format!("unknown address family {other}"),
                });
            }
        };
        let port = self.u16()?;
        Ok(SocketAddr::new(ip, port))
    }

    pub(super) fn finish(&self) -> Result<(), SceneWireError> {
        let extra = self.remaining();
        if extra == 0 {
            Ok(())
        } else {
            Err(SceneWireError::TrailingPayload { extra })
        }
    }
}

pub(super) struct ValueDecoder {
    pub(super) nodes: usize,
    pub(super) text_bytes: usize,
}

impl ValueDecoder {
    pub(super) fn new() -> Self {
        Self {
            nodes: 0,
            text_bytes: 0,
        }
    }

    pub(super) fn count_node(&mut self) -> Result<(), SceneWireError> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > MAX_VALUE_NODES {
            return Err(SceneWireError::InvalidValue(format!(
                "component value exceeds {MAX_VALUE_NODES} nodes"
            )));
        }
        Ok(())
    }

    pub(super) fn text(
        &mut self,
        reader: &mut Reader<'_>,
        field: &'static str,
    ) -> Result<String, SceneWireError> {
        let len = reader.u32()? as usize;
        if len > MAX_STRING_BYTES {
            return Err(SceneWireError::StringTooLong {
                field,
                len,
                limit: MAX_STRING_BYTES,
            });
        }
        self.text_bytes = self.text_bytes.saturating_add(len);
        if self.text_bytes > MAX_VALUE_TEXT_BYTES {
            return Err(SceneWireError::InvalidValue(format!(
                "component value exceeds {MAX_VALUE_TEXT_BYTES} text bytes"
            )));
        }
        let raw = reader.take(len)?;
        let text = std::str::from_utf8(raw).map_err(|_| SceneWireError::InvalidUtf8 { field })?;
        Ok(text.to_owned())
    }

    pub(super) fn value(
        &mut self,
        reader: &mut Reader<'_>,
        depth: usize,
    ) -> Result<ComponentValue, SceneWireError> {
        if depth > MAX_VALUE_DEPTH {
            return Err(SceneWireError::InvalidValue(format!(
                "component value nesting exceeds {MAX_VALUE_DEPTH}"
            )));
        }
        self.count_node()?;
        let tag = reader.u8()?;
        match tag {
            0 => Ok(ComponentValue::Null),
            1 => Ok(ComponentValue::Bool(reader.bool("value.bool")?)),
            2 => Ok(ComponentValue::Int(reader.i64()?)),
            3 => {
                let bits = reader.u64()?;
                let number = f64::from_bits(bits);
                if number.is_finite() {
                    Ok(ComponentValue::Float(number))
                } else {
                    Err(SceneWireError::InvalidValue(
                        "float must be finite".to_owned(),
                    ))
                }
            }
            4 => Ok(ComponentValue::Text(self.text(reader, "value.text")?)),
            5 => Ok(ComponentValue::Vec3i([
                reader.i64()?,
                reader.i64()?,
                reader.i64()?,
            ])),
            6 => {
                let count = reader.u32()? as usize;
                if count > MAX_COLLECTION_LEN {
                    return Err(SceneWireError::InvalidValue(format!(
                        "list has {count} items, limit is {MAX_COLLECTION_LEN}"
                    )));
                }
                let mut items = Vec::with_capacity(count.min(MAX_COLLECTION_LEN));
                for _ in 0..count {
                    items.push(self.value(reader, depth + 1)?);
                }
                Ok(ComponentValue::List(items))
            }
            7 => {
                let count = reader.u32()? as usize;
                if count > MAX_COLLECTION_LEN {
                    return Err(SceneWireError::InvalidValue(format!(
                        "map has {count} entries, limit is {MAX_COLLECTION_LEN}"
                    )));
                }
                let mut entries = BTreeMap::new();
                for _ in 0..count {
                    let key = self.text(reader, "value.key")?;
                    let value = self.value(reader, depth + 1)?;
                    if entries.insert(key, value).is_some() {
                        return Err(SceneWireError::InvalidValue(
                            "duplicate map key in component value".to_owned(),
                        ));
                    }
                }
                Ok(ComponentValue::Map(entries))
            }
            other => Err(SceneWireError::UnknownValueTag(other)),
        }
    }
}
