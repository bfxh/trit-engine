//! Headless command line interface for the editor crate.
//!
//! [`run`] takes the arguments after the program name and returns a
//! [`CliOutcome`] (exit code plus standard output) or a [`CliError`] (usage or
//! operation error). The binary in `src/bin/trit-editor.rs` prints the outcome
//! or error and exits with the matching code.
//!
//! # Subcommands
//!
//! - `validate <file>... [--kind auto|scene|prefab|world] [--schema <file>
//!   [--schema-policy allow-unknown|strict]]` — strict validation of scene,
//!   prefab and world files; reports every bad file and continues. With
//!   `--schema` every scene file is also validated against a
//!   `trit-component-schema 1` registry; non-scene files are reported invalid.
//! - `convert (--out-dir <dir> | --out <file>) <file>... [--kind ...]
//!   [--schema <file> [--schema-policy ...]]` — canonicalize files
//!   (`Scene::try_to_text` / `Prefab::try_to_text` / `World::to_scene_text`)
//!   into an output directory (same file name) or a single output file;
//!   refuses to overwrite an input, writes atomically. With `--schema` scene
//!   inputs are validated before the canonical text (which contains the same
//!   components) is written; non-scene inputs fail.
//! - `diff <old> <new> [--patch-out <file>]` — structural diff summary of two
//!   scene files; `--patch-out` additionally writes the `trit-scene-diff 1`
//!   patch turning `old` into `new`.
//! - `merge --base <file> --ours <file> --theirs <file> --out <file>
//!   [--prefer ours|theirs] [--patch-out <file>]
//!   [--schema <file> [--schema-policy ...]]` — three-way merge of scene files;
//!   unresolved conflicts print `conflict entity=<id> ...` lines, write nothing
//!   and exit 1. With `--schema` inputs are validated before merging and the
//!   merged scene is validated before anything is written. `--patch-out`
//!   writes the `trit-scene-diff 1` patch from `ours` to the merged scene.
//! - `refs <file>... [--component <name>]... [--asset <value>]
//!   [--cook-manifest <manifest> --cache <dir>] [--guid <guid>]` — list asset
//!   references in scene files; with a cooked manifest + cache each reference
//!   is resolved to its cooked asset (GUID + artifacts) or marked `unresolved`
//!   (exit code 1 when any matched reference is unresolved); `--guid` lists
//!   references that resolve to a cooked GUID.
//! - `prefab list --library <file>` / `prefab validate --library <file>` /
//!   `prefab instantiate --library <file> --scene <file> --prefab <name>
//!   --out <file> [--parent <id>]` — inspect, validate and instantiate from a
//!   `trit-prefab-lib 1` prefab library.
//! - `apply-script --scene <file> --script <file> --out <file>
//!   [--library <file>] [--schema <file> [--schema-policy ...]]` — replay a
//!   `trit-editor-script 1` command script against a scene document and write
//!   the resulting scene atomically.
//! - `help`, `--help`, `-h` — print usage.
//!
//! Every flag accepts both `--flag value` and `--flag=value`. Unknown options,
//! missing values and repeated single-valued options are usage errors (exit
//! code 2). Operation errors (unreadable or malformed input for `diff`, `merge`,
//! `refs`, `prefab` and `apply-script`, a bad `--schema` file, or failed
//! writes) are reported through [`CliError::Operation`] (exit code 1).
//! `validate` and `convert` never stop at a bad input file: they report it on
//! standard output, keep going and finish with exit code 1.

use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use trit_scene::{
    ComponentRegistry, ComponentValue, EntityId, Prefab, PrefabLibrary, Scene, PREFAB_HEADER,
    SCENE_HEADER,
};
use trit_world::World;

use crate::merge::{
    diff_scenes, encode_component_value, merge_scenes_via_patch, scene_patch, MergeConflictKind,
    MergePreference,
};
use crate::refs::{
    canonical_guid_text, scan_scene_asset_refs, AssetRefRules, AssetRefTarget, AssetRefValue,
    CookedAssetLookup, CookedAssetResolution, SceneAssetRef,
};
use crate::replace_file_atomically;
use crate::scene_command::SceneEditCommand;
use crate::scene_document::{SceneDocument, SchemaPolicy};
use crate::script::{apply_script, SceneScript};

/// Usage text printed by `help`, `--help` and `-h`.
const HELP: &str = "\
trit-editor - headless scene tools

USAGE:
    trit-editor <command> [options]

COMMANDS:
    validate <file>... [--kind auto|scene|prefab|world]
             [--schema <file> [--schema-policy allow-unknown|strict]]
        Strictly validate scene, prefab and world files. --kind auto (default)
        detects the format from the first line: `trit-scene 1`, `trit-prefab 1`
        or a `trit-world` version header (1..=10). Prints
        `validate: ok files=<n> entities=<n>` and exits 0 when every file is
        valid. Bad files are reported as `invalid <file>: <error>` (validation
        continues with the remaining files), followed by
        `validate: failed files=<n> invalid=<m>` and exit code 1. `entities`
        counts scene entities, prefab entities (including the root) and world
        bodies plus statics. With --schema every scene file is also validated
        against the `trit-component-schema 1` registry (non-scene files are
        invalid); --schema-policy defaults to allow-unknown, `strict` rejects
        components without a schema.

    convert (--out-dir <dir> | --out <file>) <file>... [--kind auto|scene|prefab|world]
            [--schema <file> [--schema-policy allow-unknown|strict]]
        Parse each input and write its canonical text (scene and prefab
        `try_to_text`, world `to_scene_text`) atomically. --out-dir writes
        <dir>/<input file name> for every input (creating <dir> if needed);
        --out writes one explicit file and accepts exactly one input. An output
        path that resolves to its input path is refused. With --schema scene
        inputs are validated before writing (non-scene inputs fail). Prints
        `converted <in> -> <out>` per file; failed inputs are reported as
        `failed <in>: <error>` without writing anything, remaining files are
        still processed, and the summary is
        `convert: ok files=<n>` (exit 0) or
        `convert: failed files=<n> converted=<ok> failed=<bad>` (exit 1).

    diff <old> <new> [--patch-out <file>]
        Compare two scene files structurally and print
        `diff: entities_added=<n> entities_removed=<n> components_added=<n> components_modified=<n> components_removed=<n> parent_changes=<n>`
        followed by `diff: identical` when nothing changed. Exits 0.
        --patch-out writes the `trit-scene-diff 1` patch turning old into new
        atomically (creating parent directories) and prints
        `diff: patch written=<file>`; the patch path must differ from both
        inputs.

    merge --base <file> --ours <file> --theirs <file> --out <file>
          [--prefer ours|theirs] [--patch-out <file>]
          [--schema <file> [--schema-policy allow-unknown|strict]]
        Three-way merge of three scene files. Without --prefer, any conflict
        prints one `conflict entity=<id> ...` line per conflict plus
        `merge: unresolved conflicts=<n>`, writes nothing and exits 1. With
        --prefer (or when there are no conflicts) the merged scene is written
        atomically to --out (creating parent directories) and
        `merge: ok conflicts=<n> ours=<n> theirs=<n>` is printed (exit 0).
        --out must differ from every input path; inputs are never modified.
        With --schema the inputs are validated before merging and the merged
        scene is validated before writing. --patch-out writes the
        `trit-scene-diff 1` patch from ours to the merged scene and prints
        `merge: patch written=<file>`; it is not written while conflicts are
        unresolved and must differ from every input and from --out.

    refs <file>... [--component <name>]... [--asset <value>]
         [--cook-manifest <manifest> --cache <dir>] [--guid <guid>]
        Scan scene files for asset references and print
        `<file>:<entity>:<component>=<value>` lines sorted by file, entity id
        and component name, followed by `refs: matches=<n>`. Without
        --component the default rules apply (render.asset, asset, texture,
        model); each --component replaces the default set with the listed
        names. --asset keeps only references matching the value: a decimal u64
        matches numeric references, anything else matches text exactly.
        Zero matches still print `refs: matches=0` and exit 0.
        With --cook-manifest and --cache (both required together) every matched
        reference is resolved through the verified runtime asset library:
        resolved lines append `guid=<guid> artifacts=<label>:<hash>:<bytes>,...`
        (or `artifacts=none`), unresolved lines append `unresolved`, and the
        summary becomes `refs: matches=<n> resolved=<r> unresolved=<u>` with
        exit code 1 when any matched reference is unresolved. --guid requires
        the manifest and cache, cannot be combined with --asset, and lists only
        references that resolve to that GUID (numeric ids mapped to the GUID
        plus matching GUID text); it exits 0.

    prefab list --library <file>
        Load a `trit-prefab-lib 1` library strictly and print one
        `prefab <name> entities=<n>` line per prefab in ascending name order,
        followed by `prefab: list count=<n>`. Exits 0.

    prefab validate --library <file>
        Load a prefab library strictly, round-trip every prefab through its
        canonical prefab text and instantiate it into a fresh scene. Prints
        `prefab: ok prefabs=<n> entities=<n>` and exits 0; a bad library is an
        operation error (exit 1).

    prefab instantiate --library <file> --scene <file> --prefab <name> --out <file> [--parent <id>]
        Instantiate library prefab <name> into the scene and write the result
        atomically to --out (creating parent directories). --parent names an
        optional existing non-zero entity id in the scene. --out must differ
        from --scene and --library. Prints
        `prefab: ok prefab=<name> root=<id> entities=<n> out=<file>`. A missing
        prefab, missing parent or invalid scene writes nothing and is an
        operation error (exit 1); an invalid --parent value is a usage error.

    apply-script --scene <file> --script <file> --out <file>
                 [--library <file>] [--schema <file>]
                 [--schema-policy allow-unknown|strict]
        Replay a `trit-editor-script 1` command script against the scene and
        write the resulting scene atomically to --out (creating parent
        directories). --library supplies the prefab library used by
        `instantiate-library`; --schema attaches a component registry that
        validates the initial scene and every command. --out must differ from
        every input path (scene, script, library, schema). A rejected script
        restores the document and writes nothing (an existing --out file is
        left untouched). Prints `apply-script: ok applied=<n> entities=<n>`.

    help, --help, -h
        Show this help.

OPTIONS:
    --flag value and --flag=value are both accepted.
    Exit codes: 0 success, 1 invalid files / unresolved conflicts / operation
    failure, 2 usage error.
";

/// Result of a successful run: process exit code and standard output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliOutcome {
    /// Process exit code (`0` for success, `1` for reported failures).
    pub exit_code: i32,
    /// Text to print on standard output (may be empty).
    pub stdout: String,
}

/// Why [`run`] could not produce a [`CliOutcome`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliError {
    /// The command line was malformed (unknown command or option, missing or
    /// repeated option, bad option value). Exit code 2.
    Usage(String),
    /// An operation failed fatally (unreadable or malformed input file for
    /// `diff`, `merge`, `refs`, `prefab` or `apply-script`, a bad `--schema`
    /// file, or a failed write). Exit code 1.
    Operation(String),
}

impl CliError {
    /// Build a usage error.
    pub fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    /// Build an operation error.
    pub fn operation(message: impl Into<String>) -> Self {
        Self::Operation(message.into())
    }

    /// Process exit code: `2` for usage errors, `1` for operation errors.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) => 2,
            Self::Operation(_) => 1,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) => write!(f, "usage error: {message}"),
            Self::Operation(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for CliError {}

/// Run one command line (without the program name).
///
/// `args` are the arguments after `argv[0]`: `args[0]` is the subcommand.
/// Empty `args` and unknown subcommands are usage errors. Any `--help` or `-h`
/// argument (or the `help` subcommand) prints the help text and exits 0.
pub fn run(args: &[String]) -> Result<CliOutcome, CliError> {
    if args.is_empty() {
        return Err(CliError::usage(
            "missing command; run `trit-editor help` for usage",
        ));
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") || args[0] == "help" {
        return Ok(CliOutcome {
            exit_code: 0,
            stdout: HELP.to_owned(),
        });
    }
    let command = args[0].as_str();
    let rest = &args[1..];
    match command {
        "validate" => cmd_validate(rest),
        "convert" => cmd_convert(rest),
        "diff" => cmd_diff(rest),
        "merge" => cmd_merge(rest),
        "refs" => cmd_refs(rest),
        "prefab" => cmd_prefab(rest),
        "apply-script" => cmd_apply_script(rest),
        other => Err(CliError::usage(format!(
            "unknown command {other:?}; run `trit-editor help` for usage"
        ))),
    }
}

/// File formats understood by `validate` and `convert`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileKind {
    Scene,
    Prefab,
    World,
}

/// A parsed input document.
enum ParsedDocument {
    Scene(Scene),
    Prefab(Prefab),
    World(Box<World>),
}

/// Parsed arguments of one subcommand: positionals in order and `(flag, value)`
/// pairs in order (both `--flag value` and `--flag=value` forms).
struct ParsedArgs {
    positionals: Vec<String>,
    flags: Vec<(String, String)>,
}

impl ParsedArgs {
    /// The single value of `name`, `None` when absent, or a usage error when repeated.
    fn single(&self, name: &str) -> Result<Option<String>, CliError> {
        let mut values = self
            .flags
            .iter()
            .filter(|(flag, _)| flag == name)
            .map(|(_, value)| value.clone());
        let first = values.next();
        if values.next().is_some() {
            return Err(CliError::usage(format!(
                "option {name} specified more than once"
            )));
        }
        Ok(first)
    }

    /// Every value of the repeatable option `name`, in argument order.
    fn many(&self, name: &str) -> Vec<String> {
        self.flags
            .iter()
            .filter(|(flag, _)| flag == name)
            .map(|(_, value)| value.clone())
            .collect()
    }
}

/// Split `args` into positionals and value-taking flags, rejecting unknown
/// options and missing values.
fn parse_flags(
    args: &[String],
    value_flags: &[&str],
    command: &str,
) -> Result<ParsedArgs, CliError> {
    let mut parsed = ParsedArgs {
        positionals: Vec::new(),
        flags: Vec::new(),
    };
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if let Some(body) = arg.strip_prefix("--") {
            let (name, inline) = match body.split_once('=') {
                Some((name, value)) => (format!("--{name}"), Some(value.to_owned())),
                None => (arg.clone(), None),
            };
            if !value_flags.contains(&name.as_str()) {
                return Err(CliError::usage(format!("{command}: unknown option {name}")));
            }
            let value = match inline {
                Some(value) => {
                    if value.is_empty() {
                        return Err(CliError::usage(format!(
                            "{command}: option {name} needs a value"
                        )));
                    }
                    value
                }
                None => {
                    index += 1;
                    match args.get(index) {
                        Some(value) => value.clone(),
                        None => {
                            return Err(CliError::usage(format!(
                                "{command}: option {name} needs a value"
                            )))
                        }
                    }
                }
            };
            parsed.flags.push((name, value));
        } else if arg.starts_with('-') && arg != "-" {
            return Err(CliError::usage(format!("{command}: unknown option {arg}")));
        } else {
            parsed.positionals.push(arg.clone());
        }
        index += 1;
    }
    Ok(parsed)
}

/// Parse `--kind`: `None` for auto, or an explicit format kind.
fn parse_kind_flag(value: Option<&str>) -> Result<Option<FileKind>, CliError> {
    match value {
        None | Some("auto") => Ok(None),
        Some("scene") => Ok(Some(FileKind::Scene)),
        Some("prefab") => Ok(Some(FileKind::Prefab)),
        Some("world") => Ok(Some(FileKind::World)),
        Some(other) => Err(CliError::usage(format!(
            "invalid --kind {other:?} (expected auto, scene, prefab or world)"
        ))),
    }
}

/// Parse `--schema-policy` given whether `--schema` was supplied.
fn parse_schema_policy(value: Option<&str>, has_schema: bool) -> Result<SchemaPolicy, CliError> {
    match (has_schema, value) {
        (false, Some(_)) => Err(CliError::usage("--schema-policy requires --schema <file>")),
        (_, None) => Ok(SchemaPolicy::default()),
        (_, Some("allow-unknown")) => Ok(SchemaPolicy::allow_unknown()),
        (_, Some("strict")) => Ok(SchemaPolicy::strict()),
        (_, Some(other)) => Err(CliError::usage(format!(
            "invalid --schema-policy {other:?} (expected allow-unknown or strict)"
        ))),
    }
}

/// Read and parse a `trit-component-schema 1` registry file.
fn load_schema_file(file: &str) -> Result<ComponentRegistry, CliError> {
    let text = fs::read_to_string(file)
        .map_err(|error| CliError::operation(format!("{file}: {error}")))?;
    ComponentRegistry::from_text(&text)
        .map_err(|error| CliError::operation(format!("{file}: invalid schema: {error}")))
}

/// Validate a parsed document against an optional schema registry.
fn check_schema(
    document: &ParsedDocument,
    schema: Option<&(ComponentRegistry, SchemaPolicy)>,
) -> Result<(), String> {
    let Some((registry, policy)) = schema else {
        return Ok(());
    };
    match document {
        ParsedDocument::Scene(scene) => registry
            .validate_scene(scene, policy.allow_unknown)
            .map_err(|error| format!("schema: {error}")),
        ParsedDocument::Prefab(_) => {
            Err("schema validation applies to scene files only (found prefab)".to_owned())
        }
        ParsedDocument::World(_) => {
            Err("schema validation applies to scene files only (found world)".to_owned())
        }
    }
}

/// Detect the format from the first line of `text`.
fn detect_kind(text: &str) -> Result<FileKind, String> {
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
fn parse_document(text: &str, kind: FileKind) -> Result<ParsedDocument, String> {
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
fn parsed_entity_count(document: &ParsedDocument) -> usize {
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
fn canonical_text(document: ParsedDocument) -> Result<String, String> {
    match document {
        ParsedDocument::Scene(scene) => scene.try_to_text().map_err(|error| error.to_string()),
        ParsedDocument::Prefab(prefab) => prefab.try_to_text().map_err(|error| error.to_string()),
        ParsedDocument::World(world) => Ok(world.to_scene_text()),
    }
}

/// Read and validate one file; returns its entity count.
fn validate_one(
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
fn cmd_validate(args: &[String]) -> Result<CliOutcome, CliError> {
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
fn cmd_convert(args: &[String]) -> Result<CliOutcome, CliError> {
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
fn convert_one(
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
fn paths_same(left: &Path, right: &Path) -> bool {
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
fn write_output_file(path: &str, text: &str) -> Result<(), CliError> {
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
fn load_scene_file(file: &str) -> Result<Scene, CliError> {
    let text = fs::read_to_string(file)
        .map_err(|error| CliError::operation(format!("{file}: {error}")))?;
    Scene::from_text(&text).map_err(|error| CliError::operation(format!("{file}: {error}")))
}

/// `diff <old> <new> [--patch-out <file>]`.
fn cmd_diff(args: &[String]) -> Result<CliOutcome, CliError> {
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

/// `merge --base <file> --ours <file> --theirs <file> --out <file> [--prefer ...]`.
fn cmd_merge(args: &[String]) -> Result<CliOutcome, CliError> {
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
fn cmd_refs(args: &[String]) -> Result<CliOutcome, CliError> {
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

/// Comma-separated `label:hash:bytes` list, or `none` when empty.
fn format_cooked_artifacts(resolution: &CookedAssetResolution) -> String {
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
fn cmd_prefab(args: &[String]) -> Result<CliOutcome, CliError> {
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
fn load_prefab_library(file: &str) -> Result<PrefabLibrary, CliError> {
    PrefabLibrary::load(file).map_err(|error| CliError::operation(format!("{file}: {error}")))
}

/// Shared positional/`--library` parsing for `prefab list` and `validate`.
fn prefab_library_arg(args: &[String], command: &str) -> Result<String, CliError> {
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
fn cmd_prefab_list(args: &[String]) -> Result<CliOutcome, CliError> {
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
fn cmd_prefab_validate(args: &[String]) -> Result<CliOutcome, CliError> {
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
fn cmd_prefab_instantiate(args: &[String]) -> Result<CliOutcome, CliError> {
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
fn parse_parent_token(token: &str) -> Result<EntityId, CliError> {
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

/// `apply-script --scene <file> --script <file> --out <file> [--library <file>] [--schema <file>]`.
fn cmd_apply_script(args: &[String]) -> Result<CliOutcome, CliError> {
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
fn format_conflict_kind(kind: &MergeConflictKind) -> String {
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
fn format_optional_entity(entity: Option<trit_scene::EntityId>) -> String {
    match entity {
        Some(id) => id.to_string(),
        None => "none".to_owned(),
    }
}

/// `none` or the value in scene text grammar.
fn format_optional_value(value: Option<&ComponentValue>) -> String {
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
fn format_ref_value(value: &AssetRefValue) -> String {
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
