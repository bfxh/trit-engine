#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Typed CVar registry, cheat flags, config persistence and console commands.
//!
//! `trit-config` is a pure value library with no I/O beyond explicit
//! save/load calls. It provides three layers:
//!
//! - [`CvarValue`], [`CvarFlags`], [`CvarRange`] and [`CvarDef`]: typed values
//!   (`Bool`, `Int`, finite `Float`, `Text`), semantic formatting and strict
//!   parsing, range constraints (inclusive integer/float bounds, text enum,
//!   text byte limit) and flags (`cheat`, `archive`, `readonly`).
//! - [`CvarRegistry`]: validated registration (names `[a-z0-9_.-]`, 1..=64
//!   bytes, descriptions up to 256 bytes, at most [`MAX_CVARS`] entries),
//!   permission-checked setters with all-or-nothing validation, typed getters,
//!   reset helpers, and a deterministic versioned archive text format
//!   (`trit-cvar-archive 1`) with strict and lenient appliers plus atomic
//!   [`CvarRegistry::save_archive`] / [`CvarRegistry::load_archive`].
//! - [`Console`]: a line interpreter over the registry with quoted/escaped
//!   tokens, `#` comments, aliases with bounded recursion, custom
//!   [`ConsoleCommand`]s and built-in `cvar` / `cvarlist` commands (cvars can
//!   also be queried and set implicitly by typing their name first).
//!
//! # Semantics
//!
//! - **Out-of-range values are rejected, never clamped**, and every failed set
//!   leaves the stored value unchanged.
//! - **Cheat flags** require [`CvarAccess::Cheat`]; read-only cvars reject all
//!   changes (`reset` only restores the already-equal default).
//! - **Archives** contain `archive`-flagged cvars whose value differs from the
//!   default, sorted by name. Strict loading rejects unknown names and is
//!   atomic; lenient loading ignores unknown names and rejects invalid entries
//!   through an [`ArchiveReport`].
//! - **Floats** are finite everywhere in the registry; `-0.0` is folded to
//!   `0.0` and equality compares canonical IEEE-754 bits.
//!
//! ```
//! use trit_config::{CvarAccess, CvarDef, CvarRegistry, CvarValue};
//!
//! let mut registry = CvarRegistry::new();
//! registry
//!     .register(CvarDef::new("game.gravity", CvarValue::Float(800.0), "downward acceleration").with_archive())
//!     .unwrap();
//! registry
//!     .set_from_text("game.gravity", "1200.5", CvarAccess::Normal)
//!     .unwrap();
//! assert_eq!(registry.get_float("game.gravity"), Some(1200.5));
//! let dump = registry.archive_dump();
//! assert!(dump.starts_with("trit-cvar-archive 1\n"));
//! ```

mod console;
mod registry;
mod value;

pub use console::{
    Console, ConsoleCommand, ConsoleContext, ConsoleError, ConsoleOutput, MAX_ALIASES,
    MAX_ALIAS_DEPTH, MAX_ALIAS_EXPANSION_BYTES, MAX_COMMAND_TOKENS, MAX_CONSOLE_COMMANDS,
};
pub use registry::{
    ArchiveReport, ConfigIoError, CvarError, CvarRegistry, ARCHIVE_HEADER, MAX_ARCHIVE_BYTES,
};
pub use value::{
    CvarAccess, CvarDef, CvarFlags, CvarRange, CvarValue, CvarValueError, SetOutcome, MAX_CVARS,
    MAX_CVAR_DESCRIPTION_LEN, MAX_CVAR_NAME_LEN, MAX_CVAR_TEXT_BYTES, MAX_ENUM_VALUES,
};
