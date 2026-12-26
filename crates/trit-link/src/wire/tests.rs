//! `tests` for `wire.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;

#[test]
fn fnv1a_known_vectors() {
    assert_eq!(fnv1a32(b""), 0x811c_9dc5);
    assert_eq!(fnv1a32(b"a"), 0xe40c_292c);
    assert_eq!(fnv1a32(b"foobar"), 0xbf9c_f968);
}

#[test]
fn snapshot_size_matches_the_encoder() {
    let snapshot = Snapshot {
        client: ClientId::new(1),
        session: SessionToken::new(1),
        tick: 7,
        snapshot_seq: 3,
        players: vec![
            PlayerSnapshot {
                client: ClientId::new(1),
                body: 1,
                center_mm: [1, 2, 3],
                velocity_mm_s: [4, 5, 6],
                last_seq: 9,
                connected: true,
            };
            5
        ],
    };
    assert_eq!(
        encode(&Message::Snapshot(snapshot)).len(),
        snapshot_frame_len(5)
    );
    assert_eq!(snapshot_frame_len(0), MIN_SNAPSHOT_FRAME_LEN);
}
