//! Prefab sub-commands and helpers.
//!
//! Split out of `cli.rs` in round 107; same code, own module.

use super::*;

/// Comma-separated `label:hash:bytes` list, or `none` when empty.
pub(super) fn format_cooked_artifacts(resolution: &CookedAssetResolution) -> String {
    if resolution.artifacts.is_empty() {
        return "none".to_owned();
    }
    resolution
        .artifacts
        .iter()
        .map(|artifact| format!("{}:{}:{}", artifact.label, artifact.hash, artifact.bytes))
        .collect::<Vec<_>>()
        .join(",")
}

/// `prefab <list|validate|instantiate> ...`.
pub(super) fn cmd_prefab(args: &[String]) -> Result<CliOutcome, CliError> {
    let Some((sub, rest)) = args.split_first() else {
        return Err(CliError::usage(
            "prefab needs a subcommand: list, validate or instantiate",
        ));
    };
    match sub.as_str() {
        "list" => cmd_prefab_list(rest),
        "validate" => cmd_prefab_validate(rest),
        "instantiate" => cmd_prefab_instantiate(rest),
        other => Err(CliError::usage(format!(
            "unknown prefab subcommand {other:?} (expected list, validate or instantiate)"
        ))),
    }
}

/// Loads a prefab library, naming the file in any error.
pub(super) fn load_prefab_library(file: &str) -> Result<PrefabLibrary, CliError> {
    PrefabLibrary::load(file).map_err(|error| CliError::operation(format!("{file}: {error}")))
}

/// Shared positional/`--library` parsing for `prefab list` and `validate`.
pub(super) fn prefab_library_arg(args: &[String], command: &str) -> Result<String, CliError> {
    let parsed = parse_flags(args, &["--library"], command)?;
    if let Some(extra) = parsed.positionals.first() {
        return Err(CliError::usage(format!(
            "{command} takes no positional arguments (found {extra:?})"
        )));
    }
    let library = parsed
        .single("--library")?
        .ok_or_else(|| CliError::usage(format!("{command} needs --library <file>")))?;
    if library.is_empty() {
        return Err(CliError::usage(format!(
            "{command}: --library needs a non-empty file path"
        )));
    }
    Ok(library)
}

/// `prefab list --library <file>`.
pub(super) fn cmd_prefab_list(args: &[String]) -> Result<CliOutcome, CliError> {
    let library_path = prefab_library_arg(args, "prefab list")?;
    let library = load_prefab_library(&library_path)?;
    let mut stdout = String::new();
    for (name, prefab) in library.iter() {
        let _ = writeln!(stdout, "prefab {name} entities={}", prefab.len());
    }
    let _ = writeln!(stdout, "prefab: list count={}", library.len());
    Ok(CliOutcome {
        exit_code: 0,
        stdout,
    })
}

/// `prefab validate --library <file>`.
pub(super) fn cmd_prefab_validate(args: &[String]) -> Result<CliOutcome, CliError> {
    let library_path = prefab_library_arg(args, "prefab validate")?;
    let library = load_prefab_library(&library_path)?;
    let mut entities = 0usize;
    let mut count = 0usize;
    for (name, prefab) in library.iter() {
        let text = prefab.to_text();
        Prefab::from_text(&text).map_err(|error| {
            CliError::operation(format!(
                "{library_path}: prefab {name:?} does not round-trip: {error}"
            ))
        })?;
        let mut probe = Scene::new();
        prefab.instantiate(&mut probe).map_err(|error| {
            CliError::operation(format!(
                "{library_path}: prefab {name:?} cannot instantiate: {error}"
            ))
        })?;
        entities += prefab.len();
        count += 1;
    }
    Ok(CliOutcome {
        exit_code: 0,
        stdout: format!("prefab: ok prefabs={count} entities={entities}\n"),
    })
}

/// `prefab instantiate --library <file> --scene <file> --prefab <name> --out <file> [--parent <id>]`.
pub(super) fn cmd_prefab_instantiate(args: &[String]) -> Result<CliOutcome, CliError> {
    let parsed = parse_flags(
        args,
        &["--library", "--scene", "--prefab", "--out", "--parent"],
        "prefab instantiate",
    )?;
    if let Some(extra) = parsed.positionals.first() {
        return Err(CliError::usage(format!(
            "prefab instantiate takes no positional arguments (found {extra:?})"
        )));
    }
    let library_path = parsed
        .single("--library")?
        .ok_or_else(|| CliError::usage("prefab instantiate needs --library <file>"))?;
    let scene_path = parsed
        .single("--scene")?
        .ok_or_else(|| CliError::usage("prefab instantiate needs --scene <file>"))?;
    let prefab_name = parsed
        .single("--prefab")?
        .ok_or_else(|| CliError::usage("prefab instantiate needs --prefab <name>"))?;
    let out_path = parsed
        .single("--out")?
        .ok_or_else(|| CliError::usage("prefab instantiate needs --out <file>"))?;
    if library_path.is_empty()
        || scene_path.is_empty()
        || prefab_name.is_empty()
        || out_path.is_empty()
    {
        return Err(CliError::usage(
            "prefab instantiate options need non-empty values",
        ));
    }
    let parent = match parsed.single("--parent")? {
        None => None,
        Some(token) => Some(parse_parent_token(&token)?),
    };
    for input in [&scene_path, &library_path] {
        if paths_same(Path::new(input), Path::new(&out_path)) {
            return Err(CliError::operation(format!(
                "prefab instantiate output {out_path} must differ from input file {input}"
            )));
        }
    }
    let library = load_prefab_library(&library_path)?;
    let template = library.get(&prefab_name).ok_or_else(|| {
        CliError::operation(format!(
            "prefab {prefab_name:?} does not exist in {library_path}"
        ))
    })?;
    let mut document = SceneDocument::open(&scene_path)
        .map_err(|error| CliError::operation(format!("{scene_path}: {error}")))?;
    let report = document
        .apply(SceneEditCommand::InstantiatePrefab {
            prefab: template.clone(),
            parent,
            root_local_override: None,
        })
        .map_err(|error| CliError::operation(format!("prefab instantiate failed: {error}")))?;
    let crate::SceneCommandOutcome::Instantiated { root, entities } = report.outcome else {
        return Err(CliError::operation(
            "prefab instantiate produced an unexpected outcome",
        ));
    };
    let text = document
        .scene()
        .try_to_text()
        .map_err(|error| CliError::operation(format!("scene text: {error}")))?;
    write_output_file(&out_path, &text)?;
    Ok(CliOutcome {
        exit_code: 0,
        stdout: format!(
            "prefab: ok prefab={prefab_name} root={root} entities={} out={out_path}\n",
            entities.len()
        ),
    })
}

/// Parses `--parent`: a canonical non-zero decimal entity id.
pub(super) fn parse_parent_token(token: &str) -> Result<EntityId, CliError> {
    let raw: u64 = token.parse().map_err(|_| {
        CliError::usage(format!(
            "invalid --parent {token:?} (expected a positive entity id)"
        ))
    })?;
    if raw == 0 || raw.to_string() != token {
        return Err(CliError::usage(format!(
            "invalid --parent {token:?} (expected a canonical positive entity id)"
        )));
    }
    EntityId::new(raw).ok_or_else(|| {
        CliError::usage(format!(
            "invalid --parent {token:?} (expected a positive entity id)"
        ))
    })
}
