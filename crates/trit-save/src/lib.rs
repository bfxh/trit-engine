#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! **L3 · persistence** — a user-level library of multi-generation save slots on
//! top of [`RuntimeCheckpoint`].
//!
//! [`RuntimeCheckpoint`] already knows how to write and read one session file.
//! This crate adds what a game needs around it, without physics, rendering or
//! any device: named save slots, user-facing labels and metadata, a checksummed
//! self-describing file format, several rotated generations per slot, and
//! automatic fallback to the previous generation when the newest file is
//! damaged. It is `std`-only, spawns no threads and owns no UI.
//!
//! # Directory layout
//!
//! ```text
//! <root>/<slot>/<16-digit generation>.sav      e.g. <root>/slot-a/0000000000000001.sav
//! ```
//!
//! A slot name is 1..=48 bytes of ASCII `[a-z0-9_-]`; `.`, `..`, slashes, upper
//! case and anything else are rejected with [`SaveError::InvalidSlot`] before
//! any path is built, so a slot can never leave the root. The root may not
//! exist when the library is created; it is created lazily by the first
//! [`SaveLibrary::save`].
//!
//! Generation files are immutable. `save` never uses a replacing rename: it
//! creates the next generation with `create_new`, writes it, flushes it and
//! calls `sync_all`. A crash that leaves a half-written newest generation
//! cannot damage an older one; `load` walks generations from the highest number
//! down and returns the newest one that validates, reporting the damaged ones
//! it skipped.
//!
//! # File format (`TRITSAVE 1`)
//!
//! ```text
//! TRITSAVE 1\n
//! <16 lowercase hex digits: FNV-1a 64 of the body>\n
//! slot <slot>\n
//! generation <decimal generation>\n
//! label_len <byte length of the label>\n
//! label <label bytes>\n
//! tick <checkpoint.next_tick()>\n
//! next_frame <checkpoint.next_frame()>\n
//! scenes <checkpoint.scene_count()>\n
//! state <boot|running|paused|headless|shutdown>\n
//! payload_len <byte length of the payload>\n
//! payload\n
//! <payload bytes: RuntimeCheckpoint::to_text()>
//! ```
//!
//! The digest on line 2 covers the body, meaning everything after the digest
//! line, including the payload. It is a plain FNV-1a 64 checksum rendered as
//! 16 lowercase hex digits ([`body_digest`]): it detects torn writes,
//! truncation and bit rot, and is explicitly **not** cryptographic — it is not
//! a MAC or signature and anyone who can write the file can recompute it.
//!
//! Parsing is strict and bounded. Before anything is allocated the file size
//! and every declared length are checked against [`MAX_SAVE_BYTES`] (64 MiB),
//! and before any field is read the declared length is checked against the
//! bytes that actually remain. The magic line, digest syntax and value, field
//! grammar, label rules, UTF-8, trailing bytes and the exact payload length are
//! all verified. The `slot` and `generation` written in the file must match the
//! directory and file name the file was found under, so copying a slot file to
//! another slot or renaming its generation is rejected. Finally the payload is
//! re-parsed with [`RuntimeCheckpoint::from_text`] and its `next_tick`,
//! `next_frame`, `scene_count` and `state` must equal the stored metadata.
//! Any violation is a corrupt generation, never a panic.
//!
//! # Generations, rotation and pruning
//!
//! `save` assigns `generation = max(existing numeric .sav names) + 1`. Every
//! 16-digit numeric name counts, including files with corrupt contents or a
//! directory occupying a generation name; malformed names are ignored for
//! numbering and never overwritten. If a concurrent save takes the number
//! first, the next number is tried. While a numeric file is present its number
//! is never reused: deleting or pruning a lower generation leaves a permanent
//! gap rather than a number to refill. (Numbering is derived from the
//! directory, so removing the highest file by hand would make its number
//! available again.)
//!
//! After the new generation is safely on disk, `save` keeps the highest
//! `max_generations` numeric generation files and deletes the rest, never
//! deleting the file it just wrote and never touching names outside the exact
//! `16 digits + .sav` grammar. Prune failures do not fail the save: the
//! [`SaveReceipt`] reports what was removed in `pruned` and sets
//! `prune_deferred = true` when something should have been removed but could
//! not be; the next save tries again.
//!
//! # Concurrency
//!
//! [`SaveLibrary`] methods take `&self` and the library holds no locks and no
//! mutable state. Concurrent saves to different slots are independent;
//! concurrent saves to the same slot get different generation numbers via
//! `create_new` and never overwrite each other. Rotation always spares the
//! generation its own call just wrote, but it is computed from the directory
//! as it is at that moment: with concurrent writers a slot can briefly hold
//! more than `max_generations` files, and with `max_generations == 1` one
//! writer's rotation may remove another writer's newly written generation.
//! Callers that save the same slot concurrently should keep `max_generations`
//! at least as large as the number of concurrent writers, or serialize saves.
//!
//! # Limits and non-goals
//!
//! - No encryption, no authentication: the digest only detects accidental
//!   damage. Use an external signature if saves must resist tampering.
//! - Symbolic links and other writers modifying the library concurrently are
//!   not defended against; `delete_slot` removes only real directories.
//! - File contents are synced with `sync_all`; the directory entry itself is
//!   not fsynced.
//! - Not here: cloud sync, compression, background threads, UI, physical
//!   simulation, rendering or audio devices.

//! # Generic scene saves (`TRITSCENESAVE 1`)
//!
//! On top of the legacy [`RuntimeCheckpoint`] library above, the crate provides
//! [`SceneSaveLibrary`] for generic [`trit_scene::Scene`] data. It keeps the
//! same slot and label grammar, rotation, pruning and corruption-fallback rules
//! but stores files under a disjoint layout and container:
//!
//! ```text
//! <root>/<slot>/<16-digit generation>.scene.sav
//! ```
//!
//! The magic line is `TRITSCENESAVE 1`, the payload is canonical
//! [`Scene::to_text`](trit_scene::Scene::to_text) output bounded by
//! [`trit_scene::MAX_TEXT_BYTES`], and the header records `entities`, `roots`,
//! `components`, `payload_len` and a 32-hex-digit FNV-1a 128 `payload_digest`
//! in addition to the FNV-1a 64 body checksum. Legacy `.sav` files and
//! `.scene.sav` files are mutually invisible for numbering, listing and
//! rotation, so both libraries can share a root (and even a slot directory).
//! The legacy types, format and behavior are unchanged.

mod error;
mod format;
mod library;
mod scene_format;
mod scene_library;
mod scene_runtime_format;
mod scene_runtime_library;
mod slot;

pub use error::SaveError;
pub use format::body_digest;
pub use library::{LoadedSave, SaveLibrary, SaveMeta, SaveReceipt, SlotSummary};
pub use scene_format::scene_payload_digest;
pub use scene_library::{
    LoadedSceneSave, SceneLoadReceipt, SceneSaveError, SceneSaveLibrary, SceneSaveMeta,
    SceneSaveReceipt, SceneSlotSummary,
};
pub use scene_runtime_library::{
    migrate_runtime_save_container, LoadedSceneRuntimeSave, MigratedRuntimeSave,
    SceneRuntimeLoadReceipt, SceneRuntimeSaveError, SceneRuntimeSaveLibrary, SceneRuntimeSaveMeta,
    SceneRuntimeSaveReceipt, SceneRuntimeSlotSummary,
};

/// Magic line that opens every save file, including its format version.
pub const MAGIC: &str = "TRITSAVE 1";

/// Number of hex digits in the body digest line.
pub const DIGEST_HEX_LEN: usize = 16;

/// Magic line that opens every generic scene save file, including its format
/// version.
pub const SCENE_MAGIC: &str = "TRITSCENESAVE 1";

/// Number of hex digits in the body digest line of a generic scene save file.
pub const SCENE_DIGEST_HEX_LEN: usize = 16;

/// Number of hex digits in the payload digest of a generic scene save file.
pub const SCENE_PAYLOAD_DIGEST_HEX_LEN: usize = 32;

/// Magic line that opens every version 1 runtime checkpoint save file,
/// including its format version.
///
/// Version 1 containers remain readable; new saves are written as
/// [`SCENE_RUNTIME_MAGIC_V2`] containers.
pub const SCENE_RUNTIME_MAGIC: &str = "TRITRUNTIMESAVE 1";

/// Magic line that opens every version 2 runtime checkpoint save file,
/// including its format version.
///
/// Version 2 containers add a `checkpoint_version <1|2>` body field naming the
/// version of the embedded checkpoint payload (which may be version 1 text for
/// a stateless runtime or version 2 text when system states are present).
pub const SCENE_RUNTIME_MAGIC_V2: &str = "TRITRUNTIMESAVE 2";

/// Number of hex digits in the body digest line of a runtime save file.
pub const SCENE_RUNTIME_DIGEST_HEX_LEN: usize = 16;

/// Number of hex digits in the payload digest of a runtime save file.
pub const SCENE_RUNTIME_PAYLOAD_DIGEST_HEX_LEN: usize = 32;

/// Maximum size in bytes of one save file (64 MiB).
///
/// Enforced when saving ([`SaveError::TooLarge`]) and when reading: a larger
/// file is rejected from its metadata alone, without being read into memory.
pub const MAX_SAVE_BYTES: usize = 64 * 1024 * 1024;

/// Maximum slot-name length in bytes.
pub const MAX_SLOT_LEN: usize = 48;

/// Maximum label length in bytes, measured after trimming surrounding
/// whitespace.
pub const MAX_LABEL_BYTES: usize = 128;

/// Largest accepted `max_generations` value for [`SaveLibrary::new`].
pub const MAX_GENERATIONS: usize = 32;

/// Largest generation number representable in the 16-digit file name
/// (`9999999999999999.sav`).
pub const MAX_GENERATION: u64 = 9_999_999_999_999_999;
