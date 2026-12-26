//! `tests` for `scene_runtime_library.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;

#[test]
fn runtime_generation_file_names_round_trip_and_malformed_names_are_ignored() {
    for generation in [0, 1, 42, 123_456_789, MAX_GENERATION] {
        let name = runtime_generation_file_name(generation);
        assert_eq!(name.len(), 28);
        assert_eq!(parse_runtime_generation_file_name(&name), Some(generation));
    }
    assert_eq!(
        runtime_generation_file_name(7),
        "0000000000000007.runtime.sav"
    );
    for bad in [
        "1.runtime.sav",
        "000000000000001.runtime.sav",
        "00000000000000001.runtime.sav",
        "000000000000000A.runtime.sav",
        "0000000000000001.RUNTIME.SAV",
        "0000000000000001.runtime.sav.tmp",
        "0000000000000001.sav",
        "0000000000000001.scene.sav",
        "0000000000000001.runtime",
        "notes.txt",
        "",
        ".runtime.sav",
    ] {
        assert_eq!(parse_runtime_generation_file_name(bad), None, "{bad:?}");
    }
}

#[test]
fn body_digest_is_stable_and_runtime_magic_is_distinct() {
    assert_eq!(crate::body_digest(b""), "cbf29ce484222325");
    assert_eq!(crate::SCENE_RUNTIME_MAGIC, "TRITRUNTIMESAVE 1");
    assert_eq!(crate::SCENE_RUNTIME_MAGIC_V2, "TRITRUNTIMESAVE 2");
    assert_ne!(crate::SCENE_RUNTIME_MAGIC, crate::MAGIC);
    assert_ne!(crate::SCENE_RUNTIME_MAGIC, crate::SCENE_MAGIC);
    assert_ne!(crate::SCENE_RUNTIME_MAGIC_V2, crate::MAGIC);
    assert_ne!(crate::SCENE_RUNTIME_MAGIC_V2, crate::SCENE_MAGIC);
    assert_ne!(crate::SCENE_RUNTIME_MAGIC, crate::SCENE_RUNTIME_MAGIC_V2);
}
