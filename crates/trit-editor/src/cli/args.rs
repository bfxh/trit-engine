//! CLI outcome/error types, parsed args and flag / schema parsing.
//!
//! Split out of `cli.rs` in round 107; same code, own module.

use super::*;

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
pub(super) enum FileKind {
    Scene,
    Prefab,
    World,
}

/// A parsed input document.
pub(super) enum ParsedDocument {
    Scene(Scene),
    Prefab(Prefab),
    World(Box<World>),
}

/// Parsed arguments of one subcommand: positionals in order and `(flag, value)`
/// pairs in order (both `--flag value` and `--flag=value` forms).
pub(super) struct ParsedArgs {
    pub(super) positionals: Vec<String>,
    pub(super) flags: Vec<(String, String)>,
}

impl ParsedArgs {
    /// The single value of `name`, `None` when absent, or a usage error when repeated.
    pub(super) fn single(&self, name: &str) -> Result<Option<String>, CliError> {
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
    pub(super) fn many(&self, name: &str) -> Vec<String> {
        self.flags
            .iter()
            .filter(|(flag, _)| flag == name)
            .map(|(_, value)| value.clone())
            .collect()
    }
}

/// Split `args` into positionals and value-taking flags, rejecting unknown
/// options and missing values.
pub(super) fn parse_flags(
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
pub(super) fn parse_kind_flag(value: Option<&str>) -> Result<Option<FileKind>, CliError> {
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
pub(super) fn parse_schema_policy(
    value: Option<&str>,
    has_schema: bool,
) -> Result<SchemaPolicy, CliError> {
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
pub(super) fn load_schema_file(file: &str) -> Result<ComponentRegistry, CliError> {
    let text = fs::read_to_string(file)
        .map_err(|error| CliError::operation(format!("{file}: {error}")))?;
    ComponentRegistry::from_text(&text)
        .map_err(|error| CliError::operation(format!("{file}: invalid schema: {error}")))
}

/// Validate a parsed document against an optional schema registry.
pub(super) fn check_schema(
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
