//! Library operations: construction, rotation, numbering, listing, deletion,
//! failure isolation and concurrent saves.

mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::thread;

use common::*;
use trit_runtime::CheckpointError;
use trit_save::{SaveError, SaveLibrary};

/// All numeric generation files in `slot`, ascending.
fn numeric_files(slot: &Path) -> Vec<u64> {
    let mut out: Vec<u64> = fs::read_dir(slot)
        .expect("slot dir")
        .filter_map(|entry| {
            let entry = entry.expect("entry");
            let name = entry.file_name().into_string().ok()?;
            let digits = name.strip_suffix(".sav")?;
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

#[test]
fn new_validates_root_and_generation_limit() {
    let dir = TempDir::new("new");
    let root = dir.join("does-not-exist-yet");
    let library = SaveLibrary::new(&root, 1).unwrap();
    assert!(!root.exists(), "new must not create a missing root");
    assert_eq!(library.root(), root.as_path());
    assert_eq!(library.max_generations(), 1);
    assert_eq!(SaveLibrary::new(&root, 32).unwrap().max_generations(), 32);
    assert!(!root.exists());

    for bad in [0, 33, 64, usize::MAX] {
        match SaveLibrary::new(&root, bad) {
            Err(SaveError::InvalidMaxGenerations(value)) => assert_eq!(value, bad),
            other => panic!("expected InvalidMaxGenerations({bad}), got {other:?}"),
        }
    }
    assert!(!root.exists());

    let existing = dir.join("existing");
    fs::create_dir(&existing).unwrap();
    assert_eq!(
        SaveLibrary::new(&existing, 2).unwrap().root(),
        existing.as_path()
    );

    // An existing regular file is not a library root, and is left alone.
    let file_root = dir.join("plain-file");
    fs::write(&file_root, b"precious bytes").unwrap();
    match SaveLibrary::new(&file_root, 3) {
        Err(SaveError::RootNotDirectory(path)) => assert_eq!(path, file_root),
        other => panic!("expected RootNotDirectory, got {other:?}"),
    }
    assert_eq!(fs::read(&file_root).unwrap(), b"precious bytes");

    // An empty path is an error rather than "the current directory".
    match SaveLibrary::new("", 3) {
        Err(SaveError::Io(error)) => {
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput)
        }
        other => panic!("expected Io(InvalidInput), got {other:?}"),
    }

    // `save` on a library whose root turned into a file fails cleanly too.
    let late_root = dir.join("late-root");
    let late_library = SaveLibrary::new(&late_root, 2).unwrap();
    fs::write(&late_root, b"now a file").unwrap();
    assert!(matches!(
        late_library.save("slot", &small_checkpoint(), "x"),
        Err(SaveError::Io(_))
    ));
    assert_eq!(fs::read(&late_root).unwrap(), b"now a file");
    assert!(late_library.list().is_err());
}

#[test]
fn save_rotates_generations_and_prunes_only_old_numeric_generation_files() {
    let dir = TempDir::new("rotation");
    let library = SaveLibrary::new(dir.path(), 3).unwrap();
    let slot = dir.join("main");
    fs::create_dir(&slot).unwrap();

    // Unrelated entries that must survive every rotation untouched.
    let unrelated: Vec<(&str, &[u8])> = vec![
        ("notes.txt", b"keep me"),
        ("orphan.tmp", b"orphan stage file"),
        ("0000000000000002.sav.tmp", b"temp for generation 2"),
        ("1.sav", b"short numeric name"),
        ("00000000000000001.sav", b"17 digits"),
        ("000000000000000A.sav", b"non-numeric 16-byte name"),
        ("0000000000000001.sav.bak", b"backup copy"),
    ];
    for (name, content) in &unrelated {
        fs::write(slot.join(name), content).unwrap();
    }
    fs::create_dir(slot.join("old-notes")).unwrap();
    fs::write(
        slot.join("old-notes").join("0000000000000001.sav"),
        b"nested",
    )
    .unwrap();

    let mut runtime = runtime_with(false).with_world(sample_world());
    let mut receipts = Vec::new();
    for index in 1..=5u64 {
        advance(&mut runtime, 1, true);
        let label = format!("save {index}");
        let receipt = library.save("main", &runtime.checkpoint(), &label).unwrap();
        assert_eq!(
            fs::metadata(&receipt.path).unwrap().len(),
            receipt.bytes,
            "receipt size matches the file right after the save"
        );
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

    assert_eq!(numeric_files(&slot), vec![3, 4, 5]);
    assert!(!slot.join("0000000000000001.sav").exists());
    assert!(!slot.join("0000000000000002.sav").exists());
    for (name, content) in &unrelated {
        assert_eq!(
            fs::read(slot.join(name)).unwrap(),
            *content,
            "rotation must not touch {name}"
        );
    }
    assert_eq!(
        fs::read(slot.join("old-notes").join("0000000000000001.sav")).unwrap(),
        b"nested"
    );

    let loaded = library.load("main").unwrap();
    assert_eq!(loaded.generation, 5);
    assert_eq!(loaded.meta.label, "save 5");
    assert_eq!(loaded.meta.tick, 5);
    assert!(!loaded.recovered_from_corrupt);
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

    // max_generations = 1 keeps only the newest file.
    let single = SaveLibrary::new(dir.join("single-root"), 1).unwrap();
    let checkpoint = small_checkpoint();
    let first = single.save("only", &checkpoint, "a").unwrap();
    assert_eq!((first.generation, first.pruned.len()), (1, 0));
    let second = single.save("only", &checkpoint, "b").unwrap();
    assert_eq!((second.generation, second.pruned.clone()), (2, vec![1]));
    assert!(!second.prune_deferred);
    let third = single.save("only", &checkpoint, "c").unwrap();
    assert_eq!((third.generation, third.pruned.clone()), (3, vec![2]));
    assert_eq!(
        numeric_files(&dir.join("single-root").join("only")),
        vec![3]
    );
}

#[test]
fn generation_numbers_advance_past_deleted_and_corrupt_generations() {
    let dir = TempDir::new("no-reuse");
    let library = SaveLibrary::new(dir.path(), 2).unwrap();
    let checkpoint = sample_checkpoint();

    let first = library.save("slot", &checkpoint, "one").unwrap();
    let second = library.save("slot", &checkpoint, "two").unwrap();
    assert_eq!((first.generation, second.generation), (1, 2));

    // Deleting the older generation by hand leaves a hole that is not refilled.
    fs::remove_file(&first.path).unwrap();
    let third = library.save("slot", &checkpoint, "three").unwrap();
    assert_eq!(third.generation, 3, "generation 1 must not be reused");
    assert!(third.pruned.is_empty());

    // A corrupt numeric generation still owns its number.
    fs::write(&third.path, b"corrupted in place").unwrap();
    let fourth = library.save("slot", &checkpoint, "four").unwrap();
    assert_eq!(
        fourth.generation, 4,
        "corrupt generation 3 must not be reused"
    );
    assert_eq!(
        fourth.pruned,
        vec![2],
        "retention counts numeric names: 4 and corrupt 3 are the top two"
    );
    assert!(!fourth.prune_deferred);
    assert!(
        third.path.exists(),
        "the corrupt file is kept while inside the top N"
    );
    let loaded = library.load("slot").unwrap();
    assert_eq!(loaded.generation, 4);
    assert_eq!(loaded.meta.label, "four");
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());
    let summary = &library.list().unwrap()[0];
    assert_eq!(summary.oldest_generation, Some(3));
    assert_eq!(summary.newest_generation, Some(4));
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 1);
    assert!(!summary.has_corrupt_newer);

    // Once the corrupt file falls out of the top N it is pruned like any other.
    let fifth = library.save("slot", &checkpoint, "five").unwrap();
    assert_eq!(fifth.generation, 5);
    assert_eq!(fifth.pruned, vec![3]);
    assert!(!third.path.exists());
    assert!(
        fourth.path.exists(),
        "generation 4 stays inside the top two"
    );
    assert_eq!(numeric_files(&dir.join("slot")), vec![4, 5]);
}

#[test]
fn malformed_names_are_ignored_for_numbering_and_never_overwritten() {
    let dir = TempDir::new("malformed");
    let library = SaveLibrary::new(dir.path(), 2).unwrap();
    let checkpoint = small_checkpoint();
    let slot = dir.join("weird");
    fs::create_dir(&slot).unwrap();
    let junk: [(&str, &[u8]); 6] = [
        ("1.sav", b"short numeric name"),
        ("00000000000000001.sav", b"17 digits"),
        ("0000000000000005.sav.tmp", b"tmp suffix"),
        ("000000000000000A.sav", b"hex digit"),
        ("0000000000000005.SAV", b"upper-case extension"),
        (" 0000000000000005.sav", b"leading space"),
    ];
    for (name, content) in junk {
        fs::write(slot.join(name), content).unwrap();
    }

    let receipt = library.save("weird", &checkpoint, "first").unwrap();
    assert_eq!(
        receipt.generation, 1,
        "malformed names must not raise the generation"
    );
    for (name, content) in junk {
        assert_eq!(
            fs::read(slot.join(name)).unwrap(),
            content,
            "{name} must not be overwritten"
        );
    }
    assert_eq!(fs::read_dir(&slot).unwrap().count(), junk.len() + 1);
    let loaded = library.load("weird").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "first");
}

#[test]
fn list_summarizes_slots_sorted_with_corrupt_counts_and_latest_metadata() {
    let dir = TempDir::new("list");
    let root = dir.join("library");
    let library = SaveLibrary::new(&root, 4).unwrap();
    assert!(library.list().unwrap().is_empty());
    assert!(!root.exists(), "list must not create a missing root");

    let mut runtime = runtime_with(false).with_world(sample_world());
    let mut next_checkpoint = |frames: u32| {
        advance(&mut runtime, frames, true);
        runtime.checkpoint()
    };

    // alpha: generations 1 and 2 valid, generation 3 corrupt.
    let r1 = library
        .save("alpha", &next_checkpoint(1), "alpha one")
        .unwrap();
    let m2 = next_checkpoint(2);
    let r2 = library.save("alpha", &m2, "alpha two").unwrap();
    fs::write(root.join("alpha").join("0000000000000003.sav"), b"broken").unwrap();

    // zebra: one valid save.
    let mz = next_checkpoint(1);
    let rz = library.save("zebra", &mz, "zebra one").unwrap();

    // mid_1: two valid saves, nothing corrupt.
    library
        .save("mid_1", &next_checkpoint(1), "mid one")
        .unwrap();
    let mb = next_checkpoint(1);
    let rb = library.save("mid_1", &mb, "mid two").unwrap();

    // A valid slot directory holding only unrelated files.
    let quiet = root.join("valid_but_empty");
    fs::create_dir_all(&quiet).unwrap();
    fs::write(quiet.join("notes.txt"), b"no saves here").unwrap();

    // Entries that are not slot directories are ignored by list.
    fs::create_dir(root.join("BadUpper")).unwrap();
    fs::create_dir(root.join("has space")).unwrap();
    fs::create_dir(root.join("dot.name")).unwrap();
    fs::write(root.join("regular_file"), b"x").unwrap();
    fs::write(root.join("0000000000000001.sav"), b"x").unwrap();

    let listed = library.list().unwrap();
    let slots: Vec<&str> = listed.iter().map(|summary| summary.slot.as_str()).collect();
    assert_eq!(slots, vec!["alpha", "mid_1", "valid_but_empty", "zebra"]);

    let alpha = &listed[0];
    assert_eq!(alpha.oldest_generation, Some(1));
    assert_eq!(alpha.newest_generation, Some(3));
    assert_eq!(alpha.valid_generations, 2);
    assert_eq!(alpha.corrupt_files, 1);
    assert!(alpha.has_corrupt_newer);
    let latest = alpha.latest.as_ref().expect("alpha has valid saves");
    assert_eq!(latest.label, "alpha two");
    assert_eq!(latest.generation, 2);
    assert_eq!(latest.tick, m2.next_tick());
    assert_eq!(latest.next_frame, m2.next_frame());
    assert_eq!(latest.state, m2.state());
    assert_eq!(latest.scenes, m2.scene_count());
    assert_eq!(latest.bytes, r2.bytes);
    assert_eq!(fs::metadata(&r2.path).unwrap().len(), r2.bytes);
    assert!(r1.generation == 1 && r1.path.exists() && r1.bytes > 0);

    let mid = &listed[1];
    assert_eq!(mid.oldest_generation, Some(1));
    assert_eq!(mid.newest_generation, Some(2));
    assert_eq!(mid.valid_generations, 2);
    assert_eq!(mid.corrupt_files, 0);
    assert!(!mid.has_corrupt_newer);
    let mid_latest = mid.latest.as_ref().expect("mid_1 has valid saves");
    assert_eq!(mid_latest.label, "mid two");
    assert_eq!(mid_latest.generation, rb.generation);
    assert_eq!(mid_latest.tick, mb.next_tick());
    assert_eq!(mid_latest.bytes, rb.bytes);
    assert_eq!(mid_latest.scenes, mb.scene_count());
    assert_eq!(mid_latest.state, mb.state());

    let empty = &listed[2];
    assert_eq!(empty.oldest_generation, None);
    assert_eq!(empty.newest_generation, None);
    assert_eq!(empty.valid_generations, 0);
    assert_eq!(empty.corrupt_files, 0);
    assert!(empty.latest.is_none());
    assert!(!empty.has_corrupt_newer);

    let zebra = &listed[3];
    assert_eq!(zebra.oldest_generation, Some(1));
    assert_eq!(zebra.newest_generation, Some(1));
    assert_eq!(zebra.valid_generations, 1);
    assert_eq!(zebra.corrupt_files, 0);
    assert!(!zebra.has_corrupt_newer);
    let zebra_latest = zebra.latest.as_ref().expect("zebra has a valid save");
    assert_eq!(zebra_latest.label, "zebra one");
    assert_eq!(zebra_latest.generation, 1);
    assert_eq!(zebra_latest.tick, mz.next_tick());
    assert_eq!(zebra_latest.bytes, rz.bytes);
}

#[test]
fn delete_slot_removes_only_the_named_slot_directory() {
    let dir = TempDir::new("delete");
    let root = dir.join("library");
    let library = SaveLibrary::new(&root, 2).unwrap();
    let checkpoint = small_checkpoint();

    // Missing root: nothing to delete, nothing created.
    assert!(!library.delete_slot("alpha").unwrap());
    assert!(!root.exists());

    let ra = library.save("alpha", &checkpoint, "a").unwrap();
    let rb = library.save("beta", &checkpoint, "b").unwrap();
    fs::write(root.join("alpha").join("extra.txt"), b"unrelated").unwrap();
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
        Err(SaveError::NotFound { .. })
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
    assert!(matches!(library.load("file_slot"), Err(SaveError::Io(_))));

    // Deleting the last slot leaves an empty listing and the root in place.
    assert!(library.delete_slot("beta").unwrap());
    assert!(library.list().unwrap().is_empty());
    assert!(root.is_dir());

    // A slot deleted and saved again starts a fresh history at generation 1.
    let again = library.save("beta", &checkpoint, "fresh").unwrap();
    assert_eq!(again.generation, 1);

    for bad in ["", "../alpha", "a/b", "a\\b", "Upper", "."] {
        match library.delete_slot(bad) {
            Err(SaveError::InvalidSlot(_)) => {}
            other => panic!("expected InvalidSlot for {bad:?}, got {other:?}"),
        }
    }
    assert!(again.path.exists());
    assert_eq!(again.generation, 1);
}

#[test]
fn invalid_slot_and_label_inputs_never_touch_the_disk() {
    let dir = TempDir::new("invalid");
    let root = dir.join("never-created");
    let library = SaveLibrary::new(&root, 2).unwrap();
    let checkpoint = small_checkpoint();
    let mut runtime = runtime_with(false);
    advance(&mut runtime, 1, false);
    let runtime_before = format!("{runtime:?}");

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
        "a".repeat(49),
        "*".into(),
        "slot:name".into(),
        "slot\nname".into(),
    ];
    for bad in &bad_slots {
        let errors = [
            library.save(bad, &checkpoint, "label").unwrap_err(),
            library.load(bad).unwrap_err(),
            library.load_generation(bad, 1).unwrap_err(),
            library.delete_slot(bad).unwrap_err(),
            library.load_into(bad, &mut runtime).unwrap_err(),
        ];
        for error in errors {
            match error {
                SaveError::InvalidSlot(_) => {}
                other => panic!("slot {bad:?}: expected InvalidSlot, got {other:?}"),
            }
        }
        assert!(!root.exists(), "slot {bad:?} must not create anything");
        assert_eq!(format!("{runtime:?}"), runtime_before);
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
        "a".repeat(129),
        "é".repeat(65),
        "ok\u{0}tail".into(),
    ];
    for bad in &bad_labels {
        match library.save("ok", &checkpoint, bad) {
            Err(SaveError::InvalidLabel(_)) => {}
            other => panic!("label {bad:?}: expected InvalidLabel, got {other:?}"),
        }
        assert!(!root.exists(), "label {bad:?} must not create anything");
    }

    // With an existing root, rejected input must not leave an empty slot dir.
    let existing = TempDir::new("invalid-existing");
    let library = SaveLibrary::new(existing.path(), 2).unwrap();
    for bad in &bad_labels {
        assert!(matches!(
            library.save("ok", &checkpoint, bad),
            Err(SaveError::InvalidLabel(_))
        ));
    }
    for bad in &bad_slots {
        assert!(matches!(
            library.save(bad, &checkpoint, "label"),
            Err(SaveError::InvalidSlot(_))
        ));
    }
    assert_eq!(
        fs::read_dir(existing.path()).unwrap().count(),
        0,
        "nothing may be created inside the root by rejected input"
    );
}

#[test]
fn blocked_paths_occupied_names_and_exhaustion_fail_without_damaging_existing_generations() {
    let dir = TempDir::new("blocked");
    let root = dir.join("library");
    let library = SaveLibrary::new(&root, 3).unwrap();
    let checkpoint = sample_checkpoint();

    // A regular file where a new slot directory would go.
    let blocked = root.join("blocked");
    fs::create_dir_all(&root).unwrap();
    fs::write(&blocked, b"do not overwrite this file").unwrap();
    match library.save("blocked", &checkpoint, "nope") {
        Err(SaveError::Io(_)) => {}
        other => panic!("expected Io for a file blocking the slot path, got {other:?}"),
    }
    assert_eq!(fs::read(&blocked).unwrap(), b"do not overwrite this file");

    // A file occupying the next generation name is skipped, never replaced.
    let first = library.save("alpha", &checkpoint, "first").unwrap();
    let first_bytes = fs::read(&first.path).unwrap();
    let occupied = root.join("alpha").join("0000000000000002.sav");
    fs::write(&occupied, b"someone else's 16-digit file").unwrap();
    let second = library.save("alpha", &checkpoint, "second").unwrap();
    assert_eq!(
        second.generation, 3,
        "occupied generation 2 must be skipped"
    );
    assert!(
        second.pruned.is_empty(),
        "three numeric files fit max_generations = 3"
    );
    assert!(!second.prune_deferred);
    assert_eq!(
        fs::read(&occupied).unwrap(),
        b"someone else's 16-digit file"
    );
    assert_eq!(fs::read(&first.path).unwrap(), first_bytes);
    assert!(matches!(
        library.load_generation("alpha", 2),
        Err(SaveError::Corrupt { generation: 2, .. })
    ));
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 3);
    assert_eq!(loaded.meta.label, "second");

    // A file already at the largest 16-digit generation exhausts the slot.
    let keep = library.save("full", &checkpoint, "keep me").unwrap();
    let keep_bytes = fs::read(&keep.path).unwrap();
    let ceiling = root.join("full").join("9999999999999999.sav");
    fs::write(&ceiling, b"ceiling occupant").unwrap();
    match library.save("full", &checkpoint, "too much") {
        Err(SaveError::GenerationExhausted { slot }) => assert_eq!(slot, "full"),
        other => panic!("expected GenerationExhausted, got {other:?}"),
    }
    assert_eq!(fs::read(&keep.path).unwrap(), keep_bytes);
    assert_eq!(fs::read(&ceiling).unwrap(), b"ceiling occupant");
    assert_eq!(
        numeric_files(&root.join("full")),
        vec![1, 9_999_999_999_999_999]
    );
    let loaded = library.load("full").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "keep me");
}

#[test]
fn prune_failure_is_reported_in_the_receipt_and_retried_by_the_next_save() {
    let dir = TempDir::new("prune-deferred");
    let library = SaveLibrary::new(dir.path(), 1).unwrap();
    let checkpoint = small_checkpoint();
    let slot = dir.join("alpha");
    fs::create_dir(&slot).unwrap();
    // A directory occupying generation 1's name: numeric, so it raises the
    // numbering, but `remove_file` cannot delete it.
    let stuck = slot.join("0000000000000001.sav");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("inner.txt"), b"not a save file").unwrap();

    let first = library.save("alpha", &checkpoint, "first").unwrap();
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

    let second = library.save("alpha", &checkpoint, "second").unwrap();
    assert_eq!(second.generation, 3);
    assert_eq!(second.pruned, vec![2], "generation 2 was removed");
    assert!(second.prune_deferred, "generation 1 is still stuck");
    assert!(!first.path.exists());
    assert_eq!(numeric_files(&slot), vec![1, 3]);
    let summary = library.list().unwrap().remove(0);
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 1);
    assert_eq!(summary.latest.as_ref().map(|meta| meta.generation), Some(3));
    assert!(!summary.has_corrupt_newer);

    // Once the stuck entry is gone, the next save finishes cleanly.
    fs::remove_dir_all(&stuck).unwrap();
    let third = library.save("alpha", &checkpoint, "third").unwrap();
    assert_eq!(third.generation, 4);
    assert_eq!(third.pruned, vec![3]);
    assert!(!third.prune_deferred);
    assert_eq!(numeric_files(&slot), vec![4]);
}

#[cfg(unix)]
#[test]
fn unix_read_only_slot_directory_fails_save_and_keeps_old_generations() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("readonly");
    let library = SaveLibrary::new(dir.path(), 2).unwrap();
    let checkpoint = sample_checkpoint();
    let first = library.save("alpha", &checkpoint, "first").unwrap();
    let first_bytes = fs::read(&first.path).unwrap();
    let slot = dir.join("alpha");
    let original = fs::metadata(&slot).unwrap().permissions();
    fs::set_permissions(&slot, fs::Permissions::from_mode(0o555)).unwrap();
    let outcome = library.save("alpha", &checkpoint, "second");
    fs::set_permissions(&slot, original).unwrap();
    match outcome {
        Err(SaveError::Io(_)) => {}
        other => panic!("expected Io for a read-only slot directory, got {other:?}"),
    }
    assert_eq!(fs::read(&first.path).unwrap(), first_bytes);
    assert_eq!(numeric_files(&slot), vec![1]);
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "first");
    assert!(!loaded.recovered_from_corrupt);
}

#[test]
fn concurrent_saves_to_different_slots_and_the_same_slot_never_overwrite() {
    let dir = TempDir::new("concurrent");
    let library = Arc::new(SaveLibrary::new(dir.path(), 32).unwrap());

    // Different slots in parallel.
    let mut handles = Vec::new();
    for worker in 0..3u64 {
        let library = Arc::clone(&library);
        handles.push(thread::spawn(move || -> Vec<(u64, String)> {
            let mut saved = Vec::new();
            for index in 0..6u32 {
                let slot = format!("slot-{worker}");
                let label = format!("{slot}-save-{index}");
                let receipt = library.save(&slot, &small_checkpoint(), &label).unwrap();
                saved.push((receipt.generation, label));
            }
            saved
        }));
    }
    for handle in handles {
        let saved = handle.join().unwrap();
        assert_eq!(saved.len(), 6);
        let slot = saved[0].1.split("-save-").next().unwrap().to_owned();
        for (generation, label) in &saved {
            let loaded = library.load_generation(&slot, *generation).unwrap();
            assert_eq!(loaded.meta.label, *label);
        }
    }
    for worker in 0..3u64 {
        let slot = format!("slot-{worker}");
        assert_eq!(
            numeric_files(&dir.join(&slot)),
            (1..=6).collect::<Vec<u64>>()
        );
    }

    // The same slot from two threads.
    let root = dir.join("same-root");
    let library = Arc::new(SaveLibrary::new(&root, 32).unwrap());
    let mut handles = Vec::new();
    for worker in 0..2u32 {
        let library = Arc::clone(&library);
        handles.push(thread::spawn(move || -> Vec<(u64, String)> {
            let mut receipts = Vec::new();
            for index in 0..8u32 {
                let label = format!("worker-{worker}-save-{index}");
                let receipt = library.save("shared", &small_checkpoint(), &label).unwrap();
                assert!(!receipt.prune_deferred);
                receipts.push((receipt.generation, label));
            }
            receipts
        }));
    }
    let mut all: Vec<(u64, String)> = Vec::new();
    for handle in handles {
        all.extend(handle.join().unwrap());
    }
    assert_eq!(all.len(), 16);
    let mut generations: Vec<u64> = all.iter().map(|(generation, _)| *generation).collect();
    generations.sort_unstable();
    assert_eq!(
        generations,
        (1..=16).collect::<Vec<u64>>(),
        "16 concurrent saves must receive 16 distinct generations"
    );
    // Every receipt still finds its own label at its own generation: no
    // concurrent save overwrote another writer's file.
    for (generation, label) in &all {
        let loaded = library.load_generation("shared", *generation).unwrap();
        assert_eq!(loaded.meta.label, *label, "generation {generation}");
        assert_eq!(loaded.generation, *generation);
        assert_eq!(loaded.meta.generation, *generation);
    }
    let newest = library.load("shared").unwrap();
    assert_eq!(newest.generation, 16);
    assert!(!newest.recovered_from_corrupt);
    assert!(newest.ignored_corrupt_generations.is_empty());
    assert_eq!(numeric_files(&root.join("shared")).len(), 16);
    let summary = library.list().unwrap().remove(0);
    assert_eq!(summary.slot, "shared");
    assert_eq!(summary.valid_generations, 16);
    assert_eq!(summary.corrupt_files, 0);
    assert_eq!(summary.oldest_generation, Some(1));
    assert_eq!(summary.newest_generation, Some(16));
}

#[test]
fn errors_display_messages_and_expose_sources() {
    use std::error::Error;
    use std::io;

    let cases: Vec<(SaveError, &str)> = vec![
        (SaveError::InvalidSlot("bad slot".into()), "bad slot"),
        (SaveError::InvalidLabel("too long".into()), "too long"),
        (SaveError::InvalidMaxGenerations(99), "99"),
        (
            SaveError::RootNotDirectory(Path::new("save-root").to_path_buf()),
            "save-root",
        ),
        (
            SaveError::Io(io::Error::new(io::ErrorKind::PermissionDenied, "denied")),
            "denied",
        ),
        (
            SaveError::Corrupt {
                generation: 7,
                reason: "digest mismatch".into(),
            },
            "digest mismatch",
        ),
        (
            SaveError::NotFound {
                slot: "alpha".into(),
                generation: None,
            },
            "alpha",
        ),
        (
            SaveError::NotFound {
                slot: "alpha".into(),
                generation: Some(4),
            },
            "4",
        ),
        (
            SaveError::GenerationExhausted {
                slot: "alpha".into(),
            },
            "alpha",
        ),
        (
            SaveError::TooLarge {
                bytes: 10,
                limit: 5,
            },
            "10",
        ),
        (SaveError::Restore(CheckpointError::Shutdown), "shut-down"),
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
    // CheckpointError's own Display flows through the Restore wrapper.
    assert!(SaveError::Restore(CheckpointError::Invalid("x".into()))
        .source()
        .is_some());
}
