//! Component schemas and a typed component registry.
//!
//! A [`ComponentSchema`] binds a valid component name to a [`ValueKind`] (an
//! allowed value shape with optional numeric bounds), an optional default value
//! and an advisory `required` flag. [`ComponentRegistry`] stores schemas by
//! name in a `BTreeMap` (sorted, duplicate-free, bounded by
//! [`MAX_COMPONENT_SCHEMAS`]) and validates component values and whole scenes
//! without mutating them.
//!
//! `ValueKind::Vec3i` uses one unified range for all three axes: each axis
//! component must be inside `[min, max]` when the corresponding bound is
//! `Some`. `ValueKind::Float` bounds must be finite and `min <= max`, and
//! values must be actual `Float`s (an `Int` is not accepted for a `Float`
//! schema). `ValueKind::Text { max_bytes }` limits the UTF-8 byte length of a
//! `Text` value; [`MAX_STRING_BYTES`] still applies as a hard upper bound.
//! `ValueKind::Transform` validates the value with
//! [`Transform::from_component_value`]. `ValueKind::Any` accepts every
//! [`ComponentValue`] that passes `ComponentValue::validate`.
//!
//! The `required` flag is advisory metadata for authoring tools: this crate
//! never implicitly requires a component (entities may omit built-in
//! components such as `name`, `visible` or `transform`), so
//! [`ComponentRegistry::validate_scene`] validates the components an entity
//! actually has and does not reject entities missing a `required` schema.
//!
//! Registries serialize as deterministic `trit-component-schema 1` text:
//!
//! ```text
//! trit-component-schema 1
//! component <name>
//! kind <bool|int <min> <max>|float <min> <max>|text <max_bytes>|vec3i <min|none> <max|none>|transform|any>
//! default none|<value>
//! required true|false
//! end
//! ...                         (components in strictly ascending name order)
//! ```
//!
//! Values use the crate's canonical component-value grammar. Parsing is
//! strict: header, block order, canonical numeric spellings, ascending unique
//! names, valid bounds, defaults that satisfy their own schema, the schema
//! limit and trailing data are all checked before a registry is built.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use crate::codec::{document_lines, encode_value, parse_value_full};
use crate::id::EntityId;
use crate::limits::{MAX_COMPONENT_SCHEMAS, MAX_STRING_BYTES, MAX_TEXT_BYTES};
use crate::scene::{Scene, SceneError, COMPONENT_NAME, COMPONENT_TRANSFORM, COMPONENT_VISIBLE};
use crate::transform::Transform;
use crate::value::{validate_component_name, ComponentValue};

mod parse;
mod registry_impl;
mod types;

use self::parse::*;
pub use self::types::{
    ComponentRegistry, ComponentSchema, SchemaError, ValueKind, COMPONENT_SCHEMA_FORMAT_VERSION,
    COMPONENT_SCHEMA_HEADER,
};
