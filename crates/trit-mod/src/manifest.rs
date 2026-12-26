//! Manifest (`mod.toml`), IDs, SemVer constraints and API ranges.
//!
//! The manifest is a restricted, valid TOML subset: top-level keys (`id`, `version`, `kind`,
//! `api`, `side`, `authority`, `determinism`, `load_phase`, `entry`), optional `[dependencies]`,
//! `[optional]`, `[conflicts]` tables (`id = "constraint"`) and a `[capabilities]` table with
//! `read`/`write` as string arrays, inline allocation tables (`read = { "world.zone" = true }`)
//! or allocation sub-tables (`[capabilities.read]` / `[capabilities.write]`).
//!
//! Supported TOML: comments, basic strings with `\\ \" \n \t \r` escapes, booleans, arrays
//! (multi-line allowed) and single-line inline tables. Not supported (rejected as syntax
//! errors): literal strings, multi-line strings, numbers, dates, `[[array]]` tables and
//! dotted keys.
//!
//! Version constraints: `*`, exact `=1.2.3` (or bare `1.2.3`, three components required),
//! `^` caret, `~` tilde, and comparisons `>=`, `>`, `<=`, `<` over partial versions
//! (`1`, `1.2`, `1.2.3`), combined by commas as AND. No OR and no guessing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

mod error;
mod fields;
mod id;
mod model;
mod parse;
mod toml;
mod version_req;

pub use self::error::{ManifestError, ManifestErrorCode};
use self::fields::*;
pub use self::id::{ModId, PartialVersion, Version};
pub use self::model::{
    Authority, Capabilities, Determinism, Entry, Kind, LoadPhase, Manifest, Side,
};
pub use self::parse::parse_manifest;
use self::toml::*;
pub use self::version_req::{ApiReq, ApiVersion, Comparator, ConstraintOp, VersionReq};
