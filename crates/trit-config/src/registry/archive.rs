//! Archive entry parsing and file reading.
//!
//! Split out of `registry.rs` in round 107; same code, own module.

use super::*;

pub(super) struct ArchiveEntry {
    pub(super) name: String,
    pub(super) value: CvarValue,
}

pub(super) fn archive_syntax(line: usize, what: impl Into<String>) -> CvarError {
    CvarError::ArchiveSyntax {
        line,
        what: what.into(),
    }
}

pub(super) fn parse_archive(text: &str) -> Result<Vec<ArchiveEntry>, CvarError> {
    if text.len() > MAX_ARCHIVE_BYTES {
        return Err(archive_syntax(
            0,
            format!(
                "archive is {} bytes, limit is {MAX_ARCHIVE_BYTES}",
                text.len()
            ),
        ));
    }
    let mut lines = text.split('\n');
    let header = lines.next().unwrap_or("").trim_end_matches('\r');
    if header != ARCHIVE_HEADER {
        return Err(archive_syntax(
            1,
            format!("expected header `{ARCHIVE_HEADER}`"),
        ));
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut entries = Vec::new();
    for (index, raw) in lines.enumerate() {
        let number = index + 2;
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line != trimmed {
            return Err(archive_syntax(
                number,
                "leading or trailing whitespace is not allowed",
            ));
        }
        let (name, rest) = line
            .split_once(' ')
            .ok_or_else(|| archive_syntax(number, "expected `<name> <type> <value>`"))?;
        if !valid_name(name) {
            return Err(archive_syntax(number, "invalid cvar name"));
        }
        let (kind, value_text) = rest
            .split_once(' ')
            .ok_or_else(|| archive_syntax(number, "expected `<name> <type> <value>`"))?;
        if value_text.is_empty() {
            return Err(archive_syntax(number, "missing value"));
        }
        let parsed = match kind {
            "bool" => parse_bool_strict(value_text).map(CvarValue::Bool),
            "int" => parse_int_strict(value_text).map(CvarValue::Int),
            "float" => parse_float_strict(value_text).map(CvarValue::Float),
            "text" => parse_quoted_strict(value_text).map(CvarValue::Text),
            _ => return Err(archive_syntax(number, "unknown value type")),
        }
        .map_err(|error| archive_syntax(number, format!("bad {kind} value: {error}")))?;
        if !seen.insert(name.to_string()) {
            return Err(CvarError::ArchiveDuplicate {
                line: number,
                name: name.to_string(),
            });
        }
        entries.push(ArchiveEntry {
            name: name.to_string(),
            value: parsed,
        });
    }
    Ok(entries)
}

pub(super) fn read_archive_file(path: &Path) -> Result<String, ConfigIoError> {
    let metadata = fs::metadata(path).map_err(ConfigIoError::Io)?;
    if metadata.len() > MAX_ARCHIVE_BYTES as u64 {
        return Err(ConfigIoError::Archive(archive_syntax(
            0,
            format!(
                "archive is {} bytes, limit is {MAX_ARCHIVE_BYTES}",
                metadata.len()
            ),
        )));
    }
    fs::read_to_string(path).map_err(ConfigIoError::Io)
}
