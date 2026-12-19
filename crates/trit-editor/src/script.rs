//! Deterministic command scripts for [`crate::SceneDocument`].
//!
//! A script is strict LF-only text with header line `trit-editor-script 1`
//! ([`SCRIPT_HEADER`]). After the header each non-empty line (after trimming
//! leading/trailing ASCII spaces and tabs) is either a comment starting with
//! `#` or one command. Inline comments and raw carriage returns are rejected.
//! Script text is bounded by the same size limit as scene text.
//!
//! # Value grammar
//!
//! Tokens are separated by spaces or tabs. A double-quoted string (`"..."`,
//! with the scene text escapes `\\`, `\"`, `\n`, `\r`, `\t`, `\u{hex}`) may
//! contain spaces; brackets `()`, `[]`, `{}` group a token so canonical
//! component values such as `map{...}` stay one token. Text arguments (names,
//! prefab names, labels) are always quoted strings, or the bare literal `none`
//! where the argument is optional. Component values and transforms use the
//! canonical `trit-scene` component-value grammar (`int:5`, `text:"a"`,
//! `float:1.5`, `vec3i(1,2,3)`, `list[...]`, `map{...}`, `null`, `true`,
//! `false`). A transform is the canonical map with the three keys
//! `rotation_q30`, `scale_q16` and `translation_mm`, exactly as stored in the
//! `transform` component.
//!
//! # Commands
//!
//! ```text
//! spawn <name|none|"text"> <parent|none|id> <transform|none|value>
//! spawn-rich <name|none|"text"> <parent|none|id> <transform|none|value> [<component> <value>]...
//! despawn <entity>
//! set-parent <entity> <parent|none|id>
//! set-transform <entity> <transform>
//! set-name <entity> "text"
//! set-visible <entity> true|false
//! set-component <entity> <component> <value>
//! set-components <entity> [<component> <value>]...
//! remove-component <entity> <component>
//! remove-components <entity> [<component>]...
//! instantiate-library "prefab" <parent|none|id> <transform|none|value>
//! begin "label"
//! commit
//! rollback
//! ```
//!
//! `compose-scene`, `instantiate-prefab` and `capture-prefab` are not supported
//! in scripts and are rejected at parse time with a clear error;
//! `instantiate-library` resolves a prefab name from the optional
//! [`PrefabLibrary`] passed to [`apply_script`].
//!
//! # Replay and atomicity
//!
//! [`apply_script`] executes operations in order through the document's own
//! validated API, so schema enforcement, history and transactions behave
//! exactly as for single commands. When any operation fails (parse-time library
//! errors, document rejection, schema violation or transaction misuse), the
//! document is restored to a full clone taken before the script started: scene
//! text and events, saved baseline and dirty flag, undo and redo stacks,
//! transaction state, selection, registry and schema policy are all exactly as
//! they were before the call.

use std::collections::{BTreeMap, BTreeSet};

use trit_scene::{
    validate_component_name, ComponentValue, EntityId, PrefabLibrary, Scene, Transform,
    MAX_TEXT_BYTES, SCENE_HEADER,
};

use crate::scene_command::{SceneCommandOutcome, SceneEditCommand};
use crate::scene_document::SceneDocument;
use crate::scene_error::SceneDocumentError;

/// Exact script header line.
pub const SCRIPT_HEADER: &str = "trit-editor-script 1";

/// Why a script failed to parse or apply.
#[derive(Debug)]
pub enum ScriptError {
    /// The script text is malformed.
    Parse {
        /// 1-based line number, or `0` for a document-wide failure (for example
        /// an oversized script).
        line: usize,
        /// Description of the problem.
        message: String,
    },
    /// The script used `instantiate-library` but [`apply_script`] was called
    /// without a prefab library.
    MissingLibrary {
        /// Prefab name requested by the script.
        prefab: String,
    },
    /// The prefab library passed to [`apply_script`] has no such prefab.
    UnknownPrefab(String),
    /// A document operation was rejected (command failure, schema violation,
    /// transaction misuse or invalid script history).
    Document(SceneDocumentError),
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse { line, message } => write!(f, "line {line}: {message}"),
            Self::MissingLibrary { prefab } => {
                write!(f, "instantiate-library {prefab:?} needs a prefab library")
            }
            Self::UnknownPrefab(name) => write!(f, "prefab {name:?} is not in the prefab library"),
            Self::Document(error) => write!(f, "scene document: {error}"),
        }
    }
}

impl std::error::Error for ScriptError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Document(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SceneDocumentError> for ScriptError {
    fn from(error: SceneDocumentError) -> Self {
        Self::Document(error)
    }
}

/// One scriptable edit command.
///
/// Mirrors the [`SceneEditCommand`] variants supported by scripts, replacing
/// inline prefab snapshots with a prefab library name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptCommand {
    /// Spawn a new entity, optionally named, parented and given a local transform.
    Spawn {
        /// Optional `name` component text.
        name: Option<String>,
        /// Optional existing parent entity.
        parent: Option<EntityId>,
        /// Optional local transform.
        transform: Option<Transform>,
    },
    /// Spawn a new entity with optional name, parent, transform and components.
    SpawnRich {
        /// Optional `name` component text.
        name: Option<String>,
        /// Optional existing parent entity.
        parent: Option<EntityId>,
        /// Optional local transform.
        transform: Option<Transform>,
        /// Additional components stored in ascending name order.
        components: BTreeMap<String, ComponentValue>,
    },
    /// Remove an existing entity and its descendants.
    Despawn {
        /// Root of the subtree to remove.
        entity: EntityId,
    },
    /// Change an entity's parent, or detach it when `parent` is `None`.
    SetParent {
        /// Entity to move.
        entity: EntityId,
        /// New parent, or `None` for a root.
        parent: Option<EntityId>,
    },
    /// Replace an entity's local transform.
    SetTransform {
        /// Target entity.
        entity: EntityId,
        /// New local transform.
        transform: Transform,
    },
    /// Replace an entity's `name` component.
    SetName {
        /// Target entity.
        entity: EntityId,
        /// New name text.
        name: String,
    },
    /// Set an entity's `visible` component.
    SetVisible {
        /// Target entity.
        entity: EntityId,
        /// New visibility flag.
        visible: bool,
    },
    /// Store one component value under `name`.
    SetComponent {
        /// Target entity.
        entity: EntityId,
        /// Component name.
        name: String,
        /// Component value.
        value: ComponentValue,
    },
    /// Atomically set several components on one entity.
    SetComponents {
        /// Target entity.
        entity: EntityId,
        /// Components to store, applied in ascending name order.
        values: BTreeMap<String, ComponentValue>,
    },
    /// Remove a component that is present on an entity.
    RemoveComponent {
        /// Target entity.
        entity: EntityId,
        /// Component name.
        name: String,
    },
    /// Atomically remove several components from one entity.
    RemoveComponents {
        /// Target entity.
        entity: EntityId,
        /// Component names in application order.
        names: Vec<String>,
    },
    /// Instantiate a prefab looked up by name in the supplied prefab library.
    InstantiateLibrary {
        /// Prefab name in the library.
        prefab: String,
        /// Optional parent for the instantiated root.
        parent: Option<EntityId>,
        /// Optional replacement for the root's local transform.
        root_local_override: Option<Transform>,
    },
}

impl ScriptCommand {
    /// Resolve this script command to a [`SceneEditCommand`].
    ///
    /// `InstantiateLibrary` requires `library`; a missing library yields
    /// [`ScriptError::MissingLibrary`] and an absent name yields
    /// [`ScriptError::UnknownPrefab`]. Every other command converts directly.
    pub fn to_edit_command(
        &self,
        library: Option<&PrefabLibrary>,
    ) -> Result<SceneEditCommand, ScriptError> {
        Ok(match self {
            Self::Spawn {
                name,
                parent,
                transform,
            } => SceneEditCommand::Spawn {
                name: name.clone(),
                parent: *parent,
                transform: *transform,
            },
            Self::SpawnRich {
                name,
                parent,
                transform,
                components,
            } => SceneEditCommand::SpawnRich {
                name: name.clone(),
                parent: *parent,
                transform: *transform,
                components: components.clone(),
            },
            Self::Despawn { entity } => SceneEditCommand::Despawn { entity: *entity },
            Self::SetParent { entity, parent } => SceneEditCommand::SetParent {
                entity: *entity,
                parent: *parent,
            },
            Self::SetTransform { entity, transform } => SceneEditCommand::SetTransform {
                entity: *entity,
                transform: *transform,
            },
            Self::SetName { entity, name } => SceneEditCommand::SetName {
                entity: *entity,
                name: name.clone(),
            },
            Self::SetVisible { entity, visible } => SceneEditCommand::SetVisible {
                entity: *entity,
                visible: *visible,
            },
            Self::SetComponent {
                entity,
                name,
                value,
            } => SceneEditCommand::SetComponent {
                entity: *entity,
                name: name.clone(),
                value: value.clone(),
            },
            Self::SetComponents { entity, values } => SceneEditCommand::SetComponents {
                entity: *entity,
                values: values.clone(),
            },
            Self::RemoveComponent { entity, name } => SceneEditCommand::RemoveComponent {
                entity: *entity,
                name: name.clone(),
            },
            Self::RemoveComponents { entity, names } => SceneEditCommand::RemoveComponents {
                entity: *entity,
                names: names.clone(),
            },
            Self::InstantiateLibrary {
                prefab,
                parent,
                root_local_override,
            } => {
                let library = library.ok_or_else(|| ScriptError::MissingLibrary {
                    prefab: prefab.clone(),
                })?;
                let template = library
                    .get(prefab)
                    .ok_or_else(|| ScriptError::UnknownPrefab(prefab.clone()))?;
                SceneEditCommand::InstantiatePrefab {
                    prefab: template.clone(),
                    parent: *parent,
                    root_local_override: *root_local_override,
                }
            }
        })
    }
}

/// One operation of a parsed script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptOp {
    /// Open a transaction with this label.
    Begin {
        /// 1-based source line.
        line: usize,
        /// Transaction label.
        label: String,
    },
    /// Commit the open transaction.
    Commit {
        /// 1-based source line.
        line: usize,
    },
    /// Roll back the open transaction.
    Rollback {
        /// 1-based source line.
        line: usize,
    },
    /// Apply one edit command.
    Command {
        /// 1-based source line.
        line: usize,
        /// The command to apply.
        command: ScriptCommand,
    },
}

impl ScriptOp {
    /// 1-based source line the operation was parsed from.
    #[must_use]
    pub fn line(&self) -> usize {
        match self {
            Self::Begin { line, .. }
            | Self::Commit { line }
            | Self::Rollback { line }
            | Self::Command { line, .. } => *line,
        }
    }
}

/// A parsed script: an ordered list of [`ScriptOp`]s.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneScript {
    ops: Vec<ScriptOp>,
}

impl SceneScript {
    /// Build a script from already parsed operations.
    #[must_use]
    pub fn new(ops: Vec<ScriptOp>) -> Self {
        Self { ops }
    }

    /// Parse `text` into a script; equivalent to
    /// [`SceneScript::new`]`(`[`parse_script`]`(text)?)`.
    pub fn from_text(text: &str) -> Result<Self, ScriptError> {
        Ok(Self {
            ops: parse_script(text)?,
        })
    }

    /// The operations in execution order.
    #[must_use]
    pub fn ops(&self) -> &[ScriptOp] {
        &self.ops
    }

    /// Number of operations.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Whether the script has no operations (for example header-only text).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Consume the script and return its operations.
    #[must_use]
    pub fn into_ops(self) -> Vec<ScriptOp> {
        self.ops
    }
}

impl From<Vec<ScriptOp>> for SceneScript {
    fn from(ops: Vec<ScriptOp>) -> Self {
        Self { ops }
    }
}

/// Report produced by a successful [`apply_script`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptReport {
    /// Number of edit commands applied (transaction operations are not counted).
    pub applied: usize,
    /// Every entity created by `spawn`, `spawn-rich` and `instantiate-library`,
    /// in creation order (for prefab instantiation: every created entity in
    /// prefab local-id order).
    pub created_entities: Vec<EntityId>,
    /// Number of `commit` operations that recorded an undo entry (a commit with
    /// no net change is not counted).
    pub transactions_committed: usize,
    /// Number of `rollback` operations executed.
    pub transactions_rolled_back: usize,
}

/// Parses script text into its operations.
///
/// Strict parsing rules are documented on the [module](self). The header must
/// be the first line and equal [`SCRIPT_HEADER`]. Comments (lines whose first
/// non-whitespace character is `#`) and blank lines are ignored; the first
/// error stops parsing and reports its 1-based line.
pub fn parse_script(text: &str) -> Result<Vec<ScriptOp>, ScriptError> {
    if text.len() > MAX_TEXT_BYTES {
        return Err(ScriptError::Parse {
            line: 0,
            message: format!(
                "script text of {} bytes exceeds {MAX_TEXT_BYTES} bytes",
                text.len()
            ),
        });
    }
    if let Some(offset) = text.find('\r') {
        let line = text[..offset].bytes().filter(|&byte| byte == b'\n').count() + 1;
        return Err(parse_error(
            line,
            "raw carriage return is not allowed; use the \\r escape inside strings",
        ));
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    let mut lines = body.split('\n');
    let header = lines.next().unwrap_or("");
    if header != SCRIPT_HEADER {
        return Err(parse_error(1, format!("expected header {SCRIPT_HEADER:?}")));
    }
    let mut ops = Vec::new();
    for (index, raw) in lines.enumerate() {
        let line_no = index + 2;
        let trimmed = raw.trim_matches(|ch| ch == ' ' || ch == '\t');
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let tokens = tokenize_line(trimmed).map_err(|message| parse_error(line_no, message))?;
        if tokens.is_empty() {
            continue;
        }
        ops.push(parse_op(&tokens, line_no)?);
    }
    Ok(ops)
}

/// Applies every operation of `script` to `doc` in order.
///
/// Each edit command goes through [`SceneDocument::apply`] (so schema
/// enforcement, history, transactions and selection reconciliation apply) and
/// `begin`/`commit`/`rollback` call the matching document transaction methods.
/// `instantiate-library` commands resolve their prefab in `library`; a missing
/// library or unknown prefab fails.
///
/// The script is atomic: if any operation fails, the document is restored from
/// a clone taken before the script started, so scene text and events, saved
/// baseline and dirty flag, undo/redo stacks, transaction state, selection,
/// registry and schema policy are exactly as before the call. On success the
/// document keeps every change (including an open transaction when the script
/// leaves one open) and the [`ScriptReport`] is returned.
pub fn apply_script(
    doc: &mut SceneDocument,
    script: &SceneScript,
    library: Option<&PrefabLibrary>,
) -> Result<ScriptReport, ScriptError> {
    let backup = doc.clone();
    match run_script(doc, script, library) {
        Ok(report) => Ok(report),
        Err(error) => {
            *doc = backup;
            Err(error)
        }
    }
}

fn run_script(
    doc: &mut SceneDocument,
    script: &SceneScript,
    library: Option<&PrefabLibrary>,
) -> Result<ScriptReport, ScriptError> {
    let mut report = ScriptReport {
        applied: 0,
        created_entities: Vec::new(),
        transactions_committed: 0,
        transactions_rolled_back: 0,
    };
    for op in script.ops() {
        match op {
            ScriptOp::Begin { label, .. } => {
                doc.begin_transaction(label.clone())
                    .map_err(ScriptError::Document)?;
            }
            ScriptOp::Commit { .. } => {
                if doc
                    .commit_transaction()
                    .map_err(ScriptError::Document)?
                    .is_some()
                {
                    report.transactions_committed += 1;
                }
            }
            ScriptOp::Rollback { .. } => {
                doc.rollback_transaction().map_err(ScriptError::Document)?;
                report.transactions_rolled_back += 1;
            }
            ScriptOp::Command { command, .. } => {
                let edit = command.to_edit_command(library)?;
                let outcome = doc.apply(edit).map_err(ScriptError::Document)?;
                report.applied += 1;
                match outcome.outcome {
                    SceneCommandOutcome::Entity(id) => report.created_entities.push(id),
                    SceneCommandOutcome::Instantiated { entities, .. }
                    | SceneCommandOutcome::Composed { entities, .. } => {
                        report.created_entities.extend(entities);
                    }
                    SceneCommandOutcome::Prefab(_) | SceneCommandOutcome::Applied => {}
                }
            }
        }
    }
    Ok(report)
}

fn parse_error(line: usize, message: impl Into<String>) -> ScriptError {
    ScriptError::Parse {
        line,
        message: message.into(),
    }
}

/// Splits one command line into tokens, keeping quoted strings and bracketed
/// groups (`()`, `[]`, `{}`) together even when they contain spaces.
fn tokenize_line(line: &str) -> Result<Vec<String>, String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut in_quotes = false;
    let mut escaped = false;
    let mut closers: Vec<char> = Vec::new();
    for ch in line.chars() {
        if in_quotes {
            current.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            has_token = true;
        } else {
            match ch {
                '"' => {
                    in_quotes = true;
                    current.push(ch);
                    has_token = true;
                }
                '(' => {
                    closers.push(')');
                    current.push(ch);
                    has_token = true;
                }
                '[' => {
                    closers.push(']');
                    current.push(ch);
                    has_token = true;
                }
                '{' => {
                    closers.push('}');
                    current.push(ch);
                    has_token = true;
                }
                ')' | ']' | '}' => {
                    match closers.pop() {
                        Some(expected) if expected == ch => {}
                        _ => return Err(format!("unbalanced {ch:?} in command line")),
                    }
                    current.push(ch);
                    has_token = true;
                }
                ' ' | '\t' => {
                    if closers.is_empty() {
                        if has_token {
                            tokens.push(std::mem::take(&mut current));
                            has_token = false;
                        }
                    } else {
                        current.push(ch);
                        has_token = true;
                    }
                }
                other => {
                    current.push(other);
                    has_token = true;
                }
            }
        }
    }
    if in_quotes {
        return Err("unterminated quoted string".to_owned());
    }
    if !closers.is_empty() {
        return Err("unbalanced brackets in command line".to_owned());
    }
    if has_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Decodes one quoted string token (`"..."` with scene text escapes).
fn decode_quoted_string(token: &str, line: usize) -> Result<String, ScriptError> {
    let mut chars = token.chars();
    if chars.next() != Some('"') {
        return Err(parse_error(
            line,
            format!("expected a quoted string, found {token:?}"),
        ));
    }
    let mut out = String::new();
    loop {
        let Some(ch) = chars.next() else {
            return Err(parse_error(line, "unterminated quoted string"));
        };
        match ch {
            '"' => {
                if chars.next().is_some() {
                    return Err(parse_error(
                        line,
                        format!("trailing characters after quoted string: {token:?}"),
                    ));
                }
                return Ok(out);
            }
            '\\' => {
                let Some(escape) = chars.next() else {
                    return Err(parse_error(line, "unterminated escape sequence"));
                };
                match escape {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        if chars.next() != Some('{') {
                            return Err(parse_error(line, "expected '{' after \\u"));
                        }
                        let mut digits = 0usize;
                        let mut value = 0u32;
                        loop {
                            let Some(next) = chars.next() else {
                                return Err(parse_error(line, "unterminated \\u{...} escape"));
                            };
                            if next == '}' {
                                break;
                            }
                            let Some(digit) = next.to_digit(16) else {
                                return Err(parse_error(
                                    line,
                                    format!("invalid hex digit {next:?} in \\u{{...}} escape"),
                                ));
                            };
                            digits += 1;
                            if digits > 6 {
                                return Err(parse_error(
                                    line,
                                    "\\u{...} escape has more than 6 digits",
                                ));
                            }
                            value = value * 16 + digit;
                        }
                        if digits == 0 {
                            return Err(parse_error(line, "\\u{} escape has no digits"));
                        }
                        let Some(decoded) = char::from_u32(value) else {
                            return Err(parse_error(
                                line,
                                format!("\\u{{{value:x}}} is not a Unicode scalar value"),
                            ));
                        };
                        out.push(decoded);
                    }
                    other => {
                        return Err(parse_error(line, format!("illegal escape \\{other}")));
                    }
                }
            }
            ch if ch.is_control() => {
                return Err(parse_error(
                    line,
                    format!("raw control character U+{:04X} in string", ch as u32),
                ));
            }
            ch => out.push(ch),
        }
    }
}

fn parse_u64_token(token: &str, line: usize, what: &str) -> Result<u64, ScriptError> {
    if token.is_empty() {
        return Err(parse_error(line, format!("{what} is missing")));
    }
    let value: u64 = token
        .parse()
        .map_err(|_| parse_error(line, format!("{what} {token:?} is not a u64")))?;
    if value.to_string() != token {
        return Err(parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(value)
}

fn parse_entity_token(token: &str, line: usize, what: &str) -> Result<EntityId, ScriptError> {
    let raw = parse_u64_token(token, line, what)?;
    EntityId::new(raw).ok_or_else(|| parse_error(line, format!("{what} must be non-zero")))
}

fn parse_optional_entity(
    token: &str,
    line: usize,
    what: &str,
) -> Result<Option<EntityId>, ScriptError> {
    if token == "none" {
        Ok(None)
    } else {
        parse_entity_token(token, line, what).map(Some)
    }
}

fn parse_optional_text(
    token: &str,
    line: usize,
    what: &str,
) -> Result<Option<String>, ScriptError> {
    if token == "none" {
        Ok(None)
    } else {
        decode_quoted_string(token, line)
            .map(Some)
            .map_err(|error| reword_quoted_error(error, what))
    }
}

fn parse_required_text(token: &str, line: usize, what: &str) -> Result<String, ScriptError> {
    decode_quoted_string(token, line).map_err(|error| reword_quoted_error(error, what))
}

fn reword_quoted_error(error: ScriptError, what: &str) -> ScriptError {
    match error {
        ScriptError::Parse { line, message } => parse_error(line, format!("{what}: {message}")),
        other => other,
    }
}

fn parse_component_name_token(token: &str, line: usize) -> Result<String, ScriptError> {
    validate_component_name(token)
        .map_err(|_| parse_error(line, format!("invalid component name {token:?}")))?;
    Ok(token.to_owned())
}

/// Parses one canonical component value using the `trit-scene` value parser by
/// embedding it in a minimal canonical scene text.
fn parse_component_value_token(token: &str, line: usize) -> Result<ComponentValue, ScriptError> {
    if token.is_empty() {
        return Err(parse_error(line, "missing component value"));
    }
    let text = format!(
        "{SCENE_HEADER}\nnext_id 2\nentity 1\nparent none\nchildren\ncomponent probe {token}\nend\n"
    );
    let scene = Scene::from_text(&text).map_err(|error| {
        parse_error(line, format!("invalid component value {token:?}: {error}"))
    })?;
    let probe = EntityId::new(1).expect("literal one is non-zero");
    scene
        .entity(probe)
        .and_then(|entity| entity.component("probe").cloned())
        .ok_or_else(|| parse_error(line, "component value parser produced no value"))
}

fn parse_optional_transform(
    token: &str,
    line: usize,
    what: &str,
) -> Result<Option<Transform>, ScriptError> {
    if token == "none" {
        Ok(None)
    } else {
        parse_transform_token(token, line, what).map(Some)
    }
}

fn parse_transform_token(token: &str, line: usize, what: &str) -> Result<Transform, ScriptError> {
    let value = parse_component_value_token(token, line)?;
    Transform::from_component_value(&value)
        .map_err(|error| parse_error(line, format!("invalid {what}: {error}")))
}

fn parse_bool_token(token: &str, line: usize) -> Result<bool, ScriptError> {
    match token {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(parse_error(
            line,
            format!("expected true or false, found {other:?}"),
        )),
    }
}

fn parse_component_pairs(
    tokens: &[String],
    line: usize,
) -> Result<BTreeMap<String, ComponentValue>, ScriptError> {
    if !tokens.len().is_multiple_of(2) {
        return Err(parse_error(
            line,
            "component arguments must be <name> <value> pairs",
        ));
    }
    let mut values = BTreeMap::new();
    let mut index = 0usize;
    while index < tokens.len() {
        let name = parse_component_name_token(&tokens[index], line)?;
        let value = parse_component_value_token(&tokens[index + 1], line)?;
        if values.insert(name.clone(), value).is_some() {
            return Err(parse_error(
                line,
                format!("duplicate component name {name:?}"),
            ));
        }
        index += 2;
    }
    Ok(values)
}

fn parse_op(tokens: &[String], line: usize) -> Result<ScriptOp, ScriptError> {
    let keyword = tokens[0].as_str();
    let args = &tokens[1..];
    let expect = |text: &str| {
        parse_error(
            line,
            format!("{keyword} expects {text} (found {} arguments)", args.len()),
        )
    };
    match keyword {
        "spawn" => {
            if args.len() != 3 {
                return Err(expect("<name|none|\"text\"> <parent|none|id> <transform|none|value>"));
            }
            let name = parse_optional_text(&args[0], line, "spawn name")?;
            let parent = parse_optional_entity(&args[1], line, "spawn parent")?;
            let transform = parse_optional_transform(&args[2], line, "spawn transform")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::Spawn {
                    name,
                    parent,
                    transform,
                },
            })
        }
        "spawn-rich" => {
            if args.len() < 3 {
                return Err(expect(
                    "<name|none|\"text\"> <parent|none|id> <transform|none|value> [<component> <value>]...",
                ));
            }
            let name = parse_optional_text(&args[0], line, "spawn-rich name")?;
            let parent = parse_optional_entity(&args[1], line, "spawn-rich parent")?;
            let transform = parse_optional_transform(&args[2], line, "spawn-rich transform")?;
            let components = parse_component_pairs(&args[3..], line)?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SpawnRich {
                    name,
                    parent,
                    transform,
                    components,
                },
            })
        }
        "despawn" => {
            if args.len() != 1 {
                return Err(expect("<entity>"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::Despawn { entity },
            })
        }
        "set-parent" => {
            if args.len() != 2 {
                return Err(expect("<entity> <parent|none|id>"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let parent = parse_optional_entity(&args[1], line, "parent")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetParent { entity, parent },
            })
        }
        "set-transform" => {
            if args.len() != 2 {
                return Err(expect("<entity> <transform>"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            if args[1] == "none" {
                return Err(parse_error(line, "set-transform needs a transform value, not none"));
            }
            let transform = parse_transform_token(&args[1], line, "transform")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetTransform { entity, transform },
            })
        }
        "set-name" => {
            if args.len() != 2 {
                return Err(expect("<entity> \"text\""));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let name = parse_required_text(&args[1], line, "set-name name")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetName { entity, name },
            })
        }
        "set-visible" => {
            if args.len() != 2 {
                return Err(expect("<entity> true|false"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let visible = parse_bool_token(&args[1], line)?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetVisible { entity, visible },
            })
        }
        "set-component" => {
            if args.len() != 3 {
                return Err(expect("<entity> <component> <value>"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let name = parse_component_name_token(&args[1], line)?;
            let value = parse_component_value_token(&args[2], line)?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetComponent {
                    entity,
                    name,
                    value,
                },
            })
        }
        "set-components" => {
            if args.is_empty() {
                return Err(expect("<entity> [<component> <value>]..."));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let values = parse_component_pairs(&args[1..], line)?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::SetComponents { entity, values },
            })
        }
        "remove-component" => {
            if args.len() != 2 {
                return Err(expect("<entity> <component>"));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let name = parse_component_name_token(&args[1], line)?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::RemoveComponent { entity, name },
            })
        }
        "remove-components" => {
            if args.is_empty() {
                return Err(expect("<entity> [<component>]..."));
            }
            let entity = parse_entity_token(&args[0], line, "entity")?;
            let mut names = Vec::with_capacity(args.len() - 1);
            let mut seen: BTreeSet<String> = BTreeSet::new();
            for token in &args[1..] {
                let name = parse_component_name_token(token, line)?;
                if !seen.insert(name.clone()) {
                    return Err(parse_error(
                        line,
                        format!("duplicate component name {name:?}"),
                    ));
                }
                names.push(name);
            }
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::RemoveComponents { entity, names },
            })
        }
        "instantiate-library" => {
            if args.len() != 3 {
                return Err(expect("\"prefab\" <parent|none|id> <transform|none|value>"));
            }
            let prefab = parse_required_text(&args[0], line, "prefab name")?;
            let parent = parse_optional_entity(&args[1], line, "parent")?;
            let root_local_override = parse_optional_transform(&args[2], line, "transform")?;
            Ok(ScriptOp::Command {
                line,
                command: ScriptCommand::InstantiateLibrary {
                    prefab,
                    parent,
                    root_local_override,
                },
            })
        }
        "begin" => {
            if args.len() != 1 {
                return Err(expect("\"label\""));
            }
            let label = parse_required_text(&args[0], line, "transaction label")?;
            Ok(ScriptOp::Begin { line, label })
        }
        "commit" => {
            if !args.is_empty() {
                return Err(expect("no arguments"));
            }
            Ok(ScriptOp::Commit { line })
        }
        "rollback" => {
            if !args.is_empty() {
                return Err(expect("no arguments"));
            }
            Ok(ScriptOp::Rollback { line })
        }
        "compose-scene" => Err(parse_error(
            line,
            "compose-scene is not supported in scripts",
        )),
        "instantiate-prefab" => Err(parse_error(
            line,
            "instantiate-prefab is not supported in scripts; use instantiate-library with a prefab library",
        )),
        "capture-prefab" => Err(parse_error(
            line,
            "capture-prefab is not supported in scripts",
        )),
        other => Err(parse_error(
            line,
            format!("unknown script command {other:?}"),
        )),
    }
}
