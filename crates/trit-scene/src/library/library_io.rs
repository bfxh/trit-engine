//! `PrefabLibrary`: text serialization / parsing and file save / load.
//!
//! Split out of `library.rs` in round 107; same code, own module.

use super::*;

impl PrefabLibrary {
    /// Serializes the library deterministically.
    ///
    /// A library without nested definitions serializes as `trit-prefab-lib 1`
    /// text, byte-identical to earlier versions. A library with at least one
    /// nested definition serializes as `trit-prefab-lib 2` text with flat and
    /// nested entries in ascending name order. Entries always end with a
    /// newline; an empty library is exactly `trit-prefab-lib 1\n`. This method
    /// cannot fail; use [`PrefabLibrary::try_to_text`] to enforce
    /// [`MAX_PREFAB_LIBRARY_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let has_nested = self
            .entries
            .values()
            .any(|entry| matches!(entry, LibraryEntry::Nested(_)));
        if has_nested {
            out.push_str(PREFAB_LIBRARY_HEADER_V2);
        } else {
            out.push_str(PREFAB_LIBRARY_HEADER);
        }
        out.push('\n');
        for entry in self.entries.values() {
            match entry {
                LibraryEntry::Flat(prefab) => {
                    out.push_str("prefab\n");
                    prefab.encode_prefab_body(&mut out);
                    out.push_str("end\n");
                }
                LibraryEntry::Nested(def) => encode_nested_def(def, &mut out),
            }
        }
        out
    }

    /// Like [`PrefabLibrary::to_text`], but rejects a document above
    /// [`MAX_PREFAB_LIBRARY_BYTES`].
    pub fn try_to_text(&self) -> Result<String, SceneError> {
        let text = self.to_text();
        if text.len() > MAX_PREFAB_LIBRARY_BYTES {
            return Err(SceneError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_PREFAB_LIBRARY_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a library from `trit-prefab-lib 1` or `trit-prefab-lib 2` text.
    ///
    /// Parsing is strict: the header, per-entry `prefab` blocks (a full prefab
    /// body and terminating `end`) and version 2 `nested` blocks (`name`,
    /// `base` prefab body, `instance` lines with canonical root overrides and
    /// strictly ascending `override` lines), strictly ascending unique names
    /// across both entry kinds, the entry count limit, the text size limit,
    /// reference existence, cycles and expansion limits are all validated
    /// before the library is built. Version 2 documents must contain at least
    /// one `nested` block; flat-only libraries use version 1. Unsorted or
    /// duplicate names, malformed prefabs or references, trailing data, blank
    /// lines and raw carriage returns are rejected.
    pub fn from_text(text: &str) -> Result<PrefabLibrary, SceneError> {
        if text.len() > MAX_PREFAB_LIBRARY_BYTES {
            return Err(SceneError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_PREFAB_LIBRARY_BYTES,
            });
        }
        let lines = document_lines(text)?;
        let version_two = match lines.first().copied() {
            Some(PREFAB_LIBRARY_HEADER) => false,
            Some(PREFAB_LIBRARY_HEADER_V2) => true,
            _ => {
                return Err(SceneError::Parse {
                    line: 1,
                    message: format!(
                        "expected header {PREFAB_LIBRARY_HEADER:?} or {PREFAB_LIBRARY_HEADER_V2:?}"
                    ),
                })
            }
        };
        let mut library = PrefabLibrary::new();
        let mut index = 1usize;
        let mut previous_name: Option<String> = None;
        let mut nested_entries: Vec<(usize, String)> = Vec::new();
        while index < lines.len() {
            let line_no = index + 1;
            let kind = lines[index];
            let is_nested = kind == "nested";
            if kind != "prefab" && !(version_two && is_nested) {
                return Err(SceneError::Parse {
                    line: line_no,
                    message: format!("expected `prefab`, found {:?}", lines[index]),
                });
            }
            if library.entries.len() >= MAX_PREFAB_LIBRARY_ENTRIES {
                return Err(SceneError::Parse {
                    line: line_no,
                    message: format!(
                        "prefab count exceeds the limit of {MAX_PREFAB_LIBRARY_ENTRIES}"
                    ),
                });
            }
            let name_line_no = line_no + 1;
            if is_nested {
                let (def, next) = parse_nested_body(&lines, index + 1, line_no)?;
                check_entry_order(&mut previous_name, &def.name, name_line_no)?;
                nested_entries.push((line_no, def.name.clone()));
                library
                    .entries
                    .insert(def.name.clone(), LibraryEntry::Nested(def));
                index = next;
            } else {
                let (name, entities, next) = parse_prefab_body(&lines, index + 1, true)?;
                check_entry_order(&mut previous_name, &name, name_line_no)?;
                library
                    .entries
                    .insert(name.clone(), LibraryEntry::Flat(Prefab { name, entities }));
                index = next;
            }
        }
        if version_two && nested_entries.is_empty() {
            return Err(SceneError::Parse {
                line: 1,
                message: format!(
                    "{PREFAB_LIBRARY_HEADER_V2} requires at least one nested entry; use {PREFAB_LIBRARY_HEADER} for flat libraries"
                ),
            });
        }
        // Semantic validation after all entries are present so references may
        // point forward in name order.
        for (line_no, name) in &nested_entries {
            if let Err(error) = library.flatten_prefab(name, None, &mut Vec::new()) {
                return Err(SceneError::Parse {
                    line: *line_no,
                    message: error.to_string(),
                });
            }
        }
        Ok(library)
    }

    /// Atomically saves the canonical text of this library to `path`.
    ///
    /// The text is written to a uniquely named temporary file in the same
    /// directory, flushed and synced, then renamed over `path`; on failure the
    /// temporary file is removed and `path` is left untouched. Text above
    /// [`MAX_PREFAB_LIBRARY_BYTES`] is rejected before touching the filesystem.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), SceneError> {
        let path = path.as_ref();
        let text = self.try_to_text()?;
        let file_name = path
            .file_name()
            .ok_or_else(|| SceneError::Io(format!("path {} has no file name", path.display())))?;
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(file_name);
        temp_name.push(format!(
            ".{}.{}.tmp",
            std::process::id(),
            SAVE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let temp_path = path.with_file_name(temp_name);
        let result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temp_path, path)
        })();
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = std::fs::remove_file(&temp_path);
                Err(SceneError::Io(format!(
                    "failed to save prefab library to {}: {error}",
                    path.display()
                )))
            }
        }
    }

    /// Loads and strictly parses a library from `path`.
    ///
    /// Files larger than [`MAX_PREFAB_LIBRARY_BYTES`] are rejected from their
    /// metadata before being read. A missing or unreadable file is reported as
    /// [`SceneError::Io`]. Because [`PrefabLibrary::save`] replaces files
    /// atomically, a load observes either the old or the new complete library.
    pub fn load(path: impl AsRef<Path>) -> Result<PrefabLibrary, SceneError> {
        let path = path.as_ref();
        let metadata = std::fs::metadata(path).map_err(|error| {
            SceneError::Io(format!("failed to read {}: {error}", path.display()))
        })?;
        let bytes = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
        if bytes > MAX_PREFAB_LIBRARY_BYTES {
            return Err(SceneError::TextTooLarge {
                bytes,
                limit: MAX_PREFAB_LIBRARY_BYTES,
            });
        }
        let text = std::fs::read_to_string(path).map_err(|error| {
            SceneError::Io(format!("failed to read {}: {error}", path.display()))
        })?;
        PrefabLibrary::from_text(&text)
    }
}
