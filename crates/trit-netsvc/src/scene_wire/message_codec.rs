//! Encode/decode functions for client and server scene messages.
//!
//! Split out of `scene_wire.rs` in round 107; same code, own module.

use super::*;

/// Encodes one client-to-server message into a complete scene frame.
///
/// `session` is written into the wire frame for `Input`, `Ack`, `RequestFull`
/// and `Leave`; it is ignored for `Join`, which is sent before a session
/// exists (the returned session token from [`decode_client_message`] is
/// [`SceneSessionToken::NONE`]). The token is not validated here: the server
/// compares it against the connection's bound session and answers a mismatch
/// with [`SceneRejectCode::BadSession`].
///
/// `Input::payload` must pass [`ComponentValue::validate`]; its encoding is
/// the tagged format used by this protocol: tag bytes `0 Null`, `1 Bool`,
/// `2 Int(i64 LE)`, `3 Float(f64 LE bits, finite)`, `4 Text(u32 len + UTF-8)`,
/// `5 Vec3i(3 x i64 LE)`, `6 List(u32 count + values)` and `7 Map(u32 count +
/// (key string, value) pairs)`.
///
/// Errors: [`SceneWireError::StringTooLong`] for an oversized name,
/// [`SceneWireError::InvalidValue`] for an invalid payload and
/// [`SceneWireError::FrameTooLarge`] when the frame exceeds
/// [`MAX_SCENE_FRAME_BYTES`].
pub fn encode_client_message(
    message: &ClientMessage,
    session: SceneSessionToken,
) -> Result<Vec<u8>, SceneWireError> {
    let mut writer = Writer::new();
    let kind = match message {
        ClientMessage::Join { name } => {
            writer.put_str("join.name", name, MAX_SCENE_NAME_BYTES)?;
            KIND_JOIN
        }
        ClientMessage::Input { seq, payload } => {
            payload
                .validate()
                .map_err(|error| SceneWireError::InvalidValue(error.to_string()))?;
            writer.put_u64(session.get());
            writer.put_u64(*seq);
            writer.write_value(payload)?;
            KIND_INPUT
        }
        ClientMessage::Ack { tick } => {
            writer.put_u64(session.get());
            writer.put_u64(*tick);
            KIND_ACK
        }
        ClientMessage::RequestFull => {
            writer.put_u64(session.get());
            KIND_REQUEST_FULL
        }
        ClientMessage::Leave => {
            writer.put_u64(session.get());
            KIND_LEAVE
        }
        ClientMessage::JoinResume { name, resume_tick } => {
            writer.put_str("join.name", name, MAX_SCENE_NAME_BYTES)?;
            writer.put_u64(*resume_tick);
            KIND_JOIN_RESUME
        }
        ClientMessage::UdpOffer { addr } => {
            writer.put_u64(session.get());
            writer.put_socket_addr(addr);
            KIND_UDP_OFFER
        }
        ClientMessage::UdpDisable => {
            writer.put_u64(session.get());
            KIND_UDP_DISABLE
        }
    };
    finish_frame(kind, &writer.bytes)
}

/// Decodes one complete client-to-server scene frame.
///
/// Returns the session token carried by the frame (for `Join` the value is
/// always [`SceneSessionToken::NONE`]) and the decoded message. Rejects
/// trailing frame bytes, trailing payload bytes, invalid UTF-8, invalid
/// component values and every other violation with a [`SceneWireError`].
pub fn decode_client_message(
    bytes: &[u8],
) -> Result<(SceneSessionToken, ClientMessage), SceneWireError> {
    let (kind, payload) = parse_frame(bytes)?;
    if !is_client_kind(kind) {
        return Err(SceneWireError::WrongDirection { kind });
    }
    let mut reader = Reader::new(payload);
    let decoded = match kind {
        KIND_JOIN => {
            let name = reader.string("join.name", MAX_SCENE_NAME_BYTES)?;
            (SceneSessionToken::NONE, ClientMessage::Join { name })
        }
        KIND_INPUT => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            let seq = reader.u64()?;
            let mut decoder = ValueDecoder::new();
            let payload = decoder.value(&mut reader, 0)?;
            payload
                .validate()
                .map_err(|error| SceneWireError::InvalidValue(error.to_string()))?;
            (session, ClientMessage::Input { seq, payload })
        }
        KIND_ACK => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            let tick = reader.u64()?;
            (session, ClientMessage::Ack { tick })
        }
        KIND_REQUEST_FULL => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            (session, ClientMessage::RequestFull)
        }
        KIND_LEAVE => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            (session, ClientMessage::Leave)
        }
        KIND_JOIN_RESUME => {
            let name = reader.string("join.name", MAX_SCENE_NAME_BYTES)?;
            let resume_tick = reader.u64()?;
            (
                SceneSessionToken::NONE,
                ClientMessage::JoinResume { name, resume_tick },
            )
        }
        KIND_UDP_OFFER => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            let addr = reader.socket_addr("udp_offer.addr")?;
            (session, ClientMessage::UdpOffer { addr })
        }
        KIND_UDP_DISABLE => {
            let session = SceneSessionToken::from_raw(reader.u64()?);
            (session, ClientMessage::UdpDisable)
        }
        other => return Err(SceneWireError::WrongDirection { kind: other }),
    };
    reader.finish()?;
    Ok(decoded)
}

/// Encodes one server-to-client message into a complete scene frame.
///
/// Errors: [`SceneWireError::InvalidField`] for a zero client id or session
/// token on `Welcome` or an empty snapshot payload,
/// [`SceneWireError::FieldTooLarge`] when the encoded snapshot exceeds
/// `trit_netcode::MAX_SNAPSHOT_BYTES`, [`SceneWireError::StringTooLong`] for
/// an oversized error or reject text and [`SceneWireError::FrameTooLarge`]
/// when the whole frame exceeds [`MAX_SCENE_FRAME_BYTES`].
pub fn encode_server_message(message: &ServerMessage) -> Result<Vec<u8>, SceneWireError> {
    let mut writer = Writer::new();
    let kind = match message {
        ServerMessage::Welcome(welcome) => {
            if !welcome.client_id.is_valid() {
                return Err(SceneWireError::InvalidField {
                    field: "welcome.client_id",
                    detail: "client id must be non-zero".to_owned(),
                });
            }
            if !welcome.session.is_valid() {
                return Err(SceneWireError::InvalidField {
                    field: "welcome.session",
                    detail: "session token must be non-zero".to_owned(),
                });
            }
            writer.put_u64(welcome.client_id.get());
            writer.put_u64(welcome.session.get());
            writer.put_bool(welcome.resumed);
            writer.put_u64(welcome.tick);
            KIND_WELCOME
        }
        ServerMessage::Snapshot(snapshot) => {
            if snapshot.encoded.is_empty() {
                return Err(SceneWireError::InvalidField {
                    field: "snapshot.encoded",
                    detail: "encoded snapshot must not be empty".to_owned(),
                });
            }
            if snapshot.encoded.len() > MAX_SNAPSHOT_BYTES {
                return Err(SceneWireError::FieldTooLarge {
                    field: "snapshot.encoded",
                    len: snapshot.encoded.len(),
                    limit: MAX_SNAPSHOT_BYTES,
                });
            }
            writer.put_u64(snapshot.tick);
            writer.put_u64(snapshot.acked_input_seq);
            writer.put_bytes(&snapshot.encoded)?;
            KIND_SNAPSHOT
        }
        ServerMessage::CommandAck(ack) => {
            writer.put_u64(ack.seq);
            writer.put_bool(ack.accepted);
            writer.put_opt_str(
                "command_ack.error",
                ack.error.as_deref(),
                MAX_SCENE_TEXT_BYTES,
            )?;
            KIND_COMMAND_ACK
        }
        ServerMessage::Reject(rejection) => {
            writer.put_opt_u64(rejection.seq);
            writer.put_u8(rejection.code.to_u8());
            writer.put_str("reject.message", &rejection.message, MAX_SCENE_TEXT_BYTES)?;
            KIND_REJECT
        }
        ServerMessage::UdpAccept { conn_id, addr } => {
            if *conn_id == 0 {
                return Err(SceneWireError::InvalidField {
                    field: "udp_accept.conn_id",
                    detail: "connection id must be non-zero".to_owned(),
                });
            }
            writer.put_u64(*conn_id);
            writer.put_socket_addr(addr);
            KIND_UDP_ACCEPT
        }
        ServerMessage::UdpDisable => KIND_SERVER_UDP_DISABLE,
    };
    finish_frame(kind, &writer.bytes)
}

/// Decodes one complete server-to-client scene frame.
///
/// Rejects every malformed frame, a zero client id or session token in
/// `Welcome`, an unknown reject code, an oversized snapshot or text, trailing
/// bytes and invalid UTF-8 with a [`SceneWireError`].
pub fn decode_server_message(bytes: &[u8]) -> Result<ServerMessage, SceneWireError> {
    let (kind, payload) = parse_frame(bytes)?;
    if !is_server_kind(kind) {
        return Err(SceneWireError::WrongDirection { kind });
    }
    let mut reader = Reader::new(payload);
    let decoded = match kind {
        KIND_WELCOME => {
            let raw_client = reader.u64()?;
            let client_id =
                SceneClientId::new(raw_client).ok_or_else(|| SceneWireError::InvalidField {
                    field: "welcome.client_id",
                    detail: "client id must be non-zero".to_owned(),
                })?;
            let raw_session = reader.u64()?;
            let session = SceneSessionToken::new(raw_session).ok_or_else(|| {
                SceneWireError::InvalidField {
                    field: "welcome.session",
                    detail: "session token must be non-zero".to_owned(),
                }
            })?;
            let resumed = reader.bool("welcome.resumed")?;
            let tick = reader.u64()?;
            ServerMessage::Welcome(SceneWelcome {
                client_id,
                session,
                resumed,
                tick,
            })
        }
        KIND_SNAPSHOT => {
            let tick = reader.u64()?;
            let acked_input_seq = reader.u64()?;
            let len = reader.u32()? as usize;
            if len > MAX_SNAPSHOT_BYTES {
                return Err(SceneWireError::FieldTooLarge {
                    field: "snapshot.encoded",
                    len,
                    limit: MAX_SNAPSHOT_BYTES,
                });
            }
            let encoded = reader.take(len)?.to_vec();
            ServerMessage::Snapshot(SceneSnapshot {
                tick,
                acked_input_seq,
                encoded,
            })
        }
        KIND_COMMAND_ACK => {
            let seq = reader.u64()?;
            let accepted = reader.bool("command_ack.accepted")?;
            let error = reader.opt_string("command_ack.error", MAX_SCENE_TEXT_BYTES)?;
            ServerMessage::CommandAck(SceneCommandAck {
                seq,
                accepted,
                error,
            })
        }
        KIND_REJECT => {
            let seq = reader.opt_u64()?;
            let raw_code = reader.u8()?;
            let code = SceneRejectCode::from_u8(raw_code)
                .ok_or(SceneWireError::UnknownRejectCode(raw_code))?;
            let message = reader.string("reject.message", MAX_SCENE_TEXT_BYTES)?;
            ServerMessage::Reject(SceneRejection { seq, code, message })
        }
        KIND_UDP_ACCEPT => {
            let conn_id = reader.u64()?;
            if conn_id == 0 {
                return Err(SceneWireError::InvalidField {
                    field: "udp_accept.conn_id",
                    detail: "connection id must be non-zero".to_owned(),
                });
            }
            let addr = reader.socket_addr("udp_accept.addr")?;
            ServerMessage::UdpAccept { conn_id, addr }
        }
        KIND_SERVER_UDP_DISABLE => ServerMessage::UdpDisable,
        other => return Err(SceneWireError::WrongDirection { kind: other }),
    };
    reader.finish()?;
    Ok(decoded)
}
