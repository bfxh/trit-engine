//! Wire-format roundtrips and every boundary the decoder must refuse.

use std::io::{self, Cursor, Read};

use trit_link::{
    decode, encode, read_frame, snapshot_frame_len, write_frame, Ack, Action, ClientId, CommandAck,
    Hello, Input, Join, Leave, Limits, Message, PlayerSnapshot, Reject, RejectCode, SessionToken,
    Snapshot, Welcome, WireError, HEADER_LEN, INPUT_FRAME_LEN, MAGIC, MAX_DETAIL_BYTES,
    MAX_NAME_BYTES, MIN_SNAPSHOT_FRAME_LEN, PLAYER_SNAPSHOT_BYTES, PROTOCOL_VERSION, TYPE_ACK,
    TYPE_COMMAND_ACK, TYPE_HELLO, TYPE_INPUT, TYPE_JOIN, TYPE_REJECT, TYPE_SNAPSHOT,
};

const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

/// Independent FNV-1a implementation, written from the documented algorithm.
fn fnv1a(bytes: &[u8], mut hash: u32) -> u32 {
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

fn checksum(kind: u8, payload: &[u8]) -> u32 {
    let len = (payload.len() as u32).to_le_bytes();
    let meta = [PROTOCOL_VERSION, kind, len[0], len[1], len[2], len[3]];
    fnv1a(payload, fnv1a(&meta, FNV_OFFSET))
}

/// Build a header-correct, checksum-correct frame around arbitrary payload bytes.
fn build_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
    frame.extend_from_slice(&MAGIC);
    frame.push(PROTOCOL_VERSION);
    frame.push(kind);
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&checksum(kind, payload).to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn payload_of(frame: &[u8]) -> &[u8] {
    &frame[HEADER_LEN..]
}

fn player(client: u64, body: u64, seq: u64) -> PlayerSnapshot {
    PlayerSnapshot {
        client: ClientId::new(client),
        body,
        center_mm: [client as i64 * 10, -20, 30],
        velocity_mm_s: [client as i64, 2, -3],
        last_seq: seq,
        connected: true,
    }
}

fn sample_snapshot(players: Vec<PlayerSnapshot>) -> Snapshot {
    Snapshot {
        client: ClientId::new(1),
        session: SessionToken::new(7),
        tick: 42,
        snapshot_seq: 3,
        players,
    }
}

fn sample_messages() -> Vec<Message> {
    vec![
        Message::Hello(Hello {
            name: String::new(),
        }),
        Message::Hello(Hello {
            name: "alice".to_owned(),
        }),
        Message::Join(Join {
            client: ClientId::NONE,
            name: "bob".to_owned(),
        }),
        Message::Join(Join {
            client: ClientId::new(9),
            name: String::new(),
        }),
        Message::Welcome(Welcome {
            client: ClientId::new(2),
            body: 11,
            session: SessionToken::new(4),
            tick: 120,
        }),
        Message::Input(Input {
            client: ClientId::new(2),
            session: SessionToken::new(4),
            seq: 5,
            velocity_mm_s: [-1, 2, -3],
            action: Action::None,
        }),
        Message::Input(Input {
            client: ClientId::new(2),
            session: SessionToken::new(4),
            seq: 6,
            velocity_mm_s: [i64::MIN, 0, i64::MAX],
            action: Action::Disconnect,
        }),
        Message::Snapshot(sample_snapshot(Vec::new())),
        Message::Snapshot(sample_snapshot(vec![
            player(1, 10, 4),
            PlayerSnapshot {
                connected: false,
                ..player(2, 20, 0)
            },
        ])),
        Message::Ack(Ack {
            client: ClientId::new(2),
            session: SessionToken::new(4),
            tick: 42,
        }),
        Message::CommandAck(CommandAck {
            client: ClientId::new(2),
            session: SessionToken::new(4),
            tick: 43,
            processed_seq: 6,
            velocity_mm_s: [100, -200, 300],
            clamped: true,
        }),
        Message::Reject(Reject {
            code: RejectCode::BadSession,
            client: ClientId::new(2),
            session: SessionToken::new(99),
            detail: RejectCode::BadSession.message().to_owned(),
        }),
        Message::Leave(Leave {
            client: ClientId::new(2),
            session: SessionToken::new(4),
        }),
    ]
}

#[test]
fn every_message_roundtrips_and_reencodes_identically() {
    let limits = Limits::default();
    for message in sample_messages() {
        let frame = encode(&message);
        assert_eq!(decode(&frame, &limits).unwrap(), message);
        let decoded = decode(&frame, &limits).unwrap();
        assert_eq!(encode(&decoded), frame, "encoding must be deterministic");

        assert_eq!(&frame[..4], &MAGIC[..]);
        assert_eq!(frame[4], PROTOCOL_VERSION);
        assert_eq!(frame[5], message.type_id());
        let declared = u32::from_le_bytes([frame[6], frame[7], frame[8], frame[9]]);
        assert_eq!(declared as usize, frame.len() - HEADER_LEN);
        let stored = u32::from_le_bytes([frame[10], frame[11], frame[12], frame[13]]);
        assert_eq!(stored, checksum(frame[5], payload_of(&frame)));
    }
}

#[test]
fn hello_frame_layout_is_pinned_byte_for_byte() {
    let message = Message::Hello(Hello {
        name: "hi".to_owned(),
    });
    let frame = encode(&message);
    let mut expected = vec![b'T', b'R', b'L', b'K', 1, TYPE_HELLO];
    // Payload is the 4-byte name length plus the 2 name bytes.
    expected.extend_from_slice(&6u32.to_le_bytes());
    expected.extend_from_slice(&checksum(TYPE_HELLO, &[2, 0, 0, 0, b'h', b'i']).to_le_bytes());
    expected.extend_from_slice(&[2, 0, 0, 0, b'h', b'i']);
    assert_eq!(frame, expected);

    let input = Message::Input(Input {
        client: ClientId::new(0x0102_0304_0506_0708),
        session: SessionToken::new(0x1112_1314_1516_1718),
        seq: 0x2122_2324_2526_2728,
        velocity_mm_s: [1, -1, 0x0102_0304_0506_0708],
        action: Action::Disconnect,
    });
    let frame = encode(&input);
    assert_eq!(frame.len(), INPUT_FRAME_LEN);
    let payload = payload_of(&frame);
    assert_eq!(&payload[0..8], &0x0102_0304_0506_0708u64.to_le_bytes());
    assert_eq!(&payload[8..16], &0x1112_1314_1516_1718u64.to_le_bytes());
    assert_eq!(&payload[16..24], &0x2122_2324_2526_2728u64.to_le_bytes());
    assert_eq!(&payload[24..32], &1i64.to_le_bytes());
    assert_eq!(&payload[32..40], &(-1i64).to_le_bytes());
    assert_eq!(&payload[40..48], &0x0102_0304_0506_0708i64.to_le_bytes());
    assert_eq!(payload[48], 1);
}

#[test]
fn snapshot_size_helpers_match_the_encoder() {
    for count in [0usize, 1, 2, 7] {
        let players = (0..count)
            .map(|i| player(i as u64 + 1, i as u64 + 1, 0))
            .collect();
        let frame = encode(&Message::Snapshot(sample_snapshot(players)));
        assert_eq!(frame.len(), snapshot_frame_len(count));
        assert_eq!(
            frame.len(),
            MIN_SNAPSHOT_FRAME_LEN + count * PLAYER_SNAPSHOT_BYTES
        );
    }
    assert_eq!(MIN_SNAPSHOT_FRAME_LEN, HEADER_LEN + 36);
    assert_eq!(PLAYER_SNAPSHOT_BYTES, 73);
}

#[test]
fn truncated_prefixes_and_trailing_bytes_are_rejected() {
    let limits = Limits::default();
    for message in sample_messages() {
        let frame = encode(&message);
        for cut in 0..frame.len() {
            assert!(
                matches!(decode(&frame[..cut], &limits), Err(WireError::Truncated)),
                "prefix of {cut} bytes must be truncated"
            );
        }
        let mut with_tail = frame.clone();
        with_tail.push(0);
        assert!(matches!(
            decode(&with_tail, &limits),
            Err(WireError::TrailingBytes { extra: 1 })
        ));
    }
}

#[test]
fn declared_length_is_checked_against_limits_before_anything_else() {
    let limits = Limits::default();
    let frame = encode(&Message::Hello(Hello {
        name: "abc".to_owned(),
    }));

    // Declared payload length u32::MAX in an otherwise tiny slice: rejected on
    // the length alone, no checksum or payload needed.
    let mut huge = frame[..HEADER_LEN].to_vec();
    huge[6..10].copy_from_slice(&u32::MAX.to_le_bytes());
    let expected_len = HEADER_LEN + u32::MAX as usize;
    match decode(&huge, &limits) {
        Err(WireError::FrameTooLarge { len, limit }) => {
            assert_eq!(len, expected_len);
            assert_eq!(limit, limits.max_frame_bytes);
        }
        other => panic!("expected FrameTooLarge, got {other:?}"),
    }

    // A valid frame against a tighter limit.
    let tight = Limits {
        max_frame_bytes: frame.len() - 1,
        ..Limits::default()
    };
    match decode(&frame, &tight) {
        Err(WireError::FrameTooLarge { len, limit }) => {
            assert_eq!(len, frame.len());
            assert_eq!(limit, frame.len() - 1);
        }
        other => panic!("expected FrameTooLarge, got {other:?}"),
    }

    // Limits smaller than the header must not panic.
    for tiny in [0usize, 1, HEADER_LEN - 1, HEADER_LEN] {
        let tiny_limits = Limits {
            max_frame_bytes: tiny,
            ..Limits::default()
        };
        assert!(matches!(
            decode(&frame, &tiny_limits),
            Err(WireError::FrameTooLarge { .. }) | Err(WireError::Truncated)
        ));
    }
}

#[test]
fn header_corruption_is_rejected_with_specific_errors() {
    let limits = Limits::default();
    let frame = encode(&Message::Input(Input {
        client: ClientId::new(1),
        session: SessionToken::new(1),
        seq: 1,
        velocity_mm_s: [0, 0, 0],
        action: Action::None,
    }));

    let mut bad_magic = frame.clone();
    bad_magic[0] = b'X';
    match decode(&bad_magic, &limits) {
        Err(WireError::BadMagic { found }) => assert_eq!(found, *b"XRLK"),
        other => panic!("expected BadMagic, got {other:?}"),
    }

    let mut bad_version = frame.clone();
    bad_version[4] = PROTOCOL_VERSION + 1;
    match decode(&bad_version, &limits) {
        Err(WireError::UnsupportedVersion { found }) => assert_eq!(found, PROTOCOL_VERSION + 1),
        other => panic!("expected UnsupportedVersion, got {other:?}"),
    }

    let mut unknown_type = frame.clone();
    unknown_type[5] = 200;
    assert!(matches!(
        decode(&unknown_type, &limits),
        Err(WireError::UnknownType(200))
    ));
    // Still unknown even with a matching checksum.
    let with_checksum = build_frame(200, payload_of(&frame));
    assert!(matches!(
        decode(&with_checksum, &limits),
        Err(WireError::UnknownType(200))
    ));

    // Flipping a payload byte breaks the checksum.
    let mut bad_payload = frame.clone();
    let last = bad_payload.len() - 1;
    bad_payload[last] ^= 0x01;
    match decode(&bad_payload, &limits) {
        Err(WireError::BadChecksum { expected, found }) => {
            assert_eq!(found, checksum(frame[5], payload_of(&frame)));
            assert_ne!(expected, found);
        }
        other => panic!("expected BadChecksum, got {other:?}"),
    }

    // Flipping the stored checksum breaks the checksum.
    let mut bad_stored = frame.clone();
    bad_stored[10] ^= 0x80;
    assert!(matches!(
        decode(&bad_stored, &limits),
        Err(WireError::BadChecksum { .. })
    ));

    // Changing the type byte to another known type breaks the checksum (type is
    // covered by the checksum).
    let mut retyped = frame.clone();
    retyped[5] = TYPE_ACK;
    assert!(matches!(
        decode(&retyped, &limits),
        Err(WireError::BadChecksum { .. })
    ));
}

#[test]
fn invalid_utf8_and_oversized_strings_are_rejected() {
    let limits = Limits::default();

    // Invalid UTF-8 in Hello.name.
    let payload = [3, 0, 0, 0, b'a', 0xFF, b'b'];
    match decode(&build_frame(TYPE_HELLO, &payload), &limits) {
        Err(WireError::InvalidUtf8 { field }) => assert_eq!(field, "hello.name"),
        other => panic!("expected InvalidUtf8, got {other:?}"),
    }

    // Invalid UTF-8 in Join.name.
    let mut join_payload = vec![0u8; 8];
    join_payload.extend_from_slice(&[2, 0, 0, 0, 0xC3, 0x28]);
    match decode(&build_frame(TYPE_JOIN, &join_payload), &limits) {
        Err(WireError::InvalidUtf8 { field }) => assert_eq!(field, "join.name"),
        other => panic!("expected InvalidUtf8, got {other:?}"),
    }

    // Invalid UTF-8 in Reject.detail.
    let mut reject_payload = vec![RejectCode::BadSession.to_u8()];
    reject_payload.extend_from_slice(&[0u8; 16]);
    reject_payload.extend_from_slice(&[1, 0, 0, 0, 0xFF]);
    match decode(&build_frame(TYPE_REJECT, &reject_payload), &limits) {
        Err(WireError::InvalidUtf8 { field }) => assert_eq!(field, "reject.detail"),
        other => panic!("expected InvalidUtf8, got {other:?}"),
    }

    // Name one byte over the limit, with all bytes present.
    let long_name = vec![b'a'; MAX_NAME_BYTES + 1];
    let mut hello_payload = (long_name.len() as u32).to_le_bytes().to_vec();
    hello_payload.extend_from_slice(&long_name);
    match decode(&build_frame(TYPE_HELLO, &hello_payload), &limits) {
        Err(WireError::StringTooLong { field, len, limit }) => {
            assert_eq!(field, "hello.name");
            assert_eq!(len, MAX_NAME_BYTES + 1);
            assert_eq!(limit, MAX_NAME_BYTES);
        }
        other => panic!("expected StringTooLong, got {other:?}"),
    }

    // A tighter custom limit rejects a name that the default would accept.
    let hello_abc = encode(&Message::Hello(Hello {
        name: "abc".to_owned(),
    }));
    let tight_name = Limits {
        max_name_bytes: 2,
        ..Limits::default()
    };
    match decode(&hello_abc, &tight_name) {
        Err(WireError::StringTooLong { field, len, limit }) => {
            assert_eq!(field, "hello.name");
            assert_eq!(len, 3);
            assert_eq!(limit, 2);
        }
        other => panic!("expected StringTooLong, got {other:?}"),
    }

    // Declared string length u32::MAX with no bytes behind it: rejected from the
    // length alone under the default limit, truncated if the limit is huge.
    let huge_len = build_frame(TYPE_HELLO, &[0xFF, 0xFF, 0xFF, 0xFF]);
    match decode(&huge_len, &limits) {
        Err(WireError::StringTooLong { field, len, limit }) => {
            assert_eq!(field, "hello.name");
            assert_eq!(len, u32::MAX as usize);
            assert_eq!(limit, MAX_NAME_BYTES);
        }
        other => panic!("expected StringTooLong, got {other:?}"),
    }
    let huge_name_limit = Limits {
        max_name_bytes: usize::MAX,
        ..Limits::default()
    };
    assert!(matches!(
        decode(&huge_len, &huge_name_limit),
        Err(WireError::Truncated)
    ));

    // Reject detail over the limit.
    let long_detail = vec![b'd'; MAX_DETAIL_BYTES + 1];
    let mut reject_payload = vec![RejectCode::ServerFull.to_u8()];
    reject_payload.extend_from_slice(&[0u8; 16]);
    reject_payload.extend_from_slice(&(long_detail.len() as u32).to_le_bytes());
    reject_payload.extend_from_slice(&long_detail);
    match decode(&build_frame(TYPE_REJECT, &reject_payload), &limits) {
        Err(WireError::StringTooLong { field, len, limit }) => {
            assert_eq!(field, "reject.detail");
            assert_eq!(len, MAX_DETAIL_BYTES + 1);
            assert_eq!(limit, MAX_DETAIL_BYTES);
        }
        other => panic!("expected StringTooLong, got {other:?}"),
    }
}

#[test]
fn unknown_enum_and_bool_values_are_rejected() {
    let limits = Limits::default();

    // Unknown Input action byte.
    let input = encode(&Message::Input(Input {
        client: ClientId::new(1),
        session: SessionToken::new(1),
        seq: 1,
        velocity_mm_s: [0, 0, 0],
        action: Action::None,
    }));
    let mut payload = payload_of(&input).to_vec();
    *payload.last_mut().unwrap() = 7;
    match decode(&build_frame(TYPE_INPUT, &payload), &limits) {
        Err(WireError::InvalidEnum { field, value }) => {
            assert_eq!(field, "action");
            assert_eq!(value, 7);
        }
        other => panic!("expected InvalidEnum, got {other:?}"),
    }

    // Unknown Reject code byte.
    let reject = encode(&Message::Reject(Reject {
        code: RejectCode::QueueFull,
        client: ClientId::new(1),
        session: SessionToken::new(1),
        detail: "full".to_owned(),
    }));
    let mut payload = payload_of(&reject).to_vec();
    payload[0] = 99;
    match decode(&build_frame(TYPE_REJECT, &payload), &limits) {
        Err(WireError::InvalidEnum { field, value }) => {
            assert_eq!(field, "reject.code");
            assert_eq!(value, 99);
        }
        other => panic!("expected InvalidEnum, got {other:?}"),
    }

    // Invalid boolean in Snapshot.connected.
    let snapshot = encode(&Message::Snapshot(sample_snapshot(vec![player(1, 10, 0)])));
    let mut payload = payload_of(&snapshot).to_vec();
    *payload.last_mut().unwrap() = 2;
    match decode(&build_frame(TYPE_SNAPSHOT, &payload), &limits) {
        Err(WireError::InvalidEnum { field, value }) => {
            assert_eq!(field, "snapshot.connected");
            assert_eq!(value, 2);
        }
        other => panic!("expected InvalidEnum, got {other:?}"),
    }

    // Invalid boolean in CommandAck.clamped.
    let ack = encode(&Message::CommandAck(CommandAck {
        client: ClientId::new(1),
        session: SessionToken::new(1),
        tick: 1,
        processed_seq: 1,
        velocity_mm_s: [0, 0, 0],
        clamped: false,
    }));
    let mut payload = payload_of(&ack).to_vec();
    *payload.last_mut().unwrap() = 3;
    match decode(&build_frame(TYPE_COMMAND_ACK, &payload), &limits) {
        Err(WireError::InvalidEnum { field, value }) => {
            assert_eq!(field, "command_ack.clamped");
            assert_eq!(value, 3);
        }
        other => panic!("expected InvalidEnum, got {other:?}"),
    }
}

#[test]
fn trailing_and_missing_payload_bytes_are_rejected() {
    let limits = Limits::default();

    // Extra payload byte on Hello.
    let mut hello_payload = vec![2, 0, 0, 0, b'h', b'i'];
    hello_payload.push(0);
    match decode(&build_frame(TYPE_HELLO, &hello_payload), &limits) {
        Err(WireError::TrailingPayload { extra }) => assert_eq!(extra, 1),
        other => panic!("expected TrailingPayload, got {other:?}"),
    }

    // An Input frame with 24 extra bytes (an attempted position field) is
    // rejected; the wire message has no position field to decode.
    let input = encode(&Message::Input(Input {
        client: ClientId::new(1),
        session: SessionToken::new(1),
        seq: 1,
        velocity_mm_s: [0, 0, 0],
        action: Action::None,
    }));
    let mut with_position = payload_of(&input).to_vec();
    with_position.extend_from_slice(&[0u8; 24]);
    match decode(&build_frame(TYPE_INPUT, &with_position), &limits) {
        Err(WireError::TrailingPayload { extra }) => assert_eq!(extra, 24),
        other => panic!("expected TrailingPayload, got {other:?}"),
    }

    // Removing one byte from the same payload yields Truncated.
    let mut short_input = payload_of(&input).to_vec();
    short_input.pop();
    assert!(matches!(
        decode(&build_frame(TYPE_INPUT, &short_input), &limits),
        Err(WireError::Truncated)
    ));

    // Every message type rejects one trailing payload byte added before checksum.
    for message in sample_messages() {
        let frame = encode(&message);
        let mut payload = payload_of(&frame).to_vec();
        payload.push(0xAA);
        match decode(&build_frame(frame[5], &payload), &limits) {
            Err(WireError::TrailingPayload { extra }) => assert_eq!(extra, 1),
            other => panic!("expected TrailingPayload for {message:?}, got {other:?}"),
        }
    }
}

#[test]
fn snapshot_player_count_is_bounded_before_allocation() {
    let limits = Limits::default();

    // count = u32::MAX in a 36-byte payload: rejected from the count alone.
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u64.to_le_bytes()); // client
    payload.extend_from_slice(&1u64.to_le_bytes()); // session
    payload.extend_from_slice(&0u64.to_le_bytes()); // tick
    payload.extend_from_slice(&1u64.to_le_bytes()); // snapshot_seq
    payload.extend_from_slice(&u32::MAX.to_le_bytes()); // count
    match decode(&build_frame(TYPE_SNAPSHOT, &payload), &limits) {
        Err(WireError::TooManyPlayers { count, limit }) => {
            assert_eq!(count, u32::MAX as usize);
            assert_eq!(limit, limits.max_players);
        }
        other => panic!("expected TooManyPlayers, got {other:?}"),
    }

    // Custom tighter player limit on a valid two-player snapshot.
    let snapshot = encode(&Message::Snapshot(sample_snapshot(vec![
        player(1, 10, 0),
        player(2, 20, 0),
    ])));
    let one_player = Limits {
        max_players: 1,
        ..Limits::default()
    };
    match decode(&snapshot, &one_player) {
        Err(WireError::TooManyPlayers { count, limit }) => {
            assert_eq!(count, 2);
            assert_eq!(limit, 1);
        }
        other => panic!("expected TooManyPlayers, got {other:?}"),
    }

    // count says 2 but only one player record is present.
    let mut payload = payload_of(&snapshot).to_vec();
    let count_offset = 32;
    payload[count_offset..count_offset + 4].copy_from_slice(&2u32.to_le_bytes());
    payload.truncate(count_offset + 4 + PLAYER_SNAPSHOT_BYTES);
    assert!(matches!(
        decode(&build_frame(TYPE_SNAPSHOT, &payload), &limits),
        Err(WireError::Truncated)
    ));

    // count says more players than the payload holds, under a huge frame limit
    // and player limit; still Truncated (and still no allocation blow-up because
    // the byte check runs first).
    let mut payload = payload_of(&snapshot).to_vec();
    payload[count_offset..count_offset + 4].copy_from_slice(&1_000_000u32.to_le_bytes());
    let permissive = Limits {
        max_frame_bytes: usize::MAX,
        max_players: usize::MAX,
        ..Limits::default()
    };
    assert!(matches!(
        decode(&build_frame(TYPE_SNAPSHOT, &payload), &permissive),
        Err(WireError::Truncated)
    ));
}

#[test]
fn decode_never_panics_on_mutated_or_arbitrary_frames() {
    let limits = Limits::default();
    let tiny = Limits {
        max_frame_bytes: 8,
        max_name_bytes: 0,
        max_detail_bytes: 0,
        max_players: 0,
    };

    for message in sample_messages() {
        let frame = encode(&message);
        for index in 0..frame.len() {
            for mask in [0x01u8, 0x80, 0xFF] {
                let mut mutated = frame.clone();
                mutated[index] ^= mask;
                let _ = decode(&mutated, &limits);
                let _ = decode(&mutated, &tiny);
            }
        }
        for cut in 0..frame.len() {
            let _ = decode(&frame[..cut], &limits);
            let _ = decode(&frame[..cut], &tiny);
        }
    }

    // Deterministic pseudo-random byte soups, headers mostly valid and mostly not.
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for case in 0..512 {
        let len = (next() % 96) as usize;
        let mut bytes = vec![0u8; len];
        for byte in &mut bytes {
            *byte = next() as u8;
        }
        if case % 3 == 0 && len >= 6 {
            bytes[..4].copy_from_slice(&MAGIC);
            bytes[4] = PROTOCOL_VERSION;
            bytes[5] = (next() % 12) as u8;
        }
        let _ = decode(&bytes, &limits);
        let _ = decode(&bytes, &tiny);
    }
}

#[test]
fn reject_codes_and_actions_roundtrip_with_short_messages() {
    for raw in 1..=13u8 {
        let code = RejectCode::from_u8(raw).expect("known reject code");
        assert_eq!(code.to_u8(), raw);
        assert!(!code.message().is_empty());
        assert!(
            code.message().len() <= MAX_DETAIL_BYTES,
            "detail for {code:?} must fit the wire bound"
        );
        assert_eq!(code.to_string(), code.message());
    }
    assert_eq!(RejectCode::from_u8(0), None);
    assert_eq!(RejectCode::from_u8(14), None);
    assert_eq!(RejectCode::from_u8(255), None);

    for raw in 0..=1u8 {
        let action = Action::from_u8(raw).expect("known action");
        assert_eq!(action.to_u8(), raw);
    }
    assert_eq!(Action::from_u8(2), None);
    assert_eq!(Action::default(), Action::None);

    // Every reject code survives a frame roundtrip.
    let limits = Limits::default();
    for raw in 1..=13u8 {
        let code = RejectCode::from_u8(raw).unwrap();
        let message = Message::Reject(Reject {
            code,
            client: ClientId::new(4),
            session: SessionToken::new(2),
            detail: code.message().to_owned(),
        });
        let frame = encode(&message);
        assert_eq!(decode(&frame, &limits).unwrap(), message);
        assert_eq!(frame[5], TYPE_REJECT);
    }
}

#[test]
fn frame_io_roundtrips_and_reports_clean_eof() {
    let limits = Limits::default();
    let messages = sample_messages();
    let mut bytes = Vec::new();
    for message in &messages {
        write_frame(&mut bytes, message).unwrap();
    }
    let mut cursor = Cursor::new(bytes.as_slice());
    for expected in &messages {
        let got = read_frame(&mut cursor, &limits).unwrap().expect("frame");
        assert_eq!(&got, expected);
    }
    assert!(read_frame(&mut cursor, &limits).unwrap().is_none());
    // Still clean EOF on repeated reads.
    assert!(read_frame(&mut cursor, &limits).unwrap().is_none());
}

#[test]
fn frame_io_rejects_truncation_bad_checksum_and_oversize_without_reading_payload() {
    let limits = Limits::default();
    let frame = encode(&Message::Join(Join {
        client: ClientId::NONE,
        name: "alice".to_owned(),
    }));

    // EOF at every point inside a frame is Truncated (never a panic or hang).
    for cut in 1..frame.len() {
        let mut cursor = Cursor::new(&frame[..cut]);
        assert!(
            matches!(read_frame(&mut cursor, &limits), Err(WireError::Truncated)),
            "cut at {cut}"
        );
    }

    // Bad checksum over a stream.
    let mut corrupted = frame.clone();
    let last = corrupted.len() - 1;
    corrupted[last] ^= 0x10;
    let mut cursor = Cursor::new(corrupted.as_slice());
    assert!(matches!(
        read_frame(&mut cursor, &limits),
        Err(WireError::BadChecksum { .. })
    ));

    // A header declaring u32::MAX payload bytes with a limit of 512: rejected
    // from the 14 header bytes alone, before allocation or a payload read.
    let mut oversize_header = Vec::new();
    oversize_header.extend_from_slice(&MAGIC);
    oversize_header.push(PROTOCOL_VERSION);
    oversize_header.push(TYPE_JOIN);
    oversize_header.extend_from_slice(&u32::MAX.to_le_bytes());
    oversize_header.extend_from_slice(&0u32.to_le_bytes());
    let mut cursor = Cursor::new(oversize_header.as_slice());
    match read_frame(&mut cursor, &Limits::default()) {
        Err(WireError::FrameTooLarge { limit, .. }) => {
            assert_eq!(limit, Limits::default().max_frame_bytes);
        }
        other => panic!("expected FrameTooLarge, got {other:?}"),
    }
    assert_eq!(cursor.position(), HEADER_LEN as u64);

    // Same with the tighter server-style inbound limit.
    let inbound = Limits {
        max_frame_bytes: 512,
        ..Limits::default()
    };
    let mut cursor = Cursor::new(oversize_header.as_slice());
    match read_frame(&mut cursor, &inbound) {
        Err(WireError::FrameTooLarge { limit, .. }) => assert_eq!(limit, 512),
        other => panic!("expected FrameTooLarge, got {other:?}"),
    }
    assert_eq!(cursor.position(), HEADER_LEN as u64);

    // Header only valid with a tiny payload length that is within limit but
    // missing bytes -> Truncated.
    let mut short = frame[..HEADER_LEN].to_vec();
    short[6..10].copy_from_slice(&10u32.to_le_bytes());
    let mut cursor = Cursor::new(short.as_slice());
    assert!(matches!(
        read_frame(&mut cursor, &limits),
        Err(WireError::Truncated)
    ));

    // Unknown type is rejected at header parse time too.
    let mut unknown = frame[..HEADER_LEN].to_vec();
    unknown[5] = 99;
    let mut cursor = Cursor::new(unknown.as_slice());
    assert!(matches!(
        read_frame(&mut cursor, &limits),
        Err(WireError::UnknownType(99))
    ));
    assert_eq!(cursor.position(), HEADER_LEN as u64);
}

struct InterruptingReader {
    inner: Cursor<Vec<u8>>,
    interrupt_next: bool,
    interrupts: usize,
}

impl Read for InterruptingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.interrupt_next {
            self.interrupt_next = false;
            self.interrupts += 1;
            return Err(io::Error::new(io::ErrorKind::Interrupted, "try again"));
        }
        self.interrupt_next = true;
        self.inner.read(buf)
    }
}

#[test]
fn frame_io_retries_interrupted_reads_and_handles_channel_eof() {
    let limits = Limits::default();
    let first = Message::Ack(Ack {
        client: ClientId::new(1),
        session: SessionToken::new(1),
        tick: 5,
    });
    let second = Message::Leave(Leave {
        client: ClientId::new(1),
        session: SessionToken::new(1),
    });
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &first).unwrap();
    write_frame(&mut bytes, &second).unwrap();

    let mut reader = InterruptingReader {
        inner: Cursor::new(bytes),
        interrupt_next: true,
        interrupts: 0,
    };
    assert_eq!(read_frame(&mut reader, &limits).unwrap(), Some(first));
    assert_eq!(read_frame(&mut reader, &limits).unwrap(), Some(second));
    assert_eq!(read_frame(&mut reader, &limits).unwrap(), None);
    assert!(reader.interrupts >= 2, "interrupted reads must be retried");
}

struct FailingWriter;

impl io::Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn write_frame_propagates_io_errors() {
    let mut writer = FailingWriter;
    let result = write_frame(
        &mut writer,
        &Message::Hello(Hello {
            name: "x".to_owned(),
        }),
    );
    assert!(matches!(result, Err(WireError::Io(_))));
}
