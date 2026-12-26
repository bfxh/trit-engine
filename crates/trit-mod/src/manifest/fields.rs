//! Field-level manifest parsing helpers.
//!
//! Split out of `manifest.rs` in round 107; same code, own module.

use super::*;

pub(super) fn take_field(
    root: &mut BTreeMap<String, Spanned>,
    key: &str,
) -> Result<Spanned, ManifestError> {
    root.remove(key).ok_or_else(|| {
        ManifestError::new(
            ManifestErrorCode::MissingField,
            None,
            format!("missing required field `{key}`"),
        )
    })
}

pub(super) fn expect_str(node: Spanned, what: &str) -> Result<String, ManifestError> {
    match node.value {
        Value::Str(text) => Ok(text),
        _ => Err(ManifestError::at(
            ManifestErrorCode::InvalidValue,
            node.line,
            format!("{what} must be a string"),
        )),
    }
}

pub(super) fn parse_entry(node: Spanned) -> Result<Entry, ManifestError> {
    let line = node.line;
    match node.value {
        Value::Str(text) => {
            validate_rel_path(&text).map_err(|err| err.with_line(line))?;
            Ok(Entry {
                script: Some(text),
                data: None,
            })
        }
        Value::Table(entries) => {
            let mut script = None;
            let mut data = None;
            for (key, value) in entries {
                let value_line = value.line;
                match key.as_str() {
                    "script" => {
                        let text = expect_str(value, "entry.script")?;
                        validate_rel_path(&text).map_err(|err| err.with_line(value_line))?;
                        script = Some(text);
                    }
                    "data" => {
                        let text = expect_str(value, "entry.data")?;
                        validate_rel_path(&text).map_err(|err| err.with_line(value_line))?;
                        data = Some(text);
                    }
                    other => {
                        return Err(ManifestError::at(
                            ManifestErrorCode::UnknownKey,
                            value_line,
                            format!("unknown key `{other}` in entry"),
                        ));
                    }
                }
            }
            if script.is_none() && data.is_none() {
                return Err(ManifestError::at(
                    ManifestErrorCode::InvalidEntry,
                    line,
                    "entry table must define `script` and/or `data`",
                ));
            }
            Ok(Entry { script, data })
        }
        _ => Err(ManifestError::at(
            ManifestErrorCode::InvalidEntry,
            line,
            "entry must be a path string or an inline table",
        )),
    }
}

pub(super) fn validate_rel_path(raw: &str) -> Result<(), ManifestError> {
    let err = |why: &str| {
        ManifestError::new(
            ManifestErrorCode::InvalidPath,
            None,
            format!("entry path `{raw}` {why}"),
        )
    };
    if raw.is_empty() || raw.len() > 512 {
        return Err(err("must be 1..=512 bytes"));
    }
    if raw.starts_with('/') {
        return Err(err("must be relative"));
    }
    if raw.contains('\\') {
        return Err(err("must use `/` separators"));
    }
    if raw.contains(':') {
        return Err(err("must not contain `:`"));
    }
    if raw.chars().any(char::is_control) {
        return Err(err("must not contain control characters"));
    }
    let trimmed = raw.strip_suffix('/').unwrap_or(raw);
    if trimmed.is_empty() {
        return Err(err("has no path segments"));
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() {
            return Err(err("has an empty segment"));
        }
        if segment == "." || segment == ".." {
            return Err(err("must not contain `.` or `..` segments"));
        }
    }
    Ok(())
}

pub(super) fn validate_capability(raw: &str) -> Result<(), ManifestError> {
    let ok = !raw.is_empty()
        && raw.len() <= 128
        && raw.split('.').all(|segment| {
            let mut chars = segment.chars();
            matches!(chars.next(), Some(first) if first.is_ascii_lowercase())
                && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        });
    if ok {
        Ok(())
    } else {
        Err(ManifestError::new(
            ManifestErrorCode::InvalidValue,
            None,
            format!("capability `{raw}` must be dot-separated lowercase segments"),
        ))
    }
}

pub(super) fn set_capabilities(
    slot: &mut Option<(BTreeSet<String>, u32)>,
    incoming: BTreeSet<String>,
    line: u32,
    what: &str,
) -> Result<(), ManifestError> {
    if slot.is_some() {
        return Err(ManifestError::at(
            ManifestErrorCode::Duplicate,
            line,
            format!("{what} is declared more than once"),
        ));
    }
    *slot = Some((incoming, line));
    Ok(())
}

pub(super) fn parse_capabilities_value(
    node: Spanned,
    what: &str,
) -> Result<BTreeSet<String>, ManifestError> {
    let line = node.line;
    match node.value {
        Value::Array(items) => {
            let mut set = BTreeSet::new();
            for item in items {
                let item_line = item.line;
                let text = match item.value {
                    Value::Str(text) => text,
                    _ => {
                        return Err(ManifestError::at(
                            ManifestErrorCode::InvalidValue,
                            item_line,
                            format!("{what} array entries must be capability name strings"),
                        ));
                    }
                };
                validate_capability(&text).map_err(|err| err.with_line(item_line))?;
                if !set.insert(text.clone()) {
                    return Err(ManifestError::at(
                        ManifestErrorCode::Duplicate,
                        item_line,
                        format!("duplicate capability `{text}` in {what}"),
                    ));
                }
            }
            Ok(set)
        }
        Value::Table(entries) => {
            let mut set = BTreeSet::new();
            for (name, value) in entries {
                let value_line = value.line;
                if !matches!(value.value, Value::Bool(true)) {
                    return Err(ManifestError::at(
                        ManifestErrorCode::InvalidValue,
                        value_line,
                        format!("{what} allocation `{name}` must be `true`"),
                    ));
                }
                validate_capability(&name).map_err(|err| err.with_line(value_line))?;
                if !set.insert(name.clone()) {
                    return Err(ManifestError::at(
                        ManifestErrorCode::Duplicate,
                        value_line,
                        format!("duplicate capability `{name}` in {what}"),
                    ));
                }
            }
            Ok(set)
        }
        _ => Err(ManifestError::at(
            ManifestErrorCode::InvalidValue,
            line,
            format!("{what} must be an array of names or an allocation table"),
        )),
    }
}

pub(super) fn parse_allocation_section(
    keys: Vec<(String, Spanned)>,
    what: &str,
) -> Result<BTreeSet<String>, ManifestError> {
    let mut set = BTreeSet::new();
    for (name, value) in keys {
        let line = value.line;
        if !matches!(value.value, Value::Bool(true)) {
            return Err(ManifestError::at(
                ManifestErrorCode::InvalidValue,
                line,
                format!("{what} allocation `{name}` must be `true`"),
            ));
        }
        validate_capability(&name).map_err(|err| err.with_line(line))?;
        if !set.insert(name.clone()) {
            return Err(ManifestError::at(
                ManifestErrorCode::Duplicate,
                line,
                format!("duplicate capability `{name}` in {what}"),
            ));
        }
    }
    Ok(set)
}

pub(super) fn parse_constraints(
    raw: BTreeMap<String, Spanned>,
    table: &str,
) -> Result<BTreeMap<ModId, VersionReq>, ManifestError> {
    let mut out = BTreeMap::new();
    for (raw_id, node) in raw {
        let line = node.line;
        let id = ModId::parse(&raw_id).map_err(|err| err.with_line(line))?;
        let text = expect_str(node, &format!("{table}.{raw_id}"))?;
        let req = VersionReq::parse(&text).map_err(|err| err.with_line(line))?;
        out.insert(id, req);
    }
    Ok(out)
}

pub(super) fn fill_constraint_table(
    path: &[String],
    target: &mut BTreeMap<String, Spanned>,
    keys: Vec<(String, Spanned)>,
) -> Result<(), ManifestError> {
    for (key, value) in keys {
        if target.contains_key(&key) {
            return Err(ManifestError::at(
                ManifestErrorCode::Duplicate,
                value.line,
                format!("duplicate key `{key}` in [{}]", path.join(".")),
            ));
        }
        target.insert(key, value);
    }
    Ok(())
}

pub(super) fn parse_decimal(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if raw.len() > 1 && raw.starts_with('0') {
        return None;
    }
    raw.parse::<u64>().ok()
}
