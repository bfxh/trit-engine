//! Payload encoders, primitive writers and `Reader`.
//!
//! Split out of `wire.rs` in round 107; same code, own module.

use super::*;

pub(super) fn encode_payload(message: &Message, out: &mut Vec<u8>) {
    match message {
        Message::Hello(hello) => put_str(out, &hello.name),
        Message::Join(join) => {
            put_u64(out, join.client.get());
            put_str(out, &join.name);
        }
        Message::Welcome(welcome) => {
            put_u64(out, welcome.client.get());
            put_u64(out, welcome.body);
            put_u64(out, welcome.session.get());
            put_u64(out, welcome.tick);
        }
        Message::Input(input) => {
            put_u64(out, input.client.get());
            put_u64(out, input.session.get());
            put_u64(out, input.seq);
            put_vec3(out, input.velocity_mm_s);
            out.push(input.action.to_u8());
        }
        Message::Snapshot(snapshot) => {
            put_u64(out, snapshot.client.get());
            put_u64(out, snapshot.session.get());
            put_u64(out, snapshot.tick);
            put_u64(out, snapshot.snapshot_seq);
            let count = u32::try_from(snapshot.players.len()).unwrap_or(u32::MAX);
            put_u32(out, count);
            for player in &snapshot.players {
                put_u64(out, player.client.get());
                put_u64(out, player.body);
                put_vec3(out, player.center_mm);
                put_vec3(out, player.velocity_mm_s);
                put_u64(out, player.last_seq);
                out.push(u8::from(player.connected));
            }
        }
        Message::Ack(ack) => {
            put_u64(out, ack.client.get());
            put_u64(out, ack.session.get());
            put_u64(out, ack.tick);
        }
        Message::CommandAck(ack) => {
            put_u64(out, ack.client.get());
            put_u64(out, ack.session.get());
            put_u64(out, ack.tick);
            put_u64(out, ack.processed_seq);
            put_vec3(out, ack.velocity_mm_s);
            out.push(u8::from(ack.clamped));
        }
        Message::Reject(reject) => {
            out.push(reject.code.to_u8());
            put_u64(out, reject.client.get());
            put_u64(out, reject.session.get());
            put_str(out, &reject.detail);
        }
        Message::Leave(leave) => {
            put_u64(out, leave.client.get());
            put_u64(out, leave.session.get());
        }
    }
}

pub(super) fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn put_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

pub(super) fn put_vec3(out: &mut Vec<u8>, value: [i64; 3]) {
    for component in value {
        put_i64(out, component);
    }
}

pub(super) fn put_str(out: &mut Vec<u8>, value: &str) {
    let len = u32::try_from(value.len()).unwrap_or(u32::MAX);
    put_u32(out, len);
    out.extend_from_slice(value.as_bytes());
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

    pub(super) fn take(&mut self, len: usize) -> Result<&'a [u8], WireError> {
        let end = self.pos.checked_add(len).ok_or(WireError::Truncated)?;
        if end > self.bytes.len() {
            return Err(WireError::Truncated);
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub(super) fn array<const N: usize>(&mut self) -> Result<[u8; N], WireError> {
        let raw = self.take(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(raw);
        Ok(out)
    }

    pub(super) fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    pub(super) fn bool(&mut self, field: &'static str) -> Result<bool, WireError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(WireError::InvalidEnum {
                field,
                value: u64::from(other),
            }),
        }
    }

    pub(super) fn u32(&mut self) -> Result<u32, WireError> {
        Ok(u32::from_le_bytes(self.array::<4>()?))
    }

    pub(super) fn u64(&mut self) -> Result<u64, WireError> {
        Ok(u64::from_le_bytes(self.array::<8>()?))
    }

    pub(super) fn i64(&mut self) -> Result<i64, WireError> {
        Ok(i64::from_le_bytes(self.array::<8>()?))
    }

    pub(super) fn vec3(&mut self) -> Result<[i64; 3], WireError> {
        Ok([self.i64()?, self.i64()?, self.i64()?])
    }

    pub(super) fn string(&mut self, field: &'static str, max: usize) -> Result<String, WireError> {
        let len = self.u32()? as usize;
        if len > max {
            return Err(WireError::StringTooLong {
                field,
                len,
                limit: max,
            });
        }
        let raw = self.take(len)?;
        let text = std::str::from_utf8(raw).map_err(|_| WireError::InvalidUtf8 { field })?;
        Ok(text.to_owned())
    }

    pub(super) fn finish(&self) -> Result<(), WireError> {
        let extra = self.remaining();
        if extra == 0 {
            Ok(())
        } else {
            Err(WireError::TrailingPayload { extra })
        }
    }
}
