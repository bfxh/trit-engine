//! Manifest parsing entry point and semantic validation.
//!
//! Split out of `manifest.rs` in round 107; same code, own module.

use super::*;

/// Parse and validate a `mod.toml` text.
///
/// Unknown keys, duplicates, bad ids/paths/versions and bad field combinations are rejected;
/// see the module documentation for the accepted TOML subset and the type docs for rules.
pub fn parse_manifest(text: &str) -> Result<Manifest, ManifestError> {
    let sections = TomlParser::new(text).parse_document()?;

    let mut root: BTreeMap<String, Spanned> = BTreeMap::new();
    let mut dependencies_raw: BTreeMap<String, Spanned> = BTreeMap::new();
    let mut optional_raw: BTreeMap<String, Spanned> = BTreeMap::new();
    let mut conflicts_raw: BTreeMap<String, Spanned> = BTreeMap::new();
    let mut read_caps: Option<(BTreeSet<String>, u32)> = None;
    let mut write_caps: Option<(BTreeSet<String>, u32)> = None;

    for section in sections {
        let path: Vec<&str> = section.path.iter().map(String::as_str).collect();
        match path.as_slice() {
            [] => {
                for (key, value) in section.keys {
                    root.insert(key, value);
                }
            }
            ["dependencies"] => {
                fill_constraint_table(&section.path, &mut dependencies_raw, section.keys)?;
            }
            ["optional"] => {
                fill_constraint_table(&section.path, &mut optional_raw, section.keys)?;
            }
            ["conflicts"] => {
                fill_constraint_table(&section.path, &mut conflicts_raw, section.keys)?;
            }
            ["capabilities"] => {
                for (key, node) in section.keys {
                    let line = node.line;
                    match key.as_str() {
                        "read" => {
                            let set = parse_capabilities_value(node, "capabilities.read")?;
                            set_capabilities(&mut read_caps, set, line, "capabilities.read")?;
                        }
                        "write" => {
                            let set = parse_capabilities_value(node, "capabilities.write")?;
                            set_capabilities(&mut write_caps, set, line, "capabilities.write")?;
                        }
                        other => {
                            return Err(ManifestError::at(
                                ManifestErrorCode::UnknownKey,
                                line,
                                format!("unknown key `{other}` in [capabilities]"),
                            ));
                        }
                    }
                }
            }
            ["capabilities", "read"] => {
                let set = parse_allocation_section(section.keys, "capabilities.read")?;
                set_capabilities(
                    &mut read_caps,
                    set,
                    section.header_line,
                    "capabilities.read",
                )?;
            }
            ["capabilities", "write"] => {
                let set = parse_allocation_section(section.keys, "capabilities.write")?;
                set_capabilities(
                    &mut write_caps,
                    set,
                    section.header_line,
                    "capabilities.write",
                )?;
            }
            _ => {
                return Err(ManifestError::at(
                    ManifestErrorCode::UnknownKey,
                    section.header_line,
                    format!("unknown table [{}]", section.path.join(".")),
                ));
            }
        }
    }

    for key in root.keys() {
        if !is_root_key(key) {
            let line = root.get(key).map(|node| node.line);
            return Err(ManifestError::new(
                ManifestErrorCode::UnknownKey,
                line,
                format!("unknown key `{key}`"),
            ));
        }
    }

    let id_raw = take_field(&mut root, "id")?;
    let id_line = id_raw.line;
    let id_text = expect_str(id_raw, "id")?;
    let id = ModId::parse(&id_text).map_err(|err| err.with_line(id_line))?;

    let version_raw = take_field(&mut root, "version")?;
    let version_line = version_raw.line;
    let version_text = expect_str(version_raw, "version")?;
    let version = Version::parse(&version_text).map_err(|err| err.with_line(version_line))?;

    let kind_raw = take_field(&mut root, "kind")?;
    let kind_line = kind_raw.line;
    let kind_text = expect_str(kind_raw, "kind")?;
    let kind = Kind::parse(&kind_text).ok_or_else(|| {
        ManifestError::at(
            ManifestErrorCode::InvalidValue,
            kind_line,
            format!("kind `{kind_text}` is not one of data|script|native|asset|game"),
        )
    })?;

    let api_raw = take_field(&mut root, "api")?;
    let api_line = api_raw.line;
    let api_text = expect_str(api_raw, "api")?;
    let api = ApiReq::parse(&api_text).map_err(|err| err.with_line(api_line))?;

    let side_raw = take_field(&mut root, "side")?;
    let side_line = side_raw.line;
    let side_text = expect_str(side_raw, "side")?;
    let side = Side::parse(&side_text).ok_or_else(|| {
        ManifestError::at(
            ManifestErrorCode::InvalidValue,
            side_line,
            format!("side `{side_text}` is not one of client|server|both"),
        )
    })?;

    let authority_raw = take_field(&mut root, "authority")?;
    let authority_line = authority_raw.line;
    let authority_text = expect_str(authority_raw, "authority")?;
    let authority = Authority::parse(&authority_text).ok_or_else(|| {
        ManifestError::at(
            ManifestErrorCode::InvalidValue,
            authority_line,
            format!("authority `{authority_text}` is not one of server|client|shared"),
        )
    })?;

    let determinism_raw = take_field(&mut root, "determinism")?;
    let determinism_line = determinism_raw.line;
    let determinism_text = expect_str(determinism_raw, "determinism")?;
    let determinism = Determinism::parse(&determinism_text).ok_or_else(|| {
        ManifestError::at(
            ManifestErrorCode::InvalidValue,
            determinism_line,
            format!("determinism `{determinism_text}` is not one of D0|D1|D2"),
        )
    })?;

    let load_phase_raw = take_field(&mut root, "load_phase")?;
    let load_phase_line = load_phase_raw.line;
    let load_phase_text = expect_str(load_phase_raw, "load_phase")?;
    let load_phase = LoadPhase::parse(&load_phase_text).ok_or_else(|| {
        ManifestError::at(
            ManifestErrorCode::InvalidValue,
            load_phase_line,
            format!("load_phase `{load_phase_text}` is not one of data|registry|world|runtime"),
        )
    })?;

    let entry_raw = take_field(&mut root, "entry")?;
    let entry = parse_entry(entry_raw)?;

    let dependencies = parse_constraints(dependencies_raw, "dependencies")?;
    let optional = parse_constraints(optional_raw, "optional")?;
    let conflicts = parse_constraints(conflicts_raw, "conflicts")?;

    for (name, left, right) in [
        ("[dependencies] and [optional]", &dependencies, &optional),
        ("[dependencies] and [conflicts]", &dependencies, &conflicts),
        ("[optional] and [conflicts]", &optional, &conflicts),
    ] {
        if let Some(shared) = left.keys().find(|id| right.contains_key(*id)) {
            return Err(ManifestError::new(
                ManifestErrorCode::Duplicate,
                None,
                format!("`{shared}` is declared in both {name}"),
            ));
        }
    }
    if optional.contains_key(&id) {
        return Err(ManifestError::new(
            ManifestErrorCode::BadSemantics,
            None,
            format!("`{id}` cannot be an optional dependency of itself"),
        ));
    }

    let capabilities = Capabilities {
        read: read_caps.map(|(set, _)| set).unwrap_or_default(),
        write: write_caps.map(|(set, _)| set).unwrap_or_default(),
    };

    let manifest = Manifest {
        id,
        version,
        kind,
        api,
        side,
        authority,
        determinism,
        load_phase,
        entry,
        dependencies,
        optional,
        conflicts,
        capabilities,
    };
    validate_semantics(&manifest)?;
    Ok(manifest)
}

pub(super) fn is_root_key(key: &str) -> bool {
    matches!(
        key,
        "id" | "version"
            | "kind"
            | "api"
            | "side"
            | "authority"
            | "determinism"
            | "load_phase"
            | "entry"
    )
}

pub(super) fn validate_semantics(manifest: &Manifest) -> Result<(), ManifestError> {
    let bad = |message: String| {
        Err(ManifestError::new(
            ManifestErrorCode::BadSemantics,
            None,
            message,
        ))
    };
    if manifest.kind == Kind::Script && manifest.entry.script.is_none() {
        return bad("kind `script` requires entry.script".to_owned());
    }
    if manifest.kind == Kind::Script
        && !matches!(manifest.load_phase, LoadPhase::World | LoadPhase::Runtime)
    {
        return bad(format!(
            "kind `script` cannot run in load_phase `{}` (use world or runtime)",
            manifest.load_phase
        ));
    }
    match manifest.authority {
        Authority::Server => {
            if !matches!(manifest.side, Side::Server | Side::Both) {
                return bad(format!(
                    "authority `server` requires side server or both, found `{}`",
                    manifest.side
                ));
            }
            if manifest.determinism == Determinism::D0 {
                return bad("authority `server` requires determinism D1 or D2, found D0".to_owned());
            }
        }
        Authority::Client => {
            if !matches!(manifest.side, Side::Client | Side::Both) {
                return bad(format!(
                    "authority `client` requires side client or both, found `{}`",
                    manifest.side
                ));
            }
        }
        Authority::Shared => {
            if manifest.side != Side::Both {
                return bad(format!(
                    "authority `shared` requires side both, found `{}`",
                    manifest.side
                ));
            }
        }
    }
    Ok(())
}
