//! The runtime scene save library: multi-generation slots of
//! [`SceneRuntimeCheckpoint`] data.
//!
//! # Layout
//!
//! ```text
//! <root>/<slot>/<16-digit generation>.runtime.sav     one immutable runtime save
//! ```
//!
//! Slot names follow the same closed grammar as the legacy and scene
//! libraries: 1..=48 bytes of ASCII `[a-z0-9_-]`, validated before any path is
//! built. Labels are trimmed and must satisfy the same rule (non-empty, at most
//! 128 bytes after trimming, no control characters). Root handling matches
//! [`crate::SaveLibrary`] and [`crate::SceneSaveLibrary`]: the root may not
//! exist yet, `new` never touches the disk, and an existing non-directory root
//! is rejected.
//!
//! The `.runtime.sav` suffix is disjoint from the legacy `16 digits + .sav`
//! and generic scene `16 digits + .scene.sav` names, so all three libraries
//! can share one root and even one slot directory. Each library ignores the
//! other formats' files for numbering, listing and rotation;
//! [`SceneRuntimeSaveLibrary::delete_slot`] still removes the whole slot
//! directory, including any legacy or scene files inside it.
//!
//! # File format (`TRITRUNTIMESAVE 2`, version 1 also readable)
//!
//! New saves are written as version 2 containers:
//!
//! ```text
//! TRITRUNTIMESAVE 2\n
//! <16 lowercase hex digits: FNV-1a 64 of the body>\n
//! slot <slot>\n
//! generation <decimal generation>\n
//! label_len <byte length of the label>\n
//! label <label bytes>\n
//! tick <checkpoint.time().tick>\n
//! elapsed_ns <checkpoint.time().elapsed_ns>\n
//! entities <number of live entities in the checkpoint scene>\n
//! resources <number of named resources>\n
//! events <number of queued runtime events>\n
//! timers <number of named timers>\n
//! checkpoint_version <1|2: version of the payload checkpoint text>\n
//! payload_len <byte length of the payload>\n
//! payload_digest <32 lowercase hex digits: FNV-1a 128 of the payload>\n
//! payload\n
//! <payload_len bytes of canonical SceneRuntimeCheckpoint text>
//! ```
//!
//! The payload is the canonical text produced by
//! [`SceneRuntimeCheckpoint::try_to_text`] (bounded by
//! [`trit_scene_runtime::MAX_CHECKPOINT_BYTES`], 32 MiB) and is re-validated
//! with [`SceneRuntimeCheckpoint::from_text`] before saving. For a runtime
//! without system state the payload is the byte-identical version 1 checkpoint
//! text and `checkpoint_version` is `1`; when any registered system reports
//! state the payload is version 2 checkpoint text and `checkpoint_version` is
//! `2`. The declared `checkpoint_version` must always equal the payload's own
//! header version.
//!
//! Version 1 containers (`TRITRUNTIMESAVE 1`, the historical format) have the
//! same body without the `checkpoint_version` line and carry version 1
//! checkpoint payloads only. Every load path (`load`, `load_generation`,
//! `load_into`, `list`) accepts both container versions transparently; a
//! version 1 container yields a checkpoint with no system states, so
//! `load_into` restores the runtime data and leaves the target runtime's
//! current system state untouched (version 1 checkpoints never call
//! `load_state`). Any other container version (`TRITRUNTIMESAVE 0`,
//! `TRITRUNTIMESAVE 3`, ...) is rejected as corrupt. The digest on line 2
//! covers the body, meaning everything after the digest line, including the
//! payload; it is FNV-1a 64 rendered as 16 lowercase hex digits
//! ([`crate::body_digest`]). The `payload_digest` covers the canonical payload
//! bytes as 32 lowercase hex digits of FNV-1a 128
//! ([`crate::scene_payload_digest`]). Both detect torn writes, truncation and
//! bit rot and are explicitly **not** cryptographic: they are not MACs or
//! signatures and anyone who can write the file can recompute them.
//!
//! Parsing is strict and bounded. Before anything is allocated the file size
//! and every declared length are checked against [`crate::MAX_SAVE_BYTES`] (64
//! MiB), and before any field is read the declared length is checked against
//! the bytes that actually remain. The magic line and version, digest syntax
//! and value, field grammar (including `checkpoint_version` for version 2
//! containers), label rules, UTF-8, trailing bytes and the exact payload
//! length are all verified. The `slot` and `generation` written in the file
//! must match the directory and file name the file was found under, so copying
//! a slot file to another slot or renaming its generation is rejected. The
//! payload digest must match the payload bytes, and the payload is re-parsed
//! with [`SceneRuntimeCheckpoint::from_text`] and cross-checked against the
//! stored `tick`, `elapsed_ns`, `entities`, `resources`, `events` and `timers`
//! metadata and the payload checkpoint version. Any violation is a corrupt
//! generation, never a panic.
//!
//! # Generations, rotation and pruning
//!
//! `save` assigns `generation = max(existing numeric .runtime.sav names) + 1`.
//! Every 16-digit numeric `.runtime.sav` name counts, including files with
//! corrupt contents or a directory occupying a generation name; malformed
//! names and legacy or generic scene save names are ignored for numbering and
//! never overwritten. If a concurrent save takes the number first, the next
//! number is tried; if the 16-digit space is exhausted,
//! [`SceneRuntimeSaveError::GenerationExhausted`] is returned. While a numeric
//! file is present its number is never reused: deleting or pruning a lower
//! generation leaves a permanent gap rather than a number to refill.
//!
//! After the new generation is safely on disk, `save` keeps the highest
//! `max_generations` numeric `.runtime.sav` entries and deletes the rest,
//! never deleting the file it just wrote and never touching names outside the
//! exact `16 digits + .runtime.sav` grammar. Prune failures do not fail the
//! save: the [`SceneRuntimeSaveReceipt`] reports what was removed in `pruned`
//! and sets `prune_deferred = true` when something should have been removed
//! but could not be; the next save tries again.
//!
//! # Loading and corruption fallback
//!
//! [`SceneRuntimeSaveLibrary::load`] walks numeric runtime generation files
//! from the highest number down and returns the first one that validates.
//! Numeric entries above it that fail to read or validate are listed in
//! [`LoadedSceneRuntimeSave::ignored_corrupt_generations`] newest first and
//! set [`LoadedSceneRuntimeSave::recovered_from_corrupt`]. Corrupt entries
//! below the returned generation are not examined and not reported. A numeric
//! entry larger than [`crate::MAX_SAVE_BYTES`] is rejected from its metadata
//! alone and never read into memory; an unreadable entry is treated as
//! corrupt; an entry that disappears between listing and reading is skipped
//! without counting as corruption.
//!
//! `load` returns [`SceneRuntimeSaveError::NotFound`] with `generation: None`
//! when the slot directory is missing or holds no valid generation at all — a
//! slot whose files are all corrupt is an error, never a silent empty runtime.
//! [`SceneRuntimeSaveLibrary::load_generation`] instead reports a missing
//! generation as `NotFound { generation: Some(..) }` and a damaged file as
//! [`SceneRuntimeSaveError::Corrupt`] with the parser's reason. Neither method
//! deletes, repairs or rewrites files.
//!
//! [`SceneRuntimeSaveLibrary::load_into`] parses and validates a full
//! checkpoint before touching the target runtime, then restores it with
//! [`SceneRuntime::restore_checkpoint`]. Every failure (invalid slot, missing
//! slot, no valid generation, corrupt data, fixed-step mismatch, invalid
//! checkpoint, unknown system name, failing `load_state`) leaves the target
//! exactly as it was: `restore_checkpoint` validates completely and rolls back
//! system states before replacing any runtime field. A version 1 save (or any
//! checkpoint without system states) never calls `load_state` and keeps the
//! target's current system state; a version 2 save with system states restores
//! them into the target's registered systems in ascending name order.
//!
//! # Concurrency
//!
//! [`SceneRuntimeSaveLibrary`] methods take `&self` and the library holds no
//! locks and no mutable state. Concurrent saves to different slots are
//! independent; concurrent saves to the same slot get different generation
//! numbers via `create_new` and never overwrite each other. Rotation always
//! spares the generation its own call just wrote, but it is computed from the
//! directory as it is at that moment: with concurrent writers a slot can
//! briefly hold more than `max_generations` files, and with
//! `max_generations == 1` one writer's rotation may remove another writer's
//! newly written generation. Callers that save the same slot concurrently
//! should keep `max_generations` at least as large as the number of concurrent
//! writers, or serialize saves.
//!
//! # Limits and non-goals
//!
//! - No encryption, no authentication: the digests only detect accidental
//!   damage. Use an external signature if saves must resist tampering.
//! - Symbolic links and other writers modifying the library concurrently are
//!   not defended against; `delete_slot` removes only real directories.
//! - File contents are synced with `sync_all`; the directory entry itself is
//!   not fsynced.
//! - A checkpoint captures runtime-owned state and the private state reported
//!   by registered systems through `save_state`; the schedule itself (which
//!   systems exist and how they are ordered) is not part of a runtime save.
//! - This library does not change the legacy [`crate::SaveLibrary`],
//!   [`crate::SceneSaveLibrary`] or their formats.
//! - Not here: cloud sync, compression, background threads or UI.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use trit_scene_runtime::{SceneRuntime, SceneRuntimeCheckpoint, SceneRuntimeError};

use crate::library::{read_candidate, Candidate};
use crate::scene_payload_digest;
use crate::scene_runtime_format::{self, checkpoint_meta, DecodedRuntimeSave, Entry};
use crate::slot::{
    normalize_label_reason, prune_generation_files, validate_slot_reason, GenerationFile,
};
use crate::{MAX_GENERATION, MAX_GENERATIONS};

mod helpers;
mod library;
mod migrate;
mod types;

use self::helpers::*;
pub use self::library::SceneRuntimeSaveLibrary;
pub use self::migrate::migrate_runtime_save_container;
pub use self::types::{
    LoadedSceneRuntimeSave, MigratedRuntimeSave, SceneRuntimeLoadReceipt, SceneRuntimeSaveError,
    SceneRuntimeSaveMeta, SceneRuntimeSaveReceipt, SceneRuntimeSlotSummary,
};

#[cfg(test)]
mod tests;
