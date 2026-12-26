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

mod apply;
mod parse;
mod parse_op;
mod types;

pub use self::apply::apply_script;
pub use self::parse::parse_script;
use self::parse::*;
use self::parse_op::*;
pub use self::types::{
    SceneScript, ScriptCommand, ScriptError, ScriptOp, ScriptReport, SCRIPT_HEADER,
};
