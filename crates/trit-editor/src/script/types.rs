//! Script header, errors, commands, ops, script and report records.
//!
//! Split out of `script.rs` in round 107; same code, own module.

use super::*;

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
    pub(super) ops: Vec<ScriptOp>,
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
