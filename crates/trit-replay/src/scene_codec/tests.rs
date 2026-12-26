//! `tests` for `scene_codec.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;

#[test]
fn save_rejects_oversized_replay_before_writing_anything() {
    let replay = SceneReplay {
        initial_text: "x".repeat(MAX_SCENE_REPLAY_BYTES),
        initial_digest: WorldDigest::from_bytes([0; 16]),
        dt_ns: 1,
        frames: Vec::new(),
    };
    let dir = std::env::temp_dir().join(format!(
        "trit-replay-scene-save-limit-{}-{}",
        std::process::id(),
        NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let target = dir.join("oversized.tritscene");
    fs::write(&target, b"old bytes").unwrap();

    match replay.save(&target) {
        Err(SceneReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "scene replay bytes");
            assert!(value > max);
            assert_eq!(max, MAX_SCENE_REPLAY_BYTES as u64);
        }
        other => panic!("expected scene replay bytes limit, got {other:?}"),
    }
    assert_eq!(
        fs::read(&target).unwrap(),
        b"old bytes",
        "the old destination must survive a rejected save"
    );
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        1,
        "no staging file may be created for an oversized replay"
    );
    let _ = fs::remove_dir_all(&dir);
}
