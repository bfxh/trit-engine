//! Slot names, label rules and generation file naming.
//!
//! Slot names and generation file names are the only user-controlled strings
//! that ever become path components. Both are validated against closed ASCII
//! grammars before any path is built, so no slot name can escape the library
//! root or name a file outside the `<root>/<slot>/<16 digits>.sav` layout.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::error::SaveError;
use crate::{MAX_LABEL_BYTES, MAX_SLOT_LEN};

/// A short, escaped, bounded rendering of untrusted text for error messages.
///
/// Never returns more than a few dozen characters, so a corrupt multi-megabyte
/// line cannot inflate an error message into a second copy of itself.
pub(crate) fn preview(text: &str) -> String {
    const LIMIT: usize = 32;
    let cut = text
        .char_indices()
        .nth(LIMIT)
        .map_or(text, |(index, _)| &text[..index]);
    let mut out: String = cut.chars().flat_map(char::escape_debug).collect();
    if cut.len() < text.len() {
        out.push_str("...");
    }
    out
}

/// Check the slot-name grammar and return the failure reason as a `String`.
///
/// Shared by [`validate_slot`] and the generic scene save library so both
/// libraries apply exactly the same rules and messages.
pub(crate) fn validate_slot_reason(slot: &str) -> Result<(), String> {
    if slot.is_empty() {
        return Err("slot name is empty".to_owned());
    }
    if slot.len() > MAX_SLOT_LEN {
        return Err(format!(
            "slot name is {} bytes, limit is {MAX_SLOT_LEN}",
            slot.len()
        ));
    }
    let allowed = |byte: u8| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
    };
    if !slot.bytes().all(allowed) {
        return Err(format!(
            "slot name \"{}\" must contain only ASCII a-z, 0-9, '_' and '-'",
            preview(slot)
        ));
    }
    Ok(())
}

/// Check the slot-name grammar: 1..=48 bytes of ASCII `[a-z0-9_-]`.
///
/// `.` and `..` are rejected by the byte class (a dot is not allowed at all),
/// which also rules out every relative path component and extension trick.
pub(crate) fn validate_slot(slot: &str) -> Result<(), SaveError> {
    validate_slot_reason(slot).map_err(SaveError::InvalidSlot)
}

/// The rules a normalized (already trimmed) label must satisfy.
///
/// Shared by the write path and the parser so a stored label can never differ
/// from what [`normalize_label`] would accept.
pub(crate) fn label_rule(label: &str) -> Result<(), &'static str> {
    if label.is_empty() {
        return Err("label is empty after trimming");
    }
    if label.len() > MAX_LABEL_BYTES {
        return Err("label is longer than 128 bytes after trimming");
    }
    if label.chars().any(char::is_control) {
        return Err("label contains a control character");
    }
    Ok(())
}

/// Trim surrounding whitespace, validate the result and return the stored text
/// or a failure reason string.
///
/// Shared by [`normalize_label`] and the generic scene save library.
pub(crate) fn normalize_label_reason(label: &str) -> Result<String, String> {
    let trimmed = label.trim();
    label_rule(trimmed).map_err(|reason| format!("{reason} (input \"{}\")", preview(label)))?;
    Ok(trimmed.to_owned())
}

/// Trim surrounding whitespace, validate the result and return the text that
/// will be stored.
pub(crate) fn normalize_label(label: &str) -> Result<String, SaveError> {
    normalize_label_reason(label).map_err(SaveError::InvalidLabel)
}

/// File name of one generation inside its slot directory.
pub(crate) fn generation_file_name(generation: u64) -> String {
    format!("{generation:016}.sav")
}

/// File name of one generic scene generation inside its slot directory.
///
/// The `.scene.sav` suffix keeps scene saves disjoint from the legacy
/// `16 digits + .sav` names so both formats can share one root and even one
/// slot directory.
pub(crate) fn scene_generation_file_name(generation: u64) -> String {
    format!("{generation:016}.scene.sav")
}

fn parse_generation_file_name_with_suffix(name: &str, suffix: &str) -> Option<u64> {
    let digits = name.strip_suffix(suffix)?;
    if digits.len() != 16 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// Inverse of [`generation_file_name`]: exactly 16 ASCII digits plus `.sav`.
///
/// Anything else (shorter or longer digit runs, other extensions, subdirectories,
/// non-UTF-8 names) returns `None` and is ignored by the library: it neither
/// counts as a generation nor blocks its number from being chosen, and it is
/// never deleted by rotation.
pub(crate) fn parse_generation_file_name(name: &str) -> Option<u64> {
    parse_generation_file_name_with_suffix(name, ".sav")
}

/// Inverse of [`scene_generation_file_name`]: exactly 16 ASCII digits plus
/// `.scene.sav`.
///
/// Legacy `.sav` names and every other name return `None` and are ignored by
/// the generic scene save library for numbering, listing and rotation.
pub(crate) fn parse_scene_generation_file_name(name: &str) -> Option<u64> {
    parse_generation_file_name_with_suffix(name, ".scene.sav")
}

/// One numeric `.sav` entry found in a slot directory.
#[derive(Clone, Debug)]
pub(crate) struct GenerationFile {
    pub(crate) generation: u64,
    pub(crate) path: PathBuf,
}

fn list_generation_files_matching(
    dir: &Path,
    parse: fn(&str) -> Option<u64>,
) -> io::Result<Vec<GenerationFile>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(generation) = parse(name) else {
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

/// List the generation-named entries of `dir`, newest (highest number) first.
///
/// Only names matching the 16-digit `.sav` grammar are returned, regardless of
/// whether the entry is a readable file, a corrupt file or even a directory
/// with that name: every such entry occupies its generation number for
/// [`crate::SaveLibrary::save`] and rotation.
pub(crate) fn list_generation_files(dir: &Path) -> Result<Vec<GenerationFile>, SaveError> {
    list_generation_files_matching(dir, parse_generation_file_name).map_err(SaveError::Io)
}

/// List the generic scene generation entries of `dir`, newest first.
///
/// Only names matching the 16-digit `.scene.sav` grammar are returned,
/// regardless of whether the entry is a readable file, a corrupt file or a
/// directory occupying the name. Legacy `.sav` files and unrelated names are
/// ignored.
pub(crate) fn list_scene_generation_files(dir: &Path) -> io::Result<Vec<GenerationFile>> {
    list_generation_files_matching(dir, parse_scene_generation_file_name)
}

/// Retain the highest `max_generations` entries of `files` (newest first) and
/// best-effort remove the rest, never touching `own_generation`.
///
/// `pruned` is the ascending list of removed generations; the flag is `true`
/// when at least one entry should have been removed but could not be. Shared
/// by the legacy and scene libraries so both rotate identically.
pub(crate) fn prune_generation_files(
    files: Vec<GenerationFile>,
    max_generations: usize,
    own_generation: u64,
) -> (Vec<u64>, bool) {
    let mut kept: Vec<u64> = files
        .iter()
        .take(max_generations)
        .map(|file| file.generation)
        .collect();
    if !kept.contains(&own_generation) {
        kept.push(own_generation);
    }
    let mut pruned = Vec::new();
    let mut deferred = false;
    for file in files {
        if kept.contains(&file.generation) {
            continue;
        }
        match fs::remove_file(&file.path) {
            Ok(()) => pruned.push(file.generation),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => deferred = true,
        }
    }
    pruned.sort_unstable();
    (pruned, deferred)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MAX_GENERATION;

    #[test]
    fn slot_grammar_accepts_only_the_closed_ascii_set() {
        for good in ["a", "0", "player_1", "slot-a", "a_b-c09", &"a".repeat(48)] {
            assert!(validate_slot(good).is_ok(), "{good:?} should be accepted");
        }
        for bad in [
            "",
            ".",
            "..",
            "../x",
            "a/b",
            "a\\b",
            "Upper",
            "has space",
            "dot.ted",
            "é",
            "a\nb",
            "a\0b",
            &"a".repeat(49),
        ] {
            assert!(
                matches!(validate_slot(bad), Err(SaveError::InvalidSlot(_))),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn labels_are_trimmed_validated_and_bounded() {
        assert_eq!(normalize_label("  hello  ").unwrap(), "hello");
        assert_eq!(normalize_label(" 存档 ✨ ").unwrap(), "存档 ✨");
        assert_eq!(normalize_label(&"é".repeat(64)).unwrap().len(), 128);
        for bad in [
            "",
            "   ",
            "\t\n",
            "line\nbreak",
            "tab\tinside",
            "nul\0byte",
            "del\u{7f}",
            "esc\u{1b}",
            &"a".repeat(129),
            &"é".repeat(65),
        ] {
            assert!(
                matches!(normalize_label(bad), Err(SaveError::InvalidLabel(_))),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn generation_file_names_round_trip_and_malformed_names_are_ignored() {
        for generation in [0, 1, 42, 123_456_789, MAX_GENERATION] {
            let name = generation_file_name(generation);
            assert_eq!(name.len(), 20);
            assert_eq!(parse_generation_file_name(&name), Some(generation));
        }
        assert_eq!(generation_file_name(7), "0000000000000007.sav");
        for bad in [
            "1.sav",
            "000000000000001.sav",
            "00000000000000001.sav",
            "000000000000000A.sav",
            "0000000000000001.SAV",
            "0000000000000001.sav.tmp",
            "0000000000000001.txt",
            "0000000000000001.sav/",
            "notes.txt",
            "",
            ".sav",
        ] {
            assert_eq!(parse_generation_file_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn preview_is_bounded_and_escapes_control_characters() {
        let long = format!("{}\n\u{1b}", "x".repeat(10_000));
        let shown = preview(&long);
        assert!(shown.len() < 80, "{shown}");
        assert!(!shown.contains('\n'));
        assert!(!shown.contains('\u{1b}'));
    }
}
