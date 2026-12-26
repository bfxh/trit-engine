//! `tests` for `scene_wire.rs`, split out in round 106: same tests,
//! same module path, the production file stays readable.

use super::*;

fn map(pairs: &[(&str, ComponentValue)]) -> ComponentValue {
    ComponentValue::Map(
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect(),
    )
}

fn session(raw: u64) -> SceneSessionToken {
    SceneSessionToken::new(raw).expect("non-zero session")
}

#[test]
fn client_messages_round_trip_and_validate() {
    let payload = map(&[
        ("a", ComponentValue::Null),
        ("b", ComponentValue::Bool(true)),
        ("c", ComponentValue::Int(-9)),
        ("d", ComponentValue::float(0.5).unwrap()),
        ("e", ComponentValue::Text("hé".to_owned())),
        ("f", ComponentValue::Vec3i([1, -2, 3])),
        (
            "g",
            ComponentValue::List(vec![
                ComponentValue::Int(1),
                map(&[("k", ComponentValue::Text("v".to_owned()))]),
            ]),
        ),
    ]);
    let cases = [
        (
            session(7),
            ClientMessage::Join {
                name: "alice".to_owned(),
            },
        ),
        (session(7), ClientMessage::Input { seq: 42, payload }),
        (session(7), ClientMessage::Ack { tick: 99 }),
        (session(7), ClientMessage::RequestFull),
        (session(7), ClientMessage::Leave),
    ];
    for (token, message) in cases {
        let bytes = encode_client_message(&message, token).expect("encode");
        let (decoded_session, decoded) = decode_client_message(&bytes).expect("decode");
        assert_eq!(decoded, message);
        match message {
            ClientMessage::Join { .. } => assert_eq!(decoded_session, SceneSessionToken::NONE),
            _ => assert_eq!(decoded_session, token),
        }
    }
}

#[test]
fn server_messages_round_trip() {
    let cases = [
        ServerMessage::Welcome(SceneWelcome {
            client_id: SceneClientId::new(1).unwrap(),
            session: session(2),
            resumed: true,
            tick: 17,
        }),
        ServerMessage::Snapshot(SceneSnapshot {
            tick: 5,
            acked_input_seq: 3,
            encoded: vec![0xde, 0xad, 0xbe, 0xef],
        }),
        ServerMessage::CommandAck(SceneCommandAck {
            seq: 9,
            accepted: false,
            error: Some("boom".to_owned()),
        }),
        ServerMessage::CommandAck(SceneCommandAck {
            seq: 10,
            accepted: true,
            error: None,
        }),
        ServerMessage::Reject(SceneRejection {
            seq: Some(4),
            code: SceneRejectCode::StaleSequence,
            message: "stale".to_owned(),
        }),
        ServerMessage::Reject(SceneRejection {
            seq: None,
            code: SceneRejectCode::ServerFull,
            message: "server full".to_owned(),
        }),
    ];
    for message in cases {
        let bytes = encode_server_message(&message).expect("encode");
        let decoded = decode_server_message(&bytes).expect("decode");
        assert_eq!(decoded, message);
    }
}

#[test]
fn encode_rejects_invalid_fields() {
    assert_eq!(
        encode_client_message(
            &ClientMessage::Join {
                name: "a".repeat(MAX_SCENE_NAME_BYTES + 1),
            },
            session(1),
        ),
        Err(SceneWireError::StringTooLong {
            field: "join.name",
            len: MAX_SCENE_NAME_BYTES + 1,
            limit: MAX_SCENE_NAME_BYTES,
        })
    );
    assert!(matches!(
        encode_client_message(
            &ClientMessage::Input {
                seq: 1,
                payload: ComponentValue::Float(f64::NAN),
            },
            session(1),
        ),
        Err(SceneWireError::InvalidValue(_))
    ));
    assert!(matches!(
        encode_server_message(&ServerMessage::Welcome(SceneWelcome {
            client_id: SceneClientId::NONE,
            session: session(1),
            resumed: false,
            tick: 0,
        })),
        Err(SceneWireError::InvalidField {
            field: "welcome.client_id",
            ..
        })
    ));
    assert!(matches!(
        encode_server_message(&ServerMessage::Welcome(SceneWelcome {
            client_id: SceneClientId::new(1).unwrap(),
            session: SceneSessionToken::NONE,
            resumed: false,
            tick: 0,
        })),
        Err(SceneWireError::InvalidField {
            field: "welcome.session",
            ..
        })
    ));
    assert!(matches!(
        encode_server_message(&ServerMessage::Snapshot(SceneSnapshot {
            tick: 0,
            acked_input_seq: 0,
            encoded: Vec::new(),
        })),
        Err(SceneWireError::InvalidField {
            field: "snapshot.encoded",
            ..
        })
    ));
    assert!(matches!(
        encode_server_message(&ServerMessage::Reject(SceneRejection {
            seq: None,
            code: SceneRejectCode::ServerFull,
            message: "x".repeat(MAX_SCENE_TEXT_BYTES + 1),
        })),
        Err(SceneWireError::StringTooLong {
            field: "reject.message",
            ..
        })
    ));
    assert!(matches!(
        encode_raw_frame(1, &vec![0u8; MAX_SCENE_FRAME_BYTES]),
        Err(SceneWireError::FrameTooLarge { .. })
    ));
}

#[test]
fn header_violations_are_rejected_strictly() {
    let frame = encode_client_message(
        &ClientMessage::Join {
            name: "alice".to_owned(),
        },
        SceneSessionToken::NONE,
    )
    .unwrap();

    let mut bad_magic = frame.clone();
    bad_magic[0] = b'X';
    assert_eq!(
        decode_client_message(&bad_magic),
        Err(SceneWireError::BadMagic { found: *b"XRSC" })
    );

    let mut bad_version = frame.clone();
    bad_version[4] = 2;
    assert_eq!(
        decode_client_message(&bad_version),
        Err(SceneWireError::UnsupportedVersion { found: 2 })
    );

    let mut bad_kind = frame.clone();
    bad_kind[5] = 200;
    // Recompute nothing: unknown kind is rejected before the checksum.
    assert_eq!(
        decode_client_message(&bad_kind),
        Err(SceneWireError::UnknownKind(200))
    );

    let mut bad_checksum = frame.clone();
    bad_checksum[SCENE_HEADER_LEN] ^= 0xff;
    assert!(matches!(
        decode_client_message(&bad_checksum),
        Err(SceneWireError::BadChecksum { .. })
    ));

    assert_eq!(
        decode_client_message(&frame[..SCENE_HEADER_LEN - 1]),
        Err(SceneWireError::Truncated)
    );

    let mut trailing = frame.clone();
    trailing.push(0);
    assert_eq!(
        decode_client_message(&trailing),
        Err(SceneWireError::TrailingBytes { extra: 1 })
    );

    // Declared payload length beyond the frame limit is rejected before
    // any allocation or checksum work.
    let mut huge = frame.clone();
    huge[6..10].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        decode_client_message(&huge),
        Err(SceneWireError::FrameTooLarge { .. })
    ));

    // Payload shorter than declared.
    let mut truncated = frame.clone();
    truncated.pop();
    assert_eq!(
        decode_client_message(&truncated),
        Err(SceneWireError::Truncated)
    );
}

#[test]
fn payload_violations_and_direction_are_rejected() {
    // Trailing payload bytes inside a Join frame.
    let mut payload = Vec::new();
    payload.extend_from_slice(&5u32.to_le_bytes());
    payload.extend_from_slice(b"alice");
    payload.push(0xee);
    let frame = encode_raw_frame(KIND_JOIN, &payload).unwrap();
    assert_eq!(
        decode_client_message(&frame),
        Err(SceneWireError::TrailingPayload { extra: 1 })
    );

    // Invalid UTF-8 in the name.
    let mut payload = Vec::new();
    payload.extend_from_slice(&2u32.to_le_bytes());
    payload.extend_from_slice(&[0xff, 0xfe]);
    let frame = encode_raw_frame(KIND_JOIN, &payload).unwrap();
    assert_eq!(
        decode_client_message(&frame),
        Err(SceneWireError::InvalidUtf8 { field: "join.name" })
    );

    // Declared name longer than the bound.
    let payload = 1000u32.to_le_bytes().to_vec();
    let frame = encode_raw_frame(KIND_JOIN, &payload).unwrap();
    assert_eq!(
        decode_client_message(&frame),
        Err(SceneWireError::StringTooLong {
            field: "join.name",
            len: 1000,
            limit: MAX_SCENE_NAME_BYTES,
        })
    );

    // Unknown component value tag.
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.push(9);
    let frame = encode_raw_frame(KIND_INPUT, &payload).unwrap();
    assert_eq!(
        decode_client_message(&frame),
        Err(SceneWireError::UnknownValueTag(9))
    );

    // Non-finite float inside a component value.
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.push(3);
    payload.extend_from_slice(&f64::INFINITY.to_bits().to_le_bytes());
    let frame = encode_raw_frame(KIND_INPUT, &payload).unwrap();
    assert!(matches!(
        decode_client_message(&frame),
        Err(SceneWireError::InvalidValue(_))
    ));

    // Invalid boolean in CommandAck.
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.push(2);
    payload.push(0);
    let frame = encode_raw_frame(KIND_COMMAND_ACK, &payload).unwrap();
    assert_eq!(
        decode_server_message(&frame),
        Err(SceneWireError::InvalidBool {
            field: "command_ack.accepted",
            value: 2,
        })
    );

    // Unknown reject code.
    let mut payload = Vec::new();
    payload.push(0);
    payload.push(99);
    payload.extend_from_slice(&0u32.to_le_bytes());
    let frame = encode_raw_frame(KIND_REJECT, &payload).unwrap();
    assert_eq!(
        decode_server_message(&frame),
        Err(SceneWireError::UnknownRejectCode(99))
    );

    // Zero client id in Welcome.
    let mut payload = Vec::new();
    payload.extend_from_slice(&0u64.to_le_bytes());
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.push(0);
    payload.extend_from_slice(&0u64.to_le_bytes());
    let frame = encode_raw_frame(KIND_WELCOME, &payload).unwrap();
    assert!(matches!(
        decode_server_message(&frame),
        Err(SceneWireError::InvalidField {
            field: "welcome.client_id",
            ..
        })
    ));

    // Server kind sent to the client decoder and vice versa.
    let welcome = ServerMessage::Welcome(SceneWelcome {
        client_id: SceneClientId::new(1).unwrap(),
        session: session(1),
        resumed: false,
        tick: 0,
    });
    let frame = encode_server_message(&welcome).unwrap();
    assert_eq!(
        decode_client_message(&frame),
        Err(SceneWireError::WrongDirection { kind: KIND_WELCOME })
    );
    let join = ClientMessage::Join {
        name: "a".to_owned(),
    };
    let frame = encode_client_message(&join, SceneSessionToken::NONE).unwrap();
    assert_eq!(
        decode_server_message(&frame),
        Err(SceneWireError::WrongDirection { kind: KIND_JOIN })
    );
}

#[test]
fn value_depth_and_node_limits_are_enforced_on_decode() {
    // A deeply nested list (depth MAX_VALUE_DEPTH + 2) built by hand.
    let depth = MAX_VALUE_DEPTH + 2;
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.extend_from_slice(&1u64.to_le_bytes());
    for _ in 0..depth {
        payload.push(6);
        payload.extend_from_slice(&1u32.to_le_bytes());
    }
    payload.push(0);
    let frame = encode_raw_frame(KIND_INPUT, &payload).unwrap();
    assert!(matches!(
        decode_client_message(&frame),
        Err(SceneWireError::InvalidValue(_))
    ));

    // More value nodes than the limit allows.
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.extend_from_slice(&1u64.to_le_bytes());
    payload.push(6);
    payload.extend_from_slice(&(MAX_COLLECTION_LEN as u32).to_le_bytes());
    for _ in 0..MAX_COLLECTION_LEN {
        payload.push(6);
        payload.extend_from_slice(&(MAX_COLLECTION_LEN as u32).to_le_bytes());
        payload.resize(payload.len() + MAX_COLLECTION_LEN, 0);
    }
    let frame = encode_raw_frame(KIND_INPUT, &payload).unwrap();
    assert!(matches!(
        decode_client_message(&frame),
        Err(SceneWireError::InvalidValue(_)) | Err(SceneWireError::FrameTooLarge { .. })
    ));
}
