//! Named prefab library: deterministic storage, nested definitions and
//! versioned text.
//!
//! A [`PrefabLibrary`] maps prefab names (the same rule as [`Prefab::name`]:
//! non-empty, at most [`MAX_PREFAB_NAME_BYTES`] bytes, no control characters)
//! to validated entries in a `BTreeMap`, so iteration and text output are always
//! ordered by name and never depend on insertion order. Two kinds of entries
//! can coexist in one library:
//!
//! - **Flat prefabs** ([`Prefab`]), added with [`PrefabLibrary::add`] or
//!   [`PrefabLibrary::replace`] and read with [`PrefabLibrary::get`] /
//!   [`PrefabLibrary::iter`]. These keep the exact behavior of earlier
//!   versions.
//! - **Nested definitions** ([`NestedPrefabDef`]), added with
//!   [`PrefabLibrary::add_nested_def`] / [`PrefabLibrary::define_nested`] or
//!   inserted/replaced with [`PrefabLibrary::set_nested`] and read with
//!   [`PrefabLibrary::nested`]. A nested definition stores its base [`Prefab`]
//!   (flattened form of the definition's own entities) and a list of
//!   [`NestedPrefabRef`] references to *other library entries* (flat or
//!   nested); it is **not** flattened on storage, so later changes to a
//!   referenced prefab are observed the next time the definition is expanded.
//!
//! [`PrefabLibrary::expand`] resolves any entry into a self-contained flat
//! [`Prefab`]: base entities first, then each reference's expanded entities
//! appended in reference order, recursively. The resulting local ids are
//! contiguous; base local ids `0..base_len` are unchanged, and each reference's
//! expanded entity `k` becomes local `offset + k`, where `offset` is the
//! expanded entity count before that reference. A reference's root attaches to
//! `parent_local` (a local id of the definition's base prefab) after existing
//! children, its optional `root_local_override` replaces/inserts the child
//! root's `transform`, and its `overrides` (keyed by local id inside the
//! child's expanded local space, applied in ascending `(local, component)`
//! order after the root override) replace or insert components on the expanded
//! entities. [`PrefabLibrary::instantiate`] instantiates flat entries directly
//! and nested entries by expanding them first, so all atomicity, event and
//! limit guarantees of [`Prefab::instantiate_at`] apply to both.
//!
//! Validation: a nested definition's references must name entries that exist
//! in the library (forward references are allowed while parsing text), must
//! not form a cycle (including direct self-reference), respect
//! [`MAX_PREFAB_NESTING_DEPTH`], [`MAX_NESTED_PREFAB_REFS`],
//! [`MAX_PREFAB_OVERRIDES_PER_REF`], the prefab entity limit and every
//! prefab structure limit after expansion. Overrides must be strictly ascending
//! by `(local id, component)` with no duplicate keys.
//!
//! # Canonical text
//!
//! Libraries without nested definitions serialize exactly as
//! `trit-prefab-lib 1` (the format handled by [`PrefabLibrary::from_text`]
//! before nested definitions existed):
//!
//! ```text
//! trit-prefab-lib 1
//! prefab
//! name "<escaped>"
//! entity 0
//! parent none
//! component <name> <value>
//! end
//! end
//! ...                       (entries in strictly ascending name order)
//! ```
//!
//! Libraries that contain at least one nested definition serialize as
//! `trit-prefab-lib 2`; entries of both kinds share the same strictly
//! ascending name order:
//!
//! ```text
//! trit-prefab-lib 2
//! nested
//! name "<definition name>"
//! base
//! name "<definition name>"
//! entity 0
//! parent none
//! end
//! end                       (closes the base prefab body)
//! instance <parent_local> "<referenced prefab name>" none|<transform value>
//! override <local id> <component> <value>
//! ...                       (zero or more overrides, ascending key order)
//! ...                       (zero or more instance blocks, stored order)
//! end                       (closes the nested block)
//! prefab
//! name "<escaped>"
//! ...
//! end
//! ```
//!
//! The version is determined by content: a document with `trit-prefab-lib 1`
//! may only contain `prefab` blocks, and a document with `trit-prefab-lib 2`
//! must contain at least one `nested` block (a flat-only library is always
//! written as version 1). Parsing is strict: header, ascending unique names
//! across both kinds, every prefab body, nested reference syntax (canonical
//! integers, quoted names, canonical transform values, strictly ascending
//! override keys), limits, reference existence, cycles and trailing data are
//! all checked before a library is built. A missing final newline is accepted
//! and canonicalized.
//!
//! Nesting also works on stored prefabs without creating a nested definition:
//! [`PrefabLibrary::nest`] (alias [`PrefabLibrary::build_nested`]) embeds one
//! resolved library entry into another and returns the combined flat prefab
//! without changing the library; [`PrefabLibrary::embed_into`] replaces an
//! existing entry with its flattened nested form; [`PrefabLibrary::add_nested`]
//! stores a combined flat prefab under a new name.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::codec::{
    document_lines, encode_escaped_string, encode_value, parse_canonical_u64_token,
    parse_quoted_string_full, parse_value_full, ValueParser,
};
use crate::id::EntityId;
use crate::limits::{
    MAX_ENTITIES, MAX_NESTED_PREFAB_REFS, MAX_PREFAB_LIBRARY_BYTES, MAX_PREFAB_LIBRARY_ENTRIES,
    MAX_PREFAB_NESTING_DEPTH, MAX_PREFAB_OVERRIDES_PER_REF,
};
use crate::prefab::{
    parse_prefab_body, validate_prefab_name, validate_structure, Prefab, PrefabEntity,
    PrefabInstance,
};
use crate::scene::{Scene, SceneError, COMPONENT_TRANSFORM};
use crate::transform::Transform;
use crate::value::{validate_component_name, ComponentValue};

mod codec;
mod library_api;
mod library_io;
mod library_nested;
mod types;

pub(crate) use self::codec::validate_nested_def_local;
use self::codec::*;
use self::types::*;
pub use self::types::{
    NestedPrefabDef, NestedPrefabRef, PrefabComponentOverride, PrefabLibrary,
    PREFAB_LIBRARY_FORMAT_VERSION, PREFAB_LIBRARY_FORMAT_VERSION_V2, PREFAB_LIBRARY_HEADER,
    PREFAB_LIBRARY_HEADER_V2,
};
