//! Generic scene save library: creation, round trips, load_into, rotation,
//! validation, corruption fallback, listing, deletion and coexistence with the
//! legacy checkpoint library.

mod common;

use std::collections::BTreeMap;
use std::error::Error as _;
use std::fs;
use std::io;
use std::path::Path;

use common::{small_checkpoint, TempDir};
use trit_save::{
    scene_payload_digest, SaveError, SaveLibrary, SceneSaveError, SceneSaveLibrary,
    SceneSlotSummary, MAX_GENERATION, MAX_GENERATIONS, MAX_LABEL_BYTES, MAX_SAVE_BYTES,
    MAX_SLOT_LEN,
};
use trit_scene::{ComponentValue, Scene, SceneError, Transform, MAX_TEXT_BYTES, Q16_ONE, Q30_ONE};

use trit_save::SCENE_MAGIC;

const TEST_MAGIC: &str = "TRITSCENESAVE 1";

fn total_components(scene: &Scene) -> usize {
    scene
        .iter_entities()
        .map(|entity| entity.components().len())
        .sum()
}

fn named_scene(name: &str) -> Scene {
    let mut scene = Scene::new();
    let root = scene.spawn_named(name).unwrap();
    let child = scene.spawn_named("child").unwrap();
    scene.set_parent(child, Some(root)).unwrap();
    scene
        .set_component(
            child,
            "note",
            ComponentValue::Text(format!("note for {name}\nline two")),
        )
        .unwrap();
    scene
}

fn rich_scene() -> Scene {
    let mut scene = Scene::new();
    let root = scene.spawn_named("基地 Root ✨").unwrap();
    scene
        .set_transform(
            root,
            Transform::from_trs(
                [1_000, -2_000, 3_000],
                [0, 0, 0, Q30_ONE],
                [Q16_ONE, 2 * Q16_ONE, Q16_ONE / 2],
            ),
        )
        .unwrap();
    let child = scene
        .spawn_named("子节点\n第二行\t\"引号\" \\反斜杠")
        .unwrap();
    scene.set_parent(child, Some(root)).unwrap();
    scene.set_visible(child, false).unwrap();
    scene
        .set_transform(
            child,
            Transform::from_trs([-5, 6, -7], [0, 0, 0, Q30_ONE], [Q16_ONE; 3]),
        )
        .unwrap();
    let grandchild = scene.spawn_named("grandchild").unwrap();
    scene.set_parent(grandchild, Some(child)).unwrap();

    let mut map = BTreeMap::new();
    map.insert("alpha".to_owned(), ComponentValue::Int(-42));
    map.insert("beta".to_owned(), ComponentValue::Float(1.5));
    map.insert(
        "你好".to_owned(),
        ComponentValue::Text("多行\n文本 ✨\t\"quoted\"\\slash".to_owned()),
    );
    map.insert(
        "nested".to_owned(),
        ComponentValue::Map(BTreeMap::from([
            (
                "list".to_owned(),
                ComponentValue::List(vec![
                    ComponentValue::Null,
                    ComponentValue::Bool(true),
                    ComponentValue::Int(i64::MAX),
                    ComponentValue::Int(i64::MIN),
                    ComponentValue::Vec3i([1, -2, 3]),
                    ComponentValue::Float(-0.25),
                    ComponentValue::Text("🚀 emoji\r\n".to_owned()),
                ]),
            ),
            ("flag".to_owned(), ComponentValue::Bool(false)),
        ])),
    );
    scene
        .set_component(grandchild, "meta.map", ComponentValue::Map(map))
        .unwrap();
    scene
        .set_component(
            grandchild,
            "score.vec",
            ComponentValue::Vec3i([10, -20, 30]),
        )
        .unwrap();
    scene
        .set_component(grandchild, "ratio", ComponentValue::Float(0.125))
        .unwrap();

    let second_root = scene.spawn_named("Second 根 🌍").unwrap();
    scene.set_visible(second_root, true).unwrap();
    let leaf = scene.spawn_named("leaf").unwrap();
    scene.set_parent(leaf, Some(second_root)).unwrap();
    scene
        .set_component(
            leaf,
            "tags",
            ComponentValue::List(vec![
                ComponentValue::Text("a".to_owned()),
                ComponentValue::Text("b\nc".to_owned()),
                ComponentValue::Int(7),
            ]),
        )
        .unwrap();
    scene
}

fn scene_save_files(slot: &Path) -> Vec<u64> {
    let mut out: Vec<u64> = fs::read_dir(slot)
        .expect("slot dir")
        .filter_map(|entry| {
            let entry = entry.expect("entry");
            let name = entry.file_name().into_string().ok()?;
            let digits = name.strip_suffix(".scene.sav")?;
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
fn raw_scene_body(
    slot: &str,
    generation: u64,
    label_len: &str,
    label: &[u8],
    entities: &str,
    roots: &str,
    components: &str,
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
            "\nentities {entities}\nroots {roots}\ncomponents {components}\npayload_len {payload_len}\npayload_digest {payload_digest}\npayload\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(payload);
    body
}

fn scene_wrap_body(body: &[u8]) -> Vec<u8> {
    let mut out = format!("{TEST_MAGIC}\n{}\n", trit_save::body_digest(body)).into_bytes();
    out.extend_from_slice(body);
    out
}

fn scene_container_for(slot: &str, generation: u64, label: &str, scene: &Scene) -> Vec<u8> {
    let payload = scene.to_text();
    let body = raw_scene_body(
        slot,
        generation,
        &label.len().to_string(),
        label.as_bytes(),
        &scene.len().to_string(),
        &scene.roots().len().to_string(),
        &total_components(scene).to_string(),
        &payload.len().to_string(),
        &test_payload_digest(payload.as_bytes()),
        payload.as_bytes(),
    );
    scene_wrap_body(&body)
}

fn scene_body_of(container: &[u8]) -> &[u8] {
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

fn scene_split_body(body: &[u8]) -> (&[u8], &[u8]) {
    let marker = b"\npayload\n";
    let position = body
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("payload marker present");
    let cut = position + 1;
    (&body[..cut], &body[cut..])
}

fn scene_with_meta_line(body: &[u8], name: &str, value: &str) -> Vec<u8> {
    let (meta, tail) = scene_split_body(body);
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

fn scene_with_label(body: &[u8], label: &[u8], fixed_len: Option<&str>) -> Vec<u8> {
    let (meta, tail) = scene_split_body(body);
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
fn payload_digest_matches_fnv1a128_vectors() {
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
}

#[test]
fn save_and_load_roundtrip_rich_scene_and_continue_editing() {
    let dir = TempDir::new("scene-roundtrip");
    let root = dir.join("nested").join("scene-saves");
    let library = SceneSaveLibrary::new(&root, 4).unwrap();
    assert!(!root.exists(), "new must not create the root");
    assert_eq!(library.root(), root.as_path());
    assert_eq!(library.max_generations(), 4);

    let scene = rich_scene();
    let expected_text = scene.to_text();
    assert_eq!(scene.len(), 5);
    assert_eq!(scene.roots().len(), 2);
    assert_eq!(total_components(&scene), 13);
    assert_eq!(scene.next_id(), 6);

    let receipt = library.save("slot-one", "  My Scene ✨  ", &scene).unwrap();
    assert_eq!(receipt.slot, "slot-one");
    assert_eq!(receipt.generation, 1);
    assert_eq!(
        receipt.path,
        root.join("slot-one").join("0000000000000001.scene.sav")
    );
    assert!(receipt.pruned.is_empty());
    assert!(!receipt.prune_deferred);
    assert_eq!(receipt.bytes, fs::metadata(&receipt.path).unwrap().len());
    let header = fs::read(&receipt.path).unwrap();
    assert!(header.starts_with(b"TRITSCENESAVE 1\n"));

    let loaded = library.load("slot-one").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.generation, 1);
    assert_eq!(loaded.scene.to_text(), expected_text);
    assert_eq!(loaded.scene.entities(), scene.entities());
    assert_eq!(loaded.scene.next_id(), scene.next_id());
    assert_eq!(loaded.scene.roots(), scene.roots());
    for id in scene.entities() {
        assert_eq!(loaded.scene.parent(id), scene.parent(id));
        assert_eq!(loaded.scene.children(id), scene.children(id));
        assert_eq!(loaded.scene.entity(id), scene.entity(id));
        assert_eq!(loaded.scene.name(id), scene.name(id));
        assert_eq!(
            loaded.scene.visible(id).unwrap(),
            scene.visible(id).unwrap()
        );
        assert_eq!(
            loaded.scene.transform(id).unwrap(),
            scene.transform(id).unwrap()
        );
    }
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());
    assert_eq!(loaded.meta.label, "My Scene ✨");
    assert_eq!(loaded.meta.bytes, receipt.bytes);
    assert_eq!(loaded.meta.entities, scene.len());
    assert_eq!(loaded.meta.roots, scene.roots().len());
    assert_eq!(loaded.meta.components, total_components(&scene));
    assert_eq!(
        loaded.meta.payload_digest,
        test_payload_digest(expected_text.as_bytes())
    );
    assert_eq!(loaded.meta.payload_digest.len(), 32);
    assert_eq!(
        loaded.meta.payload_digest,
        loaded.meta.payload_digest.to_ascii_lowercase()
    );

    // The loaded scene is a normal editable scene; saving again makes generation 2.
    let mut edited = loaded.scene.clone();
    let appended = edited.spawn_named("after load").unwrap();
    assert_eq!(appended.to_string(), "6");
    let root_entity = edited.roots()[0];
    edited.set_parent(appended, Some(root_entity)).unwrap();
    edited
        .set_component(appended, "fresh", ComponentValue::Int(99))
        .unwrap();
    edited.set_visible(appended, false).unwrap();
    assert_eq!(edited.len(), 6);
    assert_eq!(edited.next_id(), 7);
    let second = library.save("slot-one", "edited", &edited).unwrap();
    assert_eq!(second.generation, 2);
    assert!(second.pruned.is_empty());
    let re_loaded = library.load("slot-one").unwrap();
    assert_eq!(re_loaded.generation, 2);
    assert_eq!(re_loaded.meta.label, "edited");
    assert_eq!(re_loaded.scene.to_text(), edited.to_text());
    assert_eq!(re_loaded.meta.entities, 6);
    assert_eq!(re_loaded.meta.roots, 2);
}

#[test]
fn empty_scene_and_label_boundaries_roundtrip() {
    let dir = TempDir::new("scene-empty");
    let root = dir.join("nested").join("scene-saves");
    let library = SceneSaveLibrary::new(&root, 3).unwrap();
    assert!(!root.exists());

    let empty = Scene::new();
    let padded_label = " \t\n\u{3000}空场景 ✨  \n";
    let receipt = library.save("empty", padded_label, &empty).unwrap();
    assert_eq!(receipt.slot, "empty");
    assert_eq!(receipt.generation, 1);
    assert_eq!(
        receipt.path,
        root.join("empty").join("0000000000000001.scene.sav")
    );
    assert!(receipt.pruned.is_empty());
    assert!(!receipt.prune_deferred);
    assert_eq!(receipt.bytes, fs::metadata(&receipt.path).unwrap().len());

    let loaded = library.load("empty").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.generation, 1);
    assert_eq!(loaded.meta.label, "空场景 ✨");
    assert_eq!(loaded.meta.entities, 0);
    assert_eq!(loaded.meta.roots, 0);
    assert_eq!(loaded.meta.components, 0);
    assert_eq!(loaded.meta.bytes, receipt.bytes);
    assert_eq!(
        loaded.meta.payload_digest,
        test_payload_digest(empty.to_text().as_bytes())
    );
    assert_eq!(loaded.scene.to_text(), empty.to_text());
    assert_eq!(loaded.scene.len(), 0);
    assert_eq!(loaded.scene.next_id(), 1);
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
    let dir = TempDir::new("scene-new");
    let root = dir.join("does-not-exist-yet");
    let library = SceneSaveLibrary::new(&root, 1).unwrap();
    assert!(!root.exists(), "new must not create a missing root");
    assert_eq!(library.root(), root.as_path());
    assert_eq!(library.max_generations(), 1);
    assert_eq!(
        SceneSaveLibrary::new(&root, MAX_GENERATIONS)
            .unwrap()
            .max_generations(),
        MAX_GENERATIONS
    );
    assert!(!root.exists());

    for bad in [0, MAX_GENERATIONS + 1, 64, usize::MAX] {
        match SceneSaveLibrary::new(&root, bad) {
            Err(SceneSaveError::InvalidMaxGenerations(value)) => assert_eq!(value, bad),
            other => panic!("expected InvalidMaxGenerations({bad}), got {other:?}"),
        }
    }
    assert!(!root.exists());

    let existing = dir.join("existing");
    fs::create_dir(&existing).unwrap();
    assert_eq!(
        SceneSaveLibrary::new(&existing, 2).unwrap().root(),
        existing.as_path()
    );

    // An existing regular file is not a library root, and is left alone.
    let file_root = dir.join("plain-file");
    fs::write(&file_root, b"precious bytes").unwrap();
    match SceneSaveLibrary::new(&file_root, 3) {
        Err(SceneSaveError::RootNotDirectory(path)) => assert_eq!(path, file_root),
        other => panic!("expected RootNotDirectory, got {other:?}"),
    }
    assert_eq!(fs::read(&file_root).unwrap(), b"precious bytes");

    // An empty path is an error rather than "the current directory".
    match SceneSaveLibrary::new("", 3) {
        Err(SceneSaveError::Io(error)) => assert_eq!(error.kind(), io::ErrorKind::InvalidInput),
        other => panic!("expected Io(InvalidInput), got {other:?}"),
    }

    // A missing root lists as empty without being created.
    assert!(library.list().unwrap().is_empty());
    assert!(!root.exists());

    // `save` on a library whose root turned into a file fails cleanly too.
    let late_root = dir.join("late-root");
    let late_library = SceneSaveLibrary::new(&late_root, 2).unwrap();
    fs::write(&late_root, b"now a file").unwrap();
    assert!(matches!(
        late_library.save("slot", "x", &named_scene("x")),
        Err(SceneSaveError::Io(_))
    ));
    assert_eq!(fs::read(&late_root).unwrap(), b"now a file");
    assert!(late_library.list().is_err());
}

#[test]
fn load_into_replaces_target_with_newest_scene_and_reports_metadata() {
    let dir = TempDir::new("scene-load-into-ok");
    let library = SceneSaveLibrary::new(dir.path(), 3).unwrap();
    let old_scene = named_scene("old");
    let newest = rich_scene();
    let first = library.save("slot", "old label", &old_scene).unwrap();
    let second = library.save("slot", "newest", &newest).unwrap();
    assert_eq!((first.generation, second.generation), (1, 2));

    let mut target = named_scene("destination");
    target.spawn_named("kept locally").unwrap();
    assert_ne!(target.to_text(), newest.to_text());

    let receipt = library.load_into("slot", &mut target).unwrap();
    assert_eq!(receipt.generation, 2);
    assert_eq!(receipt.meta.generation, 2);
    assert_eq!(receipt.meta.label, "newest");
    assert_eq!(receipt.meta.entities, newest.len());
    assert_eq!(receipt.meta.roots, newest.roots().len());
    assert_eq!(receipt.meta.components, total_components(&newest));
    assert_eq!(receipt.meta.bytes, second.bytes);
    assert_eq!(
        receipt.meta.payload_digest,
        test_payload_digest(newest.to_text().as_bytes())
    );
    assert!(!receipt.recovered_from_corrupt);
    assert!(receipt.ignored_corrupt_generations.is_empty());
    assert_eq!(target.to_text(), newest.to_text());
    assert_eq!(target.next_id(), newest.next_id());
    assert_eq!(target.len(), newest.len());

    // The replaced target is editable and can be saved again.
    target.spawn_named("fresh").unwrap();
    let saved = library.save("after-edit", "fresh", &target).unwrap();
    assert_eq!(
        library.load("after-edit").unwrap().scene.to_text(),
        target.to_text()
    );
    assert_eq!(saved.generation, 1);

    // A corrupt newer generation is skipped, reported, and the older scene is
    // still installed into the target.
    let gen3 = dir.join("slot").join("0000000000000003.scene.sav");
    fs::write(&gen3, b"garbage newest").unwrap();
    let mut fallback_target = named_scene("destination two");
    let recovered = library.load_into("slot", &mut fallback_target).unwrap();
    assert_eq!(recovered.generation, 2);
    assert_eq!(recovered.meta.label, "newest");
    assert!(recovered.recovered_from_corrupt);
    assert_eq!(recovered.ignored_corrupt_generations, vec![3]);
    assert_eq!(fallback_target.to_text(), newest.to_text());
}

#[test]
fn load_into_errors_leave_target_untouched() {
    let dir = TempDir::new("scene-load-into-err");
    let library = SceneSaveLibrary::new(dir.path(), 2).unwrap();
    let mut target = rich_scene();
    let before_text = target.to_text();
    let before_debug = format!("{target:?}");
    let before_next = target.next_id();

    // Missing slot.
    match library.load_into("missing", &mut target) {
        Err(SceneSaveError::NotFound {
            slot,
            generation: None,
        }) => assert_eq!(slot, "missing"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert_eq!(target.to_text(), before_text);
    assert_eq!(format!("{target:?}"), before_debug);

    // Slot with only corrupt files (all corrupt -> NotFound like the legacy load).
    let corrupt = dir.join("broken");
    fs::create_dir(&corrupt).unwrap();
    fs::write(corrupt.join("0000000000000001.scene.sav"), b"junk one").unwrap();
    fs::write(corrupt.join("0000000000000002.scene.sav"), b"junk two").unwrap();
    match library.load_into("broken", &mut target) {
        Err(SceneSaveError::NotFound {
            slot,
            generation: None,
        }) => assert_eq!(slot, "broken"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert_eq!(target.to_text(), before_text);
    assert_eq!(format!("{target:?}"), before_debug);
    assert_eq!(target.next_id(), before_next);

    // Invalid slot name.
    match library.load_into("../escape", &mut target) {
        Err(SceneSaveError::InvalidSlot(_)) => {}
        other => panic!("expected InvalidSlot, got {other:?}"),
    }
    assert_eq!(target.to_text(), before_text);
    assert_eq!(format!("{target:?}"), before_debug);

    // The untouched target still works normally.
    target.spawn_named("still alive").unwrap();
    assert_eq!(target.len(), 6);
    assert_eq!(target.next_id(), 7);
}

#[test]
fn saves_advance_generations_and_rotate_to_newest_max_generations() {
    let dir = TempDir::new("scene-rotation");
    let library = SceneSaveLibrary::new(dir.path(), 3).unwrap();
    let slot = dir.join("main");
    fs::create_dir(&slot).unwrap();

    let unrelated: Vec<(&str, &[u8])> = vec![
        ("notes.txt", b"keep me"),
        ("orphan.tmp", b"orphan stage file"),
        ("0000000000000002.scene.sav.tmp", b"temp for generation 2"),
        ("1.scene.sav", b"short numeric name"),
        ("00000000000000001.scene.sav", b"17 digits"),
        ("000000000000000A.scene.sav", b"non-numeric 16-byte name"),
        ("0000000000000001.scene.sav.bak", b"backup copy"),
        ("0000000000000001.sav", b"legacy save name"),
        ("0000000000000002.sav", b"legacy save two"),
    ];
    for (name, content) in &unrelated {
        fs::write(slot.join(name), content).unwrap();
    }
    fs::create_dir(slot.join("old-notes")).unwrap();
    fs::write(
        slot.join("old-notes").join("0000000000000001.scene.sav"),
        b"nested",
    )
    .unwrap();

    let mut receipts = Vec::new();
    for index in 1..=5u64 {
        let scene = named_scene(&format!("save {index}"));
        let label = format!("save {index}");
        let receipt = library.save("main", &label, &scene).unwrap();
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

    assert_eq!(scene_save_files(&slot), vec![3, 4, 5]);
    assert!(!slot.join("0000000000000001.scene.sav").exists());
    assert!(!slot.join("0000000000000002.scene.sav").exists());
    for (name, content) in &unrelated {
        assert_eq!(
            fs::read(slot.join(name)).unwrap(),
            *content,
            "rotation must not touch {name}"
        );
    }
    assert_eq!(
        fs::read(slot.join("old-notes").join("0000000000000001.scene.sav")).unwrap(),
        b"nested"
    );

    let loaded = library.load("main").unwrap();
    assert_eq!(loaded.generation, 5);
    assert_eq!(loaded.meta.label, "save 5");
    assert_eq!(loaded.scene.to_text(), named_scene("save 5").to_text());
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());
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
    let single = SceneSaveLibrary::new(dir.join("single-root"), 1).unwrap();
    let first = single.save("only", "a", &named_scene("a")).unwrap();
    assert_eq!((first.generation, first.pruned.len()), (1, 0));
    let second = single.save("only", "b", &named_scene("b")).unwrap();
    assert_eq!((second.generation, second.pruned.clone()), (2, vec![1]));
    assert!(!second.prune_deferred);
    let third = single.save("only", "c", &named_scene("c")).unwrap();
    assert_eq!((third.generation, third.pruned.clone()), (3, vec![2]));
    assert_eq!(
        scene_save_files(&dir.join("single-root").join("only")),
        vec![3]
    );
}

#[test]
fn prune_deferred_reports_stuck_generation_directory() {
    let dir = TempDir::new("scene-prune-deferred");
    let library = SceneSaveLibrary::new(dir.path(), 1).unwrap();
    let slot = dir.join("alpha");
    fs::create_dir(&slot).unwrap();
    // A directory occupying generation 1's name: numeric, so it raises the
    // numbering, but `remove_file` cannot delete it.
    let stuck = slot.join("0000000000000001.scene.sav");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("inner.txt"), b"not a save file").unwrap();

    let first = library
        .save("alpha", "first", &named_scene("first"))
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
        .save("alpha", "second", &named_scene("second"))
        .unwrap();
    assert_eq!(second.generation, 3);
    assert_eq!(second.pruned, vec![2], "generation 2 was removed");
    assert!(second.prune_deferred, "generation 1 is still stuck");
    assert!(!first.path.exists());
    assert_eq!(scene_save_files(&slot), vec![1, 3]);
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
        .save("alpha", "third", &named_scene("third"))
        .unwrap();
    assert_eq!(third.generation, 4);
    assert_eq!(third.pruned, vec![3]);
    assert!(!third.prune_deferred);
    assert_eq!(scene_save_files(&slot), vec![4]);
}

fn assert_scene_falls_back_to_generation_one(
    library: &SceneSaveLibrary,
    gen2_path: &Path,
    bytes: &[u8],
    expected: &Scene,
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
    assert_eq!(loaded.scene.to_text(), expected.to_text(), "{name}");
    assert_eq!(
        fs::read(gen2_path).unwrap(),
        bytes,
        "{name}: load must not repair or delete files"
    );

    match library.load_generation("alpha", 2) {
        Err(SceneSaveError::Corrupt {
            generation: 2,
            reason,
        }) => assert!(!reason.is_empty(), "{name}: empty reason"),
        other => panic!("{name}: expected Corrupt, got {other:?}"),
    }
    let direct = library.load_generation("alpha", 1).unwrap();
    assert_eq!(direct.generation, 1, "{name}");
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
    let dir = TempDir::new("scene-corrupt-fallback");
    let library = SceneSaveLibrary::new(dir.path(), 4).unwrap();
    let scene = rich_scene();
    let receipt = library.save("alpha", "good", &scene).unwrap();
    assert_eq!(receipt.generation, 1);
    let gen2_path = dir.join("alpha").join("0000000000000002.scene.sav");

    let replacement = named_scene("replacement");
    let valid2 = scene_container_for("alpha", 2, "replacement", &replacement);
    fs::write(&gen2_path, &valid2).unwrap();
    let accepted = library.load("alpha").unwrap();
    assert_eq!(accepted.generation, 2);
    assert_eq!(accepted.meta.label, "replacement");
    assert_eq!(accepted.scene.to_text(), replacement.to_text());
    assert!(!accepted.recovered_from_corrupt);

    let body = scene_body_of(&valid2).to_vec();
    let payload = replacement.to_text();
    let digest = trit_save::body_digest(&body);
    let mut flipped = digest.clone().into_bytes();
    flipped[0] = if flipped[0] == b'0' { b'1' } else { b'0' };
    let flipped_digest = String::from_utf8(flipped).expect("digest is ASCII");

    let mut wrong_magic = valid2.clone();
    let version_index = TEST_MAGIC.len() - 1;
    wrong_magic[version_index] = b'2';
    let old_magic = {
        let mut out = format!("TRITSAVE 1\n{}\n", trit_save::body_digest(&body)).into_bytes();
        out.extend_from_slice(&body);
        out
    };
    let mut payload_bit_flip = valid2.clone();
    let last = payload_bit_flip.len() - 1;
    payload_bit_flip[last] ^= 0x01;
    let trailing_body = {
        let mut wide = body.clone();
        wide.extend_from_slice(b"extra");
        scene_wrap_body(&wide)
    };
    let wrong_slot = scene_container_for("beta", 2, "replacement", &replacement);
    let wrong_generation = scene_container_for("alpha", 1, "replacement", &replacement);
    let bad_scene_payload = b"not a scene\n";
    let bad_payload = scene_wrap_body(&raw_scene_body(
        "alpha",
        2,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        &bad_scene_payload.len().to_string(),
        &test_payload_digest(bad_scene_payload),
        bad_scene_payload,
    ));
    let non_utf8_payload = scene_wrap_body(&raw_scene_body(
        "alpha",
        2,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        "2",
        &test_payload_digest(b"\xff\xfe"),
        b"\xff\xfe",
    ));
    let mut wrong_payload_digest = test_payload_digest(payload.as_bytes());
    let replacement_char = if wrong_payload_digest.starts_with('0') {
        "1"
    } else {
        "0"
    };
    wrong_payload_digest.replace_range(..1, replacement_char);
    let payload_digest_mismatch = scene_wrap_body(&scene_with_meta_line(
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
        scene_wrap_with_digest(&body, &flipped_digest),
    ));
    variants.push((
        "uppercase-digest",
        scene_wrap_with_digest(&body, &digest.to_uppercase()),
    ));
    variants.push((
        "digest-not-hex",
        scene_wrap_with_digest(&body, "zzzzzzzzzzzzzzzz"),
    ));
    variants.push(("unsupported-version", wrong_magic));
    variants.push(("legacy-magic", old_magic));
    variants.push(("payload-bit-flip", payload_bit_flip));
    variants.push(("trailing-data-after-payload", trailing_body));
    variants.push(("slot-metadata-mismatch", wrong_slot));
    variants.push(("generation-metadata-mismatch", wrong_generation));
    variants.push(("payload-not-a-scene", bad_payload));
    variants.push(("payload-not-utf8", non_utf8_payload));
    variants.push(("payload-digest-mismatch", payload_digest_mismatch));

    for (name, bytes) in &variants {
        assert_ne!(bytes, &valid2, "{name}: variant equals a valid container");
        assert_scene_falls_back_to_generation_one(&library, &gen2_path, bytes, &scene, name);
    }

    // One last check that the slot works normally once the bad file goes.
    fs::remove_file(&gen2_path).unwrap();
    fs::write(&gen2_path, &valid2).unwrap();
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 2);
    assert!(!loaded.recovered_from_corrupt);
}

fn scene_wrap_with_digest(body: &[u8], digest: &str) -> Vec<u8> {
    let mut out = format!("{TEST_MAGIC}\n{digest}\n").into_bytes();
    out.extend_from_slice(body);
    out
}

#[test]
fn several_corrupt_newer_generations_are_all_reported_newest_first() {
    let dir = TempDir::new("scene-corrupt-stack");
    let library = SceneSaveLibrary::new(dir.path(), 5).unwrap();
    let one = named_scene("one");
    let two = named_scene("two");
    library.save("alpha", "one", &one).unwrap();
    library.save("alpha", "two", &two).unwrap();
    let slot = dir.join("alpha");
    fs::write(slot.join("0000000000000003.scene.sav"), b"garbage three").unwrap();
    fs::write(slot.join("0000000000000004.scene.sav"), b"garbage four").unwrap();

    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 2);
    assert_eq!(loaded.meta.label, "two");
    assert_eq!(loaded.meta.generation, 2);
    assert_eq!(loaded.scene.to_text(), two.to_text());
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
    fs::write(slot.join("0000000000000002.scene.sav"), b"garbage two").unwrap();
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "one");
    assert_eq!(loaded.scene.to_text(), one.to_text());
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
    let dir = TempDir::new("scene-corrupt-older");
    let library = SceneSaveLibrary::new(dir.path(), 4).unwrap();
    let one = named_scene("one");
    let two = named_scene("two");
    library.save("alpha", "one", &one).unwrap();
    let gen1 = dir.join("alpha").join("0000000000000001.scene.sav");
    fs::write(&gen1, b"damaged generation one").unwrap();
    // The damaged file still owns number 1, so the next save is generation 2.
    let receipt = library.save("alpha", "two", &two).unwrap();
    assert_eq!(receipt.generation, 2);

    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 2);
    assert_eq!(loaded.meta.label, "two");
    assert_eq!(loaded.scene.to_text(), two.to_text());
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());

    let listed = library.list().unwrap();
    let summary = &listed[0];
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
    let dir = TempDir::new("scene-corrupt-only");
    let library = SceneSaveLibrary::new(dir.path(), 3).unwrap();

    // alpha: two numeric scene generation files, both garbage.
    let alpha = dir.join("alpha");
    fs::create_dir(&alpha).unwrap();
    fs::write(alpha.join("0000000000000001.scene.sav"), b"garbage one").unwrap();
    fs::write(alpha.join("0000000000000002.scene.sav"), b"garbage two").unwrap();

    // junk: only malformed, unrelated or legacy entries.
    let junk = dir.join("junk");
    fs::create_dir_all(junk.join("nested")).unwrap();
    fs::write(
        junk.join("nested").join("0000000000000001.scene.sav"),
        b"nested file",
    )
    .unwrap();
    for name in [
        "notes.txt",
        "1.scene.sav",
        "00000000000000001.scene.sav",
        "0000000000000001.scene.sav.tmp",
        "0000000000000001.scene.sav.bak",
        "000000000000000A.scene.sav",
        "0000000000000009.SCENE.SAV",
        "0000000000000001.txt",
        ".0000000000000001.scene.sav",
        "0000000000000001.scene.savx",
        " 0000000000000001.scene.sav",
        "0000000000000001.sav",
        "0000000000000002.sav",
    ] {
        fs::write(junk.join(name), b"not a generation").unwrap();
    }
    // A plain file with a slot-shaped name is ignored by load and list.
    fs::write(dir.join("not_a_slot_dir"), b"just a file").unwrap();

    match library.load("alpha") {
        Err(SceneSaveError::NotFound {
            slot,
            generation: None,
        }) => assert_eq!(slot, "alpha"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    match library.load("missing") {
        Err(SceneSaveError::NotFound {
            slot,
            generation: None,
        }) => assert_eq!(slot, "missing"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    match library.load_generation("missing", 1) {
        Err(SceneSaveError::NotFound {
            slot,
            generation: Some(1),
        }) => assert_eq!(slot, "missing"),
        other => panic!("expected NotFound(Some(1)), got {other:?}"),
    }
    match library.load_generation("junk", 0) {
        Err(SceneSaveError::NotFound {
            generation: Some(0),
            ..
        }) => {}
        other => panic!("expected NotFound(Some(0)), got {other:?}"),
    }
    match library.load_generation("junk", 1) {
        Err(SceneSaveError::NotFound {
            generation: Some(1),
            ..
        }) => {}
        other => panic!("expected NotFound(Some(1)), got {other:?}"),
    }

    let listed = library.list().unwrap();
    let slots: Vec<&str> = listed.iter().map(|summary| summary.slot.as_str()).collect();
    assert_eq!(slots, vec!["alpha", "junk"]);

    let alpha_summary = &listed[0];
    assert_eq!(alpha_summary.oldest_generation, Some(1));
    assert_eq!(alpha_summary.newest_generation, Some(2));
    assert_eq!(alpha_summary.valid_generations, 0);
    assert_eq!(alpha_summary.corrupt_files, 2);
    assert!(alpha_summary.latest.is_none());
    assert!(
        alpha_summary.has_corrupt_newer,
        "corrupt files with no valid fallback count as unrecovered corruption"
    );

    let junk_summary = &listed[1];
    assert_eq!(junk_summary.oldest_generation, None);
    assert_eq!(junk_summary.newest_generation, None);
    assert_eq!(junk_summary.valid_generations, 0);
    assert_eq!(junk_summary.corrupt_files, 0);
    assert!(junk_summary.latest.is_none());
    assert!(!junk_summary.has_corrupt_newer);
}

#[test]
fn generation_zero_file_is_corrupt_and_skipped_by_numbering() {
    let dir = TempDir::new("scene-generation-zero");
    let library = SceneSaveLibrary::new(dir.path(), 3).unwrap();
    let scene = named_scene("real");
    let slot = dir.join("zero");
    fs::create_dir(&slot).unwrap();
    let zero_bytes = scene_container_for("zero", 0, "zero", &scene);
    fs::write(slot.join("0000000000000000.scene.sav"), &zero_bytes).unwrap();

    match library.load_generation("zero", 0) {
        Err(SceneSaveError::NotFound {
            generation: Some(0),
            ..
        }) => {}
        other => panic!("expected NotFound(Some(0)), got {other:?}"),
    }
    assert!(matches!(
        library.load("zero"),
        Err(SceneSaveError::NotFound { .. })
    ));
    let listed = library.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].newest_generation, Some(0));
    assert_eq!(listed[0].oldest_generation, Some(0));
    assert_eq!(listed[0].valid_generations, 0);
    assert_eq!(listed[0].corrupt_files, 1);
    assert!(listed[0].latest.is_none());
    assert!(listed[0].has_corrupt_newer);

    // Generation 0 is never handed out: the first save is generation 1, and
    // the corrupt generation 0 below it stays untouched.
    let receipt = library.save("zero", "real", &scene).unwrap();
    assert_eq!(receipt.generation, 1);
    let loaded = library.load("zero").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "real");
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());
    assert_eq!(
        fs::read(slot.join("0000000000000000.scene.sav")).unwrap(),
        zero_bytes
    );
    let summary = &library.list().unwrap()[0];
    assert_eq!(summary.oldest_generation, Some(0));
    assert_eq!(summary.newest_generation, Some(1));
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 1);
    assert_eq!(summary.latest.as_ref().map(|meta| meta.generation), Some(1));
    assert!(!summary.has_corrupt_newer);
}

#[test]
fn load_generation_specific_success_corrupt_and_missing() {
    let dir = TempDir::new("scene-load-generation");
    let library = SceneSaveLibrary::new(dir.path(), 4).unwrap();
    let one = named_scene("one");
    let two = rich_scene();
    let r1 = library.save("slot", "label one", &one).unwrap();
    let r2 = library.save("slot", "label two", &two).unwrap();

    let loaded1 = library.load_generation("slot", 1).unwrap();
    assert_eq!(loaded1.generation, 1);
    assert_eq!(loaded1.meta.generation, 1);
    assert_eq!(loaded1.meta.label, "label one");
    assert_eq!(loaded1.meta.bytes, r1.bytes);
    assert_eq!(loaded1.scene.to_text(), one.to_text());
    assert!(!loaded1.recovered_from_corrupt);
    assert!(loaded1.ignored_corrupt_generations.is_empty());

    let loaded2 = library.load_generation("slot", 2).unwrap();
    assert_eq!(loaded2.generation, 2);
    assert_eq!(loaded2.meta.generation, 2);
    assert_eq!(loaded2.meta.label, "label two");
    assert_eq!(loaded2.meta.bytes, r2.bytes);
    assert_eq!(loaded2.meta.entities, two.len());
    assert_eq!(loaded2.meta.roots, two.roots().len());
    assert_eq!(loaded2.meta.components, total_components(&two));
    assert_eq!(
        loaded2.meta.payload_digest,
        test_payload_digest(two.to_text().as_bytes())
    );
    assert_eq!(loaded2.scene.to_text(), two.to_text());

    for missing in [3, 0, MAX_GENERATION + 1, u64::MAX] {
        match library.load_generation("slot", missing) {
            Err(SceneSaveError::NotFound {
                slot,
                generation: Some(generation),
            }) => {
                assert_eq!(slot, "slot");
                assert_eq!(generation, missing);
            }
            other => panic!("expected NotFound(Some({missing})), got {other:?}"),
        }
    }
    match library.load_generation("slot", MAX_GENERATION) {
        Err(SceneSaveError::NotFound {
            generation: Some(generation),
            ..
        }) => assert_eq!(generation, MAX_GENERATION),
        other => panic!("expected NotFound(Some(MAX_GENERATION)), got {other:?}"),
    }

    // Corrupting generation 2 reports Corrupt for that generation only.
    fs::write(r2.path, b"damaged generation two").unwrap();
    match library.load_generation("slot", 2) {
        Err(SceneSaveError::Corrupt {
            generation: 2,
            reason,
        }) => assert!(!reason.is_empty()),
        other => panic!("expected Corrupt(2), got {other:?}"),
    }
    assert_eq!(
        library.load_generation("slot", 1).unwrap().scene.to_text(),
        one.to_text()
    );
    let fallback = library.load("slot").unwrap();
    assert_eq!(fallback.generation, 1);
    assert!(fallback.recovered_from_corrupt);
    assert_eq!(fallback.ignored_corrupt_generations, vec![2]);
}

#[test]
fn copies_and_renames_are_rejected_by_location_metadata() {
    let dir = TempDir::new("scene-location");
    let library = SceneSaveLibrary::new(dir.path(), 4).unwrap();
    let scene_a = named_scene("alpha scene");
    let scene_b = named_scene("beta scene");
    let receipt_a = library.save("alpha", "alpha save", &scene_a).unwrap();
    library.save("beta", "beta save", &scene_b).unwrap();
    let alpha_bytes = fs::read(&receipt_a.path).unwrap();

    // Copy alpha's file into beta as a new generation: the embedded slot says
    // alpha, so beta ignores it and keeps its own newest valid save.
    fs::write(
        dir.join("beta").join("0000000000000002.scene.sav"),
        &alpha_bytes,
    )
    .unwrap();
    let loaded = library.load("beta").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "beta save");
    assert_eq!(loaded.scene.to_text(), scene_b.to_text());
    assert!(loaded.recovered_from_corrupt);
    assert_eq!(loaded.ignored_corrupt_generations, vec![2]);
    match library.load_generation("beta", 2) {
        Err(SceneSaveError::Corrupt {
            generation: 2,
            reason,
        }) => assert!(reason.contains("slot"), "{reason}"),
        other => panic!("expected Corrupt(2), got {other:?}"),
    }

    // Same file dropped into a fresh slot is rejected as well.
    let gamma = dir.join("gamma");
    fs::create_dir(&gamma).unwrap();
    fs::write(gamma.join("0000000000000001.scene.sav"), &alpha_bytes).unwrap();
    match library.load("gamma") {
        Err(SceneSaveError::NotFound { slot, .. }) => assert_eq!(slot, "gamma"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    let gamma_summary = library
        .list()
        .unwrap()
        .into_iter()
        .find(|summary| summary.slot == "gamma")
        .unwrap();
    assert_eq!(gamma_summary.valid_generations, 0);
    assert_eq!(gamma_summary.corrupt_files, 1);

    // Copy alpha's generation 1 file to generation 5 of alpha: the embedded
    // generation says 1, so 5 is corrupt and load still returns generation 1.
    fs::write(
        dir.join("alpha").join("0000000000000005.scene.sav"),
        &alpha_bytes,
    )
    .unwrap();
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "alpha save");
    assert_eq!(loaded.scene.to_text(), scene_a.to_text());
    assert!(loaded.recovered_from_corrupt);
    assert_eq!(loaded.ignored_corrupt_generations, vec![5]);
    match library.load_generation("alpha", 5) {
        Err(SceneSaveError::Corrupt {
            generation: 5,
            reason,
        }) => assert!(reason.contains("generation"), "{reason}"),
        other => panic!("expected Corrupt(5), got {other:?}"),
    }

    // Renaming generation 1 to generation 2 without rewriting the body is
    // rejected: the file name no longer matches the embedded generation.
    let delta = dir.join("delta");
    fs::create_dir(&delta).unwrap();
    fs::write(delta.join("0000000000000002.scene.sav"), &alpha_bytes).unwrap();
    assert!(matches!(
        library.load_generation("delta", 2),
        Err(SceneSaveError::Corrupt { generation: 2, .. })
    ));
    assert!(matches!(
        library.load("delta"),
        Err(SceneSaveError::NotFound { .. })
    ));
}

#[test]
fn tampered_metadata_is_rejected() {
    let dir = TempDir::new("scene-meta-tamper");
    let library = SceneSaveLibrary::new(dir.path(), 4).unwrap();
    let scene = rich_scene();
    let receipt = library.save("slot", "original", &scene).unwrap();
    let valid = fs::read(&receipt.path).unwrap();
    let body = scene_body_of(&valid).to_vec();

    let mut wrong_digest = test_payload_digest(scene.to_text().as_bytes());
    let replacement_char = if wrong_digest.starts_with('0') {
        "1"
    } else {
        "0"
    };
    wrong_digest.replace_range(..1, replacement_char);

    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "entities",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "entities",
                &(scene.len() + 1).to_string(),
            )),
        ),
        (
            "roots",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "roots",
                &(scene.roots().len() + 1).to_string(),
            )),
        ),
        (
            "components",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "components",
                &(total_components(&scene) + 1).to_string(),
            )),
        ),
        (
            "payload_digest",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "payload_digest",
                &wrong_digest,
            )),
        ),
    ];

    for (name, tampered) in cases {
        assert_ne!(tampered, valid, "{name}");
        fs::write(&receipt.path, &tampered).unwrap();
        match library.load_generation("slot", 1) {
            Err(SceneSaveError::Corrupt {
                generation: 1,
                reason,
            }) => {
                assert!(
                    reason.contains(name),
                    "{name}: reason {reason:?} should mention {name:?}"
                );
            }
            other => panic!("{name}: expected Corrupt, got {other:?}"),
        }
        match library.load("slot") {
            Err(SceneSaveError::NotFound {
                slot,
                generation: None,
            }) => assert_eq!(slot, "slot"),
            other => panic!("{name}: expected NotFound, got {other:?}"),
        }
    }

    fs::write(&receipt.path, &valid).unwrap();
    let loaded = library.load("slot").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.scene.to_text(), scene.to_text());
    assert!(!loaded.recovered_from_corrupt);
}

#[test]
fn tampered_labels_and_lengths_are_rejected() {
    let dir = TempDir::new("scene-label-tamper");
    let library = SceneSaveLibrary::new(dir.path(), 4).unwrap();
    let scene = named_scene("good");
    library.save("main", "good", &scene).unwrap();
    // Every tampered variant is placed at generation 2, so the base body must
    // already carry generation 2 metadata; only the tampered field differs.
    let valid2 = scene_container_for("main", 2, "good", &scene);
    let body = scene_body_of(&valid2).to_vec();
    let payload = scene.to_text();
    let gen2_path = dir.join("main").join("0000000000000002.scene.sav");
    fs::write(&gen2_path, &valid2).unwrap();
    assert_eq!(library.load_generation("main", 2).unwrap().generation, 2);

    let original_digest = test_payload_digest(payload.as_bytes());
    let mut wrong_digest = original_digest.clone();
    let replacement_char = if wrong_digest.starts_with('0') {
        "1"
    } else {
        "0"
    };
    wrong_digest.replace_range(..1, replacement_char);
    let bad_scene_payload = b"not a scene\n";
    let renamed_marker = {
        let text = String::from_utf8(body.clone()).unwrap();
        assert!(text.contains("\npayload\n"));
        text.replacen("\npayload\n", "\npayload!\n", 1).into_bytes()
    };
    let trailing_body = {
        let mut wide = body.clone();
        wide.extend_from_slice(b"extra");
        scene_wrap_body(&wide)
    };

    let cases: Vec<(&str, &str, Vec<u8>)> = vec![
        (
            "label-not-trimmed",
            "label is not trimmed",
            scene_wrap_body(&scene_with_label(&body, b" padded ", None)),
        ),
        (
            "label-control-character",
            "label",
            scene_wrap_body(&scene_with_label(&body, b"bad\x07label", None)),
        ),
        (
            "label-not-utf8",
            "UTF-8",
            scene_wrap_body(&scene_with_label(&body, b"bad\xff", None)),
        ),
        (
            "label-len-does-not-fit",
            "label",
            scene_wrap_body(&scene_with_label(&body, b"ab", Some("3"))),
        ),
        (
            "label-len-over-limit",
            "label_len",
            scene_wrap_body(&scene_with_label(&body, b"ab", Some("129"))),
        ),
        (
            "label-len-huge",
            "label_len",
            scene_wrap_body(&scene_with_label(
                &body,
                b"ab",
                Some("18446744073709551615"),
            )),
        ),
        (
            "label-len-overflows-u64",
            "label_len",
            scene_wrap_body(&scene_with_label(
                &body,
                b"ab",
                Some("99999999999999999999"),
            )),
        ),
        (
            "payload-len-over-limit",
            "payload_len",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "payload_len",
                &(MAX_TEXT_BYTES + 1).to_string(),
            )),
        ),
        (
            "payload-len-huge",
            "payload_len",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "payload_len",
                "18446744073709551615",
            )),
        ),
        (
            "payload-len-overflows-u64",
            "payload_len",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "payload_len",
                "99999999999999999999",
            )),
        ),
        (
            "payload-len-beyond-data",
            "truncated",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "payload_len",
                &(payload.len() + 10).to_string(),
            )),
        ),
        (
            "payload-len-below-data",
            "trailing",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "payload_len",
                &(payload.len() - 1).to_string(),
            )),
        ),
        ("trailing-data-after-payload", "trailing", trailing_body),
        (
            "missing-payload-marker",
            "payload",
            scene_wrap_body(&renamed_marker),
        ),
        (
            "payload-digest-not-hex",
            "payload_digest",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "payload_digest",
                &"z".repeat(32),
            )),
        ),
        (
            "payload-digest-uppercase",
            "payload_digest",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "payload_digest",
                &original_digest.to_uppercase(),
            )),
        ),
        (
            "payload-digest-short",
            "payload_digest",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "payload_digest",
                &"0".repeat(31),
            )),
        ),
        (
            "payload-digest-mismatch",
            "payload_digest",
            scene_wrap_body(&scene_with_meta_line(
                &body,
                "payload_digest",
                &wrong_digest,
            )),
        ),
        (
            "payload-not-a-scene",
            "scene payload",
            scene_wrap_body(&raw_scene_body(
                "main",
                2,
                "2",
                b"hi",
                "0",
                "0",
                "0",
                &bad_scene_payload.len().to_string(),
                &test_payload_digest(bad_scene_payload),
                bad_scene_payload,
            )),
        ),
        (
            "payload-not-utf8",
            "UTF-8",
            scene_wrap_body(&raw_scene_body(
                "main",
                2,
                "2",
                b"hi",
                "0",
                "0",
                "0",
                "2",
                &test_payload_digest(b"\xff\xfe"),
                b"\xff\xfe",
            )),
        ),
    ];

    for (name, expected, bytes) in cases {
        assert_ne!(bytes, valid2, "{name}");
        fs::write(&gen2_path, &bytes).unwrap();
        match library.load_generation("main", 2) {
            Err(SceneSaveError::Corrupt {
                generation: 2,
                reason,
            }) => {
                assert!(
                    reason.contains(expected),
                    "{name}: reason {reason:?} should contain {expected:?}"
                );
            }
            other => panic!("{name}: expected Corrupt, got {other:?}"),
        }
        let loaded = library.load("main").unwrap();
        assert_eq!(loaded.generation, 1, "{name}");
        assert!(loaded.recovered_from_corrupt, "{name}");
        assert_eq!(loaded.ignored_corrupt_generations, vec![2], "{name}");
    }

    fs::remove_file(&gen2_path).unwrap();
    let loaded = library.load("main").unwrap();
    assert_eq!(loaded.generation, 1);
    assert!(!loaded.recovered_from_corrupt);
}

#[test]
fn list_mixed_slots_sorted_with_corrupt_directory_and_ignored_files() {
    let dir = TempDir::new("scene-list");
    let root = dir.join("library");
    let library = SceneSaveLibrary::new(&root, 4).unwrap();
    assert!(library.list().unwrap().is_empty());
    assert!(!root.exists(), "list must not create a missing root");

    // alpha: generations 1 and 2 valid, generation 3 corrupt, plus legacy and
    // non-matching names that must be ignored.
    let alpha_one = named_scene("alpha one");
    let alpha_two = named_scene("alpha two");
    let r1 = library.save("alpha", "alpha one", &alpha_one).unwrap();
    let r2 = library.save("alpha", "alpha two", &alpha_two).unwrap();
    fs::write(
        root.join("alpha").join("0000000000000003.scene.sav"),
        b"broken",
    )
    .unwrap();
    fs::write(
        root.join("alpha").join("0000000000000001.sav"),
        b"legacy companion",
    )
    .unwrap();
    fs::write(
        root.join("alpha").join("0000000000000009.scene.sav.tmp"),
        b"temp",
    )
    .unwrap();

    // zebra: one valid save.
    let zebra = named_scene("zebra one");
    let rz = library.save("zebra", "zebra one", &zebra).unwrap();

    // mid_1: two valid saves.
    library
        .save("mid_1", "mid one", &named_scene("mid one"))
        .unwrap();
    let mb = named_scene("mid two");
    let rb = library.save("mid_1", "mid two", &mb).unwrap();

    // stuck: one valid save plus a directory occupying generation 2.
    library
        .save("stuck", "stuck one", &named_scene("stuck one"))
        .unwrap();
    fs::create_dir(root.join("stuck").join("0000000000000002.scene.sav")).unwrap();

    // legacy_only: only legacy `.sav` and unrelated files.
    let legacy_only = root.join("legacy_only");
    fs::create_dir_all(&legacy_only).unwrap();
    fs::write(legacy_only.join("0000000000000001.sav"), b"legacy").unwrap();
    fs::write(legacy_only.join("notes.txt"), b"no scene saves here").unwrap();

    // A slot directory holding only unrelated files.
    let quiet = root.join("valid_but_empty");
    fs::create_dir_all(&quiet).unwrap();
    fs::write(quiet.join("notes.txt"), b"nothing").unwrap();
    fs::write(quiet.join("0000000000000001.sav"), b"legacy").unwrap();

    // Entries that are not slot directories are ignored by list.
    fs::create_dir(root.join("BadUpper")).unwrap();
    fs::create_dir(root.join("has space")).unwrap();
    fs::create_dir(root.join("dot.name")).unwrap();
    fs::write(root.join("regular_file"), b"x").unwrap();
    fs::write(root.join("0000000000000001.scene.sav"), b"x").unwrap();

    let listed: Vec<SceneSlotSummary> = library.list().unwrap();
    let slots: Vec<&str> = listed.iter().map(|summary| summary.slot.as_str()).collect();
    assert_eq!(
        slots,
        vec![
            "alpha",
            "legacy_only",
            "mid_1",
            "stuck",
            "valid_but_empty",
            "zebra"
        ]
    );

    let alpha = &listed[0];
    assert_eq!(alpha.oldest_generation, Some(1));
    assert_eq!(alpha.newest_generation, Some(3));
    assert_eq!(alpha.valid_generations, 2);
    assert_eq!(alpha.corrupt_files, 1);
    assert!(alpha.has_corrupt_newer);
    let latest = alpha.latest.as_ref().expect("alpha has valid saves");
    assert_eq!(latest.label, "alpha two");
    assert_eq!(latest.generation, 2);
    assert_eq!(latest.bytes, r2.bytes);
    assert_eq!(latest.entities, alpha_two.len());
    assert_eq!(latest.roots, alpha_two.roots().len());
    assert_eq!(latest.components, total_components(&alpha_two));
    assert_eq!(
        latest.payload_digest,
        test_payload_digest(alpha_two.to_text().as_bytes())
    );
    assert!(r1.generation == 1 && r1.path.exists() && r1.bytes > 0);

    let legacy = &listed[1];
    assert_eq!(legacy.oldest_generation, None);
    assert_eq!(legacy.newest_generation, None);
    assert_eq!(legacy.valid_generations, 0);
    assert_eq!(legacy.corrupt_files, 0);
    assert!(legacy.latest.is_none());
    assert!(!legacy.has_corrupt_newer);

    let mid = &listed[2];
    assert_eq!(mid.oldest_generation, Some(1));
    assert_eq!(mid.newest_generation, Some(2));
    assert_eq!(mid.valid_generations, 2);
    assert_eq!(mid.corrupt_files, 0);
    assert!(!mid.has_corrupt_newer);
    let mid_latest = mid.latest.as_ref().expect("mid_1 has valid saves");
    assert_eq!(mid_latest.label, "mid two");
    assert_eq!(mid_latest.generation, rb.generation);
    assert_eq!(mid_latest.bytes, rb.bytes);

    let stuck = &listed[3];
    assert_eq!(stuck.oldest_generation, Some(1));
    assert_eq!(stuck.newest_generation, Some(2));
    assert_eq!(stuck.valid_generations, 1);
    assert_eq!(stuck.corrupt_files, 1);
    assert!(stuck.has_corrupt_newer);
    assert_eq!(stuck.latest.as_ref().map(|meta| meta.generation), Some(1));

    let empty = &listed[4];
    assert_eq!(empty.oldest_generation, None);
    assert_eq!(empty.newest_generation, None);
    assert_eq!(empty.valid_generations, 0);
    assert_eq!(empty.corrupt_files, 0);
    assert!(empty.latest.is_none());
    assert!(!empty.has_corrupt_newer);

    let zebra_summary = &listed[5];
    assert_eq!(zebra_summary.oldest_generation, Some(1));
    assert_eq!(zebra_summary.newest_generation, Some(1));
    assert_eq!(zebra_summary.valid_generations, 1);
    assert_eq!(zebra_summary.corrupt_files, 0);
    assert!(!zebra_summary.has_corrupt_newer);
    let zebra_latest = zebra_summary.latest.as_ref().expect("zebra has a save");
    assert_eq!(zebra_latest.label, "zebra one");
    assert_eq!(zebra_latest.generation, 1);
    assert_eq!(zebra_latest.bytes, rz.bytes);
    assert_eq!(zebra_latest.entities, zebra.len());
    assert_eq!(rz.generation, 1);
}

#[test]
fn delete_slot_removes_only_real_directory() {
    let dir = TempDir::new("scene-delete");
    let root = dir.join("library");
    let library = SceneSaveLibrary::new(&root, 2).unwrap();
    let scene = named_scene("delete me");

    // Missing root: nothing to delete, nothing created.
    assert!(!library.delete_slot("alpha").unwrap());
    assert!(!root.exists());

    let ra = library.save("alpha", "a", &scene).unwrap();
    let rb = library.save("beta", "b", &named_scene("beta")).unwrap();
    fs::write(root.join("alpha").join("extra.txt"), b"unrelated").unwrap();
    fs::write(
        root.join("alpha").join("0000000000000001.sav"),
        b"legacy sibling",
    )
    .unwrap();
    fs::create_dir(root.join("alpha").join("nested")).unwrap();
    fs::write(root.join("alpha").join("nested").join("x"), b"x").unwrap();

    // A plain file with a valid slot name is not a slot directory.
    let file_slot = root.join("file_slot");
    fs::write(&file_slot, b"precious").unwrap();

    assert!(library.delete_slot("alpha").unwrap());
    assert!(!root.join("alpha").exists());
    assert!(!ra.path.exists());
    assert!(matches!(
        library.load("alpha"),
        Err(SceneSaveError::NotFound { .. })
    ));
    assert!(
        !library.delete_slot("alpha").unwrap(),
        "second delete is a no-op"
    );

    // beta and the plain file are untouched.
    assert!(rb.path.exists());
    assert_eq!(library.load("beta").unwrap().meta.label, "b");
    assert!(!library.delete_slot("file_slot").unwrap());
    assert_eq!(fs::read(&file_slot).unwrap(), b"precious");
    assert!(matches!(
        library.load("file_slot"),
        Err(SceneSaveError::Io(_))
    ));

    // Deleting the last slot leaves an empty listing and the root in place.
    assert!(library.delete_slot("beta").unwrap());
    assert!(library.list().unwrap().is_empty());
    assert!(root.is_dir());

    // A slot deleted and saved again starts a fresh history at generation 1.
    let again = library.save("beta", "fresh", &scene).unwrap();
    assert_eq!(again.generation, 1);

    for bad in ["", "../alpha", "a/b", "a\\b", "Upper", "."] {
        match library.delete_slot(bad) {
            Err(SceneSaveError::InvalidSlot(_)) => {}
            other => panic!("expected InvalidSlot for {bad:?}, got {other:?}"),
        }
    }
    assert!(again.path.exists());
    assert_eq!(again.generation, 1);
}

#[test]
fn coexists_with_legacy_save_library_in_same_root() {
    let dir = TempDir::new("scene-coexist");
    let root = dir.join("library");
    let old_library = SaveLibrary::new(&root, 2).unwrap();
    let checkpoint = small_checkpoint();
    let old_receipt = old_library.save("shared", &checkpoint, "legacy").unwrap();
    assert_eq!(
        old_receipt.path,
        root.join("shared").join("0000000000000001.sav")
    );

    let new_library = SceneSaveLibrary::new(&root, 2).unwrap();
    let scene = rich_scene();
    let new_receipt = new_library.save("shared", "scene one", &scene).unwrap();
    assert_eq!(
        new_receipt.generation, 1,
        "legacy .sav must not raise .scene.sav numbering"
    );
    assert_eq!(
        new_receipt.path,
        root.join("shared").join("0000000000000001.scene.sav")
    );
    assert!(old_receipt.path.is_file());

    let old_loaded = old_library.load("shared").unwrap();
    assert_eq!(old_loaded.generation, 1);
    assert_eq!(old_loaded.meta.label, "legacy");
    assert_eq!(old_loaded.checkpoint.to_text(), checkpoint.to_text());
    let new_loaded = new_library.load("shared").unwrap();
    assert_eq!(new_loaded.generation, 1);
    assert_eq!(new_loaded.meta.label, "scene one");
    assert_eq!(new_loaded.scene.to_text(), scene.to_text());

    // Both libraries list only their own format's files.
    let new_summary = new_library.list().unwrap().remove(0);
    assert_eq!(new_summary.oldest_generation, Some(1));
    assert_eq!(new_summary.newest_generation, Some(1));
    assert_eq!(new_summary.valid_generations, 1);
    assert_eq!(new_summary.corrupt_files, 0);
    assert_eq!(
        new_summary.latest.as_ref().map(|meta| meta.label.as_str()),
        Some("scene one")
    );
    let old_summary = old_library.list().unwrap().remove(0);
    assert_eq!(old_summary.valid_generations, 1);
    assert_eq!(old_summary.corrupt_files, 0);
    assert_eq!(
        old_summary.latest.as_ref().map(|meta| meta.label.as_str()),
        Some("legacy")
    );

    // Second saves in each format stay independent as well.
    let new_second = new_library
        .save("shared", "scene two", &named_scene("two"))
        .unwrap();
    assert_eq!(new_second.generation, 2);
    let old_second = old_library
        .save("shared", &checkpoint, "legacy two")
        .unwrap();
    assert_eq!(old_second.generation, 2);
    assert!(old_receipt.path.exists() && new_receipt.path.exists());
    assert_eq!(old_library.load("shared").unwrap().generation, 2);
    assert_eq!(new_library.load("shared").unwrap().generation, 2);
    assert_eq!(
        old_library.load("shared").unwrap().checkpoint.to_text(),
        checkpoint.to_text()
    );
    assert_eq!(
        new_library.load("shared").unwrap().scene.to_text(),
        named_scene("two").to_text()
    );

    // A slot holding only a legacy `.sav` file looks empty to the new library.
    let legacy_only = root.join("legacy_only");
    fs::create_dir(&legacy_only).unwrap();
    fs::write(legacy_only.join("0000000000000001.sav"), b"legacy bytes").unwrap();
    assert!(matches!(
        new_library.load("legacy_only"),
        Err(SceneSaveError::NotFound { .. })
    ));
    let saved = new_library
        .save("legacy_only", "fresh", &named_scene("fresh"))
        .unwrap();
    assert_eq!(
        saved.generation, 1,
        "legacy .sav must not raise scene generation numbers"
    );
    assert_eq!(
        fs::read(legacy_only.join("0000000000000001.sav")).unwrap(),
        b"legacy bytes"
    );
}

#[test]
fn generation_exhaustion_rejects_save_without_touching_files() {
    let dir = TempDir::new("scene-exhausted");
    let root = dir.join("library");
    let library = SceneSaveLibrary::new(&root, 2).unwrap();
    let scene = named_scene("keep me");
    let first = library.save("full", "keep me", &scene).unwrap();
    let keep_bytes = fs::read(&first.path).unwrap();
    let ceiling = root
        .join("full")
        .join(format!("{MAX_GENERATION:016}.scene.sav"));
    fs::write(&ceiling, b"ceiling occupant").unwrap();

    match library.save("full", "too much", &named_scene("too much")) {
        Err(SceneSaveError::GenerationExhausted { slot }) => assert_eq!(slot, "full"),
        other => panic!("expected GenerationExhausted, got {other:?}"),
    }
    assert_eq!(fs::read(&first.path).unwrap(), keep_bytes);
    assert_eq!(fs::read(&ceiling).unwrap(), b"ceiling occupant");
    assert_eq!(
        scene_save_files(&root.join("full")),
        vec![1, MAX_GENERATION]
    );
    let loaded = library.load("full").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "keep me");
    assert_eq!(loaded.scene.to_text(), scene.to_text());
    let summary = library.list().unwrap().remove(0);
    assert_eq!(summary.oldest_generation, Some(1));
    assert_eq!(summary.newest_generation, Some(MAX_GENERATION));
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 1);
    assert!(summary.has_corrupt_newer);

    // An exhausted slot with no valid save still refuses before writing.
    let empty_slot = root.join("ceiling_only");
    fs::create_dir(&empty_slot).unwrap();
    let ceiling_only = empty_slot.join(format!("{MAX_GENERATION:016}.scene.sav"));
    fs::write(&ceiling_only, b"only ceiling").unwrap();
    match library.save("ceiling_only", "nope", &scene) {
        Err(SceneSaveError::GenerationExhausted { slot }) => assert_eq!(slot, "ceiling_only"),
        other => panic!("expected GenerationExhausted, got {other:?}"),
    }
    assert_eq!(scene_save_files(&empty_slot), vec![MAX_GENERATION]);
    assert_eq!(fs::read(&ceiling_only).unwrap(), b"only ceiling");
}

#[test]
fn invalid_slot_label_and_generation_inputs_never_touch_disk() {
    let dir = TempDir::new("scene-invalid");
    let root = dir.join("never-created");
    let library = SceneSaveLibrary::new(&root, 2).unwrap();
    let scene = named_scene("target");
    let mut target = rich_scene();
    let target_before = format!("{target:?}");

    let bad_slots: Vec<String> = vec![
        String::new(),
        ".".into(),
        "..".into(),
        "../x".into(),
        "a/b".into(),
        "a\\b".into(),
        "Upper".into(),
        "has space".into(),
        "dot.name".into(),
        "tab\tname".into(),
        "é".into(),
        "a".repeat(MAX_SLOT_LEN + 1),
        "*".into(),
        "slot:name".into(),
        "slot\nname".into(),
    ];
    for bad in &bad_slots {
        let errors = [
            library.save(bad, "label", &scene).unwrap_err(),
            library.load(bad).unwrap_err(),
            library.load_generation(bad, 1).unwrap_err(),
            library.delete_slot(bad).unwrap_err(),
            library.load_into(bad, &mut target).unwrap_err(),
        ];
        for error in errors {
            match error {
                SceneSaveError::InvalidSlot(_) => {}
                other => panic!("slot {bad:?}: expected InvalidSlot, got {other:?}"),
            }
        }
        assert!(!root.exists(), "slot {bad:?} must not create anything");
        assert_eq!(format!("{target:?}"), target_before);
    }

    let bad_labels: Vec<String> = vec![
        String::new(),
        "   ".into(),
        "\t\n".into(),
        "line\nbreak".into(),
        "carriage\rreturn".into(),
        "tab\tinside".into(),
        "nul\0byte".into(),
        "bell\u{7}".into(),
        "escape\u{1b}".into(),
        "delete\u{7f}".into(),
        "c\u{85}d".into(),
        "a".repeat(MAX_LABEL_BYTES + 1),
        "é".repeat(MAX_LABEL_BYTES / 2 + 1),
        "ok\u{0}tail".into(),
    ];
    for bad in &bad_labels {
        match library.save("ok", bad, &scene) {
            Err(SceneSaveError::InvalidLabel(_)) => {}
            other => panic!("label {bad:?}: expected InvalidLabel, got {other:?}"),
        }
        assert!(!root.exists(), "label {bad:?} must not create anything");
    }

    // With an existing root, rejected input must not leave an empty slot dir.
    let existing = TempDir::new("scene-invalid-existing");
    let existing_library = SceneSaveLibrary::new(existing.path(), 2).unwrap();
    for bad in &bad_labels {
        assert!(matches!(
            existing_library.save("ok", bad, &scene),
            Err(SceneSaveError::InvalidLabel(_))
        ));
    }
    for bad in &bad_slots {
        assert!(matches!(
            existing_library.save(bad, "label", &scene),
            Err(SceneSaveError::InvalidSlot(_))
        ));
    }
    assert_eq!(
        fs::read_dir(existing.path()).unwrap().count(),
        0,
        "nothing may be created inside the root by rejected input"
    );

    // A file occupying the next generation name is skipped, never replaced.
    let skip_root = dir.join("skip-root");
    let skip_library = SceneSaveLibrary::new(&skip_root, 3).unwrap();
    let first = skip_library.save("alpha", "first", &scene).unwrap();
    let first_bytes = fs::read(&first.path).unwrap();
    let occupied = skip_root.join("alpha").join("0000000000000002.scene.sav");
    fs::write(&occupied, b"someone else's scene file").unwrap();
    let second = skip_library.save("alpha", "second", &scene).unwrap();
    assert_eq!(second.generation, 3);
    assert_eq!(fs::read(&occupied).unwrap(), b"someone else's scene file");
    assert_eq!(fs::read(&first.path).unwrap(), first_bytes);
    assert!(matches!(
        skip_library.load_generation("alpha", 2),
        Err(SceneSaveError::Corrupt { generation: 2, .. })
    ));
}

#[test]
fn errors_display_messages_and_expose_sources() {
    let scene_error = SceneError::Parse {
        line: 1,
        message: "bad scene".into(),
    };
    let cases: Vec<(SceneSaveError, &str)> = vec![
        (SceneSaveError::InvalidSlot("bad slot".into()), "bad slot"),
        (SceneSaveError::InvalidLabel("too long".into()), "too long"),
        (SceneSaveError::InvalidMaxGenerations(99), "99"),
        (
            SceneSaveError::RootNotDirectory(Path::new("scene-root").to_path_buf()),
            "scene-root",
        ),
        (
            SceneSaveError::Io(io::Error::new(io::ErrorKind::PermissionDenied, "denied")),
            "denied",
        ),
        (
            SceneSaveError::Corrupt {
                generation: 7,
                reason: "digest mismatch".into(),
            },
            "digest mismatch",
        ),
        (
            SceneSaveError::NotFound {
                slot: "alpha".into(),
                generation: None,
            },
            "alpha",
        ),
        (
            SceneSaveError::NotFound {
                slot: "alpha".into(),
                generation: Some(4),
            },
            "4",
        ),
        (
            SceneSaveError::GenerationExhausted {
                slot: "alpha".into(),
            },
            "alpha",
        ),
        (
            SceneSaveError::TooLarge {
                bytes: 10,
                limit: 5,
            },
            "10",
        ),
        (SceneSaveError::Scene(scene_error), "bad scene"),
    ];
    for (error, expected) in &cases {
        let text = error.to_string();
        assert!(
            text.contains(expected),
            "{text:?} should contain {expected:?}"
        );
    }
    assert!(cases[4].0.source().is_some());
    assert!(cases[10].0.source().is_some());
    assert!(cases[0].0.source().is_none());
    assert!(cases[5].0.source().is_none());
    let mapped: SceneSaveError = io::Error::other("wrapped").into();
    match mapped {
        SceneSaveError::Io(error) => assert_eq!(error.kind(), io::ErrorKind::Other),
        other => panic!("expected Io, got {other:?}"),
    }
    // The legacy error type stays intact and distinct.
    let legacy = SaveError::InvalidSlot("legacy".into());
    assert!(legacy.to_string().contains("legacy"));
    assert_eq!(trit_save::MAGIC, "TRITSAVE 1");
    assert_eq!(SCENE_MAGIC, "TRITSCENESAVE 1");
    assert_ne!(trit_save::MAGIC, SCENE_MAGIC);
    assert_eq!(trit_save::DIGEST_HEX_LEN, 16);
    assert_eq!(trit_save::SCENE_DIGEST_HEX_LEN, 16);
    assert_eq!(trit_save::SCENE_PAYLOAD_DIGEST_HEX_LEN, 32);
}

#[test]
fn payload_too_large_returns_too_large_without_creating_root() {
    let dir = TempDir::new("scene-too-large");
    let root = dir.join("never-created-root");
    let library = SceneSaveLibrary::new(&root, 2).unwrap();

    // Build a valid scene whose canonical text exceeds the 16 MiB scene text
    // limit (each string is bounded at 4096 bytes, so many entities are needed).
    let mut big = Scene::new();
    let blob = ComponentValue::Text("x".repeat(4096));
    for _ in 0..4500 {
        let id = big.try_spawn().unwrap();
        big.set_component(id, "blob", blob.clone()).unwrap();
    }
    assert_eq!(big.len(), 4500);

    match library.save("big", "too large", &big) {
        Err(SceneSaveError::TooLarge { bytes, limit }) => {
            assert_eq!(limit, MAX_TEXT_BYTES as u64);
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
    let dir = TempDir::new("scene-bounded");
    let library = SceneSaveLibrary::new(dir.path(), 2).unwrap();
    let scene = named_scene("base");
    library.save("big", "base", &scene).unwrap();
    let slot = dir.join("big");

    // A 1 MiB magic line.
    let mut huge_magic = vec![b'y'; 1_000_000];
    huge_magic.extend_from_slice(b"\nrest\n");
    fs::write(slot.join("0000000000000002.scene.sav"), &huge_magic).unwrap();
    let reason = match library.load_generation("big", 2) {
        Err(SceneSaveError::Corrupt {
            generation: 2,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(2), got {other:?}"),
    };
    assert!(reason.len() < 512, "reason was {} bytes", reason.len());

    // A 1 MiB slot line with a valid body digest: the slot check rejects it
    // before any payload work, and the message stays short.
    let huge_slot = format!("slot {}\ngeneration 3\n", "x".repeat(1_000_000));
    fs::write(
        slot.join("0000000000000003.scene.sav"),
        scene_wrap_body(huge_slot.as_bytes()),
    )
    .unwrap();
    let reason = match library.load_generation("big", 3) {
        Err(SceneSaveError::Corrupt {
            generation: 3,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(3), got {other:?}"),
    };
    assert!(reason.len() < 512, "reason was {} bytes", reason.len());

    // A header that declares an enormous payload and carries none: rejected
    // from the declared length alone.
    let huge_payload_len = raw_scene_body(
        "big",
        4,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        "18446744073709551615",
        &test_payload_digest(b""),
        b"",
    );
    fs::write(
        slot.join("0000000000000004.scene.sav"),
        scene_wrap_body(&huge_payload_len),
    )
    .unwrap();
    let reason = match library.load_generation("big", 4) {
        Err(SceneSaveError::Corrupt {
            generation: 4,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(4), got {other:?}"),
    };
    assert!(reason.contains("payload_len"), "{reason}");
    assert!(reason.len() < 512, "reason was {} bytes", reason.len());

    // A payload length at the text limit but far beyond the bytes present is
    // refused by the remaining-bytes check.
    let overstated = raw_scene_body(
        "big",
        5,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        &MAX_TEXT_BYTES.to_string(),
        &test_payload_digest(b""),
        b"",
    );
    fs::write(
        slot.join("0000000000000005.scene.sav"),
        scene_wrap_body(&overstated),
    )
    .unwrap();
    let reason = match library.load_generation("big", 5) {
        Err(SceneSaveError::Corrupt {
            generation: 5,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(5), got {other:?}"),
    };
    assert!(reason.contains("truncated"), "{reason}");

    // An actual file above MAX_SAVE_BYTES is rejected from its length alone.
    let gen6 = slot.join("0000000000000006.scene.sav");
    {
        let file = fs::File::create(&gen6).unwrap();
        file.set_len(MAX_SAVE_BYTES as u64 + 1).unwrap();
    }
    let loaded = library.load("big").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "base");
    assert_eq!(loaded.scene.to_text(), scene.to_text());
    assert!(loaded.recovered_from_corrupt);
    assert_eq!(loaded.ignored_corrupt_generations, vec![6, 5, 4, 3, 2]);
    match library.load_generation("big", 6) {
        Err(SceneSaveError::Corrupt {
            generation: 6,
            reason,
        }) => assert!(reason.contains("limit"), "{reason}"),
        other => panic!("expected Corrupt(6), got {other:?}"),
    }
    let summary = library.list().unwrap().remove(0);
    assert_eq!(summary.oldest_generation, Some(1));
    assert_eq!(summary.newest_generation, Some(6));
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 5);
    assert_eq!(summary.latest.as_ref().map(|meta| meta.generation), Some(1));
    assert!(summary.has_corrupt_newer);
    fs::remove_file(&gen6).unwrap();
}

#[test]
fn every_truncation_and_single_byte_change_is_rejected() {
    let dir = TempDir::new("scene-fuzz");
    let library = SceneSaveLibrary::new(dir.path(), 2).unwrap();
    let scene = named_scene("fuzz target");
    let receipt = library.save("fuzz", "fuzz target", &scene).unwrap();
    let path = receipt.path.clone();
    let bytes = fs::read(&path).unwrap();
    assert!(library.load_generation("fuzz", 1).is_ok());

    for cut in 0..bytes.len() {
        fs::write(&path, &bytes[..cut]).unwrap();
        match library.load_generation("fuzz", 1) {
            Err(SceneSaveError::Corrupt {
                generation: 1,
                reason,
            }) => assert!(!reason.is_empty(), "cut {cut}"),
            other => panic!(
                "truncation at {cut}/{} bytes was not rejected as corrupt: {other:?}",
                bytes.len()
            ),
        }
    }

    let header_end = bytes.len().min(320);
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
                Err(SceneSaveError::Corrupt { generation: 1, .. })
            ),
            "single-byte change at offset {index} was accepted"
        );
    }

    fs::write(&path, &bytes).unwrap();
    let loaded = library.load("fuzz").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.scene.to_text(), scene.to_text());
}
