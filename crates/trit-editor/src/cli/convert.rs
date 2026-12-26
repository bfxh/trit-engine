//! Document detection, parsing, validation, conversion and diff helpers.
//!
//! Split out of `cli.rs` in round 107; same code, own module.

use super::*;

/// Detect the format from the first line of `text`.
pub(super) fn detect_kind(text: &str) -> Result<FileKind, String> {
    let first = text.lines().next().unwrap_or("");
    if first == SCENE_HEADER {
        Ok(FileKind::Scene)
    } else if first == PREFAB_HEADER {
        Ok(FileKind::Prefab)
    } else if first.starts_with("trit-world ") {
        Ok(FileKind::World)
    } else {
        Err(format!(
            "unrecognized header {first:?} (expected {SCENE_HEADER:?}, {PREFAB_HEADER:?} or \"trit-world 10\")"
        ))
    }
}

/// Strictly parse `text` as `kind`; errors are formatted for reports.
pub(super) fn parse_document(text: &str, kind: FileKind) -> Result<ParsedDocument, String> {
    match kind {
        FileKind::Scene => Scene::from_text(text)
            .map(ParsedDocument::Scene)
            .map_err(|error| error.to_string()),
        FileKind::Prefab => Prefab::from_text(text)
            .map(ParsedDocument::Prefab)
            .map_err(|error| error.to_string()),
        FileKind::World => World::from_scene_text(text)
            .map(|world| ParsedDocument::World(Box::new(world)))
            .map_err(|error| error.to_string()),
    }
}

/// Count entities in a parsed document for the `validate` summary.
pub(super) fn parsed_entity_count(document: &ParsedDocument) -> usize {
    match document {
        ParsedDocument::Scene(scene) => scene.len(),
        ParsedDocument::Prefab(prefab) => prefab.len(),
        ParsedDocument::World(world) => {
            world.body_count()
                + world
                    .zones()
                    .iter()
                    .map(|zone| zone.statics().len())
                    .sum::<usize>()
        }
    }
}

/// Canonical text of a parsed document, rejecting oversized scene/prefab text.
pub(super) fn canonical_text(document: ParsedDocument) -> Result<String, String> {
    match document {
        ParsedDocument::Scene(scene) => scene.try_to_text().map_err(|error| error.to_string()),
        ParsedDocument::Prefab(prefab) => prefab.try_to_text().map_err(|error| error.to_string()),
        ParsedDocument::World(world) => Ok(world.to_scene_text()),
    }
}

/// Read and validate one file; returns its entity count.
pub(super) fn validate_one(
    file: &str,
    forced: Option<FileKind>,
    schema: Option<&(ComponentRegistry, SchemaPolicy)>,
) -> Result<usize, String> {
    let text = fs::read_to_string(file).map_err(|error| format!("io error: {error}"))?;
    let kind = match forced {
        Some(kind) => kind,
        None => detect_kind(&text)?,
    };
    let document = parse_document(&text, kind)?;
    check_schema(&document, schema)?;
    Ok(parsed_entity_count(&document))
}

/// `validate <file>... [--kind auto|scene|prefab|world] [--schema <file>]`.
pub(super) fn cmd_validate(args: &[String]) -> Result<CliOutcome, CliError> {
    let parsed = parse_flags(args, &["--kind", "--schema", "--schema-policy"], "validate")?;
    if parsed.positionals.is_empty() {
        return Err(CliError::usage("validate needs at least one file"));
    }
    let forced = parse_kind_flag(parsed.single("--kind")?.as_deref())?;
    let schema_file = parsed.single("--schema")?;
    let policy = parse_schema_policy(
        parsed.single("--schema-policy")?.as_deref(),
        schema_file.is_some(),
    )?;
    if schema_file.as_deref() == Some("") {
        return Err(CliError::usage("--schema needs a non-empty file path"));
    }
    let schema = match &schema_file {
        Some(file) => Some((load_schema_file(file)?, policy)),
        None => None,
    };
    let mut stdout = String::new();
    let mut bad = 0usize;
    let mut entities = 0usize;
    let total = parsed.positionals.len();
    for file in &parsed.positionals {
        match validate_one(file, forced, schema.as_ref()) {
            Ok(count) => entities += count,
            Err(message) => {
                bad += 1;
                let _ = writeln!(stdout, "invalid {file}: {message}");
            }
        }
    }
    if bad == 0 {
        let _ = writeln!(stdout, "validate: ok files={total} entities={entities}");
        Ok(CliOutcome {
            exit_code: 0,
            stdout,
        })
    } else {
        let _ = writeln!(
            stdout,
            "validate: failed files={total} invalid={bad} valid={}",
            total - bad
        );
        Ok(CliOutcome {
            exit_code: 1,
            stdout,
        })
    }
}

/// `convert (--out-dir <dir> | --out <file>) <file>... [--kind ...]`.
pub(super) fn cmd_convert(args: &[String]) -> Result<CliOutcome, CliError> {
    let parsed = parse_flags(
        args,
        &[
            "--out-dir",
            "--out",
            "--kind",
            "--schema",
            "--schema-policy",
        ],
        "convert",
    )?;
    if parsed.positionals.is_empty() {
        return Err(CliError::usage("convert needs at least one file"));
    }
    let out_dir = parsed.single("--out-dir")?;
    let out_file = parsed.single("--out")?;
    if out_dir.is_some() && out_file.is_some() {
        return Err(CliError::usage("--out and --out-dir cannot be combined"));
    }
    if out_dir.is_none() && out_file.is_none() {
        return Err(CliError::usage(
            "convert needs --out-dir <dir> or --out <file>",
        ));
    }
    if out_dir.as_deref() == Some("") {
        return Err(CliError::usage("--out-dir needs a non-empty directory"));
    }
    if out_file.as_deref() == Some("") {
        return Err(CliError::usage("--out needs a non-empty file path"));
    }
    if out_file.is_some() && parsed.positionals.len() != 1 {
        return Err(CliError::usage(
            "--out accepts exactly one input file; use --out-dir for batches",
        ));
    }
    let forced = parse_kind_flag(parsed.single("--kind")?.as_deref())?;
    let schema_file = parsed.single("--schema")?;
    let policy = parse_schema_policy(
        parsed.single("--schema-policy")?.as_deref(),
        schema_file.is_some(),
    )?;
    if schema_file.as_deref() == Some("") {
        return Err(CliError::usage("--schema needs a non-empty file path"));
    }
    let schema = match &schema_file {
        Some(file) => Some((load_schema_file(file)?, policy)),
        None => None,
    };

    let mut stdout = String::new();
    let mut converted = 0usize;
    let mut failed = 0usize;
    for file in &parsed.positionals {
        match convert_one(
            file,
            forced,
            out_dir.as_deref(),
            out_file.as_deref(),
            schema.as_ref(),
        ) {
            Ok(output) => {
                converted += 1;
                let _ = writeln!(stdout, "converted {file} -> {}", output.display());
            }
            Err(message) => {
                failed += 1;
                let _ = writeln!(stdout, "failed {file}: {message}");
            }
        }
    }
    if failed == 0 {
        let _ = writeln!(stdout, "convert: ok files={converted}");
        Ok(CliOutcome {
            exit_code: 0,
            stdout,
        })
    } else {
        let _ = writeln!(
            stdout,
            "convert: failed files={} converted={converted} failed={failed}",
            parsed.positionals.len()
        );
        Ok(CliOutcome {
            exit_code: 1,
            stdout,
        })
    }
}

/// Convert one input file; returns the path written.
pub(super) fn convert_one(
    file: &str,
    forced: Option<FileKind>,
    out_dir: Option<&str>,
    out_file: Option<&str>,
    schema: Option<&(ComponentRegistry, SchemaPolicy)>,
) -> Result<PathBuf, String> {
    let text = fs::read_to_string(file).map_err(|error| format!("io error: {error}"))?;
    let kind = match forced {
        Some(kind) => kind,
        None => detect_kind(&text)?,
    };
    let document = parse_document(&text, kind)?;
    check_schema(&document, schema)?;
    let canonical = canonical_text(document)?;
    let output = match (out_dir, out_file) {
        (Some(dir), None) => {
            let name = Path::new(file)
                .file_name()
                .ok_or_else(|| format!("input path {file:?} has no file name"))?;
            Path::new(dir).join(name)
        }
        (None, Some(out)) => PathBuf::from(out),
        _ => return Err("convert needs exactly one of --out-dir or --out".to_owned()),
    };
    if paths_same(Path::new(file), &output) {
        return Err(format!(
            "refusing to overwrite input file {}",
            output.display()
        ));
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| {
                format!("cannot create directory {}: {error}", parent.display())
            })?;
        }
    }
    replace_file_atomically(&output, &canonical)
        .map_err(|error| format!("cannot write {}: {error}", output.display()))?;
    Ok(output)
}

/// Whether `left` and `right` resolve to the same file path.
///
/// Both sides are canonicalized when their parent directory exists; on Windows
/// the comparison is case-insensitive.
pub(super) fn paths_same(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    let canonical = |path: &Path| -> Option<PathBuf> {
        if path.exists() {
            return fs::canonicalize(path).ok();
        }
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = path.file_name()?;
        fs::canonicalize(parent).ok().map(|base| base.join(name))
    };
    match (canonical(left), canonical(right)) {
        (Some(a), Some(b)) => {
            if cfg!(windows) {
                a.as_os_str().to_string_lossy().to_lowercase()
                    == b.as_os_str().to_string_lossy().to_lowercase()
            } else {
                a == b
            }
        }
        _ => false,
    }
}

/// Create parent directories of `path` (when non-empty) and write `text`
/// atomically.
pub(super) fn write_output_file(path: &str, text: &str) -> Result<(), CliError> {
    if let Some(parent) = Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| {
                CliError::operation(format!(
                    "cannot create directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
    }
    replace_file_atomically(Path::new(path), text)
        .map_err(|error| CliError::operation(format!("cannot write {path}: {error}")))
}

/// Read and parse one scene file, naming the file in any error.
pub(super) fn load_scene_file(file: &str) -> Result<Scene, CliError> {
    let text = fs::read_to_string(file)
        .map_err(|error| CliError::operation(format!("{file}: {error}")))?;
    Scene::from_text(&text).map_err(|error| CliError::operation(format!("{file}: {error}")))
}

/// `diff <old> <new> [--patch-out <file>]`.
pub(super) fn cmd_diff(args: &[String]) -> Result<CliOutcome, CliError> {
    let parsed = parse_flags(args, &["--patch-out"], "diff")?;
    if parsed.positionals.len() != 2 {
        return Err(CliError::usage(
            "diff needs exactly two scene files: <old> <new>",
        ));
    }
    let patch_out = parsed.single("--patch-out")?;
    if patch_out.as_deref() == Some("") {
        return Err(CliError::usage("--patch-out needs a non-empty file path"));
    }
    if let Some(patch_out) = &patch_out {
        for input in &parsed.positionals {
            if paths_same(Path::new(input), Path::new(patch_out)) {
                return Err(CliError::operation(format!(
                    "diff patch output {patch_out} must differ from input file {input}"
                )));
            }
        }
    }
    let old = load_scene_file(&parsed.positionals[0])?;
    let new = load_scene_file(&parsed.positionals[1])?;
    let diff = diff_scenes(&old, &new);
    let mut stdout = format!("diff: {diff}\n");
    if diff.is_empty() {
        stdout.push_str("diff: identical\n");
    }
    if let Some(patch_out) = &patch_out {
        let patch = scene_patch(&old, &new);
        let text = patch
            .try_to_text()
            .map_err(|error| CliError::operation(format!("scene patch: {error}")))?;
        write_output_file(patch_out, &text)?;
        let _ = writeln!(stdout, "diff: patch written={patch_out}");
    }
    Ok(CliOutcome {
        exit_code: 0,
        stdout,
    })
}
