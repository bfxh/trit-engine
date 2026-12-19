//! Command-line front end for the asset tooling (`trit-cook` binary).
//!
//! [`run`] takes the argument list **without** the program name and returns a
//! [`CliOutcome`] on success or a [`CliError`] on failure; the binary in
//! `src/bin/trit-cook.rs` prints the outcome and exits with its code.
//!
//! # Exit codes
//!
//! - `0`: command completed with no pending work.
//! - `1`: benign non-zero outcome reported in [`CliOutcome::exit_code`]:
//!   `check --fail-on-change` found added/modified/removed assets, or
//!   `validate-scene` found scene asset issues. The report is printed to
//!   stdout and no [`CliError`] is returned.
//! - `2`: [`CliError::Usage`] (missing/unknown subcommand, unknown flag,
//!   missing flag value, invalid GUID/component argument, unexpected
//!   positional argument).
//! - `1`: [`CliError::Operation`] (project, manifest, cache, scene or I/O
//!   failure). The error text is printed to stderr by the binary.
//!
//! # Subcommands
//!
//! Every command except `help` requires `--project <file>`. Options accept both
//! `--flag value` and `--flag=value`. Paths inside the project configuration
//! are resolved relative to the directory containing the project file (see
//! [`crate::project`]); the CLI never relies on implicit paths.
//!
//! - `cook --project <file>`: cooks every asset in the project into the cache
//!   and saves the manifest. Prints
//!   `cook: cooked=<n> reused=<n> artifacts_written=<n> bytes_written=<n> manifest=<path>`.
//! - `check --project <file> [--fail-on-change]`: compares the project sources
//!   with the existing manifest (which must exist). Prints
//!   `check: added=<n> modified=<n> removed=<n> affected=<n>` followed by
//!   `  added <guid>`, `  modified <guid>`, `  removed <guid>` and
//!   `  affected <guid>` lines. With `--fail-on-change` and any added,
//!   modified or removed asset the outcome exit code is `1`.
//! - `bundle --project <file> --out <file> <root-guid>...`: builds the
//!   transitive bundle for the root GUIDs, verifies every blob against the
//!   cache (a cache failure aborts before touching `--out`), then writes the
//!   bundle atomically. Prints
//!   `bundle: roots=<n> assets=<n> blobs=<n> total_bytes=<n> out=<path>`.
//! - `verify --project <file>`: verifies every manifest artifact against the
//!   cache. Prints `verify: assets=<n> artifacts=<n> total_bytes=<n>`.
//! - `validate-scene --project <file> --scene <file> [--component <name>]...`:
//!   loads the verified runtime asset library, parses the scene file and checks
//!   the selected components (default: `render.asset` and `asset`). With no
//!   issues prints `validate-scene: ok entities=<n> components=<n>` and exits
//!   `0`; otherwise prints one
//!   `scene asset issue: entity=<id> component=<name> problem=<text>` line per
//!   issue and returns exit code `1`.
//! - `watch --project <file> [--once | --polls <n>] [--sleep-ms <n>]`:
//!   creates a [`LiveProjectRuntime`] and polls it `--polls` times (default
//!   `1`; `--once` is an alias for one poll), sleeping `--sleep-ms`
//!   milliseconds between polls (default `0`, maximum `3600000`; never after
//!   the last poll). Each poll prints one summary line:
//!   `watch: poll=<i> no changes` when nothing changed, or
//!   `watch: poll=<i> changed=<n> added=<a> modified=<m> removed=<r>
//!   affected=<f> cooked=<c> reused=<u> reload_added=<ra> reload_updated=<ru>
//!   reload_removed=<rr> manifest_saved=<bool>` followed by indented
//!   `  added <guid>`, `  modified <guid>`, `  removed <guid>`,
//!   `  affected <guid>`, `  cooked <guid>` and `  reused <guid>` detail lines
//!   (where `changed` is `added + modified + removed`). A runtime or poll
//!   failure is an operation error (exit code `1`); after all polls complete
//!   the command exits `0`.
//! - `help`, `--help`, `-h`: prints usage and exits `0`. No arguments or an
//!   unknown subcommand is a usage error (exit code `2`).
//!
//! # External importers
//!
//! `cook`, `check` and `watch` accept a repeatable global option
//! `--external-importer <name>=<program>` (both `--external-importer value`
//! and `--external-importer=value`, and it may appear before or after the
//! subcommand). The value is split at the first `=`: `<name>` must be a valid
//! `ImporterId` and `<program>` is the helper executable path (it may contain
//! `=`, spaces or backslashes; it is passed to the OS unchanged and is not
//! required to exist until an import runs). Each pair registers an
//! [`crate::external::ExternalImporter`] (protocol version `1`, name = the
//! registered name) into the registry used for cooking / change detection /
//! live reload. `check` therefore compares importer versions and availability
//! with the external importers registered, and `watch` uses them for every
//! poll.
//!
//! An empty or malformed specification, an empty or invalid name, an empty
//! program path, a duplicate name on the command line, a name already taken
//! by a built-in importer, or `--external-importer` given to any other
//! subcommand is a usage error (exit code `2`). A helper program that cannot
//! be spawned or fails during an import surfaces later as an operation error
//! (exit code `1`) through `CookError::Importer`.

use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use trit_cook::{
    cook_with_options, detect_changes_with_registry, AssetGuid, CookCache, CookManifest,
    CookOptions, ImporterId, ImporterRegistry,
};
use trit_scene::Scene;

use crate::bundle::{verify_bundle, verify_manifest_cache, write_bundle_file};
use crate::external::register_external_importers;
use crate::fsutil::{read_limited, FsError, LimitedRead};
use crate::importers::builtin_registry;
use crate::live::LiveProjectRuntime;
use crate::project::{ProjectConfig, ResolvedPaths};
use crate::runtime_library::RuntimeAssetLibrary;
use crate::validate::{validate_scene_assets, SceneAssetRules};

/// Result of a successful CLI run (including benign exit code `1` outcomes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliOutcome {
    /// Process exit code: `0` for success, `1` for pending changes or scene
    /// asset issues.
    pub exit_code: i32,
    /// Complete text to print to stdout (ends with a newline when non-empty).
    pub stdout: String,
}

/// A CLI failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliError {
    /// Invalid command line (exit code `2`).
    Usage(String),
    /// A command operation failed (exit code `1`).
    Operation(String),
}

impl CliError {
    /// Process exit code for this error: `2` for usage errors, `1` otherwise.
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
            Self::Operation(message) => write!(f, "error: {message}"),
        }
    }
}

impl std::error::Error for CliError {}

/// Maximum accepted value of `watch --polls`.
const MAX_WATCH_POLLS: u64 = 1_000_000;

/// Maximum accepted value of `watch --sleep-ms`.
const MAX_WATCH_SLEEP_MS: u64 = 3_600_000;

const USAGE: &str = "\
trit-cook - deterministic asset cooking CLI

USAGE:
  trit-cook help | --help
  trit-cook cook --project <file> [--external-importer <name>=<program>]...
  trit-cook check --project <file> [--fail-on-change] [--external-importer <name>=<program>]...
  trit-cook bundle --project <file> --out <file> <root-guid>...
  trit-cook verify --project <file>
  trit-cook validate-scene --project <file> --scene <file> [--component <name>]...
  trit-cook watch --project <file> [--once | --polls <n>] [--sleep-ms <n>] [--external-importer <name>=<program>]...

Options accept both `--flag value` and `--flag=value`.
--external-importer may be repeated and may appear before or after the subcommand;
it registers an external TRITIMP1 importer program for cook, check and watch.
watch polls --polls times (default 1; --once means one poll) and sleeps
--sleep-ms milliseconds between polls (default 0, maximum 3600000).
Relative paths in the project file resolve against the project file directory.
Exit codes: 0 success, 1 operation errors or pending changes/scene asset issues, 2 usage error.
";

/// Runs the CLI with arguments that do not include the program name.
pub fn run(args: &[String]) -> Result<CliOutcome, CliError> {
    let (raw_external, args) = extract_external_importers(args)?;
    let Some(first) = args.first() else {
        return Err(usage("missing subcommand; run 'trit-cook help' for usage"));
    };
    let rest = args.get(1..).unwrap_or(&[]);
    if !raw_external.is_empty() && !matches!(first.as_str(), "cook" | "check" | "watch") {
        return Err(usage(format!(
            "option --external-importer is not supported by subcommand {first:?}"
        )));
    }
    match first.as_str() {
        "help" | "--help" | "-h" => {
            if let Some(extra) = rest.first() {
                return Err(usage(format!(
                    "unexpected argument {extra:?} after {first}"
                )));
            }
            Ok(CliOutcome {
                exit_code: 0,
                stdout: USAGE.to_string(),
            })
        }
        "cook" => cmd_cook(rest, &raw_external),
        "check" => cmd_check(rest, &raw_external),
        "bundle" => cmd_bundle(rest),
        "verify" => cmd_verify(rest),
        "validate-scene" => cmd_validate_scene(rest),
        "watch" => cmd_watch(rest, &raw_external),
        other => Err(usage(format!(
            "unknown subcommand {other:?}; run 'trit-cook help' for usage"
        ))),
    }
}

/// Removes every `--external-importer` occurrence (global option) from `args`
/// and returns the raw specification values alongside the remaining
/// arguments.
fn extract_external_importers(args: &[String]) -> Result<(Vec<String>, Vec<String>), CliError> {
    let mut specs: Vec<String> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    let mut index = 0usize;
    while let Some(arg) = args.get(index) {
        index += 1;
        if arg == "--external-importer" {
            let Some(value) = args.get(index) else {
                return Err(usage("option --external-importer requires a value"));
            };
            index += 1;
            if value.is_empty() {
                return Err(usage(
                    "option --external-importer requires a non-empty value",
                ));
            }
            specs.push(value.clone());
        } else if let Some(value) = arg.strip_prefix("--external-importer=") {
            if value.is_empty() {
                return Err(usage(
                    "option --external-importer requires a non-empty value",
                ));
            }
            specs.push(value.to_string());
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((specs, rest))
}

fn parse_external_specs(raw: &[String]) -> Result<Vec<(String, PathBuf)>, CliError> {
    let mut specs: Vec<(String, PathBuf)> = Vec::new();
    for spec in raw {
        let Some((name, program)) = spec.split_once('=') else {
            return Err(usage(format!(
                "invalid --external-importer {spec:?}: expected <name>=<program>"
            )));
        };
        if name.is_empty() {
            return Err(usage(format!(
                "invalid --external-importer {spec:?}: importer name must not be empty"
            )));
        }
        if let Err(error) = ImporterId::new(name) {
            return Err(usage(format!(
                "invalid --external-importer name {name:?}: {error}"
            )));
        }
        if program.is_empty() {
            return Err(usage(format!(
                "invalid --external-importer {spec:?}: program path must not be empty"
            )));
        }
        if specs.iter().any(|(existing, _)| existing == name) {
            return Err(usage(format!(
                "duplicate --external-importer name {name:?}"
            )));
        }
        specs.push((name.to_string(), PathBuf::from(program)));
    }
    Ok(specs)
}

/// Builds the importer registry: the built-in importers plus the registered
/// external importers. Every argument or registration conflict is a usage
/// error.
fn build_registry(raw_external: &[String]) -> Result<ImporterRegistry, CliError> {
    let specs = parse_external_specs(raw_external)?;
    let mut registry = builtin_registry();
    if !specs.is_empty() {
        register_external_importers(&mut registry, &specs)
            .map_err(|error| usage(format!("cannot register --external-importer: {error}")))?;
    }
    Ok(registry)
}

#[derive(Clone, Copy, Default)]
struct FlagSpec {
    project: bool,
    out: bool,
    scene: bool,
    fail_on_change: bool,
    component: bool,
    once: bool,
    polls: bool,
    sleep_ms: bool,
    positionals: bool,
}

#[derive(Default)]
struct RawArgs {
    project: Option<String>,
    out: Option<String>,
    scene: Option<String>,
    fail_on_change: bool,
    components: Vec<String>,
    once: bool,
    polls: Option<String>,
    sleep_ms: Option<String>,
    positionals: Vec<String>,
}

fn usage(message: impl Into<String>) -> CliError {
    CliError::Usage(message.into())
}

fn operation(message: impl Into<String>) -> CliError {
    CliError::Operation(message.into())
}

fn take_value(
    flag: &str,
    inline: Option<String>,
    args: &[String],
    index: &mut usize,
) -> Result<String, CliError> {
    let value = match inline {
        Some(value) => value,
        None => {
            let Some(value) = args.get(*index) else {
                return Err(usage(format!("option {flag} requires a value")));
            };
            *index += 1;
            value.clone()
        }
    };
    if value.is_empty() {
        return Err(usage(format!("option {flag} requires a non-empty value")));
    }
    Ok(value)
}

fn parse_flags(args: &[String], spec: FlagSpec) -> Result<RawArgs, CliError> {
    let mut raw = RawArgs::default();
    let mut index = 0usize;
    while let Some(arg) = args.get(index) {
        index += 1;
        let (flag, inline) = if arg.starts_with("--") {
            match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (arg.as_str(), None),
            }
        } else {
            (arg.as_str(), None)
        };
        match flag {
            "--project" if spec.project => {
                if raw.project.is_some() {
                    return Err(usage("option --project given more than once"));
                }
                raw.project = Some(take_value(flag, inline, args, &mut index)?);
            }
            "--out" if spec.out => {
                if raw.out.is_some() {
                    return Err(usage("option --out given more than once"));
                }
                raw.out = Some(take_value(flag, inline, args, &mut index)?);
            }
            "--scene" if spec.scene => {
                if raw.scene.is_some() {
                    return Err(usage("option --scene given more than once"));
                }
                raw.scene = Some(take_value(flag, inline, args, &mut index)?);
            }
            "--component" if spec.component => {
                let value = take_value(flag, inline, args, &mut index)?;
                raw.components.push(value);
            }
            "--fail-on-change" if spec.fail_on_change => {
                if inline.is_some() {
                    return Err(usage("option --fail-on-change does not take a value"));
                }
                raw.fail_on_change = true;
            }
            "--once" if spec.once => {
                if inline.is_some() {
                    return Err(usage("option --once does not take a value"));
                }
                raw.once = true;
            }
            "--polls" if spec.polls => {
                if raw.polls.is_some() {
                    return Err(usage("option --polls given more than once"));
                }
                raw.polls = Some(take_value(flag, inline, args, &mut index)?);
            }
            "--sleep-ms" if spec.sleep_ms => {
                if raw.sleep_ms.is_some() {
                    return Err(usage("option --sleep-ms given more than once"));
                }
                raw.sleep_ms = Some(take_value(flag, inline, args, &mut index)?);
            }
            other => {
                if other.starts_with('-') && other != "-" {
                    return Err(usage(format!("unknown option {other:?}")));
                }
                if !spec.positionals {
                    return Err(usage(format!("unexpected positional argument {arg:?}")));
                }
                raw.positionals.push(arg.clone());
            }
        }
    }
    Ok(raw)
}

fn require_project(raw: &RawArgs) -> Result<String, CliError> {
    raw.project
        .clone()
        .ok_or_else(|| usage("missing required option --project <file>"))
}

fn load_project(project_file: &str) -> Result<(ProjectConfig, ResolvedPaths), CliError> {
    let path = PathBuf::from(project_file);
    let config = ProjectConfig::load(&path)
        .map_err(|error| operation(format!("load project {}: {error}", path.display())))?;
    let resolved = config.resolve_paths_for_file(&path);
    Ok((config, resolved))
}

fn load_manifest(path: &Path) -> Result<CookManifest, CliError> {
    CookManifest::load(path)
        .map_err(|error| operation(format!("load manifest {}: {error}", path.display())))
}

fn cmd_cook(args: &[String], external: &[String]) -> Result<CliOutcome, CliError> {
    let raw = parse_flags(
        args,
        FlagSpec {
            project: true,
            ..FlagSpec::default()
        },
    )?;
    let project = require_project(&raw)?;
    let registry = build_registry(external)?;
    let (config, paths) = load_project(&project)?;
    let db = config
        .to_database()
        .map_err(|error| operation(format!("build asset database: {error}")))?;
    let cache = CookCache::open(&paths.cache)
        .map_err(|error| operation(format!("open cache {}: {error}", paths.cache.display())))?;
    let previous = if paths.manifest.exists() {
        Some(load_manifest(&paths.manifest)?)
    } else {
        None
    };
    let options = CookOptions::new(&paths.root)
        .map_err(|error| operation(format!("invalid cook options: {error}")))?;
    let report = cook_with_options(&options, &db, &registry, &cache, previous.as_ref())
        .map_err(|error| operation(format!("cook failed: {error}")))?;
    report.manifest.save(&paths.manifest).map_err(|error| {
        operation(format!(
            "save manifest {}: {error}",
            paths.manifest.display()
        ))
    })?;
    let stdout = format!(
        "cook: cooked={} reused={} artifacts_written={} bytes_written={} manifest={}\n",
        report.cooked.len(),
        report.reused.len(),
        report.artifacts_written,
        report.bytes_written,
        paths.manifest.display()
    );
    Ok(CliOutcome {
        exit_code: 0,
        stdout,
    })
}

fn cmd_check(args: &[String], external: &[String]) -> Result<CliOutcome, CliError> {
    let raw = parse_flags(
        args,
        FlagSpec {
            project: true,
            fail_on_change: true,
            ..FlagSpec::default()
        },
    )?;
    let project = require_project(&raw)?;
    let registry = build_registry(external)?;
    let (config, paths) = load_project(&project)?;
    let db = config
        .to_database()
        .map_err(|error| operation(format!("build asset database: {error}")))?;
    let previous = load_manifest(&paths.manifest)?;
    let changes = detect_changes_with_registry(&paths.root, &db, &registry, &previous)
        .map_err(|error| operation(format!("change detection failed: {error}")))?;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "check: added={} modified={} removed={} affected={}",
        changes.added.len(),
        changes.modified.len(),
        changes.removed.len(),
        changes.affected.len()
    );
    for guid in &changes.added {
        let _ = writeln!(out, "  added {guid}");
    }
    for guid in &changes.modified {
        let _ = writeln!(out, "  modified {guid}");
    }
    for guid in &changes.removed {
        let _ = writeln!(out, "  removed {guid}");
    }
    for guid in &changes.affected {
        let _ = writeln!(out, "  affected {guid}");
    }
    let pending =
        !(changes.added.is_empty() && changes.modified.is_empty() && changes.removed.is_empty());
    let exit_code = if raw.fail_on_change && pending { 1 } else { 0 };
    Ok(CliOutcome {
        exit_code,
        stdout: out,
    })
}

fn cmd_bundle(args: &[String]) -> Result<CliOutcome, CliError> {
    let raw = parse_flags(
        args,
        FlagSpec {
            project: true,
            out: true,
            positionals: true,
            ..FlagSpec::default()
        },
    )?;
    let project = require_project(&raw)?;
    let Some(out_path) = raw.out.clone() else {
        return Err(usage("missing required option --out <file>"));
    };
    if raw.positionals.is_empty() {
        return Err(usage("bundle requires at least one <root-guid> argument"));
    }
    let mut roots: Vec<AssetGuid> = Vec::with_capacity(raw.positionals.len());
    for token in &raw.positionals {
        let guid: AssetGuid = token
            .parse()
            .map_err(|_| usage(format!("invalid root GUID {token:?}")))?;
        roots.push(guid);
    }
    let (_config, paths) = load_project(&project)?;
    let manifest = load_manifest(&paths.manifest)?;
    let cache = CookCache::new(&paths.cache);
    let bundle = manifest
        .bundle(&roots)
        .map_err(|error| operation(format!("build bundle: {error}")))?;
    verify_bundle(&bundle, &cache)
        .map_err(|error| operation(format!("verify bundle against cache: {error}")))?;
    let written = write_bundle_file(&manifest, &roots, Path::new(&out_path))
        .map_err(|error| operation(format!("write bundle {out_path}: {error}")))?;
    let stdout = format!(
        "bundle: roots={} assets={} blobs={} total_bytes={} out={out_path}\n",
        roots.len(),
        written.len(),
        written.artifacts().len(),
        written.total_bytes()
    );
    Ok(CliOutcome {
        exit_code: 0,
        stdout,
    })
}

fn cmd_verify(args: &[String]) -> Result<CliOutcome, CliError> {
    let raw = parse_flags(
        args,
        FlagSpec {
            project: true,
            ..FlagSpec::default()
        },
    )?;
    let project = require_project(&raw)?;
    let (_config, paths) = load_project(&project)?;
    let manifest = load_manifest(&paths.manifest)?;
    let cache = CookCache::new(&paths.cache);
    let artifacts = verify_manifest_cache(&manifest, &cache)
        .map_err(|error| operation(format!("verify manifest cache: {error}")))?;
    let mut total_bytes: u64 = 0;
    for entry in manifest.entries() {
        for artifact in &entry.artifacts {
            total_bytes = total_bytes.saturating_add(artifact.bytes);
        }
    }
    let stdout = format!(
        "verify: assets={} artifacts={} total_bytes={total_bytes}\n",
        manifest.len(),
        artifacts
    );
    Ok(CliOutcome {
        exit_code: 0,
        stdout,
    })
}

fn cmd_validate_scene(args: &[String]) -> Result<CliOutcome, CliError> {
    let raw = parse_flags(
        args,
        FlagSpec {
            project: true,
            scene: true,
            component: true,
            ..FlagSpec::default()
        },
    )?;
    let project = require_project(&raw)?;
    let Some(scene_path) = raw.scene.clone() else {
        return Err(usage("missing required option --scene <file>"));
    };
    let rules = if raw.components.is_empty() {
        SceneAssetRules::default()
    } else {
        SceneAssetRules::new(raw.components.clone())
            .map_err(|error| usage(format!("invalid --component value: {error}")))?
    };
    let (_config, paths) = load_project(&project)?;
    let library = RuntimeAssetLibrary::load(&paths.cache, &paths.manifest)
        .map_err(|error| operation(format!("load asset library: {error}")))?;
    let scene_text = read_scene_text(Path::new(&scene_path))?;
    let scene = Scene::from_text(&scene_text)
        .map_err(|error| operation(format!("parse scene {scene_path}: {error}")))?;
    let issues = validate_scene_assets(&scene, &library, &rules)
        .map_err(|error| operation(format!("validate scene: {error}")))?;
    if issues.is_empty() {
        let stdout = format!(
            "validate-scene: ok entities={} components={}\n",
            scene.len(),
            rules.len()
        );
        return Ok(CliOutcome {
            exit_code: 0,
            stdout,
        });
    }
    let mut out = String::new();
    for issue in &issues {
        let entity = issue.entity;
        let component = &issue.component;
        let problem = &issue.problem;
        let _ = writeln!(
            out,
            "scene asset issue: entity={entity} component={component} problem={problem}"
        );
    }
    Ok(CliOutcome {
        exit_code: 1,
        stdout: out,
    })
}

fn cmd_watch(args: &[String], external: &[String]) -> Result<CliOutcome, CliError> {
    let raw = parse_flags(
        args,
        FlagSpec {
            project: true,
            once: true,
            polls: true,
            sleep_ms: true,
            ..FlagSpec::default()
        },
    )?;
    let project = require_project(&raw)?;
    let polls = match (raw.once, raw.polls.as_deref()) {
        (true, Some(_)) => {
            return Err(usage("options --once and --polls cannot be combined"));
        }
        (true, None) => 1u64,
        (false, Some(value)) => parse_watch_polls(value)?,
        (false, None) => 1u64,
    };
    let sleep_ms = match raw.sleep_ms.as_deref() {
        Some(value) => parse_watch_sleep_ms(value)?,
        None => 0u64,
    };
    let registry = build_registry(external)?;
    let mut runtime = LiveProjectRuntime::new(&project, registry)
        .map_err(|error| operation(format!("watch: open project {project}: {error}")))?;
    let mut out = String::new();
    for round in 1..=polls {
        match runtime.poll() {
            Ok(None) => {
                let _ = writeln!(out, "watch: poll={round} no changes");
            }
            Ok(Some(report)) => {
                let changed = report.changed.added.len()
                    + report.changed.modified.len()
                    + report.changed.removed.len();
                let _ = writeln!(
                    out,
                    "watch: poll={round} changed={changed} added={} modified={} removed={} affected={} cooked={} reused={} reload_added={} reload_updated={} reload_removed={} manifest_saved={}",
                    report.changed.added.len(),
                    report.changed.modified.len(),
                    report.changed.removed.len(),
                    report.changed.affected.len(),
                    report.cooked.len(),
                    report.reused.len(),
                    report.reload.added.len(),
                    report.reload.updated.len(),
                    report.reload.removed.len(),
                    report.manifest_saved
                );
                for guid in &report.changed.added {
                    let _ = writeln!(out, "  added {guid}");
                }
                for guid in &report.changed.modified {
                    let _ = writeln!(out, "  modified {guid}");
                }
                for guid in &report.changed.removed {
                    let _ = writeln!(out, "  removed {guid}");
                }
                for guid in &report.changed.affected {
                    let _ = writeln!(out, "  affected {guid}");
                }
                for guid in &report.cooked {
                    let _ = writeln!(out, "  cooked {guid}");
                }
                for guid in &report.reused {
                    let _ = writeln!(out, "  reused {guid}");
                }
            }
            Err(error) => {
                return Err(operation(format!("watch: poll {round} failed: {error}")));
            }
        }
        if round < polls && sleep_ms > 0 {
            thread::sleep(Duration::from_millis(sleep_ms));
        }
    }
    Ok(CliOutcome {
        exit_code: 0,
        stdout: out,
    })
}

fn parse_watch_polls(value: &str) -> Result<u64, CliError> {
    let polls: u64 = value.parse().map_err(|_| {
        usage(format!(
            "invalid --polls value {value:?}: expected a decimal integer"
        ))
    })?;
    if polls == 0 || polls > MAX_WATCH_POLLS {
        return Err(usage(format!(
            "invalid --polls value {value:?}: expected 1..={MAX_WATCH_POLLS}"
        )));
    }
    Ok(polls)
}

fn parse_watch_sleep_ms(value: &str) -> Result<u64, CliError> {
    let sleep_ms: u64 = value.parse().map_err(|_| {
        usage(format!(
            "invalid --sleep-ms value {value:?}: expected a decimal integer"
        ))
    })?;
    if sleep_ms > MAX_WATCH_SLEEP_MS {
        return Err(usage(format!(
            "invalid --sleep-ms value {value:?}: expected 0..={MAX_WATCH_SLEEP_MS}"
        )));
    }
    Ok(sleep_ms)
}

fn read_scene_text(path: &Path) -> Result<String, CliError> {
    let limit = trit_scene::MAX_TEXT_BYTES;
    let action = "read scene file";
    match read_limited(path, limit, action) {
        Ok(LimitedRead::Found(bytes)) => String::from_utf8(bytes)
            .map_err(|_| operation(format!("scene file {} is not valid UTF-8", path.display()))),
        Ok(LimitedRead::Missing) => Err(operation(format!(
            "scene file {} does not exist",
            path.display()
        ))),
        Ok(LimitedRead::TooLarge) => Err(operation(format!(
            "scene file {} exceeds {limit} bytes",
            path.display()
        ))),
        Err(error) => {
            let FsError::Io {
                action,
                path,
                message,
            } = error;
            Err(operation(format!(
                "I/O error while trying to {action} at {}: {message}",
                path.display()
            )))
        }
    }
}
