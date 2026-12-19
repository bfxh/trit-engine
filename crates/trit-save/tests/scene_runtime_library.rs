//! Runtime checkpoint save library: round trips, load_into, rotation, pruning,
//! validation, corruption fallback, listing, deletion and coexistence with the
//! legacy and generic scene libraries.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use common::small_checkpoint;
use trit_save::{
    scene_payload_digest, SaveLibrary, SceneRuntimeLoadReceipt, SceneRuntimeSaveError,
    SceneRuntimeSaveLibrary, SceneRuntimeSaveMeta, SceneSaveLibrary, MAX_GENERATION,
    MAX_GENERATIONS, MAX_LABEL_BYTES, MAX_SAVE_BYTES, MAX_SLOT_LEN, SCENE_RUNTIME_DIGEST_HEX_LEN,
    SCENE_RUNTIME_MAGIC, SCENE_RUNTIME_PAYLOAD_DIGEST_HEX_LEN,
};
use trit_scene::{ComponentValue, Scene, Transform};
use trit_scene_runtime::{
    EventFilter, Events, SceneRuntime, SceneRuntimeCheckpoint, SceneRuntimeError, SimTime, Timer,
    MAX_CHECKPOINT_BYTES,
};

const DT: u64 = 100;
const TEST_MAGIC: &str = "TRITRUNTIMESAVE 1";
const TEST_MAGIC_V2: &str = "TRITRUNTIMESAVE 2";

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory under `D:/tmp` named
/// `trit-save-runtime-test-<pid>-<seq>`.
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
            let path = base.join(format!("trit-save-runtime-test-{pid}-{seq}"));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create temp dir {}: {error}", path.display()),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn join(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.path.join(rel)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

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
        .insert("a.repeat", Timer::repeating(150).unwrap())
        .unwrap();
    let mut once = Timer::once(250).unwrap();
    assert_eq!(once.tick(40), 0);
    runtime.timers_mut().insert("b.once", once).unwrap();
    let mut paused = Timer::repeating(80).unwrap();
    paused.pause();
    runtime.timers_mut().insert("c.paused", paused).unwrap();
    let mut done = Timer::once(50).unwrap();
    assert_eq!(done.tick(60), 1);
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

    let report = runtime.advance(DT + 40, 1).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(runtime.accumulator_ns(), 40);
    let report = runtime.advance(250, 1).unwrap();
    assert_eq!(report.steps_run, 1);
    assert_eq!(report.dropped_steps, 1);
    assert_eq!(runtime.accumulator_ns(), 90);
    assert_eq!(runtime.dropped_steps(), 1);
    assert_eq!(runtime.time().tick, 2);
    runtime
}

fn named_runtime(name: &str) -> SceneRuntime {
    let mut scene = Scene::new();
    scene.spawn_named(name).unwrap();
    let _ = scene.drain_events().count();
    SceneRuntime::new(scene, DT).unwrap()
}

fn runtime_counts(checkpoint: &SceneRuntimeCheckpoint) -> (u64, u64, usize, usize, usize, usize) {
    let scene = Scene::from_text(checkpoint.scene_text()).unwrap();
    let time = checkpoint.time();
    (
        time.tick,
        time.elapsed_ns,
        scene.len(),
        checkpoint.resources().len(),
        checkpoint.events().len(),
        checkpoint.timers().len(),
    )
}

fn runtime_save_files(slot: &Path) -> Vec<u64> {
    let mut out: Vec<u64> = fs::read_dir(slot)
        .expect("slot dir")
        .filter_map(|entry| {
            let entry = entry.expect("entry");
            let name = entry.file_name().into_string().ok()?;
            let digits = name.strip_suffix(".runtime.sav")?;
            if digits.len() == 16 && digits.bytes().all(|byte| byte.is_ascii_digit()) {
                digits.parse::<u64>().ok()
            } else {
                None
            }
        })
        .collect();
    out.sort_unstable();
    out
}

/// Independent FNV-1a 128 implementation used to cross-check metadata digests
/// and hand-built containers.
fn test_payload_digest(bytes: &[u8]) -> String {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    format!("{hash:032x}")
}

#[allow(clippy::too_many_arguments)]
fn raw_runtime_body(
    slot: &str,
    generation: u64,
    label_len: &str,
    label: &[u8],
    tick: &str,
    elapsed_ns: &str,
    entities: &str,
    resources: &str,
    events: &str,
    timers: &str,
    checkpoint_version: &str,
    payload_len: &str,
    payload_digest: &str,
    payload: &[u8],
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!("slot {slot}\ngeneration {generation}\nlabel_len {label_len}\nlabel ").as_bytes(),
    );
    body.extend_from_slice(label);
    body.extend_from_slice(
        format!(
            "\ntick {tick}\nelapsed_ns {elapsed_ns}\nentities {entities}\nresources {resources}\nevents {events}\ntimers {timers}\ncheckpoint_version {checkpoint_version}\npayload_len {payload_len}\npayload_digest {payload_digest}\npayload\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(payload);
    body
}

fn runtime_wrap_body(body: &[u8]) -> Vec<u8> {
    let mut out = format!("{TEST_MAGIC_V2}\n{}\n", trit_save::body_digest(body)).into_bytes();
    out.extend_from_slice(body);
    out
}

fn runtime_wrap_with_digest(body: &[u8], digest: &str) -> Vec<u8> {
    let mut out = format!("{TEST_MAGIC_V2}\n{digest}\n").into_bytes();
    out.extend_from_slice(body);
    out
}

fn runtime_container_for(
    slot: &str,
    generation: u64,
    label: &str,
    checkpoint: &SceneRuntimeCheckpoint,
) -> Vec<u8> {
    let payload = checkpoint.to_text();
    let checkpoint_version = checkpoint.format_version().to_string();
    let (tick, elapsed_ns, entities, resources, events, timers) = runtime_counts(checkpoint);
    let body = raw_runtime_body(
        slot,
        generation,
        &label.len().to_string(),
        label.as_bytes(),
        &tick.to_string(),
        &elapsed_ns.to_string(),
        &entities.to_string(),
        &resources.to_string(),
        &events.to_string(),
        &timers.to_string(),
        &checkpoint_version,
        &payload.len().to_string(),
        &test_payload_digest(payload.as_bytes()),
        payload.as_bytes(),
    );
    runtime_wrap_body(&body)
}

fn runtime_body_of(container: &[u8]) -> &[u8] {
    let first = container
        .iter()
        .position(|&byte| byte == b'\n')
        .expect("magic line");
    let second = container[first + 1..]
        .iter()
        .position(|&byte| byte == b'\n')
        .expect("digest line")
        + first
        + 1;
    &container[second + 1..]
}

fn runtime_split_body(body: &[u8]) -> (&[u8], &[u8]) {
    let marker = b"\npayload\n";
    let position = body
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("payload marker present");
    let cut = position + 1;
    (&body[..cut], &body[cut..])
}

fn runtime_with_meta_line(body: &[u8], name: &str, value: &str) -> Vec<u8> {
    let (meta, tail) = runtime_split_body(body);
    let meta_text = std::str::from_utf8(meta).expect("metadata is UTF-8");
    let prefix = format!("{name} ");
    let mut out = String::new();
    let mut found = false;
    for line in meta_text.split_inclusive('\n') {
        if line.starts_with(&prefix) {
            out.push_str(&prefix);
            out.push_str(value);
            out.push('\n');
            found = true;
        } else {
            out.push_str(line);
        }
    }
    assert!(found, "metadata line `{name}` not found");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(tail);
    bytes
}

fn runtime_with_label(body: &[u8], label: &[u8], fixed_len: Option<&str>) -> Vec<u8> {
    let (meta, tail) = runtime_split_body(body);
    let meta_text = std::str::from_utf8(meta).expect("metadata is UTF-8");
    let mut out: Vec<u8> = Vec::new();
    for line in meta_text.split_inclusive('\n') {
        if line.starts_with("label_len ") {
            out.extend_from_slice(b"label_len ");
            match fixed_len {
                Some(text) => out.extend_from_slice(text.as_bytes()),
                None => out.extend_from_slice(label.len().to_string().as_bytes()),
            }
            out.push(b'\n');
        } else if line.starts_with("label ") {
            out.extend_from_slice(b"label ");
            out.extend_from_slice(label);
            out.push(b'\n');
        } else {
            out.extend_from_slice(line.as_bytes());
        }
    }
    out.extend_from_slice(tail);
    out
}

#[test]
fn payload_digest_and_magic_constants_match_vectors() {
    assert_eq!(test_payload_digest(b""), "6c62272e07bb014262b821756295c58d");
    assert_eq!(scene_payload_digest(b""), test_payload_digest(b""));
    assert_eq!(
        scene_payload_digest(b"a"),
        "d228cb696f1a8caf78912b704e4a8964"
    );
    assert_eq!(
        scene_payload_digest(b"foobar"),
        "343e1662793c64bf6f0d3597ba446f18"
    );
    assert_eq!(scene_payload_digest(b"a").len(), 32);
    assert_eq!(SCENE_RUNTIME_MAGIC, TEST_MAGIC);
    assert_eq!(trit_save::SCENE_RUNTIME_MAGIC_V2, TEST_MAGIC_V2);
    assert_eq!(SCENE_RUNTIME_DIGEST_HEX_LEN, 16);
    assert_eq!(SCENE_RUNTIME_PAYLOAD_DIGEST_HEX_LEN, 32);
    assert_ne!(SCENE_RUNTIME_MAGIC, trit_save::MAGIC);
    assert_ne!(SCENE_RUNTIME_MAGIC, trit_save::SCENE_MAGIC);
    assert_ne!(trit_save::SCENE_RUNTIME_MAGIC_V2, TEST_MAGIC);
    assert_ne!(trit_save::SCENE_RUNTIME_MAGIC_V2, trit_save::MAGIC);
    assert_ne!(trit_save::SCENE_RUNTIME_MAGIC_V2, trit_save::SCENE_MAGIC);
}

#[test]
fn save_and_load_roundtrip_full_runtime_state() {
    let dir = TempDir::new();
    let root = dir.join("nested").join("runtime-saves");
    let library = SceneRuntimeSaveLibrary::new(&root, 4).unwrap();
    assert!(!root.exists(), "new must not create the root");
    assert_eq!(library.root(), root.as_path());
    assert_eq!(library.max_generations(), 4);

    let runtime = sample_runtime();
    let checkpoint = runtime.checkpoint().unwrap();
    let expected_text = checkpoint.to_text();
    assert_eq!(checkpoint.time().tick, 2);
    assert_eq!(checkpoint.time().elapsed_ns, 200);
    assert_eq!(checkpoint.accumulator_ns(), 90);
    assert_eq!(checkpoint.dropped_steps(), 1);
    assert_eq!(checkpoint.resources().len(), 4);
    assert_eq!(checkpoint.events().len(), 4);
    assert_eq!(checkpoint.timers().len(), 4);

    let receipt = library
        .save("slot-one", "  My Runtime ✨  ", &runtime)
        .unwrap();
    assert_eq!(receipt.slot, "slot-one");
    assert_eq!(receipt.generation, 1);
    assert_eq!(
        receipt.path,
        root.join("slot-one").join("0000000000000001.runtime.sav")
    );
    assert!(receipt.pruned.is_empty());
    assert!(!receipt.prune_deferred);
    assert_eq!(receipt.bytes, fs::metadata(&receipt.path).unwrap().len());
    let header = fs::read(&receipt.path).unwrap();
    assert!(header.starts_with(b"TRITRUNTIMESAVE 2\n"));
    let marker = b"\ncheckpoint_version 1\n";
    assert!(header.windows(marker.len()).any(|window| window == marker));

    let loaded = library.load("slot-one").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.generation, 1);
    assert_eq!(loaded.checkpoint, checkpoint);
    assert_eq!(loaded.checkpoint.to_text(), expected_text);
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());
    assert_eq!(loaded.meta.label, "My Runtime ✨");
    assert_eq!(loaded.meta.bytes, receipt.bytes);
    assert_eq!(loaded.meta.tick, 2);
    assert_eq!(loaded.meta.elapsed_ns, 200);
    assert_eq!(loaded.meta.entities, 2);
    assert_eq!(loaded.meta.resources, 4);
    assert_eq!(loaded.meta.events, 4);
    assert_eq!(loaded.meta.timers, 4);
    assert_eq!(
        loaded.meta.payload_digest,
        test_payload_digest(expected_text.as_bytes())
    );
    assert_eq!(loaded.meta.payload_digest.len(), 32);
    assert_eq!(
        loaded.meta.payload_digest,
        loaded.meta.payload_digest.to_ascii_lowercase()
    );

    // Direct generation load reports the same checkpoint and metadata.
    let direct = library.load_generation("slot-one", 1).unwrap();
    assert_eq!(direct.checkpoint, checkpoint);
    assert_eq!(direct.meta, loaded.meta);
    assert!(!direct.recovered_from_corrupt);

    // Saving the runtime again makes generation 2.
    let second = library.save("slot-one", "second", &runtime).unwrap();
    assert_eq!(second.generation, 2);
    assert!(second.pruned.is_empty());
    let reloaded = library.load("slot-one").unwrap();
    assert_eq!(reloaded.generation, 2);
    assert_eq!(reloaded.checkpoint, checkpoint);
    assert_eq!(reloaded.meta.label, "second");
}

#[test]
fn load_into_restores_runtime_and_continues_stepping() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 3).unwrap();
    let source = sample_runtime();
    let expected = source.checkpoint().unwrap();
    let expected_text = expected.to_text();
    let first = library.save("slot", "old", &named_runtime("old")).unwrap();
    let second = library.save("slot", "newest", &source).unwrap();
    assert_eq!((first.generation, second.generation), (1, 2));

    // Destination has stale state that the checkpoint must replace.
    let mut target = SceneRuntime::new(Scene::new(), DT).unwrap();
    target.scene_mut().spawn_named("stale").unwrap();
    target.resources_mut().insert("stale", 1i64).unwrap();

    let receipt: SceneRuntimeLoadReceipt = library.load_into("slot", &mut target).unwrap();
    assert_eq!(receipt.generation, 2);
    assert_eq!(receipt.meta.generation, 2);
    assert_eq!(receipt.meta.label, "newest");
    assert_eq!(receipt.meta.bytes, second.bytes);
    assert_eq!(receipt.meta.entities, 2);
    assert_eq!(receipt.meta.resources, 4);
    assert_eq!(receipt.meta.events, 4);
    assert_eq!(receipt.meta.timers, 4);
    assert!(!receipt.recovered_from_corrupt);
    assert!(receipt.ignored_corrupt_generations.is_empty());
    assert_eq!(target.checkpoint().unwrap().to_text(), expected_text);
    assert_eq!(target.scene().len(), 2);
    assert_eq!(target.resources().get_i64("stale"), None);
    assert_eq!(target.resources().get_i64("acc"), Some(7));
    assert_eq!(target.time().tick, 2);
    assert_eq!(target.accumulator_ns(), 90);
    assert_eq!(target.dropped_steps(), 1);

    // The restored runtime is a normal runtime and steps deterministically in
    // lockstep with the source.
    let mut source_mut = source;
    for _ in 0..3 {
        source_mut.step().unwrap();
        target.step().unwrap();
        assert_eq!(
            target.checkpoint().unwrap().to_text(),
            source_mut.checkpoint().unwrap().to_text()
        );
    }
    assert_eq!(target.time().tick, 5);
    assert_eq!(target.resources().get_i64("acc"), Some(7));

    // A corrupt newer generation is skipped, reported, and the older save is
    // still restored into the target.
    let gen3 = dir.join("slot").join("0000000000000003.runtime.sav");
    fs::write(&gen3, b"garbage newest").unwrap();
    let mut fallback = SceneRuntime::new(Scene::new(), DT).unwrap();
    let recovered = library.load_into("slot", &mut fallback).unwrap();
    assert_eq!(recovered.generation, 2);
    assert_eq!(recovered.meta.label, "newest");
    assert!(recovered.recovered_from_corrupt);
    assert_eq!(recovered.ignored_corrupt_generations, vec![3]);
    assert_eq!(fallback.checkpoint().unwrap().to_text(), expected_text);
}

#[test]
fn empty_runtime_and_label_boundaries_roundtrip() {
    let dir = TempDir::new();
    let root = dir.join("nested").join("runtime-saves");
    let library = SceneRuntimeSaveLibrary::new(&root, 3).unwrap();
    assert!(!root.exists());

    let empty = SceneRuntime::new(Scene::new(), DT).unwrap();
    let padded_label = " \t\n\u{3000}空运行时 ✨  \n";
    let receipt = library.save("empty", padded_label, &empty).unwrap();
    assert_eq!(receipt.slot, "empty");
    assert_eq!(receipt.generation, 1);
    assert_eq!(
        receipt.path,
        root.join("empty").join("0000000000000001.runtime.sav")
    );
    assert!(receipt.pruned.is_empty());
    assert!(!receipt.prune_deferred);
    assert_eq!(receipt.bytes, fs::metadata(&receipt.path).unwrap().len());

    let loaded = library.load("empty").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.generation, 1);
    assert_eq!(loaded.meta.label, "空运行时 ✨");
    assert_eq!(loaded.meta.tick, 0);
    assert_eq!(loaded.meta.elapsed_ns, 0);
    assert_eq!(loaded.meta.entities, 0);
    assert_eq!(loaded.meta.resources, 0);
    assert_eq!(loaded.meta.events, 0);
    assert_eq!(loaded.meta.timers, 0);
    assert_eq!(loaded.meta.bytes, receipt.bytes);
    assert_eq!(
        loaded.meta.payload_digest,
        test_payload_digest(empty.checkpoint().unwrap().to_text().as_bytes())
    );
    assert_eq!(loaded.checkpoint, empty.checkpoint().unwrap());
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());

    // Boundary lengths: 48-byte slot and 128-byte trimmed label.
    let boundary_slot = "s".repeat(MAX_SLOT_LEN);
    let boundary_label = "é".repeat(MAX_LABEL_BYTES / 2);
    assert_eq!(boundary_label.len(), MAX_LABEL_BYTES);
    let padded = format!(" \u{3000}{boundary_label}  \n");
    let receipt = library.save(&boundary_slot, &padded, &empty).unwrap();
    assert_eq!(receipt.generation, 1);
    let loaded = library.load(&boundary_slot).unwrap();
    assert_eq!(loaded.meta.label, boundary_label);
    assert_eq!(loaded.generation, 1);
}

#[test]
fn new_validates_root_max_generations_and_never_writes() {
    let dir = TempDir::new();
    let root = dir.join("does-not-exist-yet");
    let library = SceneRuntimeSaveLibrary::new(&root, 1).unwrap();
    assert!(!root.exists(), "new must not create a missing root");
    assert_eq!(library.root(), root.as_path());
    assert_eq!(library.max_generations(), 1);
    assert_eq!(
        SceneRuntimeSaveLibrary::new(&root, MAX_GENERATIONS)
            .unwrap()
            .max_generations(),
        MAX_GENERATIONS
    );
    assert!(!root.exists());

    for bad in [0, MAX_GENERATIONS + 1, 64, usize::MAX] {
        match SceneRuntimeSaveLibrary::new(&root, bad) {
            Err(SceneRuntimeSaveError::InvalidMaxGenerations(value)) => assert_eq!(value, bad),
            other => panic!("expected InvalidMaxGenerations({bad}), got {other:?}"),
        }
    }
    assert!(!root.exists());

    let existing = dir.join("existing");
    fs::create_dir(&existing).unwrap();
    assert_eq!(
        SceneRuntimeSaveLibrary::new(&existing, 2).unwrap().root(),
        existing.as_path()
    );

    let file_root = dir.join("plain-file");
    fs::write(&file_root, b"precious bytes").unwrap();
    match SceneRuntimeSaveLibrary::new(&file_root, 3) {
        Err(SceneRuntimeSaveError::RootNotDirectory(path)) => assert_eq!(path, file_root),
        other => panic!("expected RootNotDirectory, got {other:?}"),
    }
    assert_eq!(fs::read(&file_root).unwrap(), b"precious bytes");

    match SceneRuntimeSaveLibrary::new("", 3) {
        Err(SceneRuntimeSaveError::Io(error)) => {
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput)
        }
        other => panic!("expected Io(InvalidInput), got {other:?}"),
    }

    // A missing root lists as empty without being created.
    assert!(library.list().unwrap().is_empty());
    assert!(!root.exists());

    // `save` on a library whose root turned into a file fails cleanly too.
    let late_root = dir.join("late-root");
    let late_library = SceneRuntimeSaveLibrary::new(&late_root, 2).unwrap();
    fs::write(&late_root, b"now a file").unwrap();
    assert!(matches!(
        late_library.save("slot", "x", &named_runtime("x")),
        Err(SceneRuntimeSaveError::Io(_))
    ));
    assert_eq!(fs::read(&late_root).unwrap(), b"now a file");
    assert!(late_library.list().is_err());
}

#[test]
fn save_validates_inputs_and_invalid_runtime_checkpoint() {
    let dir = TempDir::new();
    let root = dir.join("never-created");
    let library = SceneRuntimeSaveLibrary::new(&root, 2).unwrap();
    let runtime = named_runtime("valid");

    for bad_slot in [
        "",
        ".",
        "..",
        "../x",
        "a/b",
        "Upper",
        "has space",
        "é",
        &"a".repeat(49),
    ] {
        match library.save(bad_slot, "label", &runtime) {
            Err(SceneRuntimeSaveError::InvalidSlot(_)) => {}
            other => panic!("expected InvalidSlot for {bad_slot:?}, got {other:?}"),
        }
    }
    for bad_label in [
        "",
        "   ",
        "line\nbreak",
        "tab\tinside",
        "nul\0byte",
        "esc\u{1b}",
        &"a".repeat(129),
        &"é".repeat(65),
    ] {
        match library.save("slot", bad_label, &runtime) {
            Err(SceneRuntimeSaveError::InvalidLabel(_)) => {}
            other => panic!("expected InvalidLabel for {bad_label:?}, got {other:?}"),
        }
    }
    // Invalid arguments are rejected before the runtime is even captured.
    let mut invalid_runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    invalid_runtime.advance(DT + 40, 1).unwrap();
    invalid_runtime
        .set_time(SimTime {
            tick: 1,
            elapsed_ns: 100,
            delta_ns: 30,
            fixed_dt_ns: 30,
        })
        .unwrap();
    assert!(matches!(
        invalid_runtime.checkpoint(),
        Err(SceneRuntimeError::InvalidCheckpoint(_))
    ));
    match library.save("slot", "label", &invalid_runtime) {
        Err(SceneRuntimeSaveError::Runtime(SceneRuntimeError::InvalidCheckpoint(_))) => {}
        other => panic!("expected Runtime(InvalidCheckpoint), got {other:?}"),
    }
    assert!(!root.exists(), "failed saves must not create the root");

    // An invalid checkpoint argument to save_checkpoint fails the same way,
    // after the slot and label checks.
    match library.save_checkpoint("../bad", "label", &runtime.checkpoint().unwrap()) {
        Err(SceneRuntimeSaveError::InvalidSlot(_)) => {}
        other => panic!("expected InvalidSlot, got {other:?}"),
    }
    assert!(!root.exists());
}

#[test]
fn save_checkpoint_direct_and_metadata_fields() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 2).unwrap();
    let runtime = sample_runtime();
    let checkpoint = runtime.checkpoint().unwrap();

    let receipt = library
        .save_checkpoint("direct", " checkpoint label ", &checkpoint)
        .unwrap();
    assert_eq!(receipt.generation, 1);
    assert_eq!(receipt.slot, "direct");
    assert_eq!(receipt.bytes, fs::metadata(&receipt.path).unwrap().len());
    let raw = fs::read_to_string(&receipt.path).unwrap();
    assert!(raw.contains("\ntick 2\n"));
    assert!(raw.contains("\nelapsed_ns 200\n"));
    assert!(raw.contains("\nentities 2\n"));
    assert!(raw.contains("\nresources 4\n"));
    assert!(raw.contains("\nevents 4\n"));
    assert!(raw.contains("\ntimers 4\n"));
    let payload = checkpoint.try_to_text().unwrap();
    assert!(raw.contains(&format!(
        "\npayload_digest {}\n",
        test_payload_digest(payload.as_bytes())
    )));
    assert!(raw.contains("\ncheckpoint_version 1\n"));
    assert!(raw.ends_with(&format!("payload\n{payload}")));

    let loaded = library.load("direct").unwrap();
    assert_eq!(loaded.checkpoint, checkpoint);
    assert_eq!(loaded.meta.label, "checkpoint label");
    assert_eq!(
        loaded.meta,
        SceneRuntimeSaveMeta {
            label: "checkpoint label".to_owned(),
            generation: 1,
            bytes: receipt.bytes,
            tick: 2,
            elapsed_ns: 200,
            entities: 2,
            resources: 4,
            events: 4,
            timers: 4,
            payload_digest: test_payload_digest(payload.as_bytes()),
        }
    );
}

#[test]
fn load_into_fixed_step_mismatch_leaves_target_untouched() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 2).unwrap();
    let source = sample_runtime();
    library.save("slot", "label", &source).unwrap();

    let mut target = SceneRuntime::new(Scene::new(), DT * 2).unwrap();
    target.scene_mut().spawn_named("keep-me").unwrap();
    target.resources_mut().insert("keep", 9i64).unwrap();
    let before_text = target.checkpoint().unwrap().to_text();
    match library.load_into("slot", &mut target) {
        Err(SceneRuntimeSaveError::Restore(SceneRuntimeError::CheckpointFixedStepMismatch {
            expected,
            found,
        })) => {
            assert_eq!(expected, DT * 2);
            assert_eq!(found, DT);
        }
        other => panic!("expected Restore(CheckpointFixedStepMismatch), got {other:?}"),
    }
    assert_eq!(target.checkpoint().unwrap().to_text(), before_text);
    assert_eq!(target.fixed_dt_ns(), DT * 2);
    assert_eq!(target.resources().get_i64("keep"), Some(9));
    assert_eq!(target.scene().len(), 1);
    assert_eq!(
        target.scene().name(trit_scene::EntityId(1)),
        Some("keep-me")
    );

    // The matching fixed step succeeds on the same target.
    let mut matching = SceneRuntime::new(Scene::new(), DT).unwrap();
    let receipt = library.load_into("slot", &mut matching).unwrap();
    assert_eq!(receipt.generation, 1);
    assert_eq!(
        matching.checkpoint().unwrap().to_text(),
        source.checkpoint().unwrap().to_text()
    );
}

#[test]
fn load_into_errors_leave_target_untouched() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 2).unwrap();
    let mut target = sample_runtime();
    let before_text = target.checkpoint().unwrap().to_text();

    match library.load_into("missing", &mut target) {
        Err(SceneRuntimeSaveError::NotFound {
            slot,
            generation: None,
        }) => assert_eq!(slot, "missing"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert_eq!(target.checkpoint().unwrap().to_text(), before_text);

    let corrupt = dir.join("broken");
    fs::create_dir(&corrupt).unwrap();
    fs::write(corrupt.join("0000000000000001.runtime.sav"), b"junk one").unwrap();
    fs::write(corrupt.join("0000000000000002.runtime.sav"), b"junk two").unwrap();
    match library.load_into("broken", &mut target) {
        Err(SceneRuntimeSaveError::NotFound {
            slot,
            generation: None,
        }) => assert_eq!(slot, "broken"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert_eq!(target.checkpoint().unwrap().to_text(), before_text);

    match library.load_into("../escape", &mut target) {
        Err(SceneRuntimeSaveError::InvalidSlot(_)) => {}
        other => panic!("expected InvalidSlot, got {other:?}"),
    }
    assert_eq!(target.checkpoint().unwrap().to_text(), before_text);

    // The untouched target still works normally.
    target.step().unwrap();
    assert_eq!(target.time().tick, 3);
}

#[test]
fn saves_advance_generations_and_rotate_to_newest_max_generations() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 3).unwrap();
    let slot = dir.join("main");
    fs::create_dir(&slot).unwrap();

    let unrelated: Vec<(&str, &[u8])> = vec![
        ("notes.txt", b"keep me"),
        ("orphan.tmp", b"orphan stage file"),
        ("0000000000000002.runtime.sav.tmp", b"temp for generation 2"),
        ("1.runtime.sav", b"short numeric name"),
        ("00000000000000001.runtime.sav", b"17 digits"),
        ("000000000000000A.runtime.sav", b"non-numeric 16-byte name"),
        ("0000000000000001.runtime.sav.bak", b"backup copy"),
        ("0000000000000001.sav", b"legacy save name"),
        ("0000000000000002.scene.sav", b"scene save name"),
    ];
    for (name, content) in &unrelated {
        fs::write(slot.join(name), content).unwrap();
    }
    fs::create_dir(slot.join("old-notes")).unwrap();
    fs::write(
        slot.join("old-notes").join("0000000000000001.runtime.sav"),
        b"nested",
    )
    .unwrap();

    let mut receipts = Vec::new();
    for index in 1..=5u64 {
        let runtime = named_runtime(&format!("save {index}"));
        let label = format!("save {index}");
        let receipt = library.save("main", &label, &runtime).unwrap();
        assert_eq!(fs::metadata(&receipt.path).unwrap().len(), receipt.bytes);
        receipts.push(receipt);
    }
    let generations: Vec<u64> = receipts.iter().map(|receipt| receipt.generation).collect();
    assert_eq!(generations, vec![1, 2, 3, 4, 5]);
    let pruned: Vec<Vec<u64>> = receipts
        .iter()
        .map(|receipt| receipt.pruned.clone())
        .collect();
    assert_eq!(
        pruned,
        vec![vec![], vec![], vec![], vec![1], vec![2]],
        "each save after the third prunes exactly the oldest remaining generation"
    );
    assert!(receipts.iter().all(|receipt| !receipt.prune_deferred));

    assert_eq!(runtime_save_files(&slot), vec![3, 4, 5]);
    assert!(!slot.join("0000000000000001.runtime.sav").exists());
    assert!(!slot.join("0000000000000002.runtime.sav").exists());
    for (name, content) in &unrelated {
        assert_eq!(
            fs::read(slot.join(name)).unwrap(),
            *content,
            "rotation must not touch {name}"
        );
    }
    assert_eq!(
        fs::read(slot.join("old-notes").join("0000000000000001.runtime.sav")).unwrap(),
        b"nested"
    );

    let loaded = library.load("main").unwrap();
    assert_eq!(loaded.generation, 5);
    assert_eq!(loaded.meta.label, "save 5");
    assert_eq!(
        loaded.checkpoint,
        named_runtime("save 5").checkpoint().unwrap()
    );
    let summary = &library.list().unwrap()[0];
    assert_eq!(summary.oldest_generation, Some(3));
    assert_eq!(summary.newest_generation, Some(5));
    assert_eq!(summary.valid_generations, 3);
    assert_eq!(summary.corrupt_files, 0);
    assert_eq!(summary.latest.as_ref().map(|meta| meta.generation), Some(5));
    assert_eq!(
        summary.latest.as_ref().map(|meta| meta.label.as_str()),
        Some("save 5")
    );
    assert!(!summary.has_corrupt_newer);

    // max_generations = 1 keeps only the newest file.
    let single = SceneRuntimeSaveLibrary::new(dir.join("single-root"), 1).unwrap();
    let first = single.save("only", "a", &named_runtime("a")).unwrap();
    assert_eq!((first.generation, first.pruned.len()), (1, 0));
    let second = single.save("only", "b", &named_runtime("b")).unwrap();
    assert_eq!((second.generation, second.pruned.clone()), (2, vec![1]));
    assert!(!second.prune_deferred);
    let third = single.save("only", "c", &named_runtime("c")).unwrap();
    assert_eq!((third.generation, third.pruned.clone()), (3, vec![2]));
    assert_eq!(
        runtime_save_files(&dir.join("single-root").join("only")),
        vec![3]
    );
}

#[test]
fn prune_deferred_reports_stuck_generation_directory() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 1).unwrap();
    let slot = dir.join("alpha");
    fs::create_dir(&slot).unwrap();
    // A directory occupying generation 1's name: numeric, so it raises the
    // numbering, but `remove_file` cannot delete it.
    let stuck = slot.join("0000000000000001.runtime.sav");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("inner.txt"), b"not a save file").unwrap();

    let first = library
        .save("alpha", "first", &named_runtime("first"))
        .unwrap();
    assert_eq!(first.generation, 2, "the occupied numeric name counts");
    assert!(first.pruned.is_empty());
    assert!(first.prune_deferred, "generation 1 could not be pruned");
    assert!(first.path.exists());
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 2);
    assert_eq!(loaded.meta.label, "first");
    assert!(
        !loaded.recovered_from_corrupt,
        "the stuck directory sits below generation 2 and is never examined"
    );

    let second = library
        .save("alpha", "second", &named_runtime("second"))
        .unwrap();
    assert_eq!(second.generation, 3);
    assert_eq!(second.pruned, vec![2], "generation 2 was removed");
    assert!(second.prune_deferred, "generation 1 is still stuck");
    assert!(!first.path.exists());
    assert_eq!(runtime_save_files(&slot), vec![1, 3]);
    let summary = library.list().unwrap().remove(0);
    assert_eq!(summary.oldest_generation, Some(1));
    assert_eq!(summary.newest_generation, Some(3));
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 1);
    assert_eq!(summary.latest.as_ref().map(|meta| meta.generation), Some(3));
    assert!(!summary.has_corrupt_newer);

    // Once the stuck entry is gone, the next save finishes cleanly.
    fs::remove_dir_all(&stuck).unwrap();
    let third = library
        .save("alpha", "third", &named_runtime("third"))
        .unwrap();
    assert_eq!(third.generation, 4);
    assert_eq!(third.pruned, vec![3]);
    assert!(!third.prune_deferred);
    assert_eq!(runtime_save_files(&slot), vec![4]);
}

fn assert_runtime_falls_back_to_generation_one(
    library: &SceneRuntimeSaveLibrary,
    gen2_path: &Path,
    bytes: &[u8],
    expected: &SceneRuntimeCheckpoint,
    name: &str,
) {
    fs::write(gen2_path, bytes).unwrap();
    let loaded = library
        .load("alpha")
        .unwrap_or_else(|error| panic!("{name}: load failed: {error}"));
    assert_eq!(loaded.generation, 1, "{name}");
    assert_eq!(loaded.meta.generation, 1, "{name}");
    assert!(
        loaded.recovered_from_corrupt,
        "{name}: recovery not flagged"
    );
    assert_eq!(loaded.ignored_corrupt_generations, vec![2], "{name}");
    assert_eq!(loaded.meta.label, "good", "{name}");
    assert_eq!(loaded.checkpoint, *expected, "{name}");
    assert_eq!(
        fs::read(gen2_path).unwrap(),
        bytes,
        "{name}: load must not repair or delete files"
    );
    match library.load_generation("alpha", 2) {
        Err(SceneRuntimeSaveError::Corrupt {
            generation: 2,
            reason,
        }) => assert!(!reason.is_empty(), "{name}: empty reason"),
        other => panic!("{name}: expected Corrupt, got {other:?}"),
    }
    let direct = library.load_generation("alpha", 1).unwrap();
    assert_eq!(direct.generation, 1, "{name}");
    assert_eq!(direct.checkpoint, *expected, "{name}");
    assert!(!direct.recovered_from_corrupt, "{name}");
    assert!(direct.ignored_corrupt_generations.is_empty(), "{name}");

    let listed = library.list().unwrap();
    let summary = &listed[0];
    assert_eq!(summary.slot, "alpha", "{name}");
    assert_eq!(summary.oldest_generation, Some(1), "{name}");
    assert_eq!(summary.newest_generation, Some(2), "{name}");
    assert_eq!(summary.valid_generations, 1, "{name}");
    assert_eq!(summary.corrupt_files, 1, "{name}");
    assert_eq!(
        summary.latest.as_ref().map(|meta| meta.generation),
        Some(1),
        "{name}"
    );
    assert_eq!(
        summary.latest.as_ref().map(|meta| meta.label.as_str()),
        Some("good"),
        "{name}"
    );
    assert!(summary.has_corrupt_newer, "{name}");
}

#[test]
#[allow(clippy::vec_init_then_push)]
fn corrupt_newest_generation_falls_back_with_recovery_report() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 4).unwrap();
    let runtime = sample_runtime();
    let receipt = library.save("alpha", "good", &runtime).unwrap();
    assert_eq!(receipt.generation, 1);
    let expected = runtime.checkpoint().unwrap();
    let gen2_path = dir.join("alpha").join("0000000000000002.runtime.sav");

    let replacement = named_runtime("replacement");
    let replacement_checkpoint = replacement.checkpoint().unwrap();
    let valid2 = runtime_container_for("alpha", 2, "replacement", &replacement_checkpoint);
    fs::write(&gen2_path, &valid2).unwrap();
    let accepted = library.load("alpha").unwrap();
    assert_eq!(accepted.generation, 2);
    assert_eq!(accepted.meta.label, "replacement");
    assert_eq!(accepted.checkpoint, replacement_checkpoint);
    assert!(!accepted.recovered_from_corrupt);

    let body = runtime_body_of(&valid2).to_vec();
    let digest = trit_save::body_digest(&body);
    let mut flipped = digest.clone().into_bytes();
    flipped[0] = if flipped[0] == b'0' { b'1' } else { b'0' };
    let flipped_digest = String::from_utf8(flipped).expect("digest is ASCII");

    let mut wrong_magic = valid2.clone();
    let version_index = TEST_MAGIC_V2.len() - 1;
    wrong_magic[version_index] = b'3';
    let old_magic = {
        let mut out = format!("TRITSCENESAVE 1\n{}\n", trit_save::body_digest(&body)).into_bytes();
        out.extend_from_slice(&body);
        out
    };
    let mut payload_bit_flip = valid2.clone();
    let last = payload_bit_flip.len() - 1;
    payload_bit_flip[last] ^= 0x01;
    let trailing_body = {
        let mut wide = body.clone();
        wide.extend_from_slice(b"extra");
        runtime_wrap_body(&wide)
    };
    let wrong_slot = runtime_container_for("beta", 2, "replacement", &replacement_checkpoint);
    let wrong_generation =
        runtime_container_for("alpha", 1, "replacement", &replacement_checkpoint);

    let bad_payload = b"not a checkpoint\n";
    let bad_checkpoint_payload = runtime_wrap_body(&raw_runtime_body(
        "alpha",
        2,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        "0",
        "0",
        "0",
        "1",
        &bad_payload.len().to_string(),
        &test_payload_digest(bad_payload),
        bad_payload,
    ));
    let non_utf8_payload = runtime_wrap_body(&raw_runtime_body(
        "alpha",
        2,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        "0",
        "0",
        "0",
        "1",
        "2",
        &test_payload_digest(b"\xff\xfe"),
        b"\xff\xfe",
    ));
    let mut wrong_payload_digest = test_payload_digest(expected.to_text().as_bytes());
    let replacement_char = if wrong_payload_digest.starts_with('0') {
        "1"
    } else {
        "0"
    };
    wrong_payload_digest.replace_range(..1, replacement_char);
    let payload_digest_mismatch = runtime_wrap_body(&runtime_with_meta_line(
        &body,
        "payload_digest",
        &wrong_payload_digest,
    ));

    let mut variants: Vec<(&str, Vec<u8>)> = Vec::new();
    variants.push(("empty-file", Vec::new()));
    variants.push(("truncated-half", valid2[..valid2.len() / 2].to_vec()));
    variants.push(("truncated-digest-line", valid2[..20].to_vec()));
    variants.push(("truncated-last-byte", valid2[..valid2.len() - 1].to_vec()));
    variants.push((
        "bad-digest-value",
        runtime_wrap_with_digest(&body, &flipped_digest),
    ));
    variants.push((
        "uppercase-digest",
        runtime_wrap_with_digest(&body, &digest.to_uppercase()),
    ));
    variants.push((
        "digest-not-hex",
        runtime_wrap_with_digest(&body, "zzzzzzzzzzzzzzzz"),
    ));
    variants.push(("unsupported-version", wrong_magic));
    variants.push(("legacy-magic", old_magic));
    variants.push(("payload-bit-flip", payload_bit_flip));
    variants.push(("trailing-data-after-payload", trailing_body));
    variants.push(("slot-metadata-mismatch", wrong_slot));
    variants.push(("generation-metadata-mismatch", wrong_generation));
    variants.push(("payload-not-a-checkpoint", bad_checkpoint_payload));
    variants.push(("payload-not-utf8", non_utf8_payload));
    variants.push(("payload-digest-mismatch", payload_digest_mismatch));

    for (name, bytes) in &variants {
        assert_ne!(bytes, &valid2, "{name}: variant equals a valid container");
        assert_runtime_falls_back_to_generation_one(&library, &gen2_path, bytes, &expected, name);
    }

    // One last check that the slot works normally once the bad file goes.
    fs::remove_file(&gen2_path).unwrap();
    fs::write(&gen2_path, &valid2).unwrap();
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 2);
    assert!(!loaded.recovered_from_corrupt);
}

#[test]
fn tampered_metadata_labels_and_lengths_are_rejected() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 4).unwrap();
    let runtime = sample_runtime();
    library.save("alpha", "good", &runtime).unwrap();
    let expected = runtime.checkpoint().unwrap();
    let gen2_path = dir.join("alpha").join("0000000000000002.runtime.sav");

    let replacement = named_runtime("replacement");
    let replacement_checkpoint = replacement.checkpoint().unwrap();
    let valid2 = runtime_container_for("alpha", 2, "replacement", &replacement_checkpoint);
    let body = runtime_body_of(&valid2).to_vec();

    let mut variants: Vec<(&str, Vec<u8>)> = Vec::new();
    // Wrong metadata values, each with a recomputed body digest.
    for (line, wrong) in [
        ("tick", "3"),
        ("elapsed_ns", "201"),
        ("entities", "3"),
        ("resources", "5"),
        ("events", "3"),
        ("timers", "5"),
    ] {
        variants.push((
            line,
            runtime_wrap_body(&runtime_with_meta_line(&body, line, wrong)),
        ));
    }
    let payload = replacement_checkpoint.to_text();
    // Payload length mismatches: one too short (trailing data) and one too long
    // (truncated); an absurd declaration is refused before reading.
    variants.push((
        "payload-len-short",
        runtime_wrap_body(&runtime_with_meta_line(
            &body,
            "payload_len",
            &(payload.len() - 1).to_string(),
        )),
    ));
    variants.push((
        "payload-len-long",
        runtime_wrap_body(&runtime_with_meta_line(
            &body,
            "payload_len",
            &(payload.len() + 1).to_string(),
        )),
    ));
    variants.push((
        "payload-len-huge",
        runtime_wrap_body(&runtime_with_meta_line(
            &body,
            "payload_len",
            "18446744073709551615",
        )),
    ));
    variants.push((
        "payload-len-over-limit",
        runtime_wrap_body(&runtime_with_meta_line(
            &body,
            "payload_len",
            &(MAX_CHECKPOINT_BYTES + 1).to_string(),
        )),
    ));
    // Payload digest syntax problems.
    for (name, bad_digest) in [
        ("payload-digest-short", "abc"),
        (
            "payload-digest-uppercase",
            "6C62272E07BB014262B821756295C58D",
        ),
        ("payload-digest-non-hex", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
    ] {
        variants.push((
            name,
            runtime_wrap_body(&runtime_with_meta_line(&body, "payload_digest", bad_digest)),
        ));
    }
    // Label problems: empty, untrimmed, over the byte limit, control char and
    // invalid UTF-8; plus a mismatched label_len.
    variants.push((
        "label-empty",
        runtime_wrap_body(&runtime_with_label(&body, b"", None)),
    ));
    variants.push((
        "label-untrimmed",
        runtime_wrap_body(&runtime_with_label(&body, b" padded ", None)),
    ));
    variants.push((
        "label-control-char",
        runtime_wrap_body(&runtime_with_label(&body, b"bad\x01label", None)),
    ));
    variants.push((
        "label-invalid-utf8",
        runtime_wrap_body(&runtime_with_label(&body, b"\xff\xfe", None)),
    ));
    let too_long_label = "a".repeat(MAX_LABEL_BYTES + 1);
    variants.push((
        "label-too-long",
        runtime_wrap_body(&runtime_with_label(&body, too_long_label.as_bytes(), None)),
    ));
    variants.push((
        "label-len-mismatch",
        runtime_wrap_body(&runtime_with_label(&body, b"replacement", Some("4"))),
    ));
    variants.push((
        "label-len-over-limit",
        runtime_wrap_body(&runtime_with_label(&body, b"replacement", Some("129"))),
    ));
    // Wrong payload marker line.
    let mut checked = 0usize;
    for (name, bytes) in &variants {
        assert_ne!(bytes, &valid2, "{name}: variant equals a valid container");
        assert_runtime_falls_back_to_generation_one(&library, &gen2_path, bytes, &expected, name);
        checked += 1;
    }
    assert_eq!(checked, 20);

    // Marker replaced by another word, with a recomputed body digest.
    let text = String::from_utf8(body.clone()).unwrap();
    let bad_marker = text.replacen("\npayload\n", "\npayloads\n", 1);
    let bytes = runtime_wrap_body(bad_marker.as_bytes());
    assert_runtime_falls_back_to_generation_one(
        &library,
        &gen2_path,
        &bytes,
        &expected,
        "bad-payload-marker-real",
    );
}

#[test]
fn several_corrupt_newer_generations_are_all_reported_newest_first() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 5).unwrap();
    let one = named_runtime("one");
    let two = named_runtime("two");
    library.save("alpha", "one", &one).unwrap();
    library.save("alpha", "two", &two).unwrap();
    let slot = dir.join("alpha");
    fs::write(slot.join("0000000000000003.runtime.sav"), b"garbage three").unwrap();
    fs::write(slot.join("0000000000000004.runtime.sav"), b"garbage four").unwrap();

    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 2);
    assert_eq!(loaded.meta.label, "two");
    assert_eq!(loaded.meta.generation, 2);
    assert_eq!(loaded.checkpoint, two.checkpoint().unwrap());
    assert!(loaded.recovered_from_corrupt);
    assert_eq!(loaded.ignored_corrupt_generations, vec![4, 3]);

    let listed = library.list().unwrap();
    let summary = &listed[0];
    assert_eq!(summary.oldest_generation, Some(1));
    assert_eq!(summary.newest_generation, Some(4));
    assert_eq!(summary.valid_generations, 2);
    assert_eq!(summary.corrupt_files, 2);
    assert_eq!(summary.latest.as_ref().map(|meta| meta.generation), Some(2));
    assert_eq!(
        summary.latest.as_ref().map(|meta| meta.label.as_str()),
        Some("two")
    );
    assert!(summary.has_corrupt_newer);

    // Corrupting the second generation too drops the fallback to generation 1.
    fs::write(slot.join("0000000000000002.runtime.sav"), b"garbage two").unwrap();
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "one");
    assert_eq!(loaded.checkpoint, one.checkpoint().unwrap());
    assert!(loaded.recovered_from_corrupt);
    assert_eq!(loaded.ignored_corrupt_generations, vec![4, 3, 2]);
    let summary = &library.list().unwrap()[0];
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 3);
    assert_eq!(summary.latest.as_ref().map(|meta| meta.generation), Some(1));
    assert!(summary.has_corrupt_newer);
}

#[test]
fn corrupt_older_generation_is_neither_reported_nor_recovered() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 4).unwrap();
    let one = named_runtime("one");
    let two = named_runtime("two");
    library.save("alpha", "one", &one).unwrap();
    let gen1 = dir.join("alpha").join("0000000000000001.runtime.sav");
    fs::write(&gen1, b"damaged generation one").unwrap();
    // The damaged file still owns number 1, so the next save is generation 2.
    let receipt = library.save("alpha", "two", &two).unwrap();
    assert_eq!(receipt.generation, 2);

    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 2);
    assert_eq!(loaded.meta.label, "two");
    assert_eq!(loaded.checkpoint, two.checkpoint().unwrap());
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());

    let summary = &library.list().unwrap()[0];
    assert_eq!(summary.oldest_generation, Some(1));
    assert_eq!(summary.newest_generation, Some(2));
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 1);
    assert_eq!(summary.latest.as_ref().map(|meta| meta.generation), Some(2));
    assert!(
        !summary.has_corrupt_newer,
        "the corrupt file is older than the newest valid generation"
    );
}

#[test]
fn all_corrupt_and_junk_slots_are_not_found_and_junk_is_ignored() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 3).unwrap();

    let alpha = dir.join("alpha");
    fs::create_dir(&alpha).unwrap();
    fs::write(alpha.join("0000000000000001.runtime.sav"), b"garbage one").unwrap();
    fs::write(alpha.join("0000000000000002.runtime.sav"), b"garbage two").unwrap();
    // Junk and other formats' files must not make an otherwise empty slot found.
    fs::write(alpha.join("0000000000000001.sav"), b"legacy").unwrap();
    fs::write(alpha.join("0000000000000002.scene.sav"), b"scene").unwrap();
    fs::write(alpha.join("0000000000000003.runtime.sav.tmp"), b"tmp").unwrap();

    let empty = dir.join("empty");
    fs::create_dir(&empty).unwrap();
    let only_legacy = dir.join("only-legacy");
    fs::create_dir(&only_legacy).unwrap();
    fs::write(only_legacy.join("0000000000000001.sav"), b"legacy").unwrap();
    fs::write(only_legacy.join("0000000000000002.scene.sav"), b"scene").unwrap();
    // Non-slot directories and files under the root are ignored by list.
    fs::create_dir(dir.join("Bad Slot")).unwrap();
    fs::write(dir.join("notes.txt"), b"notes").unwrap();

    for slot in ["alpha", "empty", "only-legacy", "missing"] {
        match library.load(slot) {
            Err(SceneRuntimeSaveError::NotFound {
                slot: reported,
                generation: None,
            }) => assert_eq!(reported, slot),
            other => panic!("expected NotFound for {slot}, got {other:?}"),
        }
    }

    let summaries = library.list().unwrap();
    let slots: Vec<&str> = summaries
        .iter()
        .map(|summary| summary.slot.as_str())
        .collect();
    assert_eq!(slots, vec!["alpha", "empty", "only-legacy"]);
    let alpha_summary = &summaries[0];
    assert_eq!(alpha_summary.oldest_generation, Some(1));
    assert_eq!(alpha_summary.newest_generation, Some(2));
    assert_eq!(alpha_summary.valid_generations, 0);
    assert_eq!(alpha_summary.corrupt_files, 2);
    assert!(alpha_summary.latest.is_none());
    assert!(alpha_summary.has_corrupt_newer);
    for summary in &summaries[1..] {
        assert_eq!(summary.oldest_generation, None);
        assert_eq!(summary.newest_generation, None);
        assert_eq!(summary.valid_generations, 0);
        assert_eq!(summary.corrupt_files, 0);
        assert!(summary.latest.is_none());
        assert!(!summary.has_corrupt_newer);
    }
}

#[test]
fn load_generation_specific_success_corrupt_and_missing() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 3).unwrap();
    let runtime = named_runtime("specific");
    let receipt = library.save("slot", "first", &runtime).unwrap();
    assert_eq!(receipt.generation, 1);
    let checkpoint = runtime.checkpoint().unwrap();

    let loaded = library.load_generation("slot", 1).unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.generation, 1);
    assert_eq!(loaded.checkpoint, checkpoint);
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());

    for missing in [0, 2, MAX_GENERATION + 1, u64::MAX] {
        match library.load_generation("slot", missing) {
            Err(SceneRuntimeSaveError::NotFound {
                slot,
                generation: Some(generation),
            }) => {
                assert_eq!(slot, "slot");
                assert_eq!(generation, missing);
            }
            other => panic!("expected NotFound(Some({missing})), got {other:?}"),
        }
    }
    match library.load_generation("missing", 1) {
        Err(SceneRuntimeSaveError::NotFound {
            slot,
            generation: Some(1),
        }) => assert_eq!(slot, "missing"),
        other => panic!("expected NotFound, got {other:?}"),
    }

    let gen2 = dir.join("slot").join("0000000000000002.runtime.sav");
    fs::write(&gen2, b"corrupt generation two").unwrap();
    match library.load_generation("slot", 2) {
        Err(SceneRuntimeSaveError::Corrupt { generation, reason }) => {
            assert_eq!(generation, 2);
            assert!(!reason.is_empty());
        }
        other => panic!("expected Corrupt(2), got {other:?}"),
    }
    // The valid generation 1 still loads directly and through load().
    assert_eq!(
        library.load_generation("slot", 1).unwrap().checkpoint,
        checkpoint
    );
    let newest = library.load("slot").unwrap();
    assert_eq!(newest.generation, 1);
    assert_eq!(newest.ignored_corrupt_generations, vec![2]);
    assert!(newest.recovered_from_corrupt);

    // Invalid slot names are rejected before reading anything.
    match library.load_generation("../slot", 1) {
        Err(SceneRuntimeSaveError::InvalidSlot(_)) => {}
        other => panic!("expected InvalidSlot, got {other:?}"),
    }
}

#[test]
fn list_mixed_slots_sorted_and_ignores_other_files() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 4).unwrap();
    let zeta = named_runtime("zeta");
    let alpha = named_runtime("alpha");
    library.save("zeta", "zeta 1", &zeta).unwrap();
    library.save("alpha", "alpha 1", &alpha).unwrap();
    let alpha2 = library.save("alpha", "alpha 2", &alpha).unwrap();
    assert_eq!(alpha2.generation, 2);

    // A slot with a placeholder directory, a legacy file and a scene file but
    // no valid runtime save.
    let placeholders = dir.join("placeholders");
    fs::create_dir_all(placeholders.join("0000000000000001.runtime.sav")).unwrap();
    fs::write(placeholders.join("0000000000000001.sav"), b"legacy").unwrap();
    fs::write(placeholders.join("0000000000000002.scene.sav"), b"scene").unwrap();
    fs::write(placeholders.join("readme.txt"), b"hi").unwrap();

    // Non-directory entries and invalid slot names at the root are ignored.
    fs::write(dir.join("plain-file"), b"not a slot").unwrap();
    fs::create_dir(dir.join("Invalid.Slot")).unwrap();

    let summaries = library.list().unwrap();
    let names: Vec<&str> = summaries.iter().map(|s| s.slot.as_str()).collect();
    assert_eq!(names, vec!["alpha", "placeholders", "zeta"]);
    let alpha_summary = &summaries[0];
    assert_eq!(alpha_summary.oldest_generation, Some(1));
    assert_eq!(alpha_summary.newest_generation, Some(2));
    assert_eq!(alpha_summary.valid_generations, 2);
    assert_eq!(alpha_summary.corrupt_files, 0);
    assert_eq!(alpha_summary.latest.as_ref().map(|m| m.generation), Some(2));
    assert_eq!(
        alpha_summary.latest.as_ref().map(|m| m.label.as_str()),
        Some("alpha 2")
    );
    assert!(!alpha_summary.has_corrupt_newer);

    let placeholder_summary = &summaries[1];
    assert_eq!(placeholder_summary.slot, "placeholders");
    assert_eq!(placeholder_summary.oldest_generation, Some(1));
    assert_eq!(placeholder_summary.newest_generation, Some(1));
    assert_eq!(placeholder_summary.valid_generations, 0);
    assert_eq!(placeholder_summary.corrupt_files, 1);
    assert!(placeholder_summary.latest.is_none());
    assert!(placeholder_summary.has_corrupt_newer);

    let zeta_summary = &summaries[2];
    assert_eq!(
        zeta_summary.latest.as_ref().map(|m| m.label.as_str()),
        Some("zeta 1")
    );
    assert_eq!(zeta_summary.valid_generations, 1);
}

#[test]
fn delete_slot_removes_only_real_directory() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 2).unwrap();
    let runtime = named_runtime("to delete");
    library.save("slot", "one", &runtime).unwrap();
    library.save("slot", "two", &runtime).unwrap();
    // Coexisting legacy/scene files inside the slot directory are removed too.
    let slot = dir.join("slot");
    fs::write(slot.join("0000000000000001.sav"), b"legacy").unwrap();
    fs::write(slot.join("0000000000000001.scene.sav"), b"scene").unwrap();
    fs::write(slot.join("notes.txt"), b"note").unwrap();

    assert!(library.delete_slot("slot").unwrap());
    assert!(!slot.exists());
    match library.load("slot") {
        Err(SceneRuntimeSaveError::NotFound {
            slot: reported,
            generation: None,
        }) => assert_eq!(reported, "slot"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert!(!library.delete_slot("slot").unwrap());

    // A regular file with a valid slot name is never deleted.
    fs::write(dir.join("file-slot"), b"precious").unwrap();
    assert!(!library.delete_slot("file-slot").unwrap());
    assert_eq!(fs::read(dir.join("file-slot")).unwrap(), b"precious");

    match library.delete_slot("Bad Slot") {
        Err(SceneRuntimeSaveError::InvalidSlot(_)) => {}
        other => panic!("expected InvalidSlot, got {other:?}"),
    }

    // A fresh save after deletion starts at generation 1 again.
    let receipt = library.save("slot", "fresh", &runtime).unwrap();
    assert_eq!(receipt.generation, 1);
}

#[test]
fn coexists_with_legacy_and_scene_libraries_in_same_root() {
    let dir = TempDir::new();
    let legacy = SaveLibrary::new(dir.path(), 2).unwrap();
    let scene_library = SceneSaveLibrary::new(dir.path(), 2).unwrap();
    let runtime_library = SceneRuntimeSaveLibrary::new(dir.path(), 2).unwrap();

    let mut scene = Scene::new();
    scene.spawn_named("scene entity").unwrap();
    let runtime = named_runtime("runtime entity");

    // All three formats save into the same slot directory with independent
    // generation numbering.
    let legacy_receipt = legacy
        .save("shared", &small_checkpoint(), "legacy")
        .unwrap();
    let scene_receipt = scene_library.save("shared", "scene", &scene).unwrap();
    let runtime_receipt = runtime_library.save("shared", "runtime", &runtime).unwrap();
    assert_eq!(legacy_receipt.generation, 1);
    assert_eq!(scene_receipt.generation, 1);
    assert_eq!(runtime_receipt.generation, 1);
    assert!(legacy_receipt.path.ends_with("0000000000000001.sav"));
    assert!(scene_receipt.path.ends_with("0000000000000001.scene.sav"));
    assert!(runtime_receipt
        .path
        .ends_with("0000000000000001.runtime.sav"));

    // Each library ignores the other formats when numbering and loading.
    let legacy2 = legacy
        .save("shared", &small_checkpoint(), "legacy2")
        .unwrap();
    let scene2 = scene_library.save("shared", "scene2", &scene).unwrap();
    let runtime2 = runtime_library
        .save("shared", "runtime2", &runtime)
        .unwrap();
    assert_eq!(legacy2.generation, 2);
    assert_eq!(scene2.generation, 2);
    assert_eq!(runtime2.generation, 2);
    assert_eq!(legacy.load("shared").unwrap().meta.label, "legacy2");
    assert_eq!(scene_library.load("shared").unwrap().meta.label, "scene2");
    assert_eq!(
        runtime_library.load("shared").unwrap().meta.label,
        "runtime2"
    );
    assert_eq!(
        runtime_library.load("shared").unwrap().checkpoint,
        runtime.checkpoint().unwrap()
    );

    // Only runtime files count in the runtime summary.
    let summary = runtime_library.list().unwrap().remove(0);
    assert_eq!(summary.valid_generations, 2);
    assert_eq!(summary.corrupt_files, 0);
    assert_eq!(summary.oldest_generation, Some(1));
    assert_eq!(summary.newest_generation, Some(2));

    // Deleting the slot removes every format's files in the directory.
    assert!(runtime_library.delete_slot("shared").unwrap());
    assert!(!dir.join("shared").exists());
    assert!(legacy.list().unwrap().is_empty());
    assert!(scene_library.list().unwrap().is_empty());
    assert!(runtime_library.list().unwrap().is_empty());
}

#[test]
fn generation_exhaustion_rejects_save_without_touching_files() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 2).unwrap();
    let slot = dir.join("full");
    fs::create_dir(&slot).unwrap();
    let max_name = format!("{MAX_GENERATION:016}.runtime.sav");
    // A numeric-named directory occupies the largest generation number.
    let occupied = slot.join(&max_name);
    fs::create_dir(&occupied).unwrap();
    let before: Vec<String> = fs::read_dir(&slot)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();

    match library.save("full", "overflow", &named_runtime("overflow")) {
        Err(SceneRuntimeSaveError::GenerationExhausted { slot: reported }) => {
            assert_eq!(reported, "full")
        }
        other => panic!("expected GenerationExhausted, got {other:?}"),
    }
    let after: Vec<String> = fs::read_dir(&slot)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(before, after, "an exhausted save must write nothing");
    assert!(occupied.is_dir());

    // Non-runtime names at or above MAX_GENERATION do not count as runtime
    // generations and are ignored for numbering (though they cannot exist as a
    // larger 16-digit value than MAX_GENERATION anyway); a lower slot with a
    // non-matching high name still saves at generation 1.
    let other = dir.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("9999999999999999.scene.sav"), b"scene").unwrap();
    fs::write(other.join("9999999999999999.sav"), b"legacy").unwrap();
    let receipt = library.save("other", "ok", &named_runtime("ok")).unwrap();
    assert_eq!(receipt.generation, 1);
}

#[test]
fn save_counts_numeric_directory_and_protects_existing_files() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 4).unwrap();
    let slot = dir.join("slot");
    fs::create_dir(&slot).unwrap();
    // Generation 1 is an existing (foreign) numeric file with arbitrary bytes:
    // it counts for numbering and must never be overwritten or removed here
    // (it is older than the new save and within max_generations).
    let gen1 = slot.join("0000000000000001.runtime.sav");
    fs::write(&gen1, b"old contents kept byte-for-byte").unwrap();
    // A malformed temp-like name does not raise the numbering.
    fs::write(
        slot.join("0000000000000009.runtime.sav.tmp"),
        b"staging leftover",
    )
    .unwrap();

    let runtime = named_runtime("newest");
    let receipt = library.save("slot", "newest", &runtime).unwrap();
    assert_eq!(receipt.generation, 2);
    assert_eq!(fs::read(&gen1).unwrap(), b"old contents kept byte-for-byte");
    assert_eq!(
        fs::read(slot.join("0000000000000009.runtime.sav.tmp")).unwrap(),
        b"staging leftover"
    );
    let loaded = library.load("slot").unwrap();
    assert_eq!(loaded.generation, 2);
    assert_eq!(loaded.checkpoint, runtime.checkpoint().unwrap());
    assert!(!loaded.recovered_from_corrupt);

    let summary = library.list().unwrap().remove(0);
    assert_eq!(summary.oldest_generation, Some(1));
    assert_eq!(summary.newest_generation, Some(2));
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 1);
    assert_eq!(summary.latest.as_ref().map(|meta| meta.generation), Some(2));
    assert!(!summary.has_corrupt_newer);

    // Direct load of the damaged generation reports Corrupt, not NotFound.
    match library.load_generation("slot", 1) {
        Err(SceneRuntimeSaveError::Corrupt { generation, reason }) => {
            assert_eq!(generation, 1);
            assert!(!reason.is_empty());
        }
        other => panic!("expected Corrupt(1), got {other:?}"),
    }

    // A numeric directory occupying the next generation raises numbering too
    // and is left untouched.
    let occupied = slot.join("0000000000000003.runtime.sav");
    fs::create_dir(&occupied).unwrap();
    let receipt = library.save("slot", "after-dir", &runtime).unwrap();
    assert_eq!(receipt.generation, 4);
    assert!(occupied.is_dir());
}

#[test]
fn save_rejects_oversized_runtime_without_creating_root() {
    let dir = TempDir::new();
    let root = dir.join("never-created-root");
    let library = SceneRuntimeSaveLibrary::new(&root, 2).unwrap();

    // Each resource value carries 16 * 4096 = 64 KiB of text (the per-value
    // text limit). 560 resources push the canonical checkpoint text above the
    // 32 MiB checkpoint limit without building a huge scene.
    let mut runtime = SceneRuntime::new(Scene::new(), DT).unwrap();
    let chunk = "x".repeat(4096);
    let template = ComponentValue::List(
        (0..16)
            .map(|_| ComponentValue::Text(chunk.clone()))
            .collect(),
    );
    for index in 0..560 {
        runtime
            .resources_mut()
            .insert(&format!("r{index:04}"), template.clone())
            .unwrap();
    }
    match library.save("big", "too large", &runtime) {
        Err(SceneRuntimeSaveError::TooLarge { bytes, limit }) => {
            assert_eq!(limit, MAX_CHECKPOINT_BYTES as u64);
            assert!(bytes > limit, "bytes {bytes} should exceed {limit}");
        }
        other => panic!("expected TooLarge, got {other:?}"),
    }
    assert!(
        !root.exists(),
        "an oversize save must not create the root or slot directory"
    );
}

#[test]
fn huge_corrupt_lines_and_oversize_files_are_rejected() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 2).unwrap();
    let runtime = named_runtime("base");
    library.save("big", "base", &runtime).unwrap();
    let slot = dir.join("big");

    // A 1 MiB magic line.
    let mut huge_magic = vec![b'y'; 1_000_000];
    huge_magic.extend_from_slice(b"\nrest\n");
    fs::write(slot.join("0000000000000002.runtime.sav"), &huge_magic).unwrap();
    let reason = match library.load_generation("big", 2) {
        Err(SceneRuntimeSaveError::Corrupt {
            generation: 2,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(2), got {other:?}"),
    };
    assert!(reason.len() < 512, "reason was {} bytes", reason.len());

    // A 1 MiB slot line with a valid body digest stays bounded and short.
    let huge_slot = format!("slot {}\ngeneration 3\n", "x".repeat(1_000_000));
    fs::write(
        slot.join("0000000000000003.runtime.sav"),
        runtime_wrap_body(huge_slot.as_bytes()),
    )
    .unwrap();
    let reason = match library.load_generation("big", 3) {
        Err(SceneRuntimeSaveError::Corrupt {
            generation: 3,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(3), got {other:?}"),
    };
    assert!(reason.len() < 512, "reason was {} bytes", reason.len());

    // A header that declares an enormous payload and carries none.
    let huge_payload_len = raw_runtime_body(
        "big",
        4,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        "0",
        "0",
        "0",
        "1",
        "18446744073709551615",
        &test_payload_digest(b""),
        b"",
    );
    fs::write(
        slot.join("0000000000000004.runtime.sav"),
        runtime_wrap_body(&huge_payload_len),
    )
    .unwrap();
    let reason = match library.load_generation("big", 4) {
        Err(SceneRuntimeSaveError::Corrupt {
            generation: 4,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(4), got {other:?}"),
    };
    assert!(reason.contains("payload_len"), "{reason}");
    assert!(reason.len() < 512, "reason was {} bytes", reason.len());

    // A payload length at the checkpoint limit but beyond the bytes present.
    let overstated = raw_runtime_body(
        "big",
        5,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        "0",
        "0",
        "0",
        "1",
        &MAX_CHECKPOINT_BYTES.to_string(),
        &test_payload_digest(b""),
        b"",
    );
    fs::write(
        slot.join("0000000000000005.runtime.sav"),
        runtime_wrap_body(&overstated),
    )
    .unwrap();
    let reason = match library.load_generation("big", 5) {
        Err(SceneRuntimeSaveError::Corrupt {
            generation: 5,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(5), got {other:?}"),
    };
    assert!(reason.contains("truncated"), "{reason}");

    // A payload length above the checkpoint limit is refused from the header.
    let too_big_declared = raw_runtime_body(
        "big",
        6,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        "0",
        "0",
        "0",
        "1",
        &(MAX_CHECKPOINT_BYTES + 1).to_string(),
        &test_payload_digest(b""),
        b"",
    );
    fs::write(
        slot.join("0000000000000006.runtime.sav"),
        runtime_wrap_body(&too_big_declared),
    )
    .unwrap();
    let reason = match library.load_generation("big", 6) {
        Err(SceneRuntimeSaveError::Corrupt { reason, .. }) => reason,
        other => panic!("expected Corrupt(6), got {other:?}"),
    };
    assert!(
        reason.contains("payload_len") && reason.contains("limit"),
        "{reason}"
    );

    // An actual file above MAX_SAVE_BYTES is rejected from its length alone.
    let gen7 = slot.join("0000000000000007.runtime.sav");
    {
        let file = fs::File::create(&gen7).unwrap();
        file.set_len(MAX_SAVE_BYTES as u64 + 1).unwrap();
    }
    let loaded = library.load("big").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "base");
    assert_eq!(loaded.checkpoint, runtime.checkpoint().unwrap());
    assert!(loaded.recovered_from_corrupt);
    assert_eq!(loaded.ignored_corrupt_generations, vec![7, 6, 5, 4, 3, 2]);
    match library.load_generation("big", 7) {
        Err(SceneRuntimeSaveError::Corrupt {
            generation: 7,
            reason,
        }) => assert!(reason.contains("limit"), "{reason}"),
        other => panic!("expected Corrupt(7), got {other:?}"),
    }
    let summary = library.list().unwrap().remove(0);
    assert_eq!(summary.oldest_generation, Some(1));
    assert_eq!(summary.newest_generation, Some(7));
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 6);
    assert_eq!(summary.latest.as_ref().map(|meta| meta.generation), Some(1));
    assert!(summary.has_corrupt_newer);
    fs::remove_file(&gen7).unwrap();
}

#[test]
fn every_truncation_and_single_byte_change_is_rejected() {
    let dir = TempDir::new();
    let library = SceneRuntimeSaveLibrary::new(dir.path(), 2).unwrap();
    let runtime = sample_runtime();
    let receipt = library.save("fuzz", "fuzz target", &runtime).unwrap();
    let path = receipt.path.clone();
    let bytes = fs::read(&path).unwrap();
    assert!(library.load_generation("fuzz", 1).is_ok());

    for cut in 0..bytes.len() {
        fs::write(&path, &bytes[..cut]).unwrap();
        match library.load_generation("fuzz", 1) {
            Err(SceneRuntimeSaveError::Corrupt {
                generation: 1,
                reason,
            }) => assert!(!reason.is_empty(), "cut {cut}"),
            other => panic!(
                "truncation at {cut}/{} bytes was not rejected as corrupt: {other:?}",
                bytes.len()
            ),
        }
    }

    let header_end = bytes.len().min(420);
    let indices: Vec<usize> = (0..header_end)
        .chain((header_end..bytes.len()).step_by(4))
        .collect();
    for index in indices {
        let mut mutated = bytes.clone();
        mutated[index] ^= 0x01;
        fs::write(&path, &mutated).unwrap();
        assert!(
            matches!(
                library.load_generation("fuzz", 1),
                Err(SceneRuntimeSaveError::Corrupt { generation: 1, .. })
            ),
            "single-byte change at offset {index} was accepted"
        );
    }

    fs::write(&path, &bytes).unwrap();
    let loaded = library.load("fuzz").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.checkpoint, runtime.checkpoint().unwrap());
}

#[test]
fn errors_display_messages_and_expose_sources() {
    let io_error = SceneRuntimeSaveError::Io(io::Error::other("boom"));
    assert!(io_error.to_string().contains("boom"));
    assert!(std::error::Error::source(&io_error).is_some());
    let from_io: SceneRuntimeSaveError = io::Error::new(io::ErrorKind::NotFound, "missing").into();
    assert!(matches!(from_io, SceneRuntimeSaveError::Io(_)));

    let runtime_error =
        SceneRuntimeSaveError::Runtime(SceneRuntimeError::InvalidCheckpoint("bad".to_owned()));
    assert!(runtime_error.to_string().contains("invalid checkpoint"));
    assert_eq!(
        std::error::Error::source(&runtime_error)
            .expect("runtime source")
            .to_string(),
        SceneRuntimeError::InvalidCheckpoint("bad".to_owned()).to_string()
    );
    let restore_error =
        SceneRuntimeSaveError::Restore(SceneRuntimeError::CheckpointFixedStepMismatch {
            expected: 2,
            found: 1,
        });
    assert!(restore_error.to_string().contains("not restorable"));
    assert!(std::error::Error::source(&restore_error).is_some());

    assert!(SceneRuntimeSaveError::InvalidSlot("x".to_owned())
        .to_string()
        .contains("slot"));
    assert!(SceneRuntimeSaveError::InvalidLabel("x".to_owned())
        .to_string()
        .contains("label"));
    assert!(SceneRuntimeSaveError::InvalidMaxGenerations(0)
        .to_string()
        .contains('0'));
    assert!(SceneRuntimeSaveError::RootNotDirectory(PathBuf::from("x"))
        .to_string()
        .contains("directory"));
    assert!(SceneRuntimeSaveError::Corrupt {
        generation: 3,
        reason: "why".to_owned(),
    }
    .to_string()
    .contains('3'));
    assert!(SceneRuntimeSaveError::NotFound {
        slot: "s".to_owned(),
        generation: None,
    }
    .to_string()
    .contains("no valid runtime save"));
    assert!(SceneRuntimeSaveError::NotFound {
        slot: "s".to_owned(),
        generation: Some(4),
    }
    .to_string()
    .contains('4'));
    assert!(SceneRuntimeSaveError::GenerationExhausted {
        slot: "s".to_owned()
    }
    .to_string()
    .contains("exhausted"));
    assert!(SceneRuntimeSaveError::TooLarge {
        bytes: 10,
        limit: 5,
    }
    .to_string()
    .contains("10"));
}
