//! Network input replay: recording, clean playback, divergence, rollback on
//! apply/step failures, strict binary codec, corruption rejection, limits and
//! atomic files.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use trit_replay::{
    NetInput, NetReplayError, SceneNetReplay, SceneNetReplayRecorder, MAX_FRAMES,
    MAX_NET_FRAME_INPUT_BYTES, MAX_NET_INPUTS_PER_FRAME, MAX_NET_REPLAY_BYTES,
};
use trit_scene::{ComponentValue, Scene};
use trit_scene_runtime::{SceneRuntime, Stage, SystemContext, SystemError};

const DT: u64 = 1_000_000;
const MAGIC: &[u8; 18] = b"TRITSCENENETREPLAY";
const HEADER_LEN: usize = 18 + 4 + 8;
const FRAME_OVERHEAD: usize = 8 + 4 + 16;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let base = PathBuf::from("D:/tmp");
        let _ = fs::create_dir_all(&base);
        let pid = std::process::id();
        loop {
            let seq = NEXT_TEMP.fetch_add(1, Ordering::SeqCst);
            let path = base.join(format!("trit-replay-net-test-{pid}-{seq}"));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create temp dir {}: {error}", path.display()),
            }
        }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Runtime with one entity carrying a `ticks` counter incremented by a
/// deterministic system every step.
fn build_runtime(dt_ns: u64) -> SceneRuntime {
    let mut scene = Scene::new();
    let entity = scene.spawn();
    scene
        .set_component(entity, "value", ComponentValue::Int(0))
        .unwrap();
    let mut runtime = SceneRuntime::new(scene, dt_ns).unwrap();
    let system = move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
        let current = ctx
            .scene
            .get_component(entity, "value")?
            .and_then(ComponentValue::as_i64)
            .unwrap_or(0);
        ctx.scene
            .set_component(entity, "value", ComponentValue::Int(current + 1))
            .map_err(SystemError::from)?;
        Ok(())
    };
    runtime
        .schedule_mut()
        .add_system(Stage::Update, "bump_value", Box::new(system))
        .unwrap();
    runtime
}

/// Apply closure storing each input payload as the resource `input.<client>`.
fn apply_resource(
    runtime: &mut SceneRuntime,
    client: u64,
    payload: &ComponentValue,
) -> Result<(), String> {
    let name = format!("input.{client}");
    runtime
        .resources_mut()
        .insert(&name, payload.clone())
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn input(client: u64, payload: ComponentValue) -> NetInput {
    NetInput::new(client, payload).expect("valid input")
}

fn fix_checksum(bytes: &mut [u8]) {
    let checksum = fnv1a_64(&bytes[HEADER_LEN..]);
    bytes[22..30].copy_from_slice(&checksum.to_le_bytes());
}

#[test]
fn record_and_play_clean_and_repeatable() {
    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    assert_eq!(recorder.fixed_dt_ns(), DT);
    assert!(recorder.is_empty());

    let frame0 = [
        input(1, ComponentValue::Int(10)),
        input(2, ComponentValue::Vec3i([1, 2, 3])),
    ];
    let d0 = recorder
        .record_step(&mut runtime, &frame0, apply_resource)
        .unwrap();
    let frame1 = [input(1, ComponentValue::Text("hello".to_owned()))];
    let d1 = recorder
        .record_step(&mut runtime, &frame1, apply_resource)
        .unwrap();
    let d2 = recorder
        .record_step(&mut runtime, &[], apply_resource)
        .unwrap();
    assert_ne!(d0, d1);
    assert_ne!(d1, d2);
    assert_eq!(recorder.len(), 3);

    let replay = recorder.finish();
    assert_eq!(replay.len(), 3);
    assert_eq!(replay.fixed_dt_ns(), DT);
    assert_eq!(replay.frames()[0].frame(), 0);
    assert_eq!(replay.frames()[0].index(), 0);
    assert_eq!(replay.frames()[0].inputs(), &frame0);
    assert_eq!(replay.frames()[0].digest(), d0);
    assert_eq!(replay.frames()[1].inputs(), &frame1);
    assert_eq!(replay.frames()[2].digest(), d2);

    // Playing on a runtime with the same schedule and initial state is clean
    // and reproduces the recorded final digest.
    let mut target = build_runtime(DT);
    let report = replay.play(&mut target, apply_resource).unwrap();
    assert!(report.is_clean());
    assert_eq!(report.frames_played, 3);
    assert_eq!(report.final_digest, d2);
    assert_eq!(report.divergence, None);
    assert_eq!(
        target.resources().get("input.1"),
        Some(&ComponentValue::Text("hello".to_owned()))
    );

    // Playback only borrows the replay and restores the initial checkpoint
    // first, so it can be repeated on a dirty runtime.
    target
        .resources_mut()
        .insert("junk", ComponentValue::Int(1))
        .unwrap();
    let again = replay.play(&mut target, apply_resource).unwrap();
    assert!(again.is_clean());
    assert_eq!(again.final_digest, d2);
}

#[test]
fn empty_replay_is_clean() {
    let runtime = build_runtime(DT);
    let recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    let original = recorder.finish();
    let initial_digest = original.initial_digest();
    let replay = SceneNetReplay::from_bytes(&original.to_bytes().unwrap()).unwrap();
    assert!(replay.is_empty());
    let mut target = build_runtime(DT);
    let report = replay.play(&mut target, apply_resource).unwrap();
    assert!(report.is_clean());
    assert_eq!(report.frames_played, 0);
    assert_eq!(report.final_digest, initial_digest);
}

#[test]
fn record_step_apply_failure_rolls_back_and_appends_no_frame() {
    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    let before = recorder
        .record_step(
            &mut runtime,
            &[input(1, ComponentValue::Int(1))],
            apply_resource,
        )
        .unwrap();
    let before_state = runtime.checkpoint().unwrap();

    // Apply closure mutates the runtime and then fails on the second input.
    let failing = |runtime: &mut SceneRuntime, client: u64, payload: &ComponentValue| {
        apply_resource(runtime, client, payload)?;
        if *payload == ComponentValue::Int(13) {
            Err("unlucky".to_owned())
        } else {
            Ok(())
        }
    };
    let error = recorder
        .record_step(
            &mut runtime,
            &[
                input(1, ComponentValue::Int(2)),
                input(2, ComponentValue::Int(13)),
            ],
            failing,
        )
        .unwrap_err();
    match error {
        NetReplayError::ApplyFailed {
            frame,
            client,
            error,
        } => {
            assert_eq!(frame, 1);
            assert_eq!(client, 2);
            assert_eq!(error, "unlucky");
        }
        other => panic!("unexpected error {other:?}"),
    }
    assert_eq!(recorder.len(), 1);
    // Runtime is restored exactly: no resources from the failed frame, tick
    // unchanged, scene unchanged.
    assert_eq!(runtime.checkpoint().unwrap(), before_state);
    // Frame 0 already stored `input.1` (Int(1)); the failed frame's later
    // inputs must leave no trace and `input.1` keeps the frame 0 value.
    assert_eq!(
        runtime.resources().get("input.1"),
        Some(&ComponentValue::Int(1))
    );
    assert!(runtime.resources().get("input.2").is_none());
    assert_eq!(runtime.time().tick, 1);

    // Recording continues after the failed step.
    let digest = recorder
        .record_step(
            &mut runtime,
            &[input(1, ComponentValue::Int(3))],
            apply_resource,
        )
        .unwrap();
    assert_ne!(digest, before);
    assert_eq!(recorder.len(), 2);
    let replay = recorder.finish();
    let mut target = build_runtime(DT);
    assert!(replay.play(&mut target, apply_resource).unwrap().is_clean());
}

#[test]
fn record_step_runtime_failure_rolls_back_and_appends_no_frame() {
    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    let before_state = runtime.checkpoint().unwrap();
    // A schedule with a missing dependency makes every step fail.
    runtime
        .schedule_mut()
        .add_system_with_order(
            Stage::Update,
            "broken",
            trit_scene_runtime::Order::new().after("missing"),
            Box::new(|_ctx: &mut SystemContext<'_>| -> Result<(), SystemError> { Ok(()) }),
        )
        .unwrap();
    let error = recorder
        .record_step(
            &mut runtime,
            &[input(1, ComponentValue::Int(1))],
            apply_resource,
        )
        .unwrap_err();
    assert!(matches!(error, NetReplayError::Runtime(_)));
    assert_eq!(recorder.len(), 0);
    assert!(runtime.resources().get("input.1").is_none());
    assert_eq!(runtime.time().tick, before_state.time().tick);

    // Repairing the schedule lets recording resume.
    runtime.schedule_mut().remove_system("broken").unwrap();
    let digest = recorder
        .record_step(&mut runtime, &[], apply_resource)
        .unwrap();
    assert_eq!(recorder.len(), 1);
    assert_eq!(recorder.finish().frames()[0].digest(), digest);
}

#[test]
fn play_reports_apply_failure_and_digest_divergence() {
    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    recorder
        .record_step(
            &mut runtime,
            &[input(7, ComponentValue::Int(1))],
            apply_resource,
        )
        .unwrap();
    let d1 = recorder
        .record_step(
            &mut runtime,
            &[input(7, ComponentValue::Int(2))],
            apply_resource,
        )
        .unwrap();
    let replay = recorder.finish();

    // Apply failure on frame 1 stops playback with a divergence carrying the
    // error text.
    let mut target = build_runtime(DT);
    let report = replay
        .play(&mut target, |runtime, client, payload| {
            if *payload == ComponentValue::Int(2) {
                Err("rejected".to_owned())
            } else {
                apply_resource(runtime, client, payload)
            }
        })
        .unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.frames_played, 1);
    let divergence = report.divergence.as_ref().expect("divergence");
    assert_eq!(divergence.frame, 1);
    assert_eq!(divergence.expected, d1);
    assert!(divergence
        .error
        .as_deref()
        .is_some_and(|e| e.contains("rejected")));
    assert!(matches!(
        report.clone().into_result(),
        Err(NetReplayError::Diverged(_))
    ));

    // A handler that silently ignores the input reproduces no digest change
    // and diverges without an error.
    let mut target = build_runtime(DT);
    let report = replay
        .play(&mut target, |runtime, client, payload| {
            if *payload == ComponentValue::Int(2) {
                Ok(())
            } else {
                apply_resource(runtime, client, payload)
            }
        })
        .unwrap();
    let divergence = report.divergence.expect("divergence");
    assert_eq!(divergence.frame, 1);
    assert_eq!(divergence.error, None);
    assert_ne!(divergence.actual, divergence.expected);
}

#[test]
fn fixed_step_mismatch_is_checked_before_touching_the_runtime() {
    let runtime = build_runtime(DT);
    let recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    let replay = recorder.finish();
    let before = runtime.checkpoint().unwrap();
    let mut wrong = build_runtime(DT * 2);
    let error = replay.play(&mut wrong, apply_resource).unwrap_err();
    assert!(matches!(
        error,
        NetReplayError::FixedStepMismatch { expected, found } if expected == DT && found == DT * 2
    ));
    assert_eq!(runtime.checkpoint().unwrap(), before);

    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    runtime
        .set_time(trit_scene_runtime::SimTime {
            tick: 0,
            elapsed_ns: 0,
            delta_ns: DT * 2,
            fixed_dt_ns: DT * 2,
        })
        .unwrap();
    let error = recorder
        .record_step(&mut runtime, &[], apply_resource)
        .unwrap_err();
    assert!(matches!(
        error,
        NetReplayError::FixedStepMismatch { expected, found } if expected == DT && found == DT * 2
    ));
}

#[test]
fn binary_roundtrip_is_deterministic_and_covers_value_variants() {
    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    let mut map = BTreeMap::new();
    map.insert("k".to_owned(), ComponentValue::Int(-7));
    map.insert("ü".to_owned(), ComponentValue::Bool(true));
    let payloads = vec![
        input(1, ComponentValue::Null),
        input(2, ComponentValue::Bool(false)),
        input(3, ComponentValue::Int(i64::MIN)),
        input(4, ComponentValue::Float(-0.5)),
        input(5, ComponentValue::Text("héllo 🌍".to_owned())),
        input(6, ComponentValue::Vec3i([1, -2, i64::MAX])),
        input(
            7,
            ComponentValue::List(vec![
                ComponentValue::Null,
                ComponentValue::Map(map),
                ComponentValue::Vec3i([0, 0, 0]),
            ]),
        ),
    ];
    let digest = recorder
        .record_step(&mut runtime, &payloads, apply_resource)
        .unwrap();
    let replay = recorder.finish();

    let bytes = replay.to_bytes().unwrap();
    assert_eq!(&bytes[..MAGIC.len()], MAGIC);
    assert_eq!(replay.to_bytes().unwrap(), bytes);
    let decoded = SceneNetReplay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(decoded.frames()[0].inputs(), payloads.as_slice());
    assert_eq!(decoded.frames()[0].digest(), digest);

    let mut target = build_runtime(DT);
    let report = decoded.play(&mut target, apply_resource).unwrap();
    assert!(report.is_clean());
    assert_eq!(report.final_digest, digest);
}

#[test]
fn binary_rejects_magic_version_checksum_truncation_and_trailing_bytes() {
    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    recorder
        .record_step(
            &mut runtime,
            &[input(1, ComponentValue::Int(5))],
            apply_resource,
        )
        .unwrap();
    let replay = recorder.finish();
    let bytes = replay.to_bytes().unwrap();

    let mut bad_magic = bytes.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        SceneNetReplay::from_bytes(&bad_magic),
        Err(NetReplayError::BadMagic)
    ));

    let mut bad_version = bytes.clone();
    bad_version[18..22].copy_from_slice(&2u32.to_le_bytes());
    assert!(matches!(
        SceneNetReplay::from_bytes(&bad_version),
        Err(NetReplayError::UnsupportedVersion(2))
    ));

    let mut bad_checksum = bytes.clone();
    let last = bad_checksum.len() - 1;
    bad_checksum[last] ^= 0xff;
    assert!(matches!(
        SceneNetReplay::from_bytes(&bad_checksum),
        Err(NetReplayError::ChecksumMismatch { .. })
    ));

    assert!(matches!(
        SceneNetReplay::from_bytes(&bytes[..HEADER_LEN - 1]),
        Err(NetReplayError::Truncated)
    ));
    // Truncating payload bytes breaks the checksum unless it is recomputed;
    // recomputing it proves the structural truncation check fires.
    let mut truncated_payload = bytes[..bytes.len() - 1].to_vec();
    fix_checksum(&mut truncated_payload);
    assert!(matches!(
        SceneNetReplay::from_bytes(&truncated_payload),
        Err(NetReplayError::Truncated)
    ));
    let mut trailing = bytes.clone();
    trailing.push(0);
    // Trailing bytes after the payload change the checksum; fixing it proves
    // the trailing check itself fires.
    fix_checksum(&mut trailing);
    assert!(matches!(
        SceneNetReplay::from_bytes(&trailing),
        Err(NetReplayError::TrailingBytes { extra: 1 })
    ));
    let oversized = vec![0u8; MAX_NET_REPLAY_BYTES + 1];
    assert!(matches!(
        SceneNetReplay::from_bytes(&oversized),
        Err(NetReplayError::LimitExceeded {
            what: "net replay bytes",
            ..
        })
    ));
}

#[test]
fn binary_rejects_unknown_value_tags_invalid_bools_and_non_finite_floats() {
    fn single_input_bytes(payload: ComponentValue) -> Vec<u8> {
        let mut runtime = build_runtime(DT);
        let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
        recorder
            .record_step(&mut runtime, &[input(1, payload)], apply_resource)
            .unwrap();
        recorder.finish().to_bytes().unwrap()
    }

    // Locate the value tag: client u64 follows the input count.
    let text_bytes = single_input_bytes(ComponentValue::Text("a".to_owned()));
    let tag_at = text_bytes.len() - 16 - 1 - 4 - 1; // digest, 'a', len, tag
                                                    // Text payload encoded as [4][u32 len=1]['a'] after client u64.
    assert_eq!(text_bytes[tag_at], 4);

    let mut unknown_tag = text_bytes.clone();
    unknown_tag[tag_at] = 9;
    fix_checksum(&mut unknown_tag);
    assert!(matches!(
        SceneNetReplay::from_bytes(&unknown_tag),
        Err(NetReplayError::UnknownValueTag(9))
    ));

    let bool_bytes = single_input_bytes(ComponentValue::Bool(true));
    let bool_tag_at = bool_bytes.len() - 16 - 1 - 1;
    let mut bad_bool = bool_bytes.clone();
    bad_bool[bool_tag_at + 1] = 2;
    fix_checksum(&mut bad_bool);
    assert!(matches!(
        SceneNetReplay::from_bytes(&bad_bool),
        Err(NetReplayError::InvalidBool(2))
    ));

    let float_bytes = single_input_bytes(ComponentValue::Float(1.0));
    let float_tag_at = float_bytes.len() - 16 - 8 - 1;
    let mut bad_float = float_bytes.clone();
    bad_float[float_tag_at + 1..float_tag_at + 9]
        .copy_from_slice(&f64::NAN.to_bits().to_le_bytes());
    fix_checksum(&mut bad_float);
    assert!(matches!(
        SceneNetReplay::from_bytes(&bad_float),
        Err(NetReplayError::InvalidValue(_))
    ));
}

#[test]
fn binary_rejects_non_consecutive_frames_and_tampered_initial_digest() {
    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    recorder
        .record_step(&mut runtime, &[], apply_resource)
        .unwrap();
    recorder
        .record_step(&mut runtime, &[], apply_resource)
        .unwrap();
    let replay = recorder.finish();
    let bytes = replay.to_bytes().unwrap();

    // Header 30 + dt 8 + text len 4 + text + digest 16 + frame count 4.
    let text_len = replay.initial_checkpoint_text().len();
    let frames_at = HEADER_LEN + 8 + 4 + text_len + 16 + 4;
    let second_frame_at = frames_at + FRAME_OVERHEAD;
    assert_eq!(bytes.len(), frames_at + 2 * FRAME_OVERHEAD);

    let mut duplicate = bytes.clone();
    duplicate[second_frame_at..second_frame_at + 8].copy_from_slice(&0u64.to_le_bytes());
    fix_checksum(&mut duplicate);
    assert!(matches!(
        SceneNetReplay::from_bytes(&duplicate),
        Err(NetReplayError::DuplicateFrame(0))
    ));

    let mut gap = bytes.clone();
    gap[second_frame_at..second_frame_at + 8].copy_from_slice(&5u64.to_le_bytes());
    fix_checksum(&mut gap);
    assert!(matches!(
        SceneNetReplay::from_bytes(&gap),
        Err(NetReplayError::FrameGap {
            expected: 1,
            found: 5
        })
    ));

    // Tampering the initial digest (same length checkpoint text) is detected.
    let mut tampered = bytes.clone();
    let text_at = HEADER_LEN + 8 + 4;
    tampered[text_at] = if tampered[text_at] == b'a' {
        b'b'
    } else {
        b'a'
    };
    fix_checksum(&mut tampered);
    assert!(matches!(
        SceneNetReplay::from_bytes(&tampered),
        Err(NetReplayError::InvalidInitialCheckpoint(_))
            | Err(NetReplayError::InitialDigestMismatch { .. })
    ));
}

#[test]
fn recorder_enforces_input_count_payload_and_byte_limits() {
    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();

    // Invalid payload value is rejected before the runtime is touched.
    let invalid = NetInput {
        client: 1,
        payload: ComponentValue::Float(f64::NAN),
    };
    let error = recorder
        .record_step(&mut runtime, &[invalid], apply_resource)
        .unwrap_err();
    assert!(matches!(
        error,
        NetReplayError::InvalidPayload { client: 1, .. }
    ));
    assert!(matches!(
        NetInput::new(1, ComponentValue::Float(f64::INFINITY)),
        Err(NetReplayError::InvalidPayload { .. })
    ));

    // More than MAX_NET_INPUTS_PER_FRAME inputs.
    let too_many: Vec<NetInput> = (0..=MAX_NET_INPUTS_PER_FRAME)
        .map(|_| input(1, ComponentValue::Null))
        .collect();
    let error = recorder
        .record_step(&mut runtime, &too_many, apply_resource)
        .unwrap_err();
    assert!(matches!(
        error,
        NetReplayError::LimitExceeded {
            what: "inputs per frame",
            ..
        }
    ));

    // Input payload bytes above MAX_NET_FRAME_INPUT_BYTES with few inputs.
    let big = ComponentValue::Text("x".repeat(4000));
    let per_input = 5 + 4000;
    let count = MAX_NET_FRAME_INPUT_BYTES / per_input + 1;
    assert!(count <= MAX_NET_INPUTS_PER_FRAME);
    let too_big: Vec<NetInput> = (0..count).map(|_| input(1, big.clone())).collect();
    let error = recorder
        .record_step(&mut runtime, &too_big, apply_resource)
        .unwrap_err();
    assert!(matches!(
        error,
        NetReplayError::LimitExceeded {
            what: "frame input bytes",
            ..
        }
    ));
    assert_eq!(recorder.len(), 0);
    assert_eq!(runtime.time().tick, 0);

    // The same input list passes once it is small enough.
    let ok = vec![input(1, ComponentValue::Text("ok".to_owned()))];
    recorder
        .record_step(&mut runtime, &ok, apply_resource)
        .unwrap();
    assert_eq!(recorder.len(), 1);
}

#[test]
fn save_and_load_roundtrip_atomically_and_clean_up() {
    let dir = TempDir::new();
    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    recorder
        .record_step(
            &mut runtime,
            &[input(1, ComponentValue::Int(9))],
            apply_resource,
        )
        .unwrap();
    let replay = recorder.finish();
    let path = dir.join("session.netreplay");
    replay.save(&path).unwrap();
    let loaded = SceneNetReplay::load(&path).unwrap();
    assert_eq!(loaded, replay);
    assert_eq!(fs::read(&path).unwrap(), replay.to_bytes().unwrap());

    // Overwrite works and leaves no temporary files behind.
    runtime
        .resources_mut()
        .insert("extra", ComponentValue::Int(1))
        .unwrap();
    replay.save(&path).unwrap();
    let names: Vec<String> = fs::read_dir(&dir.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["session.netreplay".to_owned()]);

    // Saving over a directory fails with an I/O error and keeps no temp file.
    let target_dir = dir.join("dir");
    fs::create_dir(&target_dir).unwrap();
    let error = replay.save(&target_dir).unwrap_err();
    assert!(matches!(error, NetReplayError::Io(_)));
    let names: Vec<String> = fs::read_dir(&dir.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "unexpected files: {names:?}");
    assert!(matches!(
        SceneNetReplay::load(dir.join("missing.netreplay")),
        Err(NetReplayError::Io(_))
    ));
}

#[test]
fn frame_digest_is_compared_per_frame_and_stops_early() {
    let mut runtime = build_runtime(DT);
    let mut recorder = SceneNetReplayRecorder::new(&runtime).unwrap();
    let d0 = recorder
        .record_step(
            &mut runtime,
            &[input(1, ComponentValue::Int(1))],
            apply_resource,
        )
        .unwrap();
    recorder
        .record_step(
            &mut runtime,
            &[input(1, ComponentValue::Int(2))],
            apply_resource,
        )
        .unwrap();
    let replay = recorder.finish();
    let mut bytes = replay.to_bytes().unwrap();

    // Patch the first frame digest (inside frames; frames are at the end of a
    // single-frame... here two frames each with one Int input: 8+4+8+9+16=45).
    let text_len = replay.initial_checkpoint_text().len();
    let frames_at = HEADER_LEN + 8 + 4 + text_len + 16 + 4;
    let first_frame_size = FRAME_OVERHEAD + 8 + 9;
    let digest_at = frames_at + first_frame_size - 16;
    bytes[digest_at] ^= 0xff;
    fix_checksum(&mut bytes);
    let tampered = SceneNetReplay::from_bytes(&bytes).unwrap();
    let mut target = build_runtime(DT);
    let report = tampered.play(&mut target, apply_resource).unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.frames_played, 0);
    let divergence = report.divergence.expect("divergence");
    assert_eq!(divergence.frame, 0);
    assert_eq!(divergence.error, None);
    assert_eq!(divergence.expected, tampered.frames()[0].digest());
    assert_eq!(divergence.actual, d0);
    let _ = MAX_FRAMES;
}
