//! Saving, loading and restoring real runtimes through the save library.

mod common;

use std::fs;

use common::*;
use trit_kernel::prelude::*;
use trit_runtime::{CheckpointError, GameState, Runtime};
use trit_save::{SaveError, SaveLibrary};

#[test]
fn save_load_and_load_into_restore_a_real_runtime_in_another_loop() {
    let dir = TempDir::new("roundtrip");
    let root = dir.join("nested").join("saves");
    let library = SaveLibrary::new(&root, 4).unwrap();
    assert!(!root.exists(), "new must not create the root");
    assert_eq!(library.root(), root.as_path());
    assert_eq!(library.max_generations(), 4);

    // A real world, a second attached scene, camera movement and pointer
    // rotation all feed the checkpoint.
    let mut source = runtime_with(false).with_world(sample_world());
    source.attach_scene(sample_world());
    advance(&mut source, 4, true);
    assert_eq!(source.tick_count(), 4);
    assert_eq!(source.scene_count(), 2);
    assert_eq!(source.rendered_frames(), 4);
    assert!(!source.scenes().to_scenes_text().is_empty());
    let checkpoint = source.checkpoint();
    let text = checkpoint.to_text();

    let receipt = library
        .save("slot-one", &checkpoint, "  My Save ✨  ")
        .unwrap();
    assert_eq!(receipt.slot, "slot-one");
    assert_eq!(receipt.generation, 1);
    assert_eq!(
        receipt.path,
        root.join("slot-one").join("0000000000000001.sav")
    );
    assert!(receipt.pruned.is_empty());
    assert!(!receipt.prune_deferred);
    assert_eq!(receipt.bytes, fs::metadata(&receipt.path).unwrap().len());
    assert!(receipt.path.is_file());

    let loaded = library.load("slot-one").unwrap();
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.meta.generation, 1);
    assert_eq!(loaded.checkpoint.to_text(), text);
    assert!(!loaded.recovered_from_corrupt);
    assert!(loaded.ignored_corrupt_generations.is_empty());
    assert_eq!(loaded.meta.label, "My Save ✨", "label is stored trimmed");
    assert_eq!(loaded.meta.tick, checkpoint.next_tick());
    assert_eq!(loaded.meta.next_frame, checkpoint.next_frame());
    assert_eq!(loaded.meta.state, checkpoint.state());
    assert_eq!(loaded.meta.scenes, checkpoint.scene_count());
    assert_eq!(loaded.meta.scenes, 2);
    assert_eq!(loaded.meta.tick, 4);
    assert_eq!(loaded.meta.bytes, receipt.bytes);
    assert_eq!(source.tick_count(), 4, "the source runtime is not consumed");

    // A second library over the same root and a different runtime with the
    // same frame graph restore the same session atomically.
    let reopened = SaveLibrary::new(&root, 4).unwrap();
    let mut destination = runtime_with(false).with_world(sample_world());
    advance(&mut destination, 1, false);
    let restored = reopened.load_into("slot-one", &mut destination).unwrap();
    assert_eq!(restored.meta, loaded.meta);
    assert_eq!(restored.generation, 1);
    assert_eq!(restored.checkpoint.to_text(), text);
    assert_eq!(destination.checkpoint().to_text(), text);
    assert_eq!(destination.camera(), source.camera());
    assert_eq!(destination.tick_count(), source.tick_count());
    assert_eq!(destination.scene_count(), source.scene_count());
    assert_eq!(destination.scene_ids(), source.scene_ids());
    assert_eq!(destination.state(), source.state());
    assert_eq!(destination.drive().snapshot(), source.drive().snapshot());
    assert_eq!(
        destination.scenes().to_scenes_text(),
        source.scenes().to_scenes_text()
    );

    // Both loops keep producing the same state after the restore. The pointer
    // sample is newer than the one the source loop already consumed (1_000 ns)
    // and small enough for the frame clock's skew clamp on both loops.
    advance_with(&mut source, 3, true, 5_000);
    advance_with(&mut destination, 3, true, 5_000);
    assert_eq!(destination.tick_count(), 7);
    assert_eq!(
        destination.checkpoint().to_text(),
        source.checkpoint().to_text()
    );
    assert_eq!(
        destination.scenes().to_scenes_text(),
        source.scenes().to_scenes_text()
    );
}

#[test]
fn load_into_missing_frame_and_shutdown_leave_the_runtime_untouched() {
    let dir = TempDir::new("restore-fail");
    let library = SaveLibrary::new(dir.path(), 2).unwrap();

    // The source camera sits on `Terra.Outpost`, a frame the destination graph
    // does not have (frame ids 1..=4 without it, 5 for the outpost).
    let (graph, place) = scene(true);
    let outpost = place.outpost.expect("extra frame exists");
    let camera = WorldPos::new(outpost, Vec3Mm::new(10_000, 0, 0));
    let mut source = Runtime::new(graph, camera, 0.2, 89.0)
        .with_fixed_step_ns(STEP)
        .with_world(sample_world());
    advance(&mut source, 2, true);
    let checkpoint = source.checkpoint();
    library.save("outpost", &checkpoint, "far away").unwrap();

    // The file itself is valid: only the restore can discover the frame gap.
    let loaded = library.load("outpost").unwrap();
    assert_eq!(loaded.checkpoint.to_text(), checkpoint.to_text());

    let mut destination = runtime_with(false).with_world(sample_world());
    advance(&mut destination, 2, false);
    destination.schedule_timer(5, None).unwrap();
    let ticks_before = destination.tick_count();
    let before = format!("{destination:?}");
    let error = library.load_into("outpost", &mut destination).unwrap_err();
    match error {
        SaveError::Restore(CheckpointError::MissingFrame(frame)) => assert_eq!(frame, outpost),
        other => panic!("expected Restore(MissingFrame), got {other:?}"),
    }
    assert_eq!(
        format!("{destination:?}"),
        before,
        "a failed restore must not modify any runtime field"
    );

    // A slot holding only corrupt files fails before the runtime is touched.
    let corrupt_slot = dir.join("broken");
    fs::create_dir(&corrupt_slot).unwrap();
    fs::write(corrupt_slot.join("0000000000000001.sav"), b"junk").unwrap();
    let before = format!("{destination:?}");
    match library.load_into("broken", &mut destination) {
        Err(SaveError::NotFound { slot, .. }) => assert_eq!(slot, "broken"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert_eq!(format!("{destination:?}"), before);

    // The failed destination keeps working with its own state.
    advance(&mut destination, 1, false);
    assert_eq!(destination.tick_count(), ticks_before + 1);
    assert_eq!(destination.state(), GameState::Running);

    // A terminal runtime refuses even a checkpoint its graph could restore,
    // and is left untouched.
    let mut terminal = runtime_with(false);
    terminal.set_state(GameState::Shutdown).unwrap();
    let before = format!("{terminal:?}");
    let plain = runtime_with(false).checkpoint();
    library.save("plain", &plain, "plain").unwrap();
    match library.load_into("plain", &mut terminal).unwrap_err() {
        SaveError::Restore(CheckpointError::Shutdown) => {}
        other => panic!("expected Restore(Shutdown), got {other:?}"),
    }
    assert_eq!(format!("{terminal:?}"), before);
    // Loading the same slot with a live runtime succeeds.
    let mut live = runtime_with(false);
    library.load_into("plain", &mut live).unwrap();
    assert_eq!(live.state(), GameState::Running);
}

#[test]
fn game_state_round_trips_through_metadata_and_load_into() {
    let dir = TempDir::new("states");
    let library = SaveLibrary::new(dir.path(), 4).unwrap();
    for (slot, state) in [
        ("running", GameState::Running),
        ("headless", GameState::Headless),
        ("paused", GameState::Paused),
        ("shutdown", GameState::Shutdown),
    ] {
        let mut source = runtime_with(false).with_world(sample_world());
        advance(&mut source, 2, false);
        if state != GameState::Running {
            source.set_state(state).unwrap();
        }
        let checkpoint = source.checkpoint();
        assert_eq!(checkpoint.state(), state);
        let receipt = library.save(slot, &checkpoint, slot).unwrap();
        let loaded = library.load(slot).unwrap();
        assert_eq!(loaded.generation, receipt.generation);
        assert_eq!(loaded.meta.state, state);
        assert_eq!(loaded.checkpoint.to_text(), checkpoint.to_text());

        let mut destination = runtime_with(false);
        let restored = library.load_into(slot, &mut destination).unwrap();
        assert_eq!(restored.meta.state, state);
        assert_eq!(destination.state(), state);
        assert_eq!(destination.checkpoint().to_text(), checkpoint.to_text());
    }
}

#[test]
fn labels_are_trimmed_unicode_and_bounded_at_the_limits() {
    let dir = TempDir::new("labels");
    let library = SaveLibrary::new(dir.path(), 2).unwrap();
    let checkpoint = small_checkpoint();

    let boundary_slot = "s".repeat(48);
    let boundary_label = "é".repeat(64); // 128 bytes after trimming
    assert_eq!(boundary_label.len(), 128);
    let receipt = library
        .save(&boundary_slot, &checkpoint, &boundary_label)
        .unwrap();
    assert_eq!(receipt.generation, 1);
    let loaded = library.load(&boundary_slot).unwrap();
    assert_eq!(loaded.meta.label, boundary_label);
    assert_eq!(loaded.generation, 1);

    let padded = format!(" \t\n\u{3000}{boundary_label}  \n");
    let receipt = library.save(&boundary_slot, &checkpoint, &padded).unwrap();
    assert_eq!(receipt.generation, 2);
    let loaded = library.load(&boundary_slot).unwrap();
    assert_eq!(loaded.meta.label, boundary_label, "stored label is trimmed");
    assert_eq!(loaded.generation, 2);

    let plain = "  Chapter 1: 出航 — save_01  ";
    let receipt = library.save("mixed-case_ok", &checkpoint, plain).unwrap();
    let loaded = library.load("mixed-case_ok").unwrap();
    assert_eq!(loaded.generation, receipt.generation);
    assert_eq!(loaded.meta.label, "Chapter 1: 出航 — save_01");
    assert_eq!(loaded.meta.bytes, receipt.bytes);
    assert_eq!(loaded.meta.tick, checkpoint.next_tick());
    assert_eq!(loaded.meta.next_frame, checkpoint.next_frame());
    assert_eq!(loaded.meta.scenes, 0);
}

#[test]
fn save_load_and_load_into_keep_world_force_fields() {
    use trit_world::{FieldKind, FieldSpec};

    let dir = TempDir::new("fields");
    let library = SaveLibrary::new(dir.path(), 2).unwrap();
    let wind = FieldSpec::new(FieldKind::WindDrag {
        velocity_mm_s: [400, 0, -100],
        drag_micro_s: 500_000,
    });
    let gravity = FieldSpec::new(FieldKind::PointGravity {
        center_mm: [0, -1_000, 0],
        gm_mm3_s2: 1_000_000_000_000,
        softening_mm: 500,
        max_accel_mm_s2: 2_000,
    });
    let mut world = sample_world();
    assert_eq!(world.add_field(1, wind), 1);
    assert_eq!(world.add_field(1, gravity), 2);
    let fields = world.fields().to_vec();
    let mut source = runtime_with(false).with_world(world);
    advance(&mut source, 2, false);
    let checkpoint = source.checkpoint();
    assert!(
        checkpoint
            .to_text()
            .contains("field 1 1 1 wind 400 0 -100 500000"),
        "{}",
        checkpoint.to_text()
    );
    assert!(
        checkpoint
            .to_text()
            .contains("field 2 1 1 gravity 0 -1000 0 1000000000000 500 2000"),
        "{}",
        checkpoint.to_text()
    );

    let receipt = library.save("fields", &checkpoint, "fields").unwrap();
    let loaded = library.load("fields").unwrap();
    assert_eq!(loaded.checkpoint.to_text(), checkpoint.to_text());
    assert_eq!(loaded.meta.bytes, receipt.bytes);

    let mut destination = runtime_with(false);
    library.load_into("fields", &mut destination).unwrap();
    let restored_world = destination.world().expect("active world restored");
    assert_eq!(restored_world.fields(), fields.as_slice());
    assert_eq!(destination.checkpoint().to_text(), checkpoint.to_text());

    // Both runtimes keep moving the body under the same fields after the restore.
    advance(&mut source, 2, false);
    advance(&mut destination, 2, false);
    assert_eq!(
        destination.scenes().to_scenes_text(),
        source.scenes().to_scenes_text()
    );
    assert_eq!(
        destination.world().expect("world").to_scene_text(),
        source.world().expect("world").to_scene_text()
    );
}
