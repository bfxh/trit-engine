#![no_main]

use libfuzzer_sys::fuzz_target;
use trit_qa::migration::{migrate_binary, migrate_text};
use trit_replay::{SceneNetReplay, SceneRuntimeReplay};
use trit_scene_runtime::SceneRuntimeCheckpoint;

fuzz_target!(|data: &[u8]| {
    if data.len() > 1024 * 1024 {
        return;
    }

    // Runtime replay binary container.
    if let Ok(replay) = SceneRuntimeReplay::from_bytes(data) {
        let bytes = replay.to_bytes().expect("decoded runtime replay must encode");
        let again = SceneRuntimeReplay::from_bytes(&bytes).expect("canonical replay decodes");
        assert_eq!(again, replay);
    }

    // Network input replay binary container.
    if let Ok(replay) = SceneNetReplay::from_bytes(data) {
        let bytes = replay.to_bytes().expect("decoded net replay must encode");
        let again = SceneNetReplay::from_bytes(&bytes).expect("canonical net replay decodes");
        assert_eq!(again.frames(), replay.frames());
        assert_eq!(again.fixed_dt_ns(), replay.fixed_dt_ns());
    }

    // Runtime checkpoint text (v1 and v2).
    if let Ok(text) = std::str::from_utf8(data) {
        if let Ok(checkpoint) = SceneRuntimeCheckpoint::from_text(text) {
            let canonical = checkpoint.to_text();
            let again = SceneRuntimeCheckpoint::from_text(&canonical)
                .expect("canonical checkpoint text must reparse");
            assert_eq!(again, checkpoint);
            assert_eq!(again.to_text(), canonical);
        }
        // Migration entry points never panic on any input.
        if let Ok(migrated) = migrate_text(text) {
            assert_eq!(migrated.text.as_bytes().len(), migrated.text.len());
            let second = migrate_text(&migrated.text).expect("migrated text must re-migrate");
            assert!(!second.migrated, "migration must be idempotent");
            assert_eq!(second.text, migrated.text);
        }
    }

    // Runtime save containers / binary replay through the migration entry point.
    if let Ok(migrated) = migrate_binary(data) {
        let second = migrate_binary(&migrated.bytes).expect("migrated bytes must re-migrate");
        assert!(!second.migrated, "binary migration must be idempotent");
        assert_eq!(second.bytes, migrated.bytes);
    }
});
