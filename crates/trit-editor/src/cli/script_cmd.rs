//! `apply-script` sub-command and formatting helpers.
//!
//! Split out of `cli.rs` in round 107; same code, own module.

use super::*;

/// `apply-script --scene <file> --script <file> --out <file> [--library <file>] [--schema <file>]`.
pub(super) fn cmd_apply_script(args: &[String]) -> Result<CliOutcome, CliError> {
    let parsed = parse_flags(
        args,
        &[
            "--scene",
            "--script",
            "--out",
            "--library",
            "--schema",
            "--schema-policy",
        ],
        "apply-script",
    )?;
    if let Some(extra) = parsed.positionals.first() {
        return Err(CliError::usage(format!(
            "apply-script takes no positional arguments (found {extra:?})"
        )));
    }
    let scene_path = parsed
        .single("--scene")?
        .ok_or_else(|| CliError::usage("apply-script needs --scene <file>"))?;
    let script_path = parsed
        .single("--script")?
        .ok_or_else(|| CliError::usage("apply-script needs --script <file>"))?;
    let out_path = parsed
        .single("--out")?
        .ok_or_else(|| CliError::usage("apply-script needs --out <file>"))?;
    let library_path = parsed.single("--library")?;
    let schema_file = parsed.single("--schema")?;
    let policy = parse_schema_policy(
        parsed.single("--schema-policy")?.as_deref(),
        schema_file.is_some(),
    )?;
    if scene_path.is_empty()
        || script_path.is_empty()
        || out_path.is_empty()
        || library_path.as_deref() == Some("")
        || schema_file.as_deref() == Some("")
    {
        return Err(CliError::usage(
            "apply-script options need non-empty values",
        ));
    }
    let mut inputs: Vec<&str> = vec![scene_path.as_str(), script_path.as_str()];
    if let Some(library) = &library_path {
        inputs.push(library.as_str());
    }
    if let Some(schema) = &schema_file {
        inputs.push(schema.as_str());
    }
    for input in inputs {
        if paths_same(Path::new(input), Path::new(&out_path)) {
            return Err(CliError::operation(format!(
                "apply-script output {out_path} must differ from input file {input}"
            )));
        }
    }
    let schema = match &schema_file {
        Some(file) => Some((load_schema_file(file)?, policy)),
        None => None,
    };
    let mut document = match &schema {
        Some((registry, policy)) => {
            SceneDocument::open_with_registry_policy(&scene_path, registry.clone(), *policy)
        }
        None => SceneDocument::open(&scene_path),
    }
    .map_err(|error| CliError::operation(format!("{scene_path}: {error}")))?;
    let script_text = fs::read_to_string(&script_path)
        .map_err(|error| CliError::operation(format!("{script_path}: {error}")))?;
    let script = SceneScript::from_text(&script_text)
        .map_err(|error| CliError::operation(format!("{script_path}: {error}")))?;
    let library = match &library_path {
        Some(file) => Some(load_prefab_library(file)?),
        None => None,
    };
    let report = apply_script(&mut document, &script, library.as_ref())
        .map_err(|error| CliError::operation(format!("apply-script failed: {error}")))?;
    if let Some(parent) = Path::new(&out_path).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| {
                CliError::operation(format!(
                    "cannot create directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
    }
    document
        .save(&out_path)
        .map_err(|error| CliError::operation(format!("cannot write {out_path}: {error}")))?;
    Ok(CliOutcome {
        exit_code: 0,
        stdout: format!(
            "apply-script: ok applied={} entities={}\n",
            report.applied,
            report.created_entities.len()
        ),
    })
}

/// Describe one conflict kind for the `conflict entity=<id> ...` line.
pub(super) fn format_conflict_kind(kind: &MergeConflictKind) -> String {
    match kind {
        MergeConflictKind::EntityPresence {
            base_exists,
            ours_exists,
            theirs_exists,
            ..
        } => format!(
            "presence base_exists={base_exists} ours_exists={ours_exists} theirs_exists={theirs_exists}"
        ),
        MergeConflictKind::Parent {
            base,
            ours,
            theirs,
            ..
        } => format!(
            "parent base={} ours={} theirs={}",
            format_optional_entity(*base),
            format_optional_entity(*ours),
            format_optional_entity(*theirs)
        ),
        MergeConflictKind::ParentCycle { cycle, .. } => {
            let ids: Vec<String> = cycle.iter().map(|id| id.to_string()).collect();
            format!("parent-cycle cycle={}", ids.join(","))
        }
        MergeConflictKind::Component {
            component,
            base,
            ours,
            theirs,
            ..
        } => format!(
            "component={component} base={} ours={} theirs={}",
            format_optional_value(base.as_ref()),
            format_optional_value(ours.as_ref()),
            format_optional_value(theirs.as_ref())
        ),
    }
}

/// `none` or the entity id.
pub(super) fn format_optional_entity(entity: Option<trit_scene::EntityId>) -> String {
    match entity {
        Some(id) => id.to_string(),
        None => "none".to_owned(),
    }
}

/// `none` or the value in scene text grammar.
pub(super) fn format_optional_value(value: Option<&ComponentValue>) -> String {
    match value {
        Some(value) => {
            let mut out = String::new();
            encode_component_value(value, &mut out);
            out
        }
        None => "none".to_owned(),
    }
}

/// Render one reference value for `refs` output: integers in decimal, text raw
/// except for control characters, which are escaped (`\\`, `\n`, `\r`, `\t`,
/// `\u{hex}`) so every reference stays on one line.
pub(super) fn format_ref_value(value: &AssetRefValue) -> String {
    match value {
        AssetRefValue::Int(number) => number.to_string(),
        AssetRefValue::Text(text) => {
            let mut out = String::new();
            for ch in text.chars() {
                match ch {
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    ch if ch.is_control() => {
                        let _ = write!(out, "\\u{{{:x}}}", ch as u32);
                    }
                    ch => out.push(ch),
                }
            }
            out
        }
    }
}
