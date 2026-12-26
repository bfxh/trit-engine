//! Payload decoding (`decode_payload`).
//!
//! Split out of `wire.rs` in round 107; same code, own module.

use super::*;

pub(super) fn decode_payload(
    kind: u8,
    payload: &[u8],
    limits: &Limits,
) -> Result<Message, WireError> {
    let mut r = Reader::new(payload);
    let message = match kind {
        TYPE_HELLO => {
            let name = r.string("hello.name", limits.max_name_bytes)?;
            Message::Hello(Hello { name })
        }
        TYPE_JOIN => {
            let client = ClientId::new(r.u64()?);
            let name = r.string("join.name", limits.max_name_bytes)?;
            Message::Join(Join { client, name })
        }
        TYPE_WELCOME => {
            let client = ClientId::new(r.u64()?);
            let body = r.u64()?;
            let session = SessionToken::new(r.u64()?);
            let tick = r.u64()?;
            Message::Welcome(Welcome {
                client,
                body,
                session,
                tick,
            })
        }
        TYPE_INPUT => {
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            let seq = r.u64()?;
            let velocity_mm_s = r.vec3()?;
            let raw_action = r.u8()?;
            let action = Action::from_u8(raw_action).ok_or(WireError::InvalidEnum {
                field: "action",
                value: u64::from(raw_action),
            })?;
            Message::Input(Input {
                client,
                session,
                seq,
                velocity_mm_s,
                action,
            })
        }
        TYPE_SNAPSHOT => {
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            let tick = r.u64()?;
            let snapshot_seq = r.u64()?;
            let count = r.u32()? as usize;
            if count > limits.max_players {
                return Err(WireError::TooManyPlayers {
                    count,
                    limit: limits.max_players,
                });
            }
            let needed = count
                .checked_mul(PLAYER_SNAPSHOT_BYTES)
                .ok_or(WireError::Truncated)?;
            if needed > r.remaining() {
                return Err(WireError::Truncated);
            }
            let mut players = Vec::with_capacity(count);
            for _ in 0..count {
                let client = ClientId::new(r.u64()?);
                let body = r.u64()?;
                let center_mm = r.vec3()?;
                let velocity_mm_s = r.vec3()?;
                let last_seq = r.u64()?;
                let connected = r.bool("snapshot.connected")?;
                players.push(PlayerSnapshot {
                    client,
                    body,
                    center_mm,
                    velocity_mm_s,
                    last_seq,
                    connected,
                });
            }
            Message::Snapshot(Snapshot {
                client,
                session,
                tick,
                snapshot_seq,
                players,
            })
        }
        TYPE_ACK => {
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            let tick = r.u64()?;
            Message::Ack(Ack {
                client,
                session,
                tick,
            })
        }
        TYPE_COMMAND_ACK => {
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            let tick = r.u64()?;
            let processed_seq = r.u64()?;
            let velocity_mm_s = r.vec3()?;
            let clamped = r.bool("command_ack.clamped")?;
            Message::CommandAck(CommandAck {
                client,
                session,
                tick,
                processed_seq,
                velocity_mm_s,
                clamped,
            })
        }
        TYPE_REJECT => {
            let raw_code = r.u8()?;
            let code = RejectCode::from_u8(raw_code).ok_or(WireError::InvalidEnum {
                field: "reject.code",
                value: u64::from(raw_code),
            })?;
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            let detail = r.string("reject.detail", limits.max_detail_bytes)?;
            Message::Reject(Reject {
                code,
                client,
                session,
                detail,
            })
        }
        TYPE_LEAVE => {
            let client = ClientId::new(r.u64()?);
            let session = SessionToken::new(r.u64()?);
            Message::Leave(Leave { client, session })
        }
        other => return Err(WireError::UnknownType(other)),
    };
    r.finish()?;
    Ok(message)
}
