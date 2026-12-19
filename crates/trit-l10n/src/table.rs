//! Localization tables, merging and the versioned `trit-l10n 1` text format.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{L10nError, L10nIoError};

/// Longest allowed message key in bytes.
pub const MAX_KEY_LEN: usize = 128;

/// Longest allowed message text in UTF-8 bytes.
pub const MAX_TEXT_BYTES: usize = 4096;

/// Largest number of entries in one [`LocalizationTable`].
pub const MAX_ENTRIES: usize = 8192;

/// First line of every localization table document.
pub const TABLE_HEADER: &str = "trit-l10n 1";

/// Largest `trit-l10n 1` document accepted for parsing, in bytes (8 MiB).
pub const MAX_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;

/// How [`LocalizationTable::merge`] resolves keys that already exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergePolicy {
    /// Existing entries win; incoming entries add only new keys.
    KeepExisting,
    /// Incoming entries overwrite existing keys.
    Overwrite,
    /// A key present in both tables is an error
    /// ([`L10nError::DuplicateKey`]); nothing is merged.
    Error,
}

/// Counts returned by [`LocalizationTable::merge`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// Keys that did not exist before and were added.
    pub added: usize,
    /// Existing keys whose text was replaced (only with [`MergePolicy::Overwrite`]).
    pub replaced: usize,
    /// Existing keys that were left untouched (only with [`MergePolicy::KeepExisting`]).
    pub kept: usize,
}

/// A deterministic map from message keys to localized text.
///
/// Keys are 1..=128 bytes and consist of dot-separated non-empty segments over
/// `[a-z0-9_-]` (so `menu.file`, `item.count.one`, `a.b-c_0` are valid, while
/// leading/trailing/double dots, uppercase and spaces are not). Texts are at
/// most [`MAX_TEXT_BYTES`] UTF-8 bytes (empty texts are allowed), and a table
/// holds at most [`MAX_ENTRIES`] entries. Entries are stored sorted by key, so
/// iteration and text output are deterministic.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalizationTable {
    entries: BTreeMap<String, String>,
}

impl LocalizationTable {
    /// Creates an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a message, returning the previous text if any.
    ///
    /// # Errors
    ///
    /// - [`L10nError::InvalidKey`] if `key` violates the key rule.
    /// - [`L10nError::TextTooLong`] if `text` exceeds [`MAX_TEXT_BYTES`].
    /// - [`L10nError::TableFull`] if a new key would exceed [`MAX_ENTRIES`].
    ///
    /// On error the table is unchanged.
    pub fn insert(
        &mut self,
        key: impl Into<String>,
        text: impl Into<String>,
    ) -> Result<Option<String>, L10nError> {
        let key = key.into();
        let text = text.into();
        if !valid_key(&key) {
            return Err(L10nError::InvalidKey { key });
        }
        if text.len() > MAX_TEXT_BYTES {
            return Err(L10nError::TextTooLong {
                len: text.len(),
                max: MAX_TEXT_BYTES,
            });
        }
        if !self.entries.contains_key(&key) && self.entries.len() >= MAX_ENTRIES {
            return Err(L10nError::TableFull { limit: MAX_ENTRIES });
        }
        Ok(self.entries.insert(key, text))
    }

    /// Returns the text for `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    /// Whether `key` is present.
    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    /// Removes `key`, returning its text if it existed.
    pub fn remove(&mut self, key: &str) -> Option<String> {
        self.entries.remove(key)
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the table has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Keys in ascending lexicographic order.
    pub fn keys(&self) -> impl Iterator<Item = &str> + '_ {
        self.entries.keys().map(String::as_str)
    }

    /// `(key, text)` pairs in ascending key order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.entries
            .iter()
            .map(|(key, text)| (key.as_str(), text.as_str()))
    }

    /// Merges `other` into `self` according to `policy`.
    ///
    /// - [`MergePolicy::KeepExisting`]: existing keys keep their text
    ///   (`kept`), new keys are inserted (`added`).
    /// - [`MergePolicy::Overwrite`]: existing keys take the incoming text
    ///   (`replaced`), new keys are inserted (`added`).
    /// - [`MergePolicy::Error`]: any key present in both tables returns
    ///   [`L10nError::DuplicateKey`] (the lexicographically smallest such key).
    ///
    /// The merge is atomic: duplicate errors and capacity errors
    /// ([`L10nError::TableFull`]) are detected before any entry changes.
    pub fn merge(
        &mut self,
        other: &LocalizationTable,
        policy: MergePolicy,
    ) -> Result<MergeReport, L10nError> {
        if policy == MergePolicy::Error {
            if let Some(key) = other
                .entries
                .keys()
                .find(|key| self.entries.contains_key(*key))
            {
                return Err(L10nError::DuplicateKey { key: key.clone() });
            }
        }
        let new_keys = other
            .entries
            .keys()
            .filter(|key| !self.entries.contains_key(*key))
            .count();
        if self.entries.len() + new_keys > MAX_ENTRIES {
            return Err(L10nError::TableFull { limit: MAX_ENTRIES });
        }
        let mut report = MergeReport::default();
        for (key, text) in &other.entries {
            match self.entries.get_mut(key) {
                Some(existing) => match policy {
                    MergePolicy::KeepExisting => report.kept += 1,
                    MergePolicy::Overwrite => {
                        existing.clone_from(text);
                        report.replaced += 1;
                    }
                    MergePolicy::Error => unreachable!("duplicates rejected above"),
                },
                None => {
                    self.entries.insert(key.clone(), text.clone());
                    report.added += 1;
                }
            }
        }
        Ok(report)
    }

    /// Serializes the table deterministically as `trit-l10n 1` text.
    ///
    /// Format: the first line is exactly `trit-l10n 1`; every entry is one
    /// line `msg <key> "<text>"` with entries sorted by key. Text is
    /// double-quoted; `\\`, `\"`, `\n`, `\r`, `\t` are escaped and any other
    /// control character is written as `\u{hex}` (lowercase, minimal digits).
    /// Non-ASCII characters are written as UTF-8. Output always ends in `\n`.
    ///
    /// Tables produced through the public API always satisfy the format
    /// invariants, so this method cannot fail; [`LocalizationTable::try_to_text`]
    /// re-validates the invariants and returns errors instead.
    pub fn to_text(&self) -> String {
        let mut out = String::from(TABLE_HEADER);
        out.push('\n');
        for (key, text) in &self.entries {
            out.push_str("msg ");
            out.push_str(key);
            out.push(' ');
            push_quoted(text, &mut out);
            out.push('\n');
        }
        out
    }

    /// Like [`LocalizationTable::to_text`], but validates every entry's key and
    /// text length and the entry count first.
    ///
    /// # Errors
    ///
    /// [`L10nError::InvalidKey`], [`L10nError::TextTooLong`] or
    /// [`L10nError::TableFull`].
    pub fn try_to_text(&self) -> Result<String, L10nError> {
        if self.entries.len() > MAX_ENTRIES {
            return Err(L10nError::TableFull { limit: MAX_ENTRIES });
        }
        for (key, text) in &self.entries {
            if !valid_key(key) {
                return Err(L10nError::InvalidKey { key: key.clone() });
            }
            if text.len() > MAX_TEXT_BYTES {
                return Err(L10nError::TextTooLong {
                    len: text.len(),
                    max: MAX_TEXT_BYTES,
                });
            }
        }
        Ok(self.to_text())
    }

    /// Parses a `trit-l10n 1` document strictly.
    ///
    /// Rules:
    ///
    /// - The first line must be exactly `trit-l10n 1` (CRLF line endings are
    ///   accepted; a single trailing newline is optional).
    /// - Every following line must be `msg <key> "<text>"` with single spaces,
    ///   a valid key, and a complete double-quoted text using the escapes
    ///   documented on [`LocalizationTable::to_text`]. Raw control characters
    ///   inside text, unterminated text, bad escapes and anything after the
    ///   closing quote are rejected.
    /// - Blank lines, duplicate keys, invalid keys, texts longer than
    ///   [`MAX_TEXT_BYTES`] and tables larger than [`MAX_ENTRIES`] are rejected.
    ///
    /// Every failure is [`L10nError::Parse`] with a 1-based line number; nothing
    /// partial is returned.
    ///
    /// # Errors
    ///
    /// [`L10nError::Parse`].
    pub fn from_text(text: &str) -> Result<Self, L10nError> {
        if text.len() > MAX_DOCUMENT_BYTES {
            return Err(L10nError::Parse {
                line: 0,
                what: "document too large",
            });
        }
        let mut lines: Vec<&str> = text.split('\n').collect();
        if lines.last() == Some(&"") {
            lines.pop();
        }
        let Some(first) = lines.first().copied() else {
            return Err(L10nError::Parse {
                line: 1,
                what: "missing header",
            });
        };
        if strip_cr(first) != TABLE_HEADER {
            return Err(L10nError::Parse {
                line: 1,
                what: "expected header `trit-l10n 1`",
            });
        }
        let mut table = Self::new();
        for (index, raw) in lines.iter().enumerate().skip(1) {
            let line_number = index + 1;
            let line = strip_cr(raw);
            let fail = |what| L10nError::Parse {
                line: line_number,
                what,
            };
            if line.is_empty() {
                return Err(fail("empty line"));
            }
            let Some(rest) = line.strip_prefix("msg ") else {
                return Err(fail("expected `msg <key> \"<text>\"`"));
            };
            let Some((key, quoted)) = rest.split_once(' ') else {
                return Err(fail("missing text"));
            };
            if !valid_key(key) {
                return Err(fail("invalid key"));
            }
            let value = parse_quoted(quoted).map_err(fail)?;
            if value.len() > MAX_TEXT_BYTES {
                return Err(fail("text too long"));
            }
            if table.entries.contains_key(key) {
                return Err(fail("duplicate key"));
            }
            if table.entries.len() >= MAX_ENTRIES {
                return Err(fail("too many entries"));
            }
            table.entries.insert(key.to_string(), value);
        }
        Ok(table)
    }

    /// Writes [`LocalizationTable::try_to_text`] to `path` atomically.
    ///
    /// The bytes are written to a uniquely named temporary file in the
    /// destination's directory, fsynced and renamed over `path`; on any failure
    /// the temporary file is removed and an existing destination is untouched.
    ///
    /// # Errors
    ///
    /// [`L10nIoError::Io`] for I/O failures or [`L10nIoError::Parse`] if the
    /// table fails validation.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), L10nIoError> {
        let text = self.try_to_text()?;
        replace_file_atomically(path.as_ref(), text.as_bytes(), "l10n").map_err(L10nIoError::Io)
    }

    /// Loads and strictly parses a table from `path`.
    ///
    /// The file is size-checked against [`MAX_DOCUMENT_BYTES`] before reading
    /// and fully parsed before a table is returned.
    ///
    /// # Errors
    ///
    /// [`L10nIoError::Io`] or [`L10nIoError::Parse`].
    pub fn load(path: impl AsRef<Path>) -> Result<Self, L10nIoError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(L10nIoError::Io)?;
        if metadata.len() > MAX_DOCUMENT_BYTES as u64 {
            return Err(L10nIoError::Parse(L10nError::Parse {
                line: 0,
                what: "document too large",
            }));
        }
        let text = fs::read_to_string(path).map_err(L10nIoError::Io)?;
        Self::from_text(&text).map_err(L10nIoError::Parse)
    }

    /// Replaces `self` with the table loaded from `path`.
    ///
    /// The file is parsed completely before `self` changes; on error `self` is
    /// left untouched.
    ///
    /// # Errors
    ///
    /// As [`LocalizationTable::load`].
    pub fn load_into(&mut self, path: impl AsRef<Path>) -> Result<(), L10nIoError> {
        let loaded = Self::load(path)?;
        *self = loaded;
        Ok(())
    }
}

/// Returns whether `key` satisfies the dot-segment key rule.
pub(crate) fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_KEY_LEN
        && key.split('.').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        })
}

fn strip_cr(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn parse_quoted(text: &str) -> Result<String, &'static str> {
    let Some(body) = text.strip_prefix('"') else {
        return Err("text must be double-quoted");
    };
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                if chars.next().is_some() {
                    return Err("trailing characters after text");
                }
                return Ok(out);
            }
            '\\' => {
                let Some(next) = chars.next() else {
                    return Err("bad escape");
                };
                match next {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        if chars.next() != Some('{') {
                            return Err("bad escape");
                        }
                        let mut digits = 0usize;
                        let mut value: u32 = 0;
                        loop {
                            let Some(ch) = chars.next() else {
                                return Err("bad escape");
                            };
                            if ch == '}' {
                                break;
                            }
                            let Some(digit) = ch.to_digit(16) else {
                                return Err("bad escape");
                            };
                            digits += 1;
                            if digits > 6 {
                                return Err("bad escape");
                            }
                            value = (value << 4) | digit;
                        }
                        if digits == 0 {
                            return Err("bad escape");
                        }
                        let Some(decoded) = char::from_u32(value) else {
                            return Err("bad escape");
                        };
                        out.push(decoded);
                    }
                    _ => return Err("bad escape"),
                }
            }
            other if other.is_control() => return Err("control character in text"),
            other => out.push(other),
        }
    }
    Err("unterminated text")
}

fn push_quoted(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if other.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{{{:x}}}", other as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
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
