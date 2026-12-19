//! Corruption handling: strict validation and fallback to older generations.

mod common;

use std::fs;

use common::*;
use trit_runtime::GameState;
use trit_save::{body_digest, SaveError, SaveLibrary};

/// Put `bytes` at `<root>/alpha/0000000000000002.sav` and check that loading
/// the slot ignores it, recovers generation 1 and reports the damage, while
/// `load` leaves the file untouched.
fn assert_falls_back_to_generation_one(
    library: &SaveLibrary,
    gen2_path: &std::path::Path,
    bytes: &[u8],
    expected: &str,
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
    assert_eq!(loaded.checkpoint.to_text(), expected, "{name}");
    assert_eq!(
        fs::read(gen2_path).unwrap(),
        bytes,
        "{name}: load must not repair or delete files"
    );

    match library.load_generation("alpha", 2) {
        Err(SaveError::Corrupt {
            generation: 2,
            reason,
        }) => {
            assert!(!reason.is_empty(), "{name}: empty reason");
        }
        other => panic!("{name}: expected Corrupt, got {other:?}"),
    }
    let direct = library.load_generation("alpha", 1).unwrap();
    assert_eq!(direct.generation, 1, "{name}");
    assert!(!direct.recovered_from_corrupt, "{name}");
    assert!(direct.ignored_corrupt_generations.is_empty(), "{name}");

    let listed = library.list().unwrap();
    assert_eq!(listed.len(), 1, "{name}");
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
fn every_kind_of_damaged_newest_generation_falls_back_to_the_previous_one() {
    let dir = TempDir::new("corrupt-fallback");
    let library = SaveLibrary::new(dir.path(), 4).unwrap();
    let checkpoint = sample_checkpoint();
    let expected = checkpoint.to_text();
    let receipt = library.save("alpha", &checkpoint, "good").unwrap();
    assert_eq!(receipt.generation, 1);
    let gen2_path = dir.join("alpha").join("0000000000000002.sav");

    let valid2 = container_for("alpha", 2, "replacement", &checkpoint);
    // Sanity check: the hand-built container is accepted at its own location
    // and then becomes the newest valid generation.
    fs::write(&gen2_path, &valid2).unwrap();
    let accepted = library.load("alpha").unwrap();
    assert_eq!(accepted.generation, 2);
    assert_eq!(accepted.meta.label, "replacement");
    assert!(!accepted.recovered_from_corrupt);
    assert_eq!(accepted.checkpoint.to_text(), expected);

    let body = body_of(&valid2).to_vec();
    let payload = checkpoint.to_text();
    let tick = checkpoint.next_tick().to_string();
    let next_frame = checkpoint.next_frame().to_string();
    let scenes = checkpoint.scene_count().to_string();
    let state = checkpoint.state().name();

    let digest = body_digest(&body);
    let mut flipped = digest.clone().into_bytes();
    flipped[0] = if flipped[0] == b'0' { b'1' } else { b'0' };
    let flipped_digest = String::from_utf8(flipped).expect("digest is ASCII");

    let mut variants: Vec<(&str, Vec<u8>)> = Vec::new();
    variants.push(("empty-file", Vec::new()));
    variants.push(("truncated-half", valid2[..valid2.len() / 2].to_vec()));
    variants.push(("truncated-digest-line", valid2[..20].to_vec()));
    variants.push(("truncated-last-byte", valid2[..valid2.len() - 1].to_vec()));
    variants.push(("bad-digest-value", wrap_with_digest(&body, &flipped_digest)));
    variants.push((
        "uppercase-digest",
        wrap_with_digest(&body, &digest.to_uppercase()),
    ));
    variants.push((
        "digest-not-hex",
        wrap_with_digest(&body, "zzzzzzzzzzzzzzzz"),
    ));
    let mut wrong_magic = valid2.clone();
    wrong_magic[9] = b'2';
    variants.push(("unsupported-version", wrong_magic));
    let mut payload_bit_flip = valid2.clone();
    let last = payload_bit_flip.len() - 1;
    payload_bit_flip[last] ^= 0x01;
    variants.push(("payload-bit-flip", payload_bit_flip));
    variants.push((
        "tick-metadata-mismatch",
        wrap_body(&with_meta_line(
            &body,
            "tick",
            &(checkpoint.next_tick() + 1).to_string(),
        )),
    ));
    variants.push((
        "next-frame-metadata-mismatch",
        wrap_body(&with_meta_line(
            &body,
            "next_frame",
            &(checkpoint.next_frame() + 1).to_string(),
        )),
    ));
    variants.push((
        "scenes-metadata-mismatch",
        wrap_body(&with_meta_line(
            &body,
            "scenes",
            &(checkpoint.scene_count() + 1).to_string(),
        )),
    ));
    variants.push((
        "state-metadata-mismatch",
        wrap_body(&with_meta_line(&body, "state", "paused")),
    ));
    variants.push((
        "tick-not-a-number",
        wrap_body(&with_meta_line(&body, "tick", "abc")),
    ));
    variants.push((
        "tick-leading-zero",
        wrap_body(&with_meta_line(&body, "tick", &format!("0{tick}"))),
    ));
    variants.push((
        "state-unknown",
        wrap_body(&with_meta_line(&body, "state", "sleeping")),
    ));
    variants.push((
        "missing-next-frame-field",
        wrap_body(&without_meta_line(&body, "next_frame")),
    ));
    {
        let text = String::from_utf8(body.clone()).unwrap();
        let single = format!("tick {tick}\n");
        let doubled = format!("tick {tick}\ntick {tick}\n");
        assert!(text.contains(&single));
        let duplicated = text.replacen(&single, &doubled, 1).into_bytes();
        variants.push(("duplicate-tick-field", wrap_body(&duplicated)));
    }
    variants.push((
        "slot-metadata-mismatch",
        wrap_body(&with_meta_line(&body, "slot", "beta")),
    ));
    variants.push((
        "slot-metadata-invalid",
        wrap_body(&with_meta_line(&body, "slot", "../escape")),
    ));
    variants.push((
        "generation-metadata-mismatch",
        wrap_body(&with_meta_line(&body, "generation", "1")),
    ));
    variants.push((
        "label-not-trimmed",
        wrap_body(&with_label(&body, b" padded ", None)),
    ));
    variants.push((
        "label-control-character",
        wrap_body(&with_label(&body, b"bad\x07label", None)),
    ));
    variants.push((
        "label-not-utf8",
        wrap_body(&with_label(&body, b"bad\xff", None)),
    ));
    variants.push((
        "label-len-does-not-fit",
        wrap_body(&with_label(&body, b"ab", Some("3"))),
    ));
    variants.push((
        "label-len-over-limit",
        wrap_body(&with_label(&body, b"ab", Some("129"))),
    ));
    variants.push((
        "label-len-huge",
        wrap_body(&with_label(&body, b"ab", Some("18446744073709551615"))),
    ));
    variants.push((
        "label-len-overflows-u64",
        wrap_body(&with_label(&body, b"ab", Some("99999999999999999999"))),
    ));
    variants.push((
        "payload-len-over-limit",
        wrap_body(&with_meta_line(
            &body,
            "payload_len",
            &(trit_save::MAX_SAVE_BYTES + 1).to_string(),
        )),
    ));
    variants.push((
        "payload-len-huge",
        wrap_body(&with_meta_line(
            &body,
            "payload_len",
            "18446744073709551615",
        )),
    ));
    variants.push((
        "payload-len-overflows-u64",
        wrap_body(&with_meta_line(
            &body,
            "payload_len",
            "99999999999999999999",
        )),
    ));
    variants.push((
        "payload-len-beyond-data",
        wrap_body(&with_meta_line(
            &body,
            "payload_len",
            &(payload.len() + 10).to_string(),
        )),
    ));
    variants.push((
        "payload-len-below-data",
        wrap_body(&with_meta_line(
            &body,
            "payload_len",
            &(payload.len() - 1).to_string(),
        )),
    ));
    variants.push((
        "trailing-data-after-payload",
        wrap_body(&{
            let mut wide = body.clone();
            wide.extend_from_slice(b"extra");
            wide
        }),
    ));
    {
        let text = String::from_utf8(body.clone()).unwrap();
        assert!(text.contains("\npayload\n"));
        let renamed_marker = text.replacen("\npayload\n", "\npayload!\n", 1).into_bytes();
        variants.push(("missing-payload-marker", wrap_body(&renamed_marker)));
    }
    variants.push((
        "payload-not-utf8",
        wrap_body(&raw_body(
            "alpha",
            2,
            "2",
            b"hi",
            &tick,
            &next_frame,
            &scenes,
            state,
            "2",
            b"\xff\xfe",
        )),
    ));
    variants.push((
        "payload-not-a-checkpoint",
        wrap_body(&raw_body(
            "alpha",
            2,
            "2",
            b"hi",
            &tick,
            &next_frame,
            &scenes,
            state,
            "16",
            b"not a checkpoint",
        )),
    ));
    {
        let mut other_runtime = runtime_with(false).with_world(sample_world());
        advance(&mut other_runtime, 5, false);
        let other_payload = other_runtime.checkpoint().to_text();
        variants.push((
            "payload-disagrees-with-metadata",
            wrap_body(&raw_body(
                "alpha",
                2,
                "2",
                b"hi",
                &tick,
                &next_frame,
                &scenes,
                state,
                &other_payload.len().to_string(),
                other_payload.as_bytes(),
            )),
        ));
    }

    for (name, bytes) in &variants {
        assert_ne!(bytes, &valid2, "{name}: variant equals a valid container");
        assert_falls_back_to_generation_one(&library, &gen2_path, bytes, &expected, name);
    }

    // One last check that the slot still works normally once the bad file goes.
    fs::remove_file(&gen2_path).unwrap();
    fs::write(&gen2_path, &valid2).unwrap();
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 2);
    assert!(!loaded.recovered_from_corrupt);
}

#[test]
fn several_corrupt_newer_generations_are_all_reported_newest_first() {
    let dir = TempDir::new("corrupt-stack");
    let library = SaveLibrary::new(dir.path(), 5).unwrap();
    let checkpoint = sample_checkpoint();
    let expected = checkpoint.to_text();
    library.save("alpha", &checkpoint, "one").unwrap();
    library.save("alpha", &checkpoint, "two").unwrap();
    let slot = dir.join("alpha");
    fs::write(slot.join("0000000000000003.sav"), b"garbage three").unwrap();
    fs::write(slot.join("0000000000000004.sav"), b"garbage four").unwrap();

    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 2);
    assert_eq!(loaded.meta.label, "two");
    assert_eq!(loaded.meta.generation, 2);
    assert_eq!(loaded.checkpoint.to_text(), expected);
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
    fs::write(slot.join("0000000000000002.sav"), b"garbage two").unwrap();
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "one");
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
    let dir = TempDir::new("corrupt-older");
    let library = SaveLibrary::new(dir.path(), 4).unwrap();
    let checkpoint = sample_checkpoint();
    // Generation 1 is saved, then damaged in place.
    library.save("alpha", &checkpoint, "one").unwrap();
    let gen1 = dir.join("alpha").join("0000000000000001.sav");
    fs::write(&gen1, b"damaged generation one").unwrap();
    // The damaged file still owns number 1, so the next save is generation 2.
    let receipt = library.save("alpha", &checkpoint, "two").unwrap();
    assert_eq!(receipt.generation, 2);

    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 2);
    assert_eq!(loaded.meta.label, "two");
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
fn slots_with_only_corrupt_or_junk_entries_are_not_found_and_junk_is_ignored() {
    let dir = TempDir::new("corrupt-only");
    let library = SaveLibrary::new(dir.path(), 3).unwrap();

    // alpha: two numeric generation files, both garbage.
    let alpha = dir.join("alpha");
    fs::create_dir(&alpha).unwrap();
    fs::write(alpha.join("0000000000000001.sav"), b"garbage one").unwrap();
    fs::write(alpha.join("0000000000000002.sav"), b"garbage two").unwrap();

    // junk: only malformed or unrelated entries.
    let junk = dir.join("junk");
    fs::create_dir_all(junk.join("nested")).unwrap();
    fs::write(
        junk.join("nested").join("0000000000000001.sav"),
        b"nested file",
    )
    .unwrap();
    for name in [
        "notes.txt",
        "1.sav",
        "00000000000000001.sav",
        "0000000000000001.sav.tmp",
        "0000000000000001.sav.bak",
        "000000000000000A.sav",
        "0000000000000001.txt",
        ".0000000000000001.sav",
        "0000000000000001.savx",
        " 0000000000000001.sav",
    ] {
        fs::write(junk.join(name), b"not a generation").unwrap();
    }
    // A plain file with a slot-shaped name is ignored by load and list.
    fs::write(dir.join("not_a_slot_dir"), b"just a file").unwrap();

    match library.load("alpha") {
        Err(SaveError::NotFound {
            slot,
            generation: None,
        }) => assert_eq!(slot, "alpha"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    match library.load("missing") {
        Err(SaveError::NotFound {
            slot,
            generation: None,
        }) => assert_eq!(slot, "missing"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    match library.load_generation("missing", 1) {
        Err(SaveError::NotFound {
            slot,
            generation: Some(1),
        }) => assert_eq!(slot, "missing"),
        other => panic!("expected NotFound(Some(1)), got {other:?}"),
    }
    match library.load_generation("junk", 0) {
        Err(SaveError::NotFound {
            generation: Some(0),
            ..
        }) => {}
        other => panic!("expected NotFound(Some(0)), got {other:?}"),
    }
    match library.load_generation("junk", 1) {
        Err(SaveError::NotFound {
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
    let dir = TempDir::new("generation-zero");
    let library = SaveLibrary::new(dir.path(), 3).unwrap();
    let checkpoint = small_checkpoint();
    let slot = dir.join("zero");
    fs::create_dir(&slot).unwrap();
    fs::write(
        slot.join("0000000000000000.sav"),
        container_for("zero", 0, "zero", &checkpoint),
    )
    .unwrap();

    match library.load_generation("zero", 0) {
        Err(SaveError::NotFound {
            generation: Some(0),
            ..
        }) => {}
        other => panic!("expected NotFound(Some(0)), got {other:?}"),
    }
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
    let receipt = library.save("zero", &checkpoint, "real").unwrap();
    assert_eq!(receipt.generation, 1);
    let loaded = library.load("zero").unwrap();
    assert_eq!(loaded.generation, 1);
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());
    assert_eq!(
        fs::read(slot.join("0000000000000000.sav")).unwrap(),
        container_for("zero", 0, "zero", &checkpoint)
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
fn copies_and_renames_are_rejected_because_location_metadata_must_match() {
    let dir = TempDir::new("location");
    let library = SaveLibrary::new(dir.path(), 4).unwrap();
    let checkpoint_a = sample_checkpoint();
    let checkpoint_b = small_checkpoint();
    let receipt_a = library.save("alpha", &checkpoint_a, "alpha save").unwrap();
    library.save("beta", &checkpoint_b, "beta save").unwrap();
    let alpha_bytes = fs::read(&receipt_a.path).unwrap();

    // Copy alpha's file into beta as a new generation: the embedded slot says
    // alpha, so beta ignores it and keeps its own newest valid save.
    fs::write(dir.join("beta").join("0000000000000002.sav"), &alpha_bytes).unwrap();
    let loaded = library.load("beta").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "beta save");
    assert!(loaded.recovered_from_corrupt);
    assert_eq!(loaded.ignored_corrupt_generations, vec![2]);
    match library.load_generation("beta", 2) {
        Err(SaveError::Corrupt {
            generation: 2,
            reason,
        }) => {
            assert!(reason.contains("slot"), "{reason}");
        }
        other => panic!("expected Corrupt(2), got {other:?}"),
    }

    // Same file dropped into a fresh slot is rejected as well.
    let gamma = dir.join("gamma");
    fs::create_dir(&gamma).unwrap();
    fs::write(gamma.join("0000000000000001.sav"), &alpha_bytes).unwrap();
    match library.load("gamma") {
        Err(SaveError::NotFound { slot, .. }) => assert_eq!(slot, "gamma"),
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
    fs::write(dir.join("alpha").join("0000000000000005.sav"), &alpha_bytes).unwrap();
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "alpha save");
    assert!(loaded.recovered_from_corrupt);
    assert_eq!(loaded.ignored_corrupt_generations, vec![5]);
    match library.load_generation("alpha", 5) {
        Err(SaveError::Corrupt {
            generation: 5,
            reason,
        }) => {
            assert!(reason.contains("generation"), "{reason}");
        }
        other => panic!("expected Corrupt(5), got {other:?}"),
    }

    // Renaming generation 1 to generation 2 without rewriting the body is
    // rejected: the file name no longer matches the embedded generation.
    let delta = dir.join("delta");
    fs::create_dir(&delta).unwrap();
    fs::write(delta.join("0000000000000002.sav"), &alpha_bytes).unwrap();
    assert!(matches!(
        library.load_generation("delta", 2),
        Err(SaveError::Corrupt { generation: 2, .. })
    ));
    assert!(matches!(
        library.load("delta"),
        Err(SaveError::NotFound { .. })
    ));
}

#[test]
fn every_truncation_and_single_byte_change_is_rejected_without_panicking() {
    let dir = TempDir::new("fuzz");
    let library = SaveLibrary::new(dir.path(), 2).unwrap();
    let checkpoint = sample_checkpoint();
    let receipt = library.save("fuzz", &checkpoint, "fuzz target").unwrap();
    let path = receipt.path.clone();
    let bytes = fs::read(&path).unwrap();
    assert!(library.load_generation("fuzz", 1).is_ok());

    // Every proper prefix is truncated, including an empty file.
    for cut in 0..bytes.len() {
        fs::write(&path, &bytes[..cut]).unwrap();
        match library.load_generation("fuzz", 1) {
            Err(SaveError::Corrupt {
                generation: 1,
                reason,
            }) => {
                assert!(!reason.is_empty(), "cut {cut}");
            }
            other => panic!(
                "truncation at {cut}/{} bytes was not rejected as corrupt: {other:?}",
                bytes.len()
            ),
        }
    }

    // Every single-byte change in the header and metadata area, and a sampling
    // of changes through the payload, must be rejected. (The body digest covers
    // every byte after the digest line, so a one-bit change can never parse.)
    let header_end = bytes.len().min(260);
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
                Err(SaveError::Corrupt { generation: 1, .. })
            ),
            "single-byte change at offset {index} was accepted"
        );
    }

    // The intact file still loads after all that.
    fs::write(&path, &bytes).unwrap();
    let loaded = library.load("fuzz").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.checkpoint.to_text(), checkpoint.to_text());
}

#[test]
fn huge_corrupt_lines_produce_bounded_reasons_and_declared_lengths_never_allocate() {
    let dir = TempDir::new("bounded");
    let library = SaveLibrary::new(dir.path(), 2).unwrap();
    let checkpoint = small_checkpoint();
    library.save("big", &checkpoint, "base").unwrap();
    let slot = dir.join("big");

    // A 1 MiB magic line.
    let mut huge_magic = vec![b'y'; 1_000_000];
    huge_magic.extend_from_slice(b"\nrest\n");
    fs::write(slot.join("0000000000000002.sav"), &huge_magic).unwrap();
    let reason = match library.load_generation("big", 2) {
        Err(SaveError::Corrupt {
            generation: 2,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(2), got {other:?}"),
    };
    assert!(reason.len() < 512, "reason was {} bytes", reason.len());

    // A 1 MiB slot line with a valid digest: the slot check rejects it before
    // any payload work, and the message stays short.
    let huge_slot = format!("slot {}\ngeneration 3\n", "x".repeat(1_000_000));
    fs::write(
        slot.join("0000000000000003.sav"),
        wrap_body(huge_slot.as_bytes()),
    )
    .unwrap();
    let reason = match library.load_generation("big", 3) {
        Err(SaveError::Corrupt {
            generation: 3,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(3), got {other:?}"),
    };
    assert!(reason.len() < 512, "reason was {} bytes", reason.len());

    // A header that declares an enormous payload and carries none: rejected
    // from the declared number alone.
    let tiny_body = raw_body(
        "big",
        4,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        "running",
        "18446744073709551615",
        b"",
    );
    fs::write(slot.join("0000000000000004.sav"), wrap_body(&tiny_body)).unwrap();
    let reason = match library.load_generation("big", 4) {
        Err(SaveError::Corrupt {
            generation: 4,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(4), got {other:?}"),
    };
    assert!(reason.contains("payload_len"), "{reason}");

    // An actual 64-bit payload length that is below the limit but far beyond
    // the bytes present is refused by the remaining-bytes check.
    let overstated_body = raw_body(
        "big",
        5,
        "2",
        b"hi",
        "0",
        "0",
        "0",
        "running",
        &trit_save::MAX_SAVE_BYTES.to_string(),
        b"",
    );
    fs::write(
        slot.join("0000000000000005.sav"),
        wrap_body(&overstated_body),
    )
    .unwrap();
    let reason = match library.load_generation("big", 5) {
        Err(SaveError::Corrupt {
            generation: 5,
            reason,
        }) => reason,
        other => panic!("expected Corrupt(5), got {other:?}"),
    };
    assert!(reason.contains("truncated"), "{reason}");

    let loaded = library.load("big").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "base");
    assert_eq!(loaded.ignored_corrupt_generations, vec![5, 4, 3, 2]);
    assert!(loaded.recovered_from_corrupt);
}

#[test]
fn oversize_file_is_rejected_from_its_length_without_being_read() {
    let dir = TempDir::new("oversize");
    let library = SaveLibrary::new(dir.path(), 2).unwrap();
    let checkpoint = small_checkpoint();
    library.save("alpha", &checkpoint, "good").unwrap();
    let gen2 = dir.join("alpha").join("0000000000000002.sav");
    {
        let file = fs::File::create(&gen2).unwrap();
        // Sparse/zero length only: the loader must refuse this from metadata
        // before reading a single byte of it.
        file.set_len(trit_save::MAX_SAVE_BYTES as u64 + 1).unwrap();
    }
    let loaded = library.load("alpha").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.label, "good");
    assert!(loaded.recovered_from_corrupt);
    assert_eq!(loaded.ignored_corrupt_generations, vec![2]);
    match library.load_generation("alpha", 2) {
        Err(SaveError::Corrupt {
            generation: 2,
            reason,
        }) => {
            assert!(reason.contains("limit"), "{reason}");
        }
        other => panic!("expected Corrupt(2), got {other:?}"),
    }
    let summary = &library.list().unwrap()[0];
    assert_eq!(summary.newest_generation, Some(2));
    assert_eq!(summary.valid_generations, 1);
    assert_eq!(summary.corrupt_files, 1);
    assert!(summary.has_corrupt_newer);
    fs::remove_file(&gen2).unwrap();
}

#[test]
fn a_valid_save_carries_metadata_that_matches_the_restored_checkpoint() {
    // Guards the metadata/payload cross-check from the other side: what a real
    // save writes is exactly what the checkpoint getters report.
    let dir = TempDir::new("meta-match");
    let library = SaveLibrary::new(dir.path(), 2).unwrap();
    let checkpoint = sample_checkpoint();
    let receipt = library.save("meta", &checkpoint, "meta").unwrap();
    let loaded = library.load("meta").unwrap();
    assert_eq!(loaded.meta.tick, checkpoint.next_tick());
    assert_eq!(loaded.meta.next_frame, checkpoint.next_frame());
    assert_eq!(loaded.meta.scenes, checkpoint.scene_count());
    assert_eq!(loaded.meta.state, GameState::Running);
    assert_eq!(loaded.meta.generation, receipt.generation);
    assert_eq!(loaded.meta.bytes, receipt.bytes);
    let file_len = fs::metadata(dir.join("meta").join("0000000000000001.sav"))
        .unwrap()
        .len();
    assert_eq!(file_len, receipt.bytes);
    assert_eq!(file_len, loaded.meta.bytes);
}
