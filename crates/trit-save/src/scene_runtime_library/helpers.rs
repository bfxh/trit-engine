//! Error constructors, generation file naming and listing helpers.
//!
//! Split out of `scene_runtime_library.rs` in round 107; same code, own module.

use super::*;

pub(super) fn not_found(slot: &str) -> SceneRuntimeSaveError {
    SceneRuntimeSaveError::NotFound {
        slot: slot.to_owned(),
        generation: None,
    }
}

/// Map a checkpoint serialization error during save: a size overflow becomes
/// `TooLarge`, anything else stays a runtime error.
pub(super) fn runtime_save_error(error: SceneRuntimeError) -> SceneRuntimeSaveError {
    match error {
        SceneRuntimeError::CheckpointTooLarge { bytes, limit } => SceneRuntimeSaveError::TooLarge {
            bytes: bytes as u64,
            limit: limit as u64,
        },
        other => SceneRuntimeSaveError::Runtime(other),
    }
}

/// The generation after `highest`, or `GenerationExhausted` past the 16-digit
/// limit.
pub(super) fn next_generation(
    slot: &str,
    highest: Option<u64>,
) -> Result<u64, SceneRuntimeSaveError> {
    match highest {
        None => Ok(1),
        Some(highest) => highest
            .checked_add(1)
            .filter(|next| *next <= MAX_GENERATION)
            .ok_or_else(|| SceneRuntimeSaveError::GenerationExhausted {
                slot: slot.to_owned(),
            }),
    }
}

/// File name of one runtime generation inside its slot directory.
pub(super) fn runtime_generation_file_name(generation: u64) -> String {
    format!("{generation:016}.runtime.sav")
}

/// Inverse of [`runtime_generation_file_name`]: exactly 16 ASCII digits plus
/// `.runtime.sav`.
///
/// Legacy `.sav` names, generic `.scene.sav` names and every other name return
/// `None` and are ignored by the runtime save library for numbering, listing
/// and rotation.
pub(super) fn parse_runtime_generation_file_name(name: &str) -> Option<u64> {
    let digits = name.strip_suffix(".runtime.sav")?;
    if digits.len() != 16 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// List the runtime generation entries of `dir`, newest (highest number) first.
///
/// Only names matching the 16-digit `.runtime.sav` grammar are returned,
/// regardless of whether the entry is a readable file, a corrupt file or a
/// directory occupying the name. Legacy `.sav` files, generic `.scene.sav`
/// files and unrelated names are ignored.
pub(super) fn list_runtime_generation_files(dir: &Path) -> io::Result<Vec<GenerationFile>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(generation) = parse_runtime_generation_file_name(name) else {
            continue;
        };
        files.push(GenerationFile {
            generation,
            path: entry.path(),
        });
    }
    files.sort_by_key(|file| std::cmp::Reverse(file.generation));
    Ok(files)
}
