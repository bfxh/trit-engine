//! `tests` for `runtime_replay.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;
use trit_scene::Scene;

fn empty_runtime(dt: u64) -> SceneRuntime {
    SceneRuntime::new(Scene::new(), dt).unwrap()
}

fn empty_replay(runtime: &SceneRuntime) -> SceneRuntimeReplay {
    SceneRuntimeReplayRecorder::new(runtime).unwrap().finish()
}

#[test]
fn play_rejects_invalid_initial_checkpoint_before_touching_runtime() {
    let mut runtime = empty_runtime(100);
    let replay = SceneRuntimeReplay {
        initial_checkpoint_text: "not a checkpoint\n".to_owned(),
        initial_digest: WorldDigest::from_bytes([0; 16]),
        fixed_dt_ns: 100,
        frames: Vec::new(),
    };
    let before = runtime.checkpoint().unwrap().to_text();
    match replay.play(&mut runtime) {
        Err(RuntimeReplayError::InvalidInitialCheckpoint(reason)) => {
            assert!(!reason.is_empty());
        }
        other => panic!("expected InvalidInitialCheckpoint, got {other:?}"),
    }
    assert_eq!(runtime.checkpoint().unwrap().to_text(), before);
}

#[test]
fn play_reports_initial_digest_mismatch_without_modifying_replay() {
    let mut runtime = empty_runtime(100);
    let good = empty_replay(&runtime);
    let wrong = WorldDigest::from_bytes([0x5a; 16]);
    assert_ne!(wrong, good.initial_digest());
    let replay = SceneRuntimeReplay {
        initial_checkpoint_text: good.initial_checkpoint_text.clone(),
        initial_digest: wrong,
        fixed_dt_ns: good.fixed_dt_ns,
        frames: good.frames.clone(),
    };
    runtime.scene_mut().spawn_named("stale").unwrap();
    match replay.play(&mut runtime) {
        Err(RuntimeReplayError::InitialDigestMismatch { expected, actual }) => {
            assert_eq!(expected, wrong);
            assert_eq!(actual, good.initial_digest());
        }
        other => panic!("expected InitialDigestMismatch, got {other:?}"),
    }
    // Restore happened before the digest check, so the runtime now holds
    // the replay's initial checkpoint.
    assert_eq!(
        runtime.checkpoint().unwrap().to_text(),
        replay.initial_checkpoint_text
    );
}

#[test]
fn play_maps_restore_fixed_step_mismatch_to_runtime_error() {
    let source = empty_runtime(100);
    let replay = empty_replay(&source);
    let mut runtime = empty_runtime(200);
    // Bypass the replay's own fixed-step precheck by claiming the runtime's
    // fixed step while the initial checkpoint still has 100 ns.
    let replay = SceneRuntimeReplay {
        fixed_dt_ns: 200,
        ..replay
    };
    let before = runtime.checkpoint().unwrap().to_text();
    match replay.play(&mut runtime) {
        Err(RuntimeReplayError::Runtime(SceneRuntimeError::CheckpointFixedStepMismatch {
            expected,
            found,
        })) => {
            assert_eq!(expected, 200);
            assert_eq!(found, 100);
        }
        other => panic!("expected Runtime(CheckpointFixedStepMismatch), got {other:?}"),
    }
    assert_eq!(runtime.checkpoint().unwrap().to_text(), before);
}

#[test]
fn recorder_rejects_frame_and_size_limits_before_touching_runtime() {
    let mut runtime = empty_runtime(100);
    let before = runtime.checkpoint().unwrap().to_text();

    let mut recorder = SceneRuntimeReplayRecorder::new(&runtime).unwrap();
    recorder.frames = vec![
        RuntimeReplayFrame {
            index: 0,
            digest: WorldDigest::from_bytes([0; 16]),
        };
        MAX_FRAMES
    ];
    match recorder.step(&mut runtime) {
        Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "frames");
            assert_eq!(value, MAX_FRAMES as u64 + 1);
            assert_eq!(max, MAX_FRAMES as u64);
        }
        other => panic!("expected frames limit, got {other:?}"),
    }
    assert_eq!(runtime.checkpoint().unwrap().to_text(), before);

    let mut recorder = SceneRuntimeReplayRecorder::new(&runtime).unwrap();
    recorder.encoded_payload_len = MAX_RUNTIME_REPLAY_BYTES;
    match recorder.step(&mut runtime) {
        Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "runtime replay bytes");
            assert!(value > MAX_RUNTIME_REPLAY_BYTES as u64);
            assert_eq!(max, MAX_RUNTIME_REPLAY_BYTES as u64);
        }
        other => panic!("expected replay bytes limit, got {other:?}"),
    }
    assert_eq!(runtime.checkpoint().unwrap().to_text(), before);
}

#[test]
fn save_rejects_oversized_replay_before_writing_anything() {
    use std::fs;
    use std::path::PathBuf;

    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let base = PathBuf::from("D:/tmp");
    let _ = fs::create_dir_all(&base);
    let dir = base.join(format!(
        "trit-replay-runtime-test-{}-unit",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    let _guard = Guard(dir.clone());
    let target = dir.join("oversized.tritreplay");
    fs::write(&target, b"old bytes").unwrap();

    let replay = SceneRuntimeReplay {
        initial_checkpoint_text: String::new(),
        initial_digest: WorldDigest::from_bytes([0; 16]),
        fixed_dt_ns: 1,
        frames: vec![
            RuntimeReplayFrame {
                index: 0,
                digest: WorldDigest::from_bytes([0; 16]),
            };
            MAX_FRAMES + 1
        ],
    };
    match replay.save(&target) {
        Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "frames");
            assert_eq!(value, (MAX_FRAMES + 1) as u64);
            assert_eq!(max, MAX_FRAMES as u64);
        }
        other => panic!("expected frames limit, got {other:?}"),
    }
    assert_eq!(fs::read(&target).unwrap(), b"old bytes");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
}
