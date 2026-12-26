//! `merge` and `refs` sub-commands.
//!
//! Split out of `cli.rs` in round 107; same code, own module.

use super::*;

/// `merge --base <file> --ours <file> --theirs <file> --out <file> [--prefer ...]`.
pub(super) fn cmd_merge(args: &[String]) -> Result<CliOutcome, CliError> {
    let parsed = parse_flags(
        args,
        &[
            "--base",
            "--ours",
            "--theirs",
            "--out",
            "--prefer",
            "--patch-out",
            "--schema",
            "--schema-policy",
        ],
        "merge",
    )?;
    if let Some(extra) = parsed.positionals.first() {
        return Err(CliError::usage(format!(
            "merge takes no positional arguments (found {extra:?})"
        )));
    }
    let base_path = parsed
        .single("--base")?
        .ok_or_else(|| CliError::usage("merge needs --base <file>"))?;
    let ours_path = parsed
        .single("--ours")?
        .ok_or_else(|| CliError::usage("merge needs --ours <file>"))?;
    let theirs_path = parsed
        .single("--theirs")?
        .ok_or_else(|| CliError::usage("merge needs --theirs <file>"))?;
    let out_path = parsed
        .single("--out")?
        .ok_or_else(|| CliError::usage("merge needs --out <file>"))?;
    let preference = match parsed.single("--prefer")?.as_deref() {
        None => MergePreference::Unresolved,
        Some("ours") => MergePreference::Ours,
        Some("theirs") => MergePreference::Theirs,
        Some(other) => {
            return Err(CliError::usage(format!(
                "invalid --prefer {other:?} (expected ours or theirs)"
            )))
        }
    };
    let patch_out = parsed.single("--patch-out")?;
    let schema_file = parsed.single("--schema")?;
    let policy = parse_schema_policy(
        parsed.single("--schema-policy")?.as_deref(),
        schema_file.is_some(),
    )?;
    if out_path.is_empty() {
        return Err(CliError::usage("--out needs a non-empty file path"));
    }
    if patch_out.as_deref() == Some("") {
        return Err(CliError::usage("--patch-out needs a non-empty file path"));
    }
    if schema_file.as_deref() == Some("") {
        return Err(CliError::usage("--schema needs a non-empty file path"));
    }
    for input in [&base_path, &ours_path, &theirs_path] {
        if paths_same(Path::new(input), Path::new(&out_path)) {
            return Err(CliError::operation(format!(
                "merge output {out_path} must differ from input file {input}"
            )));
        }
    }
    if let Some(patch_out) = &patch_out {
        for input in [&base_path, &ours_path, &theirs_path, &out_path] {
            if paths_same(Path::new(input), Path::new(patch_out)) {
                return Err(CliError::operation(format!(
                    "merge patch output {patch_out} must differ from file {input}"
                )));
            }
        }
    }
    let schema = match &schema_file {
        Some(file) => Some((load_schema_file(file)?, policy)),
        None => None,
    };

    let base = load_scene_file(&base_path)?;
    let ours = load_scene_file(&ours_path)?;
    let theirs = load_scene_file(&theirs_path)?;
    if let Some((registry, policy)) = &schema {
        for (file, scene) in [
            (&base_path, &base),
            (&ours_path, &ours),
            (&theirs_path, &theirs),
        ] {
            registry
                .validate_scene(scene, policy.allow_unknown)
                .map_err(|error| CliError::operation(format!("{file}: schema: {error}")))?;
        }
    }
    let result = merge_scenes_via_patch(&base, &ours, &theirs, preference)
        .map_err(|error| CliError::operation(format!("merge failed: {error}")))?;
    let merge = result.merge;

    let mut stdout = String::new();
    if !merge.conflicts.is_empty() && preference == MergePreference::Unresolved {
        for conflict in &merge.conflicts {
            let _ = writeln!(
                stdout,
                "conflict entity={} {}",
                conflict.entity,
                format_conflict_kind(&conflict.kind)
            );
        }
        let _ = writeln!(
            stdout,
            "merge: unresolved conflicts={}",
            merge.conflicts.len()
        );
        return Ok(CliOutcome {
            exit_code: 1,
            stdout,
        });
    }

    if let Some((registry, policy)) = &schema {
        registry
            .validate_scene(&merge.scene, policy.allow_unknown)
            .map_err(|error| {
                CliError::operation(format!("merge result violates schema: {error}"))
            })?;
    }
    let text = merge
        .scene
        .try_to_text()
        .map_err(|error| CliError::operation(format!("merge result: {error}")))?;
    write_output_file(&out_path, &text)?;
    if let Some(patch_out) = &patch_out {
        let patch_text = result
            .patch
            .try_to_text()
            .map_err(|error| CliError::operation(format!("merge patch: {error}")))?;
        write_output_file(patch_out, &patch_text)?;
    }
    let _ = writeln!(
        stdout,
        "merge: ok conflicts={} ours={} theirs={}",
        merge.conflicts.len(),
        merge.applied_from_ours,
        merge.applied_from_theirs
    );
    if let Some(patch_out) = &patch_out {
        let _ = writeln!(stdout, "merge: patch written={patch_out}");
    }
    Ok(CliOutcome {
        exit_code: 0,
        stdout,
    })
}

/// `refs <file>... [--component <name>]... [--asset <value>] [--cook-manifest ... --cache ...] [--guid <guid>]`.
pub(super) fn cmd_refs(args: &[String]) -> Result<CliOutcome, CliError> {
    let parsed = parse_flags(
        args,
        &[
            "--component",
            "--asset",
            "--guid",
            "--cook-manifest",
            "--cache",
        ],
        "refs",
    )?;
    if parsed.positionals.is_empty() {
        return Err(CliError::usage("refs needs at least one scene file"));
    }
    let components = parsed.many("--component");
    let rules = if components.is_empty() {
        AssetRefRules::default()
    } else {
        AssetRefRules::new(components)
            .map_err(|error| CliError::usage(format!("invalid --component: {error}")))?
    };
    let asset_flag = parsed.single("--asset")?;
    let guid_flag = parsed.single("--guid")?;
    let manifest_flag = parsed.single("--cook-manifest")?;
    let cache_flag = parsed.single("--cache")?;
    if asset_flag.is_some() && guid_flag.is_some() {
        return Err(CliError::usage("--asset and --guid cannot be combined"));
    }
    if manifest_flag.is_some() != cache_flag.is_some() {
        return Err(CliError::usage(
            "--cook-manifest and --cache must be given together",
        ));
    }
    if guid_flag.is_some() && manifest_flag.is_none() {
        return Err(CliError::usage(
            "--guid requires --cook-manifest <manifest> and --cache <dir>",
        ));
    }
    if manifest_flag.as_deref() == Some("") || cache_flag.as_deref() == Some("") {
        return Err(CliError::usage(
            "--cook-manifest and --cache need non-empty paths",
        ));
    }
    let guid_target = match &guid_flag {
        Some(guid) => Some(canonical_guid_text(guid).ok_or_else(|| {
            CliError::usage(format!(
                "invalid --guid {guid:?} (expected 32 hex digits or a hyphenated GUID)"
            ))
        })?),
        None => None,
    };
    let target = asset_flag.map(|value| match value.parse::<u64>() {
        Ok(number) => AssetRefTarget::Number(number),
        Err(_) => AssetRefTarget::Text(value),
    });
    let lookup = match (&manifest_flag, &cache_flag) {
        (Some(manifest), Some(cache)) => Some(
            CookedAssetLookup::load(cache.clone(), Path::new(manifest))
                .map_err(|error| CliError::operation(format!("{manifest}: {error}")))?,
        ),
        _ => None,
    };
    let mut rows: Vec<(String, SceneAssetRef)> = Vec::new();
    for file in &parsed.positionals {
        let scene = load_scene_file(file)?;
        let refs = scan_scene_asset_refs(&scene, &rules)
            .map_err(|error| CliError::operation(format!("{file}: {error}")))?;
        for reference in refs {
            if let Some(guid_target) = &guid_target {
                let matches = lookup
                    .as_ref()
                    .and_then(|lookup| lookup.resolve_value(&reference.value))
                    .is_some_and(|resolution| resolution.guid == *guid_target);
                if !matches {
                    continue;
                }
            } else if let Some(target) = &target {
                if !reference.matches(target) {
                    continue;
                }
            }
            rows.push((file.clone(), reference));
        }
    }
    rows.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then(left.1.entity.cmp(&right.1.entity))
            .then(left.1.component.cmp(&right.1.component))
    });
    let mut stdout = String::new();
    match &lookup {
        None => {
            for (file, reference) in &rows {
                let _ = writeln!(
                    stdout,
                    "{file}:{}:{}={}",
                    reference.entity,
                    reference.component,
                    format_ref_value(&reference.value)
                );
            }
            let _ = writeln!(stdout, "refs: matches={}", rows.len());
            Ok(CliOutcome {
                exit_code: 0,
                stdout,
            })
        }
        Some(lookup) => {
            let mut resolved = 0usize;
            let mut unresolved = 0usize;
            for (file, reference) in &rows {
                let _ = write!(
                    stdout,
                    "{file}:{}:{}={}",
                    reference.entity,
                    reference.component,
                    format_ref_value(&reference.value)
                );
                match lookup.resolve_value(&reference.value) {
                    Some(resolution) => {
                        resolved += 1;
                        let _ = writeln!(
                            stdout,
                            " guid={} artifacts={}",
                            resolution.guid,
                            format_cooked_artifacts(&resolution)
                        );
                    }
                    None => {
                        unresolved += 1;
                        stdout.push_str(" unresolved\n");
                    }
                }
            }
            let _ = writeln!(
                stdout,
                "refs: matches={} resolved={resolved} unresolved={unresolved}",
                rows.len()
            );
            Ok(CliOutcome {
                exit_code: if unresolved > 0 { 1 } else { 0 },
                stdout,
            })
        }
    }
}
