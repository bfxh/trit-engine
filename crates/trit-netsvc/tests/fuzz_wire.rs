//! Deterministic fuzz of the scene wire-frame and netcode decoders.
//!
//! No external RNG: a SplitMix64 sequence generates seeded mutations of valid
//! client/server frames and replication payloads. Decoders may accept or
//! reject any input, but must never panic, and accepted inputs must re-encode
//! to canonical frames that decode back to the same value.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use trit_netcode::{
    compute_delta, decode_encoded, encode_delta, encode_full, DecodedSnapshot, ReplicationSnapshot,
};
use trit_netsvc::{
    decode_client_message, decode_server_message, encode_client_message, encode_server_message,
    ClientMessage, SceneClientId, SceneCommandAck, SceneRejectCode, SceneRejection,
    SceneSessionToken, SceneSnapshot, SceneWelcome, ServerMessage,
};
use trit_scene::{ComponentValue, EntityId, Transform};

const ITERATIONS: usize = 4_000;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, limit: usize) -> usize {
        if limit == 0 {
            0
        } else {
            (self.next() % limit as u64) as usize
        }
    }
}

fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut bytes = base.to_vec();
    match rng.below(6) {
        0 => {
            // Flip 1..=8 bits.
            let flips = 1 + rng.below(8);
            for _ in 0..flips {
                if bytes.is_empty() {
                    break;
                }
                let index = rng.below(bytes.len());
                let bit = 1u8 << rng.below(8);
                bytes[index] ^= bit;
            }
        }
        1 => {
            // Truncate.
            let keep = rng.below(bytes.len() + 1);
            bytes.truncate(keep);
        }
        2 => {
            // Delete a slice.
            if !bytes.is_empty() {
                let at = rng.below(bytes.len());
                let len = 1 + rng.below((bytes.len() - at).min(16));
                bytes.drain(at..(at + len).min(bytes.len()));
            }
        }
        3 => {
            // Insert random bytes.
            let at = rng.below(bytes.len() + 1);
            let len = 1 + rng.below(8);
            let mut extra = Vec::with_capacity(len);
            for _ in 0..len {
                extra.push((rng.next() & 0xff) as u8);
            }
            bytes.splice(at..at, extra);
        }
        4 => {
            // Replace one byte.
            if !bytes.is_empty() {
                let index = rng.below(bytes.len());
                bytes[index] = (rng.next() & 0xff) as u8;
            }
        }
        _ => {
            // Append random trailing bytes.
            let len = 1 + rng.below(8);
            for _ in 0..len {
                bytes.push((rng.next() & 0xff) as u8);
            }
        }
    }
    bytes
}

fn valid_client_frames() -> Vec<Vec<u8>> {
    let session = SceneSessionToken::new(9).unwrap();
    let messages = vec![
        (
            SceneSessionToken::NONE,
            ClientMessage::Join {
                name: "alice".to_owned(),
            },
        ),
        (
            SceneSessionToken::NONE,
            ClientMessage::JoinResume {
                name: "alice".to_owned(),
                resume_tick: 12,
            },
        ),
        (
            session,
            ClientMessage::Input {
                seq: 7,
                payload: ComponentValue::Vec3i([1, -2, 3]),
            },
        ),
        (session, ClientMessage::Ack { tick: 5 }),
        (session, ClientMessage::RequestFull),
        (session, ClientMessage::Leave),
        (
            session,
            ClientMessage::UdpOffer {
                addr: "127.0.0.1:4040".parse::<SocketAddr>().unwrap(),
            },
        ),
        (session, ClientMessage::UdpDisable),
    ];
    messages
        .into_iter()
        .map(|(token, message)| encode_client_message(&message, token).expect("encode client"))
        .collect()
}

fn valid_snapshots() -> (Vec<u8>, Vec<u8>) {
    let mut base = ReplicationSnapshot::new(10);
    let entity = EntityId::new(1).unwrap();
    let mut components = BTreeMap::new();
    components.insert(
        "transform".to_owned(),
        Transform::from_translation([10, 20, 30])
            .to_component_value()
            .unwrap(),
    );
    components.insert("hp".to_owned(), ComponentValue::Int(100));
    base.insert(entity, components).unwrap();
    let mut target = base.clone();
    target.tick = 11;
    let mut updated = base.get(entity).unwrap().clone();
    updated.insert("hp".to_owned(), ComponentValue::Int(90));
    target.insert(entity, updated).unwrap();
    let full = encode_full(&target).unwrap();
    let delta = encode_delta(&compute_delta(&base, &target).unwrap()).unwrap();
    (full, delta)
}

#[test]
fn decoders_survive_deterministic_mutations() {
    let mut rng = Rng(0x1234_5678_9abc_def0);
    let client_frames = valid_client_frames();
    let (full, delta) = valid_snapshots();
    let server_frames: Vec<Vec<u8>> = vec![
        ServerMessage::Welcome(SceneWelcome {
            client_id: SceneClientId::new(3).unwrap(),
            session: SceneSessionToken::new(9).unwrap(),
            resumed: false,
            tick: 10,
        }),
        ServerMessage::Snapshot(SceneSnapshot {
            tick: 11,
            acked_input_seq: 7,
            encoded: full.clone(),
        }),
        ServerMessage::Snapshot(SceneSnapshot {
            tick: 11,
            acked_input_seq: 7,
            encoded: delta.clone(),
        }),
        ServerMessage::CommandAck(SceneCommandAck {
            seq: 7,
            accepted: true,
            error: None,
        }),
        ServerMessage::Reject(SceneRejection {
            seq: Some(7),
            code: SceneRejectCode::StaleSequence,
            message: "stale or duplicate sequence".to_owned(),
        }),
        ServerMessage::UdpAccept {
            conn_id: 4,
            addr: "127.0.0.1:4040".parse::<SocketAddr>().unwrap(),
        },
        ServerMessage::UdpDisable,
    ]
    .into_iter()
    .map(|message| encode_server_message(&message).expect("encode server"))
    .collect();

    // Every seed frame is canonical and decodes back to itself.
    for frame in &client_frames {
        let (session, message) = decode_client_message(frame).expect("valid client frame");
        let again = encode_client_message(&message, session).expect("re-encode client");
        assert_eq!(&again, frame);
        let (session2, message2) = decode_client_message(&again).expect("decode client again");
        assert_eq!((session2, message2), (session, message));
    }
    for frame in &server_frames {
        let message = decode_server_message(frame).expect("valid server frame");
        let again = encode_server_message(&message).expect("re-encode server");
        assert_eq!(&again, frame);
        assert_eq!(decode_server_message(&again).unwrap(), message);
    }
    for payload in [&full, &delta] {
        match decode_encoded(payload).expect("valid snapshot payload") {
            DecodedSnapshot::Full(snapshot) => {
                assert_eq!(encode_full(&snapshot).unwrap(), *payload);
            }
            DecodedSnapshot::Delta(delta) => {
                assert_eq!(encode_delta(&delta).unwrap(), *payload);
            }
        }
    }

    let mut accepted_client = 0usize;
    let mut accepted_server = 0usize;
    let mut accepted_snapshots = 0usize;
    for iteration in 0..ITERATIONS {
        let choice = rng.below(3);
        let base: &[u8] = match choice {
            0 => &client_frames[rng.below(client_frames.len())],
            1 => &server_frames[rng.below(server_frames.len())],
            _ => {
                if rng.below(2) == 0 {
                    &full
                } else {
                    &delta
                }
            }
        };
        let bytes = mutate(&mut rng, base);
        if let Ok((session, message)) = decode_client_message(&bytes) {
            accepted_client += 1;
            if let Ok(frame) = encode_client_message(&message, session) {
                let (session2, message2) =
                    decode_client_message(&frame).expect("canonical client frame must decode");
                assert_eq!((session2, message2), (session, message));
            }
        }
        if let Ok(message) = decode_server_message(&bytes) {
            accepted_server += 1;
            if let Ok(frame) = encode_server_message(&message) {
                assert_eq!(
                    decode_server_message(&frame).expect("canonical server frame must decode"),
                    message
                );
            }
        }
        if let Ok(decoded) = decode_encoded(&bytes) {
            accepted_snapshots += 1;
            match decoded {
                DecodedSnapshot::Full(snapshot) => {
                    let Some(entity) = snapshot.entities().keys().next().copied() else {
                        panic!("iteration {iteration}: snapshot without entities");
                    };
                    assert!(snapshot.get(entity).is_some());
                    let encoded = encode_full(&snapshot).expect("re-encode full");
                    assert!(decode_encoded(&encoded).is_ok());
                }
                DecodedSnapshot::Delta(delta) => {
                    let encoded = encode_delta(&delta).expect("re-encode delta");
                    match decode_encoded(&encoded).expect("decoded delta re-encodes") {
                        DecodedSnapshot::Delta(again) => assert_eq!(again, delta),
                        other => panic!("iteration {iteration}: delta became {other:?}"),
                    }
                }
            }
        }
    }
    // The mutation budget is high enough that some mutations still decode.
    assert!(accepted_client + accepted_server + accepted_snapshots > 0);
}
