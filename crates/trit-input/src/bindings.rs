//! Persisting [`ActionMap`] bindings as deterministic text.
//!
//! The format is line-oriented, versioned and canonical:
//!
//! ```text
//! trit-input-bindings 1
//! action forward 38,65,87
//! action idle -
//! axis movement 38,65,87 65
//! axis empty - -
//! ```
//!
//! - Line 1 is exactly `trit-input-bindings 1`.
//! - `action <name> <keys|->` stores one action binding; keys are decimal `u32`
//!   key codes separated by commas in strictly ascending order, or `-` for an
//!   action bound to no keys.
//! - `axis <name> <positive|-> <negative|->` stores one digital axis; each list
//!   uses the same key syntax, `-` meaning empty.
//! - Records are written sorted by name (actions first, then axes) and each
//!   record is separated by single spaces. The document always ends in `\n`.
//!
//! Names must be 1..=64 bytes from `[A-Za-z0-9_.-]` (case-sensitive, matching
//! the existing binding semantics; spaces would be ambiguous in the format).
//! At most [`MAX_ACTIONS`] actions, [`MAX_AXES`] axes, [`MAX_KEYS_PER_BINDING`]
//! keys per list and [`MAX_BINDINGS_BYTES`] bytes per document are allowed.
//!
//! Parsing is strict: missing/bad headers, unknown record kinds, wrong field
//! counts, extra spaces, blank lines, invalid names, duplicate actions or
//! axes, unsorted/duplicate key lists, non-decimal or out-of-range key codes
//! and limit violations are all rejected. One key may appear in several
//! records (one key can drive several actions, and an axis may bind the same
//! key in both directions, which cancels); those overlaps are reported by
//! [`ActionMap::conflicts`] but are not parse errors, preserving the existing
//! [`ActionMap`] semantics.
//!
//! Record order in the input is free; duplicate names are not. Only stored
//! bindings are persisted: action edges, axis values and pending releases are
//! runtime state and start fresh after [`ActionMap::from_text`].

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ActionMap;

/// First line of every bindings document.
pub const BINDINGS_HEADER: &str = "trit-input-bindings 1";

/// Longest allowed action or axis name in bytes.
pub const MAX_BINDING_NAME_LEN: usize = 64;

/// Largest number of action bindings in one map.
pub const MAX_ACTIONS: usize = 256;

/// Largest number of axis bindings in one map.
pub const MAX_AXES: usize = 256;

/// Largest number of keys in one action, positive list or negative list.
pub const MAX_KEYS_PER_BINDING: usize = 64;

/// Largest bindings document accepted or produced, in bytes (64 KiB).
pub const MAX_BINDINGS_BYTES: usize = 64 * 1024;

/// Why bindings could not be parsed or serialized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindingsError {
    /// A line was structurally malformed.
    Syntax {
        /// 1-based line number (0 for document-wide or serialization errors).
        line: usize,
        /// What was wrong.
        what: &'static str,
    },
    /// An action or axis name violates `[A-Za-z0-9_.-]`, 1..=64 bytes.
    InvalidName {
        /// 1-based line number, or 0 when serializing.
        line: usize,
        /// The rejected name.
        name: String,
    },
    /// The same action or axis name appears twice.
    Duplicate {
        /// 1-based line number of the second occurrence.
        line: usize,
        /// `"action"` or `"axis"`.
        kind: &'static str,
        /// The duplicated name.
        name: String,
    },
    /// A limit was exceeded.
    TooMany {
        /// 1-based line number, or 0 when serializing.
        line: usize,
        /// Which limit: `"actions"`, `"axes"`, `"keys per binding"` or
        /// `"bindings bytes"`.
        what: &'static str,
    },
}

impl fmt::Display for BindingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax { line, what } => write!(f, "line {line}: {what}"),
            Self::InvalidName { line, name } => write!(
                f,
                "line {line}: invalid binding name {name:?} (expected 1..=64 characters from [A-Za-z0-9_.-])"
            ),
            Self::Duplicate { line, kind, name } => {
                write!(f, "line {line}: duplicate {kind} {name:?}")
            }
            Self::TooMany { line, what } => write!(f, "line {line}: too many {what}"),
        }
    }
}

impl std::error::Error for BindingsError {}

/// Errors from [`ActionMap::save`] and the `load` helpers.
#[derive(Debug)]
pub enum BindingsIoError {
    /// Reading or atomically writing the file failed.
    Io(io::Error),
    /// The bindings could not be serialized or parsed.
    Bindings(BindingsError),
}

impl fmt::Display for BindingsIoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "bindings file I/O failed: {error}"),
            Self::Bindings(error) => write!(f, "bindings rejected: {error}"),
        }
    }
}

impl std::error::Error for BindingsIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Bindings(error) => Some(error),
        }
    }
}

impl From<BindingsError> for BindingsIoError {
    fn from(error: BindingsError) -> Self {
        Self::Bindings(error)
    }
}

impl From<io::Error> for BindingsIoError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl ActionMap {
    /// Serializes all stored bindings deterministically as
    /// `trit-input-bindings 1` text.
    ///
    /// Actions are written first (sorted by name), then axes (sorted by name);
    /// each action is `action <name> <keys|->` and each axis is
    /// `axis <name> <positive|-> <negative|->`, with keys as ascending
    /// comma-separated decimal `u32` codes. Runtime state (edges, axis values,
    /// pending releases) is not stored.
    ///
    /// # Panics
    ///
    /// Panics if the map cannot be represented (a name outside
    /// `[A-Za-z0-9_.-]` or 1..=64 bytes, or a size limit exceeded). Use
    /// [`ActionMap::try_to_text`] to get a [`BindingsError`] instead.
    pub fn to_text(&self) -> String {
        match self.try_to_text() {
            Ok(text) => text,
            Err(error) => panic!("action map is not serializable ({error}); use try_to_text"),
        }
    }

    /// Like [`ActionMap::to_text`], but validates every name and limit and
    /// returns an error instead of panicking. Serialization errors carry
    /// `line: 0`.
    ///
    /// # Errors
    ///
    /// [`BindingsError::InvalidName`] or [`BindingsError::TooMany`].
    pub fn try_to_text(&self) -> Result<String, BindingsError> {
        let action_names = self.action_names();
        let axis_names = self.axis_names();
        if action_names.len() > MAX_ACTIONS {
            return Err(BindingsError::TooMany {
                line: 0,
                what: "actions",
            });
        }
        if axis_names.len() > MAX_AXES {
            return Err(BindingsError::TooMany {
                line: 0,
                what: "axes",
            });
        }
        for name in &action_names {
            if !valid_binding_name(name) {
                return Err(BindingsError::InvalidName {
                    line: 0,
                    name: (*name).to_string(),
                });
            }
            let keys = self.action_keys(name).unwrap_or(&[]);
            if keys.len() > MAX_KEYS_PER_BINDING {
                return Err(BindingsError::TooMany {
                    line: 0,
                    what: "keys per binding",
                });
            }
        }
        for name in &axis_names {
            if !valid_binding_name(name) {
                return Err(BindingsError::InvalidName {
                    line: 0,
                    name: (*name).to_string(),
                });
            }
            if let Some((positive, negative)) = self.axis_keys(name) {
                if positive.len() > MAX_KEYS_PER_BINDING || negative.len() > MAX_KEYS_PER_BINDING {
                    return Err(BindingsError::TooMany {
                        line: 0,
                        what: "keys per binding",
                    });
                }
            }
        }
        let mut out = String::from(BINDINGS_HEADER);
        out.push('\n');
        for name in &action_names {
            let keys = self.action_keys(name).unwrap_or(&[]);
            out.push_str("action ");
            out.push_str(name);
            out.push(' ');
            push_keys(keys, &mut out);
            out.push('\n');
        }
        for name in &axis_names {
            let (positive, negative) = self.axis_keys(name).unwrap_or((&[], &[]));
            out.push_str("axis ");
            out.push_str(name);
            out.push(' ');
            push_keys(positive, &mut out);
            out.push(' ');
            push_keys(negative, &mut out);
            out.push('\n');
        }
        if out.len() > MAX_BINDINGS_BYTES {
            return Err(BindingsError::TooMany {
                line: 0,
                what: "bindings bytes",
            });
        }
        Ok(out)
    }

    /// Parses a `trit-input-bindings 1` document strictly into a fresh map.
    ///
    /// See the module documentation for the grammar and rejection rules.
    /// Records may appear in any order, but duplicate names, malformed lines
    /// and limit violations are errors; actions and axes with the same name
    /// remain separate namespaces, exactly as in [`ActionMap`]. The returned
    /// map has fresh runtime state (no edges, zero axis values).
    ///
    /// # Errors
    ///
    /// See [`BindingsError`]; nothing partial is returned.
    pub fn from_text(text: &str) -> Result<ActionMap, BindingsError> {
        if text.len() > MAX_BINDINGS_BYTES {
            return Err(BindingsError::TooMany {
                line: 0,
                what: "bindings bytes",
            });
        }
        let mut lines: Vec<&str> = text.split('\n').collect();
        if lines.last() == Some(&"") {
            lines.pop();
        }
        let Some(first) = lines.first().copied() else {
            return Err(BindingsError::Syntax {
                line: 1,
                what: "missing header",
            });
        };
        if strip_cr(first) != BINDINGS_HEADER {
            return Err(BindingsError::Syntax {
                line: 1,
                what: "expected header `trit-input-bindings 1`",
            });
        }
        let mut map = ActionMap::new();
        for (index, raw) in lines.iter().enumerate().skip(1) {
            let line_number = index + 1;
            let line = strip_cr(raw);
            if line.is_empty() {
                return Err(BindingsError::Syntax {
                    line: line_number,
                    what: "empty line",
                });
            }
            let tokens: Vec<&str> = line.split(' ').collect();
            if tokens.iter().any(|token| token.is_empty()) {
                return Err(BindingsError::Syntax {
                    line: line_number,
                    what: "malformed spacing",
                });
            }
            match tokens[0] {
                "action" => {
                    if tokens.len() != 3 {
                        return Err(BindingsError::Syntax {
                            line: line_number,
                            what: "expected `action <name> <keys|->`",
                        });
                    }
                    let name = tokens[1];
                    if !valid_binding_name(name) {
                        return Err(BindingsError::InvalidName {
                            line: line_number,
                            name: name.to_string(),
                        });
                    }
                    let keys = parse_keys(tokens[2], line_number)?;
                    if map.action_keys(name).is_some() {
                        return Err(BindingsError::Duplicate {
                            line: line_number,
                            kind: "action",
                            name: name.to_string(),
                        });
                    }
                    if action_count(&map) >= MAX_ACTIONS {
                        return Err(BindingsError::TooMany {
                            line: line_number,
                            what: "actions",
                        });
                    }
                    map.bind_action(name, keys);
                }
                "axis" => {
                    if tokens.len() != 4 {
                        return Err(BindingsError::Syntax {
                            line: line_number,
                            what: "expected `axis <name> <positive|-> <negative|->`",
                        });
                    }
                    let name = tokens[1];
                    if !valid_binding_name(name) {
                        return Err(BindingsError::InvalidName {
                            line: line_number,
                            name: name.to_string(),
                        });
                    }
                    let positive = parse_keys(tokens[2], line_number)?;
                    let negative = parse_keys(tokens[3], line_number)?;
                    if map.axis_keys(name).is_some() {
                        return Err(BindingsError::Duplicate {
                            line: line_number,
                            kind: "axis",
                            name: name.to_string(),
                        });
                    }
                    if map.axis_names().len() >= MAX_AXES {
                        return Err(BindingsError::TooMany {
                            line: line_number,
                            what: "axes",
                        });
                    }
                    map.bind_axis(name, positive, negative);
                }
                _ => {
                    return Err(BindingsError::Syntax {
                        line: line_number,
                        what: "unknown record",
                    });
                }
            }
        }
        Ok(map)
    }

    /// Writes [`ActionMap::try_to_text`] to `path` atomically.
    ///
    /// The bytes go to a uniquely named temporary file in the destination's
    /// directory, are fsynced and then renamed over `path`; on any failure the
    /// temporary file is removed and an existing destination is left untouched.
    ///
    /// # Errors
    ///
    /// [`BindingsIoError::Bindings`] if the map cannot be serialized or
    /// [`BindingsIoError::Io`] on read/write/rename failure.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), BindingsIoError> {
        let text = self.try_to_text()?;
        replace_file_atomically(path.as_ref(), text.as_bytes(), "bindings")
            .map_err(BindingsIoError::Io)
    }

    /// Loads and strictly parses bindings from `path`.
    ///
    /// The file size is checked against [`MAX_BINDINGS_BYTES`] before reading,
    /// and the document is parsed completely before a map is returned.
    ///
    /// # Errors
    ///
    /// [`BindingsIoError::Io`] or [`BindingsIoError::Bindings`].
    pub fn load(path: impl AsRef<Path>) -> Result<ActionMap, BindingsIoError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(BindingsIoError::Io)?;
        if metadata.len() > MAX_BINDINGS_BYTES as u64 {
            return Err(BindingsIoError::Bindings(BindingsError::TooMany {
                line: 0,
                what: "bindings bytes",
            }));
        }
        let text = fs::read_to_string(path).map_err(BindingsIoError::Io)?;
        Self::from_text(&text).map_err(BindingsIoError::Bindings)
    }

    /// Replaces `self` with the bindings loaded from `path`.
    ///
    /// The file is parsed completely before `self` changes, so on error the
    /// existing map (bindings and runtime state) is untouched.
    ///
    /// # Errors
    ///
    /// As [`ActionMap::load`].
    pub fn load_into(&mut self, path: impl AsRef<Path>) -> Result<(), BindingsIoError> {
        let loaded = Self::load(path)?;
        *self = loaded;
        Ok(())
    }
}

/// Number of stored action bindings (independent of transient states).
fn action_count(map: &ActionMap) -> usize {
    map.action_names().len()
}

fn strip_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

/// Returns whether `name` is a valid serializable binding name.
fn valid_binding_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_BINDING_NAME_LEN
        && name
            .bytes()
            .all(|b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

fn push_keys(keys: &[u32], out: &mut String) {
    if keys.is_empty() {
        out.push('-');
        return;
    }
    for (index, key) in keys.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        out.push_str(&key.to_string());
    }
}

fn parse_keys(token: &str, line: usize) -> Result<Vec<u32>, BindingsError> {
    if token == "-" {
        return Ok(Vec::new());
    }
    let mut keys = Vec::new();
    for piece in token.split(',') {
        if piece.is_empty()
            || !piece.bytes().all(|b| b.is_ascii_digit())
            || (piece.len() > 1 && piece.starts_with('0'))
        {
            return Err(BindingsError::Syntax {
                line,
                what: "malformed key list",
            });
        }
        let key: u32 = piece.parse().map_err(|_| BindingsError::Syntax {
            line,
            what: "key code out of range",
        })?;
        if let Some(&previous) = keys.last() {
            if previous >= key {
                return Err(BindingsError::Syntax {
                    line,
                    what: "keys must be strictly ascending",
                });
            }
        }
        if keys.len() >= MAX_KEYS_PER_BINDING {
            return Err(BindingsError::TooMany {
                line,
                what: "keys per binding",
            });
        }
        keys.push(key);
    }
    Ok(keys)
}

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// Removes a staged temporary file unless the rename consumed it.
struct StageFile(Option<std::path::PathBuf>);

impl StageFile {
    fn keep(&mut self) {
        self.0 = None;
    }
}

impl Drop for StageFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Writes `bytes` to a uniquely named sibling temporary file, fsyncs it and
/// renames it over `path`, leaving any existing destination untouched on error.
fn replace_file_atomically(path: &Path, bytes: &[u8], tag: &str) -> io::Result<()> {
    let Some(name) = path.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "save destination needs a file name",
        ));
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for _ in 0..64 {
        let mut stage_name = std::ffi::OsString::from(".");
        stage_name.push(name);
        stage_name.push(format!(
            ".{tag}-{}-{}.tmp",
            std::process::id(),
            NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
        ));
        let stage_path = parent.join(stage_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let mut stage = StageFile(Some(stage_path.clone()));
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        written.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "write of staged file {} failed (destination untouched): {error}",
                    stage_path.display()
                ),
            )
        })?;
        if let Err(error) = fs::rename(&stage_path, path) {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "atomic replace of {} failed (old destination kept): {error}",
                    path.display()
                ),
            ));
        }
        stage.keep();
        sync_parent_dir(parent);
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "temporary save names are exhausted",
    ))
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) {
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) {}
