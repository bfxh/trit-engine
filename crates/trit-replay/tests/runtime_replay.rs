//! Runtime replay: digests, recording, playback divergence, fixed-step checks,
//! binary roundtrips, strict corruption rejection and atomic files.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use trit_replay::{
    digest_scene_runtime, RuntimeReplayDivergence, RuntimeReplayError, RuntimeReplayReport,
    SceneRuntimeReplay, SceneRuntimeReplayRecorder, WorldDigest, MAX_DT_NS, MAX_FRAMES,
    MAX_INITIAL_RUNTIME_BYTES, MAX_RUNTIME_REPLAY_BYTES,
};
use trit_scene::{ComponentValue, Scene, Transform};
use trit_scene_runtime::{
    EventFilter, Events, SceneRuntime, SceneRuntimeError, SimTime, Stage, SystemContext,
    SystemError, Timer,
};

const DT: u64 = 1_000_000;
const MAGIC: &[u8; 17] = b"TRITSCENERTREPLAY";
const HEADER_LEN: usize = 17 + 4 + 8;
const FRAME_SIZE: usize = 8 + 16;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory under `D:/tmp` named
/// `trit-replay-runtime-test-<pid>-<seq>`.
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
            let path = base.join(format!("trit-replay-runtime-test-{pid}-{seq}"));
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

    fn entry_names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.path)
            .expect("read temp dir")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Rich runtime state without any systems: scene hierarchy/components,
/// resources, events with subscriptions and counters, timers, clock,
/// accumulator and dropped steps. Tick is 2 and the next step runs with
/// `ctx.time.tick == 2`.
fn sample_runtime() -> SceneRuntime {
    let mut scene = Scene::new();
    let root = scene.spawn_named("root").unwrap();
    scene
        .set_component(
            root,
            "render.asset",
            ComponentValue::Text("hero \"mesh\"\n".to_owned()),
        )
        .unwrap();
    let mut nested_map = BTreeMap::new();
    nested_map.insert("alpha".to_owned(), ComponentValue::Int(-5));
    nested_map.insert(
        "beta".to_owned(),
        ComponentValue::List(vec![ComponentValue::Bool(true), ComponentValue::Null]),
    );
    scene
        .set_component(root, "nested", ComponentValue::Map(nested_map))
        .unwrap();
    scene
        .set_transform(root, Transform::from_translation([10, 20, 30]))
        .unwrap();
    let child = scene.spawn_named("child").unwrap();
    scene
        .set_component(child, "hp", ComponentValue::Int(100))
        .unwrap();
    scene
        .set_component(child, "speed", ComponentValue::Float(1.5))
        .unwrap();
    scene
        .set_transform(child, Transform::from_translation([1, 2, 3]))
        .unwrap();
    scene.set_parent(child, Some(root)).unwrap();
    let _ = scene.drain_events().count();

    let mut runtime = SceneRuntime::with_events(scene, DT, Events::new(4).unwrap()).unwrap();
    runtime.resources_mut().insert("acc", 7i64).unwrap();
    runtime.resources_mut().insert("ratio", 0.5f64).unwrap();
    runtime.resources_mut().insert("flag", true).unwrap();
    runtime
        .resources_mut()
        .insert("title", "héllo \"world\"\n\\".to_owned())
        .unwrap();

    runtime
        .timers_mut()
        .insert("a.repeat", Timer::repeating(DT + DT / 2).unwrap())
        .unwrap();
    let mut once = Timer::once(DT * 2 + DT / 2).unwrap();
    assert_eq!(once.tick(DT * 4 / 10), 0);
    runtime.timers_mut().insert("b.once", once).unwrap();
    let mut paused = Timer::repeating(DT * 4 / 5).unwrap();
    paused.pause();
    runtime.timers_mut().insert("c.paused", paused).unwrap();
    let mut done = Timer::once(DT / 2).unwrap();
    assert_eq!(done.tick(DT * 6 / 10), 1);
    runtime.timers_mut().insert("d.done", done).unwrap();

    let all_sub = runtime.events_mut().subscribe(EventFilter::All).unwrap();
    let name_sub = runtime
        .events_mut()
        .subscribe(EventFilter::name("hit").unwrap())
        .unwrap();
    assert_eq!(all_sub.get(), 1);
    assert_eq!(name_sub.get(), 2);
    runtime.events_mut().emit(0, "hit", 1i64).unwrap();
    runtime.events_mut().emit(0, "miss", 2i64).unwrap();
    assert_eq!(runtime.events_mut().poll_events(all_sub).unwrap().len(), 2);
    runtime.events_mut().emit(1, "hit", 3i64).unwrap();
    runtime.events_mut().emit(1, "miss", 4i64).unwrap();
    runtime.events_mut().emit(1, "hit", 5i64).unwrap();

    let report = runtime.advance(DT + DT * 4 / 100, 1).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(runtime.accumulator_ns(), DT * 4 / 100);
    let report = runtime.advance(DT * 2 + DT / 2, 1).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(report.dropped_steps, 1);
    assert_eq!(runtime.accumulator_ns(), DT * 54 / 100);
    assert_eq!(runtime.dropped_steps(), 1);
    assert_eq!(runtime.time().tick, 2);
    runtime
}

/// Mounts a deterministic system that mutates the scene (component),
/// resources (counter), events (emit), timers (insert) and deferred commands
/// (spawn + set component). It fails on the step whose `ctx.time.tick` equals
/// `fail_at` or the `fail_at` resource value, after mutating state, so runtime
/// rollback is exercised.
fn mount_system(runtime: &mut SceneRuntime, fail_at: Option<u64>) {
    runtime
        .schedule_mut()
        .add_system(
            Stage::Update,
            "sim",
            Box::new(
                move |ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                    let tick = ctx.time.tick;
                    let count = ctx.resources.get_i64("counter").unwrap_or(0) + 1;
                    ctx.resources.insert("counter", count)?;
                    let child = ctx
                        .scene
                        .iter_entities()
                        .find(|entity| entity.name() == Some("child"))
                        .map(|entity| entity.id());
                    if let Some(child) = child {
                        ctx.scene.set_component(
                            child,
                            "steps",
                            ComponentValue::Int(tick as i64),
                        )?;
                    }
                    ctx.emit("tick", tick as i64)?;
                    ctx.timers
                        .insert("sys.timer", Timer::repeating(DT * 2).unwrap())?;
                    let pending = ctx
                        .commands
                        .spawn(Some(format!("cmd-{tick}")), None, None)
                        .map_err(|error| SystemError::new(error.to_string()))?;
                    let _ = pending;
                    if let Some(child) = child {
                        ctx.commands
                            .set_component(child, "via_cmd", tick as i64)
                            .map_err(|error| SystemError::new(error.to_string()))?;
                    }
                    let resource_fail = ctx.resources.get_i64("fail_at") == Some(tick as i64);
                    if fail_at == Some(tick) || resource_fail {
                        return Err(SystemError::new("boom"));
                    }
                    Ok(())
                },
            ),
        )
        .unwrap();
}

fn fresh_runtime_with_system(fail_at: Option<u64>) -> SceneRuntime {
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    mount_system(&mut runtime, fail_at);
    runtime
}

/// Records `steps` fixed steps of `source` (which must already have its
/// schedule mounted) and returns the finished replay plus the last digest.
fn record_steps(source: &mut SceneRuntime, steps: usize) -> (SceneRuntimeReplay, WorldDigest) {
    let mut recorder = SceneRuntimeReplayRecorder::new(source).unwrap();
    let mut last = digest_scene_runtime(source).unwrap();
    for _ in 0..steps {
        last = recorder.step(source).unwrap();
    }
    (recorder.finish(), last)
}

fn fnv128(bytes: &[u8]) -> u128 {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    hash
}

fn test_digest_text(text: &str) -> WorldDigest {
    WorldDigest::from_bytes(fnv128(text.as_bytes()).to_be_bytes())
}

fn fnv64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn wrap_payload(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&fnv64(payload).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn replay_payload(
    dt: u64,
    checkpoint_text: &str,
    initial_digest: WorldDigest,
    frames: &[(u64, WorldDigest)],
) -> Vec<u8> {
    let mut payload = Vec::new();
    push_u64(&mut payload, dt);
    push_u32(&mut payload, checkpoint_text.len() as u32);
    payload.extend_from_slice(checkpoint_text.as_bytes());
    payload.extend_from_slice(&initial_digest.as_bytes());
    push_u32(&mut payload, frames.len() as u32);
    for (index, digest) in frames {
        push_u64(&mut payload, *index);
        payload.extend_from_slice(&digest.as_bytes());
    }
    payload
}

fn valid_initial() -> (String, WorldDigest) {
    let runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    let text = runtime.checkpoint().unwrap().to_text();
    let digest = digest_scene_runtime(&runtime).unwrap();
    assert_eq!(digest, test_digest_text(&text));
    (text, digest)
}

#[test]
fn digest_scene_runtime_hashes_checkpoint_text_and_covers_every_field() {
    let base = sample_runtime();
    let base_text = base.checkpoint().unwrap().to_text();
    let base_digest = digest_scene_runtime(&base).unwrap();
    assert_eq!(base_digest, test_digest_text(&base_text));
    assert_eq!(base_digest.to_hex().len(), 32);
    assert_eq!(base_digest.to_string(), base_digest.to_hex());

    // Every checkpoint field changes the digest.
    let mut mutated = sample_runtime();
    mutated.scene_mut().spawn_named("extra-scene").unwrap();
    let d = digest_scene_runtime(&mutated).unwrap();
    assert_ne!(d, base_digest, "scene change must change digest");

    let mut mutated = sample_runtime();
    mutated.resources_mut().insert("acc", 8i64).unwrap();
    let d = digest_scene_runtime(&mutated).unwrap();
    assert_ne!(d, base_digest, "resource change must change digest");

    let mut mutated = sample_runtime();
    mutated.events_mut().emit(2, "extra", 9i64).unwrap();
    let d = digest_scene_runtime(&mutated).unwrap();
    assert_ne!(d, base_digest, "event queue change must change digest");

    let mut mutated = sample_runtime();
    mutated
        .events_mut()
        .subscribe(EventFilter::name("other").unwrap())
        .unwrap();
    let d = digest_scene_runtime(&mutated).unwrap();
    assert_ne!(d, base_digest, "subscription change must change digest");

    let mut mutated = sample_runtime();
    mutated
        .timers_mut()
        .insert("extra.timer", Timer::once(123).unwrap())
        .unwrap();
    let d = digest_scene_runtime(&mutated).unwrap();
    assert_ne!(d, base_digest, "timer change must change digest");

    let mut mutated = sample_runtime();
    let time = mutated.time();
    mutated
        .set_time(SimTime {
            tick: time.tick + 1,
            elapsed_ns: time.elapsed_ns + time.delta_ns,
            delta_ns: time.delta_ns,
            fixed_dt_ns: time.fixed_dt_ns,
        })
        .unwrap();
    let d = digest_scene_runtime(&mutated).unwrap();
    assert_ne!(d, base_digest, "clock change must change digest");

    // Accumulator: a sub-step advance changes only the accumulator remainder.
    let mut mutated = sample_runtime();
    let time_before = mutated.time();
    let dropped_before = mutated.dropped_steps();
    mutated.advance(1_000, 1).unwrap();
    assert_eq!(mutated.time(), time_before);
    assert_eq!(mutated.dropped_steps(), dropped_before);
    let d = digest_scene_runtime(&mutated).unwrap();
    assert_ne!(d, base_digest, "accumulator change must change digest");

    // Dropped steps: two runtimes with identical tick/elapsed/accumulator and
    // identical scene/resources/events/timers but different dropped counters.
    let fresh = || {
        let mut scene = Scene::new();
        let root = scene.spawn_named("root").unwrap();
        scene
            .set_component(root, "hp", ComponentValue::Int(10))
            .unwrap();
        let _ = scene.drain_events().count();
        let mut runtime = SceneRuntime::with_events(scene, DT, Events::new(4).unwrap()).unwrap();
        runtime.resources_mut().insert("acc", 7i64).unwrap();
        runtime
            .timers_mut()
            .insert("t", Timer::repeating(DT * 2).unwrap())
            .unwrap();
        runtime.events_mut().emit(0, "boot", 1i64).unwrap();
        let _ = runtime.events_mut().subscribe(EventFilter::All).unwrap();
        runtime
    };
    let mut dropped_one = fresh();
    dropped_one.advance(2 * DT, 1).unwrap();
    let mut dropped_zero = fresh();
    dropped_zero.advance(DT, 1).unwrap();
    assert_eq!(dropped_one.time(), dropped_zero.time());
    assert_eq!(dropped_one.accumulator_ns(), dropped_zero.accumulator_ns());
    assert_eq!(dropped_one.scene(), dropped_zero.scene());
    assert_eq!(dropped_one.resources(), dropped_zero.resources());
    assert_eq!(dropped_one.events(), dropped_zero.events());
    assert_eq!(dropped_one.timers(), dropped_zero.timers());
    assert_eq!(dropped_one.dropped_steps(), 1);
    assert_eq!(dropped_zero.dropped_steps(), 0);
    assert_ne!(
        digest_scene_runtime(&dropped_one).unwrap(),
        digest_scene_runtime(&dropped_zero).unwrap(),
        "dropped_steps change must change digest"
    );

    // A runtime that cannot be captured fails with Runtime.
    let mut invalid = SceneRuntime::new(Scene::new(), DT).unwrap();
    invalid.advance(DT + 40_000, 1).unwrap();
    invalid
        .set_time(SimTime {
            tick: 1,
            elapsed_ns: DT,
            delta_ns: 30_000,
            fixed_dt_ns: 30_000,
        })
        .unwrap();
    match digest_scene_runtime(&invalid) {
        Err(RuntimeReplayError::Runtime(SceneRuntimeError::InvalidCheckpoint(_))) => {}
        other => panic!("expected Runtime(InvalidCheckpoint), got {other:?}"),
    }
}

#[test]
fn record_play_multi_step_with_systems_events_timers_commands_and_scene() {
    let mut source = sample_runtime();
    mount_system(&mut source, None);
    let initial_text = source.checkpoint().unwrap().to_text();
    let initial_digest = digest_scene_runtime(&source).unwrap();

    let mut recorder = SceneRuntimeReplayRecorder::new(&source).unwrap();
    let mut digests = Vec::new();
    for _ in 0..5 {
        let digest = recorder.step(&mut source).unwrap();
        assert_eq!(digest, digest_scene_runtime(&source).unwrap());
        digests.push(digest);
    }
    let replay = recorder.finish();
    assert_eq!(replay.len(), 5);
    assert!(!replay.is_empty());
    assert_eq!(replay.fixed_dt_ns(), DT);
    assert_eq!(replay.initial_digest(), initial_digest);
    assert_eq!(replay.initial_checkpoint_text(), initial_text);
    for (index, frame) in replay.frames().iter().enumerate() {
        assert_eq!(frame.frame(), index as u64);
        assert_eq!(frame.digest(), digests[index]);
    }
    assert_eq!(
        replay.frames().last().unwrap().digest(),
        *digests.last().unwrap()
    );
    let source_final_text = source.checkpoint().unwrap().to_text();

    // Playback into a fresh runtime with the same schedule and system.
    let mut playback = fresh_runtime_with_system(None);
    let report = replay.play(&mut playback).unwrap();
    assert!(report.is_clean());
    assert!(report.divergence.is_none());
    assert_eq!(report.frames_played, 5);
    assert_eq!(report.final_digest, *digests.last().unwrap());
    assert_eq!(
        report.final_digest,
        digest_scene_runtime(&playback).unwrap()
    );
    assert_eq!(playback.checkpoint().unwrap().to_text(), source_final_text);
    assert_eq!(playback.resources().get_i64("counter"), Some(5));
    assert!(playback.timers().contains("sys.timer"));
    assert!(playback
        .scene()
        .iter_entities()
        .any(|e| e.name() == Some("cmd-6")));
    let child = playback
        .scene()
        .iter_entities()
        .find(|e| e.name() == Some("child"))
        .unwrap();
    assert_eq!(child.component("steps"), Some(&ComponentValue::Int(6)));
    assert_eq!(child.component("via_cmd"), Some(&ComponentValue::Int(6)));
    // 3 initial events + 5 emitted, capacity 4 -> still 4 queued.
    assert_eq!(playback.events().len(), 4);
    assert_eq!(playback.events().emitted_total(), 10);

    // The replay is plain data: it can be played again into the same runtime
    // (which first restores the initial checkpoint) or another runtime.
    let replay_again = replay.play(&mut playback).unwrap();
    assert!(replay_again.is_clean());
    assert_eq!(replay_again.frames_played, 5);
    assert_eq!(replay_again.final_digest, *digests.last().unwrap());
    assert_eq!(playback.checkpoint().unwrap().to_text(), source_final_text);
    let mut other = fresh_runtime_with_system(None);
    assert!(replay.play(&mut other).unwrap().is_clean());
    assert_eq!(other.checkpoint().unwrap().to_text(), source_final_text);

    // Decoding the encoded replay reproduces it exactly and plays cleanly.
    let bytes = replay.to_bytes().unwrap();
    let decoded = SceneRuntimeReplay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    let mut from_codec = fresh_runtime_with_system(None);
    let codec_report = decoded.play(&mut from_codec).unwrap();
    assert!(codec_report.is_clean());
    assert_eq!(codec_report.final_digest, *digests.last().unwrap());
    assert_eq!(
        from_codec.checkpoint().unwrap().to_text(),
        source_final_text
    );
}

#[test]
fn empty_replay_records_initial_state_and_plays_cleanly() {
    let runtime = sample_runtime();
    let initial_text = runtime.checkpoint().unwrap().to_text();
    let initial_digest = digest_scene_runtime(&runtime).unwrap();
    let replay = SceneRuntimeReplayRecorder::new(&runtime).unwrap().finish();
    assert!(replay.is_empty());
    assert_eq!(replay.len(), 0);
    assert!(replay.frames().is_empty());
    assert_eq!(replay.fixed_dt_ns(), DT);
    assert_eq!(replay.initial_digest(), initial_digest);
    assert_eq!(replay.initial_checkpoint_text(), initial_text);

    let mut target = SceneRuntime::new(Scene::new(), DT).unwrap();
    target.scene_mut().spawn_named("stale").unwrap();
    target.resources_mut().insert("stale", 1i64).unwrap();
    let report = replay.play(&mut target).unwrap();
    assert!(report.is_clean());
    assert_eq!(report.frames_played, 0);
    assert_eq!(report.final_digest, initial_digest);
    assert_eq!(target.checkpoint().unwrap().to_text(), initial_text);
    assert_eq!(replay.play(&mut target).unwrap(), report);

    let bytes = replay.to_bytes().unwrap();
    let decoded = SceneRuntimeReplay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert!(decoded.play(&mut target).unwrap().is_clean());
    assert_eq!(target.checkpoint().unwrap().to_text(), initial_text);
}

#[test]
fn recorder_new_captures_state_and_rejects_invalid_runtime_checkpoint() {
    let runtime = sample_runtime();
    let recorder = SceneRuntimeReplayRecorder::new(&runtime).unwrap();
    let replay = recorder.finish();
    assert_eq!(
        replay.initial_checkpoint_text(),
        runtime.checkpoint().unwrap().to_text()
    );
    assert_eq!(
        replay.initial_digest(),
        digest_scene_runtime(&runtime).unwrap()
    );
    assert_eq!(replay.fixed_dt_ns(), DT);
    assert!(replay.is_empty());

    let mut invalid = SceneRuntime::new(Scene::new(), DT).unwrap();
    invalid.advance(DT + 40_000, 1).unwrap();
    invalid
        .set_time(SimTime {
            tick: 1,
            elapsed_ns: DT,
            delta_ns: 30_000,
            fixed_dt_ns: 30_000,
        })
        .unwrap();
    assert!(matches!(
        SceneRuntimeReplayRecorder::new(&invalid),
        Err(RuntimeReplayError::Runtime(
            SceneRuntimeError::InvalidCheckpoint(_)
        ))
    ));
}

#[test]
fn recorder_step_and_play_reject_fixed_step_mismatch_without_side_effects() {
    let mut source = fresh_runtime_with_system(None);
    let mut recorder = SceneRuntimeReplayRecorder::new(&source).unwrap();
    // Change the runtime's fixed step after the recorder captured DT.
    source
        .set_time(SimTime {
            tick: 0,
            elapsed_ns: 0,
            delta_ns: DT * 2,
            fixed_dt_ns: DT * 2,
        })
        .unwrap();
    let before = source.checkpoint().unwrap().to_text();
    match recorder.step(&mut source) {
        Err(RuntimeReplayError::FixedStepMismatch { expected, found }) => {
            assert_eq!(expected, DT);
            assert_eq!(found, DT * 2);
        }
        other => panic!("expected FixedStepMismatch, got {other:?}"),
    }
    assert_eq!(source.checkpoint().unwrap().to_text(), before);
    assert!(recorder.finish().is_empty());

    // Playback checks the destination runtime's fixed step before restoring.
    let mut ok_source = fresh_runtime_with_system(None);
    let (replay, _) = record_steps(&mut ok_source, 2);
    let mut target = SceneRuntime::new(Scene::new(), DT * 2).unwrap();
    let before = target.checkpoint().unwrap().to_text();
    match replay.play(&mut target) {
        Err(RuntimeReplayError::FixedStepMismatch { expected, found }) => {
            assert_eq!(expected, DT);
            assert_eq!(found, DT * 2);
        }
        other => panic!("expected FixedStepMismatch, got {other:?}"),
    }
    assert_eq!(target.checkpoint().unwrap().to_text(), before);

    // An empty replay with a mismatched fixed step fails the same way.
    let empty = SceneRuntimeReplayRecorder::new(&SceneRuntime::new(Scene::new(), DT).unwrap())
        .unwrap()
        .finish();
    assert!(matches!(
        empty.play(&mut target),
        Err(RuntimeReplayError::FixedStepMismatch { .. })
    ));
}

#[test]
fn rec_step_failure_leaves_runtime_rolled_back_and_recording_continues() {
    let mut runtime = sample_runtime();
    mount_system(&mut runtime, None);
    let mut recorder = SceneRuntimeReplayRecorder::new(&runtime).unwrap();
    let calls = Rc::new(Cell::new(0usize));
    let hook_calls = Rc::clone(&calls);
    let first = recorder
        .step_with(&mut runtime, move |_| hook_calls.set(hook_calls.get() + 1))
        .unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(first, digest_scene_runtime(&runtime).unwrap());

    // Arm the failure resource for the next step (tick 3) after frame 0.
    runtime.resources_mut().insert("fail_at", 3i64).unwrap();
    let before_attempt = runtime.checkpoint().unwrap().to_text();
    let hook_calls = Rc::clone(&calls);
    match recorder.step_with(&mut runtime, move |_| hook_calls.set(hook_calls.get() + 1)) {
        Err(RuntimeReplayError::Runtime(SceneRuntimeError::SystemFailed {
            stage,
            system,
            error,
        })) => {
            assert_eq!(stage, Stage::Update);
            assert_eq!(system, "sim");
            assert!(error.to_string().contains("boom"), "{error}");
        }
        other => panic!("expected Runtime(SystemFailed), got {other:?}"),
    }
    // The failed step rolled back everything, and the hook was not called.
    assert_eq!(runtime.checkpoint().unwrap().to_text(), before_attempt);
    assert_eq!(calls.get(), 1, "hook must not run for a failed step");
    assert_eq!(runtime.resources().get_i64("counter"), Some(1));
    assert_eq!(runtime.time().tick, 3);

    // Disarm the failure and continue recording: state is exactly as it was
    // after frame 0, so the replayed trajectory from the initial checkpoint is
    // identical to an uninterrupted run.
    runtime.resources_mut().remove("fail_at");
    assert_eq!(
        runtime.checkpoint().unwrap().to_text(),
        {
            let mut reference = sample_runtime();
            mount_system(&mut reference, None);
            reference.step().unwrap();
            reference.checkpoint().unwrap().to_text()
        },
        "failed step must leave no trace in the runtime"
    );
    let hook_calls = Rc::clone(&calls);
    let second = recorder
        .step_with(&mut runtime, move |_| hook_calls.set(hook_calls.get() + 1))
        .unwrap();
    assert_eq!(calls.get(), 2);
    assert_ne!(second, first);
    let replay = recorder.finish();
    assert_eq!(replay.len(), 2, "failed step must not append a frame");
    assert_eq!(replay.frames()[0].frame(), 0);
    assert_eq!(replay.frames()[0].digest(), first);
    assert_eq!(replay.frames()[1].frame(), 1);
    assert_eq!(replay.frames()[1].digest(), second);

    let mut playback = fresh_runtime_with_system(None);
    let report = replay.play(&mut playback).unwrap();
    assert!(report.is_clean());
    assert_eq!(report.frames_played, 2);
    assert_eq!(report.final_digest, second);
    assert_eq!(playback.resources().get_i64("counter"), Some(2));
    assert_eq!(
        playback.checkpoint().unwrap().to_text(),
        runtime.checkpoint().unwrap().to_text()
    );
}

#[test]
fn play_reports_divergence_when_a_frame_step_fails() {
    let mut source = fresh_runtime_with_system(None);
    let (replay, _) = record_steps(&mut source, 3);
    let frame_digests: Vec<WorldDigest> = replay.frames().iter().map(|f| f.digest()).collect();

    // Same mounting but a system that fails on tick 1 (the second frame).
    let mut playback = fresh_runtime_with_system(Some(1));
    let calls = Rc::new(Cell::new(0usize));
    let hook_calls = Rc::clone(&calls);
    let report = replay
        .play_with(&mut playback, move |_index, _runtime| {
            hook_calls.set(hook_calls.get() + 1);
        })
        .unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.frames_played, 1);
    let divergence = report.divergence.clone().expect("divergence");
    assert_eq!(divergence.frame, 1);
    assert_eq!(divergence.expected, frame_digests[1]);
    assert_eq!(divergence.actual, frame_digests[0]);
    assert_eq!(report.final_digest, frame_digests[0]);
    let message = divergence.error.clone().expect("step error text");
    assert!(message.contains("boom"), "{message}");
    assert!(message.contains("sim"), "{message}");
    assert_eq!(
        digest_scene_runtime(&playback).unwrap(),
        frame_digests[0],
        "failed step is rolled back to the end of the previous frame"
    );
    assert_eq!(playback.resources().get_i64("counter"), Some(1));
    assert_eq!(
        calls.get(),
        1,
        "play_with hook runs for frame 0 only, not for the failed frame 1"
    );

    // into_result turns the report into Diverged with the same payload.
    let error = report.clone().into_result().unwrap_err();
    assert!(error.to_string().contains("frame 1"));
    assert!(std::error::Error::source(&error).is_none());
    match error {
        RuntimeReplayError::Diverged(d) => assert_eq!(d, divergence),
        other => panic!("expected Diverged, got {other:?}"),
    }

    // Failure on the very first frame reports frame 0 and the initial state.
    let initial = replay.initial_digest();
    let mut failing_first = fresh_runtime_with_system(Some(0));
    let report = replay.play(&mut failing_first).unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.frames_played, 0);
    let divergence = report.divergence.unwrap();
    assert_eq!(divergence.frame, 0);
    assert_eq!(divergence.expected, frame_digests[0]);
    assert_eq!(divergence.actual, initial);
    assert_eq!(report.final_digest, initial);
    assert!(divergence.error.unwrap().contains("boom"));
}

#[test]
fn play_reports_divergence_on_digest_mismatch_without_step_error() {
    let mut source = fresh_runtime_with_system(None);
    let (replay, _) = record_steps(&mut source, 3);
    let frame_digests: Vec<WorldDigest> = replay.frames().iter().map(|f| f.digest()).collect();

    // A destination runtime with no systems at all cannot reproduce the
    // recording: frame 0 steps successfully but its digest differs.
    let mut empty_schedule = SceneRuntime::new(Scene::new(), DT).unwrap();
    let report = replay.play(&mut empty_schedule).unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.frames_played, 0);
    let divergence = report.divergence.clone().unwrap();
    assert_eq!(divergence.frame, 0);
    assert_eq!(divergence.expected, frame_digests[0]);
    assert_eq!(divergence.error, None);
    let actual = digest_scene_runtime(&empty_schedule).unwrap();
    assert_eq!(divergence.actual, actual);
    assert_eq!(report.final_digest, actual);
    assert_ne!(actual, frame_digests[0]);
    assert_eq!(
        empty_schedule.time().tick,
        1,
        "the initial checkpoint was restored and one fruitless step ran"
    );
    assert!(matches!(
        report.into_result(),
        Err(RuntimeReplayError::Diverged(d)) if d.error.is_none()
    ));

    // A different schedule with different behavior: same system name, but a
    // different resource value written each step.
    let mut other = SceneRuntime::new(Scene::new(), DT).unwrap();
    other
        .schedule_mut()
        .add_system(
            Stage::Update,
            "sim",
            Box::new(|ctx: &mut SystemContext<'_>| -> Result<(), SystemError> {
                let tick = ctx.time.tick;
                ctx.resources.insert("counter", 100i64 + tick as i64)?;
                Ok(())
            }),
        )
        .unwrap();
    let report = replay.play(&mut other).unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.frames_played, 0);
    let divergence = report.divergence.clone().unwrap();
    assert_eq!(divergence.frame, 0);
    assert_eq!(divergence.expected, frame_digests[0]);
    assert_eq!(divergence.error, None);
    assert_ne!(divergence.actual, frame_digests[0]);
    assert_eq!(report.final_digest, divergence.actual);

    // Injection through play_with on a later frame: frames before it match
    // and playback stops at the mutated frame.
    let mut hooked = fresh_runtime_with_system(None);
    let report = replay
        .play_with(&mut hooked, |index, runtime| {
            if index == 1 {
                runtime.resources_mut().insert("injected", 123i64).unwrap();
            }
        })
        .unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.frames_played, 1);
    let divergence = report.divergence.unwrap();
    assert_eq!(divergence.frame, 1);
    assert_eq!(divergence.expected, frame_digests[1]);
    assert_eq!(divergence.error, None);
    let actual = digest_scene_runtime(&hooked).unwrap();
    assert_eq!(divergence.actual, actual);
    assert_eq!(report.final_digest, actual);
    assert_eq!(hooked.resources().get_i64("injected"), Some(123));
}

#[test]
fn step_with_and_play_with_deterministic_injection_is_clean() {
    let mut source = fresh_runtime_with_system(None);
    let mut recorder = SceneRuntimeReplayRecorder::new(&source).unwrap();
    let mut digests = Vec::new();
    for _ in 0..3 {
        let digest = recorder
            .step_with(&mut source, |runtime| {
                let tick = runtime.time().tick as i64;
                runtime.resources_mut().insert("hook", tick).unwrap();
                runtime
                    .scene_mut()
                    .spawn_named(&format!("hook-{tick}"))
                    .unwrap();
            })
            .unwrap();
        digests.push(digest);
    }
    let replay = recorder.finish();
    assert_eq!(replay.len(), 3);
    let source_final_text = source.checkpoint().unwrap().to_text();

    let hook = |_index: usize, runtime: &mut SceneRuntime| {
        let tick = runtime.time().tick as i64;
        runtime.resources_mut().insert("hook", tick).unwrap();
        runtime
            .scene_mut()
            .spawn_named(&format!("hook-{tick}"))
            .unwrap();
    };
    let mut playback = fresh_runtime_with_system(None);
    let report = replay.play_with(&mut playback, hook).unwrap();
    assert!(report.is_clean());
    assert_eq!(report.frames_played, 3);
    assert_eq!(report.final_digest, *digests.last().unwrap());
    assert_eq!(playback.resources().get_i64("hook"), Some(3));
    assert_eq!(playback.checkpoint().unwrap().to_text(), source_final_text);

    // A different deterministic hook injects a different state: frame 0
    // diverges with no step error, and the hook runs once.
    let calls = Rc::new(Cell::new(0usize));
    let hook_calls = Rc::clone(&calls);
    let mut different = fresh_runtime_with_system(None);
    let report = replay
        .play_with(&mut different, move |_index, runtime| {
            hook_calls.set(hook_calls.get() + 1);
            let tick = runtime.time().tick as i64;
            runtime.resources_mut().insert("hook", tick * 100).unwrap();
        })
        .unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.frames_played, 0);
    let divergence = report.divergence.unwrap();
    assert_eq!(divergence.frame, 0);
    assert_eq!(divergence.expected, digests[0]);
    assert_eq!(divergence.error, None);
    assert_eq!(report.final_digest, divergence.actual);
    assert_eq!(calls.get(), 1, "hook must not run after divergence");
    assert_eq!(different.resources().get_i64("hook"), Some(100));
}

#[test]
fn codec_roundtrip_is_byte_deterministic_and_checksum_covers_payload() {
    let mut source = fresh_runtime_with_system(None);
    let mut recorder = SceneRuntimeReplayRecorder::new(&source).unwrap();
    let mut digests = Vec::new();
    for _ in 0..4 {
        digests.push(recorder.step(&mut source).unwrap());
    }
    let replay = recorder.finish();

    let bytes = replay.to_bytes().unwrap();
    assert_eq!(
        bytes,
        replay.to_bytes().unwrap(),
        "encoding is deterministic"
    );
    assert_eq!(&bytes[..17], MAGIC);
    assert_eq!(
        u32::from_le_bytes([bytes[17], bytes[18], bytes[19], bytes[20]]),
        1
    );
    let stored_checksum = u64::from_le_bytes(bytes[21..29].try_into().unwrap());
    assert_eq!(stored_checksum, fnv64(&bytes[HEADER_LEN..]));
    assert_eq!(
        bytes.len(),
        HEADER_LEN + 8 + 4 + replay.initial_checkpoint_text().len() + 16 + 4 + 4 * FRAME_SIZE
    );

    let decoded = SceneRuntimeReplay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(decoded.to_bytes().unwrap(), bytes);
    assert_eq!(decoded.frames(), replay.frames());
    for (index, frame) in decoded.frames().iter().enumerate() {
        assert_eq!(frame.frame(), index as u64);
        assert_eq!(frame.digest(), digests[index]);
    }

    // Header fields of the payload match the replay.
    let payload = &bytes[HEADER_LEN..];
    assert_eq!(u64::from_le_bytes(payload[..8].try_into().unwrap()), DT);
    let text_len = u32::from_le_bytes(payload[8..12].try_into().unwrap()) as usize;
    assert_eq!(text_len, replay.initial_checkpoint_text().len());
    assert_eq!(
        &payload[12..12 + text_len],
        replay.initial_checkpoint_text().as_bytes()
    );
    let digest_at = 12 + text_len;
    assert_eq!(
        &payload[digest_at..digest_at + 16],
        &replay.initial_digest().as_bytes()
    );
    let count_at = digest_at + 16;
    assert_eq!(
        u32::from_le_bytes(payload[count_at..count_at + 4].try_into().unwrap()),
        4
    );
}

#[test]
fn codec_rejects_bad_magic_version_truncated_trailing_and_checksum() {
    let (text, digest) = valid_initial();
    let frame = WorldDigest::from_bytes([0x11; 16]);
    let payload = replay_payload(DT, &text, digest, &[(0, frame)]);
    let valid = wrap_payload(&payload);
    assert!(SceneRuntimeReplay::from_bytes(&valid).is_ok());

    // Bad magic.
    let mut bad = valid.clone();
    bad[0] ^= 0x01;
    assert!(matches!(
        SceneRuntimeReplay::from_bytes(&bad),
        Err(RuntimeReplayError::BadMagic)
    ));
    assert!(matches!(
        SceneRuntimeReplay::from_bytes(b"TRITSCENEREPLAY\0\0"),
        Err(RuntimeReplayError::BadMagic)
    ));

    // Truncated header (before and after the magic).
    for cut in [0usize, 1, 10, 16, 17, 20, 28] {
        assert!(
            matches!(
                SceneRuntimeReplay::from_bytes(&valid[..cut]),
                Err(RuntimeReplayError::Truncated)
            ),
            "cut {cut}"
        );
    }

    // Unsupported version is checked before the checksum.
    let mut wrong_version = valid.clone();
    wrong_version[17] = 9;
    match SceneRuntimeReplay::from_bytes(&wrong_version) {
        Err(RuntimeReplayError::UnsupportedVersion(version)) => assert_eq!(version, 9),
        other => panic!("expected UnsupportedVersion(9), got {other:?}"),
    }

    // Checksum mismatch.
    let mut flipped = valid.clone();
    let last = flipped.len() - 1;
    flipped[last] ^= 0x10;
    match SceneRuntimeReplay::from_bytes(&flipped) {
        Err(RuntimeReplayError::ChecksumMismatch { expected, actual }) => {
            assert_eq!(expected, fnv64(&valid[HEADER_LEN..]));
            assert_eq!(actual, fnv64(&flipped[HEADER_LEN..]));
            assert_ne!(expected, actual);
        }
        other => panic!("expected ChecksumMismatch, got {other:?}"),
    }
    let mut flipped_checksum = valid.clone();
    flipped_checksum[21] ^= 0x01;
    assert!(matches!(
        SceneRuntimeReplay::from_bytes(&flipped_checksum),
        Err(RuntimeReplayError::ChecksumMismatch { .. })
    ));

    // Truncated payload with a valid checksum for the truncated bytes.
    let mut short_payload = payload.clone();
    short_payload.pop();
    assert!(matches!(
        SceneRuntimeReplay::from_bytes(&wrap_payload(&short_payload)),
        Err(RuntimeReplayError::Truncated)
    ));
    for cut in [0usize, 1, 7, 8, 11, 12, payload.len() - 1] {
        assert!(
            matches!(
                SceneRuntimeReplay::from_bytes(&wrap_payload(&payload[..cut])),
                Err(RuntimeReplayError::Truncated)
            ),
            "payload cut {cut}"
        );
    }

    // Trailing bytes after the last frame.
    let mut trailing = payload.clone();
    trailing.extend_from_slice(b"extra");
    match SceneRuntimeReplay::from_bytes(&wrap_payload(&trailing)) {
        Err(RuntimeReplayError::TrailingBytes { extra }) => assert_eq!(extra, 5),
        other => panic!("expected TrailingBytes, got {other:?}"),
    }

    // Empty payload is truncated (no fixed_dt_ns).
    assert!(matches!(
        SceneRuntimeReplay::from_bytes(&wrap_payload(&[])),
        Err(RuntimeReplayError::Truncated)
    ));
}

#[test]
fn codec_rejects_invalid_utf8_bad_checkpoint_digest_and_dt_errors() {
    let (text, digest) = valid_initial();

    // Invalid UTF-8 in the initial checkpoint text.
    let mut payload = Vec::new();
    push_u64(&mut payload, DT);
    push_u32(&mut payload, 2);
    payload.extend_from_slice(&[0xff, 0xfe]);
    payload.extend_from_slice(&digest.as_bytes());
    push_u32(&mut payload, 0);
    assert!(matches!(
        SceneRuntimeReplay::from_bytes(&wrap_payload(&payload)),
        Err(RuntimeReplayError::InvalidUtf8)
    ));

    // Invalid checkpoint text.
    let garbage = "trit-scene-runtime-checkpoint 1\nnot valid\n";
    let bad = wrap_payload(&replay_payload(
        DT,
        garbage,
        WorldDigest::from_bytes([0; 16]),
        &[],
    ));
    match SceneRuntimeReplay::from_bytes(&bad) {
        Err(RuntimeReplayError::InvalidInitialCheckpoint(reason)) => {
            assert!(!reason.is_empty());
        }
        other => panic!("expected InvalidInitialCheckpoint, got {other:?}"),
    }

    // Stored initial digest does not match the canonical checkpoint text.
    let mut wrong_bytes = digest.as_bytes();
    wrong_bytes[0] ^= 0x01;
    let wrong = WorldDigest::from_bytes(wrong_bytes);
    match SceneRuntimeReplay::from_bytes(&wrap_payload(&replay_payload(DT, &text, wrong, &[]))) {
        Err(RuntimeReplayError::InitialDigestMismatch { expected, actual }) => {
            assert_eq!(expected, wrong);
            assert_eq!(actual, digest);
        }
        other => panic!("expected InitialDigestMismatch, got {other:?}"),
    }

    // Stored fixed step disagrees with the checkpoint's fixed step.
    match SceneRuntimeReplay::from_bytes(&wrap_payload(&replay_payload(DT * 2, &text, digest, &[])))
    {
        Err(RuntimeReplayError::FixedStepMismatch { expected, found }) => {
            assert_eq!(expected, DT * 2);
            assert_eq!(found, DT);
        }
        other => panic!("expected FixedStepMismatch, got {other:?}"),
    }

    // Zero fixed step and fixed step above MAX_DT_NS.
    assert!(matches!(
        SceneRuntimeReplay::from_bytes(&wrap_payload(&replay_payload(0, &text, digest, &[]))),
        Err(RuntimeReplayError::ZeroDt)
    ));
    match SceneRuntimeReplay::from_bytes(&wrap_payload(&replay_payload(
        MAX_DT_NS + 1,
        &text,
        digest,
        &[],
    ))) {
        Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "dt_ns");
            assert_eq!(value, MAX_DT_NS + 1);
            assert_eq!(max, MAX_DT_NS);
        }
        other => panic!("expected dt limit, got {other:?}"),
    }
}

#[test]
fn codec_rejects_duplicate_and_gap_frames() {
    let (text, digest) = valid_initial();
    let frame = WorldDigest::from_bytes([0x22; 16]);

    let duplicate = wrap_payload(&replay_payload(
        DT,
        &text,
        digest,
        &[(0, frame), (0, frame)],
    ));
    match SceneRuntimeReplay::from_bytes(&duplicate) {
        Err(RuntimeReplayError::DuplicateFrame(index)) => assert_eq!(index, 0),
        other => panic!("expected DuplicateFrame(0), got {other:?}"),
    }
    let out_of_order = wrap_payload(&replay_payload(
        DT,
        &text,
        digest,
        &[(0, frame), (1, frame), (1, frame)],
    ));
    match SceneRuntimeReplay::from_bytes(&out_of_order) {
        Err(RuntimeReplayError::DuplicateFrame(index)) => assert_eq!(index, 1),
        other => panic!("expected DuplicateFrame(1), got {other:?}"),
    }
    let gap_first = wrap_payload(&replay_payload(DT, &text, digest, &[(1, frame)]));
    match SceneRuntimeReplay::from_bytes(&gap_first) {
        Err(RuntimeReplayError::FrameGap { expected, found }) => {
            assert_eq!(expected, 0);
            assert_eq!(found, 1);
        }
        other => panic!("expected FrameGap, got {other:?}"),
    }
    let gap_middle = wrap_payload(&replay_payload(
        DT,
        &text,
        digest,
        &[(0, frame), (2, frame)],
    ));
    match SceneRuntimeReplay::from_bytes(&gap_middle) {
        Err(RuntimeReplayError::FrameGap { expected, found }) => {
            assert_eq!(expected, 1);
            assert_eq!(found, 2);
        }
        other => panic!("expected FrameGap, got {other:?}"),
    }
}

#[test]
fn codec_rejects_absurd_lengths_without_allocating() {
    let (text, digest) = valid_initial();

    // Enormous initial checkpoint text declarations.
    for text_len in [(MAX_INITIAL_RUNTIME_BYTES + 1) as u32, u32::MAX] {
        let mut payload = Vec::new();
        push_u64(&mut payload, DT);
        push_u32(&mut payload, text_len);
        match SceneRuntimeReplay::from_bytes(&wrap_payload(&payload)) {
            Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "initial checkpoint bytes");
                assert_eq!(value, u64::from(text_len));
                assert_eq!(max, MAX_INITIAL_RUNTIME_BYTES as u64);
            }
            other => panic!("expected initial checkpoint limit, got {other:?}"),
        }
    }
    // Declared text within the limit but absent.
    let mut payload = Vec::new();
    push_u64(&mut payload, DT);
    push_u32(&mut payload, 1_000);
    assert!(matches!(
        SceneRuntimeReplay::from_bytes(&wrap_payload(&payload)),
        Err(RuntimeReplayError::Truncated)
    ));

    // Frame count limits, checked before any frame bytes are needed.
    for count in [MAX_FRAMES as u32 + 1, u32::MAX] {
        let mut payload = Vec::new();
        push_u64(&mut payload, DT);
        push_u32(&mut payload, text.len() as u32);
        payload.extend_from_slice(text.as_bytes());
        payload.extend_from_slice(&digest.as_bytes());
        push_u32(&mut payload, count);
        match SceneRuntimeReplay::from_bytes(&wrap_payload(&payload)) {
            Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
                assert_eq!(what, "frames");
                assert_eq!(value, u64::from(count));
                assert_eq!(max, MAX_FRAMES as u64);
            }
            other => panic!("expected frames limit, got {other:?}"),
        }
    }
    // Frame count within the limit but not enough bytes for the frames.
    let mut exactly = Vec::new();
    push_u64(&mut exactly, DT);
    push_u32(&mut exactly, text.len() as u32);
    exactly.extend_from_slice(text.as_bytes());
    exactly.extend_from_slice(&digest.as_bytes());
    push_u32(&mut exactly, 3);
    push_u64(&mut exactly, 0);
    exactly.extend_from_slice(&[0u8; 16]);
    assert!(matches!(
        SceneRuntimeReplay::from_bytes(&wrap_payload(&exactly)),
        Err(RuntimeReplayError::Truncated)
    ));

    // Whole-file limit is checked before the magic.
    let huge = vec![0u8; MAX_RUNTIME_REPLAY_BYTES + 1];
    match SceneRuntimeReplay::from_bytes(&huge) {
        Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "runtime replay bytes");
            assert_eq!(value, (MAX_RUNTIME_REPLAY_BYTES + 1) as u64);
            assert_eq!(max, MAX_RUNTIME_REPLAY_BYTES as u64);
        }
        other => panic!("expected runtime replay bytes limit, got {other:?}"),
    }
}

#[test]
fn save_load_roundtrip_overwrite_and_failures_clean_up() {
    let dir = TempDir::new();
    let target = dir.join("run.tritreplay");
    let (first, _) = record_steps(&mut fresh_runtime_with_system(None), 3);
    let (second, _) = record_steps(&mut fresh_runtime_with_system(None), 1);
    assert_ne!(first, second);

    first.save(&target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), first.to_bytes().unwrap());
    assert_eq!(dir.entry_names(), vec!["run.tritreplay".to_owned()]);
    let loaded = SceneRuntimeReplay::load(&target).unwrap();
    assert_eq!(loaded, first);
    let mut playback = fresh_runtime_with_system(None);
    assert!(loaded.play(&mut playback).unwrap().is_clean());

    second.save(&target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), second.to_bytes().unwrap());
    assert_eq!(dir.entry_names(), vec!["run.tritreplay".to_owned()]);
    assert_eq!(SceneRuntimeReplay::load(&target).unwrap(), second);

    let blocked = dir.join("blocked");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("keep.txt"), b"keep me").unwrap();
    let error = first.save(&blocked).expect_err("a directory is not a file");
    assert!(matches!(error, RuntimeReplayError::Io(_)), "{error}");
    assert!(blocked.is_dir());
    assert_eq!(fs::read(blocked.join("keep.txt")).unwrap(), b"keep me");
    assert_eq!(
        fs::read(&target).unwrap(),
        second.to_bytes().unwrap(),
        "old file survives a failed save"
    );
    assert_eq!(
        dir.entry_names(),
        vec!["blocked".to_owned(), "run.tritreplay".to_owned()],
        "staging file removed"
    );

    let missing = dir.join("no-such-dir").join("run.tritreplay");
    let error = first.save(&missing).expect_err("missing parent");
    assert!(matches!(error, RuntimeReplayError::Io(_)), "{error}");
    assert_eq!(
        dir.entry_names(),
        vec!["blocked".to_owned(), "run.tritreplay".to_owned()]
    );

    assert!(matches!(
        SceneRuntimeReplay::load(dir.join("absent.tritreplay")),
        Err(RuntimeReplayError::Io(_))
    ));
    assert!(matches!(
        SceneRuntimeReplay::load(&blocked),
        Err(RuntimeReplayError::Io(_))
    ));
    let garbage = dir.join("garbage.bin");
    fs::write(&garbage, b"definitely not a runtime replay").unwrap();
    assert!(matches!(
        SceneRuntimeReplay::load(&garbage),
        Err(RuntimeReplayError::BadMagic)
    ));
    let corrupt = dir.join("corrupt.tritreplay");
    let mut corrupt_bytes = first.to_bytes().unwrap();
    let last = corrupt_bytes.len() - 1;
    corrupt_bytes[last] ^= 0x10;
    fs::write(&corrupt, &corrupt_bytes).unwrap();
    assert!(matches!(
        SceneRuntimeReplay::load(&corrupt),
        Err(RuntimeReplayError::ChecksumMismatch { .. })
    ));

    let final_path = dir.join("final.tritreplay");
    first.save(&final_path).unwrap();
    assert_eq!(SceneRuntimeReplay::load(&final_path).unwrap(), first);
    assert_eq!(fs::read(&final_path).unwrap(), first.to_bytes().unwrap());
}

#[test]
fn load_rejects_oversized_runtime_replay_file_before_reading() {
    let dir = TempDir::new();
    let path = dir.join("huge.tritreplay");
    let file = fs::File::create(&path).unwrap();
    file.set_len(MAX_RUNTIME_REPLAY_BYTES as u64 + 1).unwrap();
    drop(file);
    match SceneRuntimeReplay::load(&path) {
        Err(RuntimeReplayError::LimitExceeded { what, value, max }) => {
            assert_eq!(what, "runtime replay bytes");
            assert_eq!(value, MAX_RUNTIME_REPLAY_BYTES as u64 + 1);
            assert_eq!(max, MAX_RUNTIME_REPLAY_BYTES as u64);
        }
        other => panic!("expected runtime replay bytes limit, got {other:?}"),
    }
}

#[test]
fn runtime_replay_error_display_and_sources() {
    let io_error = RuntimeReplayError::Io(io::Error::other("boom"));
    assert!(io_error.to_string().contains("boom"));
    assert!(std::error::Error::source(&io_error).is_some());
    let from_io: RuntimeReplayError = io::Error::new(io::ErrorKind::NotFound, "missing").into();
    assert!(matches!(from_io, RuntimeReplayError::Io(_)));

    let runtime_error =
        RuntimeReplayError::Runtime(SceneRuntimeError::InvalidCheckpoint("bad".to_owned()));
    assert!(runtime_error.to_string().contains("invalid checkpoint"));
    assert_eq!(
        std::error::Error::source(&runtime_error)
            .expect("runtime source")
            .to_string(),
        SceneRuntimeError::InvalidCheckpoint("bad".to_owned()).to_string()
    );
    let converted: RuntimeReplayError = SceneRuntimeError::InvalidCheckpoint("x".to_owned()).into();
    assert!(matches!(converted, RuntimeReplayError::Runtime(_)));

    assert_eq!(
        RuntimeReplayError::LimitExceeded {
            what: "frames",
            value: 5,
            max: 4,
        }
        .to_string(),
        "frames 5 exceeds limit 4"
    );
    assert_eq!(
        RuntimeReplayError::ZeroDt.to_string(),
        "dt_ns must be greater than zero"
    );
    assert!(RuntimeReplayError::FixedStepMismatch {
        expected: 100,
        found: 200,
    }
    .to_string()
    .contains("100"));
    let a = WorldDigest::from_bytes([0u8; 16]);
    let b = WorldDigest::from_bytes([1u8; 16]);
    assert!(RuntimeReplayError::InitialDigestMismatch {
        expected: a,
        actual: b,
    }
    .to_string()
    .contains(&a.to_hex()));
    assert!(RuntimeReplayError::BadMagic
        .to_string()
        .contains("bad magic"));
    assert!(RuntimeReplayError::UnsupportedVersion(7)
        .to_string()
        .contains('7'));
    assert!(RuntimeReplayError::Truncated
        .to_string()
        .contains("truncated"));
    assert!(RuntimeReplayError::TrailingBytes { extra: 3 }
        .to_string()
        .contains('3'));
    assert!(RuntimeReplayError::InvalidUtf8
        .to_string()
        .contains("UTF-8"));
    assert!(RuntimeReplayError::ChecksumMismatch {
        expected: 1,
        actual: 2,
    }
    .to_string()
    .contains("checksum mismatch"));
    assert!(RuntimeReplayError::DuplicateFrame(4)
        .to_string()
        .contains('4'));
    assert!(RuntimeReplayError::FrameGap {
        expected: 1,
        found: 3,
    }
    .to_string()
    .contains('3'));
    assert!(
        RuntimeReplayError::InvalidInitialCheckpoint("why".to_owned())
            .to_string()
            .contains("why")
    );

    let divergence = RuntimeReplayDivergence {
        frame: 2,
        expected: a,
        actual: b,
        error: Some("nope".to_owned()),
    };
    let diverged = RuntimeReplayError::Diverged(divergence.clone());
    let message = diverged.to_string();
    assert!(
        message.contains("frame 2") && message.contains("nope"),
        "{message}"
    );
    assert!(std::error::Error::source(&diverged).is_none());
    let no_error = RuntimeReplayError::Diverged(RuntimeReplayDivergence {
        error: None,
        ..divergence.clone()
    });
    assert!(no_error.to_string().contains("frame 2"));

    let report = RuntimeReplayReport {
        frames_played: 2,
        final_digest: divergence.actual,
        divergence: Some(divergence),
    };
    assert!(!report.is_clean());
    assert!(matches!(
        report.into_result(),
        Err(RuntimeReplayError::Diverged(_))
    ));
    let clean = RuntimeReplayReport {
        frames_played: 0,
        final_digest: a,
        divergence: None,
    };
    assert!(clean.is_clean());
    assert_eq!(clean.clone().into_result().unwrap(), clean);
}

#[test]
fn codec_tampered_initial_checkpoint_frame_digest_and_fixed_step_detected() {
    let mut source = fresh_runtime_with_system(None);
    let (replay, _) = record_steps(&mut source, 2);
    let bytes = replay.to_bytes().unwrap();
    let payload = bytes[HEADER_LEN..].to_vec();
    let text_len = replay.initial_checkpoint_text().len();
    let digest_at = 8 + 4 + text_len;
    let frames_at = digest_at + 16 + 4;

    // Flip one byte of the stored initial digest; the checksum is recomputed
    // so the semantic check must catch it.
    let mut tampered_payload = payload.clone();
    tampered_payload[digest_at] ^= 0x01;
    match SceneRuntimeReplay::from_bytes(&wrap_payload(&tampered_payload)) {
        Err(RuntimeReplayError::InitialDigestMismatch { expected, actual }) => {
            let mut wrong = replay.initial_digest().as_bytes();
            wrong[0] ^= 0x01;
            assert_eq!(expected, WorldDigest::from_bytes(wrong));
            assert_eq!(actual, replay.initial_digest());
        }
        other => panic!("expected InitialDigestMismatch, got {other:?}"),
    }

    // Replace the initial checkpoint with a different valid checkpoint but
    // keep the old digest: rejected as an initial digest mismatch.
    let mut other_runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    other_runtime.scene_mut().spawn_named("different").unwrap();
    let other_text = other_runtime.checkpoint().unwrap().to_text();
    let other_digest = digest_scene_runtime(&other_runtime).unwrap();
    let frames: Vec<(u64, WorldDigest)> = replay
        .frames()
        .iter()
        .map(|frame| (frame.frame(), frame.digest()))
        .collect();
    let swapped = wrap_payload(&replay_payload(
        DT,
        &other_text,
        replay.initial_digest(),
        &frames,
    ));
    match SceneRuntimeReplay::from_bytes(&swapped) {
        Err(RuntimeReplayError::InitialDigestMismatch { expected, actual }) => {
            assert_eq!(expected, replay.initial_digest());
            assert_eq!(actual, other_digest);
        }
        other => panic!("expected InitialDigestMismatch, got {other:?}"),
    }

    // Invalid checkpoint text in the same position is rejected earlier.
    let garbage = wrap_payload(&replay_payload(
        DT,
        "trit-scene-runtime-checkpoint 1\nbroken\n",
        replay.initial_digest(),
        &frames,
    ));
    assert!(matches!(
        SceneRuntimeReplay::from_bytes(&garbage),
        Err(RuntimeReplayError::InvalidInitialCheckpoint(_))
    ));

    // Tamper with the first frame digest (checksum recomputed): decoding
    // accepts the raw digest value, but playback detects the mismatch.
    let mut tampered_frame_payload = payload.clone();
    tampered_frame_payload[frames_at + 8] ^= 0x80;
    let decoded = SceneRuntimeReplay::from_bytes(&wrap_payload(&tampered_frame_payload)).unwrap();
    assert_ne!(decoded, replay);
    let tampered_expected = decoded.frames()[0].digest();
    assert_ne!(tampered_expected, replay.frames()[0].digest());
    let mut playback = fresh_runtime_with_system(None);
    let report = decoded.play(&mut playback).unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.frames_played, 0);
    let divergence = report.divergence.unwrap();
    assert_eq!(divergence.frame, 0);
    assert_eq!(divergence.expected, tampered_expected);
    assert_eq!(divergence.actual, replay.frames()[0].digest());
    assert_eq!(divergence.error, None);

    // Changing the stored fixed step without changing the checkpoint is
    // rejected as a fixed-step mismatch.
    let mut wrong_dt_payload = payload.clone();
    wrong_dt_payload[..8].copy_from_slice(&(DT * 2).to_le_bytes());
    match SceneRuntimeReplay::from_bytes(&wrap_payload(&wrong_dt_payload)) {
        Err(RuntimeReplayError::FixedStepMismatch { expected, found }) => {
            assert_eq!(expected, DT * 2);
            assert_eq!(found, DT);
        }
        other => panic!("expected FixedStepMismatch, got {other:?}"),
    }
}

#[test]
fn time_overflow_fails_recording_without_frame_and_diverges_on_play() {
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    runtime
        .set_time(SimTime {
            tick: u64::MAX,
            elapsed_ns: 0,
            delta_ns: DT,
            fixed_dt_ns: DT,
        })
        .unwrap();
    let initial_text = runtime.checkpoint().unwrap().to_text();
    let initial_digest = digest_scene_runtime(&runtime).unwrap();
    let mut recorder = SceneRuntimeReplayRecorder::new(&runtime).unwrap();
    match recorder.step(&mut runtime) {
        Err(RuntimeReplayError::Runtime(SceneRuntimeError::TimeOverflow { tick, .. })) => {
            assert_eq!(tick, u64::MAX);
        }
        other => panic!("expected Runtime(TimeOverflow), got {other:?}"),
    }
    assert_eq!(runtime.checkpoint().unwrap().to_text(), initial_text);
    let replay = recorder.finish();
    assert!(replay.is_empty());

    // A hand-built replay with one frame from a tick-overflowed checkpoint:
    // playback stops at frame 0 with the runtime error recorded in the report.
    let payload = replay_payload(
        DT,
        &initial_text,
        initial_digest,
        &[(0, WorldDigest::from_bytes([0x77; 16]))],
    );
    let replay = SceneRuntimeReplay::from_bytes(&wrap_payload(&payload)).unwrap();
    assert_eq!(replay.len(), 1);
    let mut playback = SceneRuntime::new(Scene::new(), DT).unwrap();
    let report = replay.play(&mut playback).unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.frames_played, 0);
    assert_eq!(report.final_digest, initial_digest);
    let divergence = report.divergence.unwrap();
    assert_eq!(divergence.frame, 0);
    assert_eq!(divergence.expected, WorldDigest::from_bytes([0x77; 16]));
    assert_eq!(divergence.actual, initial_digest);
    let message = divergence.error.unwrap();
    assert!(message.contains("overflow"), "{message}");
    assert_eq!(playback.time().tick, u64::MAX);
}

#[test]
fn play_restores_initial_state_after_prior_divergence_and_replays_cleanly() {
    let mut source = fresh_runtime_with_system(None);
    let (replay, last) = record_steps(&mut source, 3);
    let source_final_text = source.checkpoint().unwrap().to_text();

    let mut runtime = fresh_runtime_with_system(Some(1));
    let first = replay.play(&mut runtime).unwrap();
    assert!(!first.is_clean());
    assert_eq!(first.frames_played, 1);
    assert_eq!(first.divergence.as_ref().unwrap().frame, 1);
    assert_eq!(
        digest_scene_runtime(&runtime).unwrap(),
        replay.frames()[0].digest()
    );

    // Remove the failing system and mount the proper one; playing the same
    // replay again on the same runtime restores the initial checkpoint first
    // and now succeeds.
    let removed = runtime.schedule_mut().remove_system("sim").unwrap();
    drop(removed);
    mount_system(&mut runtime, None);
    let second = replay.play(&mut runtime).unwrap();
    assert!(second.is_clean());
    assert_eq!(second.frames_played, 3);
    assert_eq!(second.final_digest, last);
    assert_eq!(runtime.checkpoint().unwrap().to_text(), source_final_text);
}

#[test]
fn play_with_hook_observes_every_frame_index_and_state_before_digest() {
    let mut source = sample_runtime();
    mount_system(&mut source, None);
    let (replay, _) = record_steps(&mut source, 4);

    let mut playback = fresh_runtime_with_system(None);
    let mut observed: Vec<(usize, u64, WorldDigest)> = Vec::new();
    let report = replay
        .play_with(&mut playback, |index, runtime| {
            let tick = runtime.time().tick;
            let digest = digest_scene_runtime(runtime).unwrap();
            observed.push((index, tick, digest));
        })
        .unwrap();
    assert!(report.is_clean());
    assert_eq!(observed.len(), 4);
    for (index, (seen_index, seen_tick, seen_digest)) in observed.iter().enumerate() {
        assert_eq!(*seen_index, index);
        // The initial checkpoint has tick 2; step `index` completes tick 3+index.
        assert_eq!(*seen_tick, 3 + index as u64);
        assert_eq!(*seen_digest, replay.frames()[index].digest());
    }
}

#[test]
fn codec_every_truncation_and_single_byte_change_is_rejected() {
    let mut source = fresh_runtime_with_system(None);
    let (replay, _) = record_steps(&mut source, 2);
    let bytes = replay.to_bytes().unwrap();
    assert!(SceneRuntimeReplay::from_bytes(&bytes).is_ok());

    for cut in 0..bytes.len() {
        assert!(
            SceneRuntimeReplay::from_bytes(&bytes[..cut]).is_err(),
            "truncation at {cut}/{} bytes was accepted",
            bytes.len()
        );
    }
    for index in 0..bytes.len() {
        let mut mutated = bytes.clone();
        mutated[index] ^= 0x01;
        assert!(
            SceneRuntimeReplay::from_bytes(&mutated).is_err(),
            "single-byte change at offset {index} was accepted"
        );
    }
    assert_eq!(SceneRuntimeReplay::from_bytes(&bytes).unwrap(), replay);
}

#[test]
fn step_with_replay_survives_codec_roundtrip_and_replays_cleanly() {
    let mut source = fresh_runtime_with_system(None);
    let mut recorder = SceneRuntimeReplayRecorder::new(&source).unwrap();
    let mut digests = Vec::new();
    for _ in 0..3 {
        digests.push(
            recorder
                .step_with(&mut source, |runtime| {
                    let tick = runtime.time().tick as i64;
                    runtime.resources_mut().insert("codec_hook", tick).unwrap();
                })
                .unwrap(),
        );
    }
    let replay = recorder.finish();
    let bytes = replay.to_bytes().unwrap();
    let decoded = SceneRuntimeReplay::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, replay);
    assert_eq!(decoded.to_bytes().unwrap(), bytes);

    let mut playback = fresh_runtime_with_system(None);
    let report = decoded
        .play_with(&mut playback, |_index, runtime| {
            let tick = runtime.time().tick as i64;
            runtime.resources_mut().insert("codec_hook", tick).unwrap();
        })
        .unwrap();
    assert!(report.is_clean());
    assert_eq!(report.frames_played, 3);
    assert_eq!(report.final_digest, *digests.last().unwrap());
    assert_eq!(
        playback.checkpoint().unwrap().to_text(),
        source.checkpoint().unwrap().to_text()
    );
}
