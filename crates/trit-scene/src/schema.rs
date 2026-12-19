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

/// Version number in the component-schema text header.
pub const COMPONENT_SCHEMA_FORMAT_VERSION: u32 = 1;
/// Exact component-schema text header line.
pub const COMPONENT_SCHEMA_HEADER: &str = "trit-component-schema 1";

/// Why a schema or registry operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaError {
    /// A schema or component name breaks the lowercase `[a-z0-9_.-]` 1..=64
    /// byte rule.
    InvalidName(String),
    /// A schema definition is inconsistent (for example `min > max`, a
    /// non-finite float bound, or a default value that fails its own schema).
    InvalidSchema {
        /// Schema (component) name.
        name: String,
        /// Description of the problem.
        message: String,
    },
    /// A schema with this component name is already registered.
    Duplicate(String),
    /// A registry count or size limit was exceeded.
    LimitExceeded {
        /// What was being limited.
        what: &'static str,
        /// The configured limit.
        limit: usize,
    },
    /// No schema is registered for the component name.
    Unregistered {
        /// The component name.
        component: String,
        /// The entity being validated, when the error comes from
        /// [`ComponentRegistry::validate_scene`].
        entity: Option<EntityId>,
    },
    /// A value does not satisfy a registered schema.
    InvalidValue {
        /// The entity being validated, when the error comes from
        /// [`ComponentRegistry::validate_scene`].
        entity: Option<EntityId>,
        /// The component name.
        component: String,
        /// Description of the mismatch.
        message: String,
    },
    /// Schema text parsing or structural validation failed.
    Parse {
        /// 1-based line number, or 0 for a document-wide failure.
        line: usize,
        /// Description of the problem.
        message: String,
    },
    /// A schema text document is larger than [`MAX_TEXT_BYTES`].
    TextTooLarge {
        /// Actual byte size.
        bytes: usize,
        /// Maximum byte size.
        limit: usize,
    },
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName(name) => write!(f, "invalid component name {name:?}"),
            Self::InvalidSchema { name, message } => {
                write!(f, "invalid schema for {name:?}: {message}")
            }
            Self::Duplicate(name) => {
                write!(f, "component schema {name:?} is already registered")
            }
            Self::LimitExceeded { what, limit } => {
                write!(f, "{what} limit of {limit} exceeded")
            }
            Self::Unregistered {
                component,
                entity: Some(entity),
            } => write!(
                f,
                "component {component:?} on entity {entity} is not registered"
            ),
            Self::Unregistered {
                component,
                entity: None,
            } => write!(f, "component {component:?} is not registered"),
            Self::InvalidValue {
                entity: Some(entity),
                component,
                message,
            } => write!(f, "component {component:?} on entity {entity}: {message}"),
            Self::InvalidValue {
                entity: None,
                component,
                message,
            } => write!(f, "component {component:?}: {message}"),
            Self::Parse { line, message } => write!(f, "line {line}: {message}"),
            Self::TextTooLarge { bytes, limit } => {
                write!(f, "text of {bytes} bytes exceeds {limit} bytes")
            }
        }
    }
}

impl std::error::Error for SchemaError {}

/// The value shape (and optional bounds) accepted by a [`ComponentSchema`].
#[derive(Clone, Debug, PartialEq)]
pub enum ValueKind {
    /// Any `Bool`.
    Bool,
    /// An `Int` in the inclusive range `min..=max`.
    Int {
        /// Inclusive lower bound.
        min: i64,
        /// Inclusive upper bound.
        max: i64,
    },
    /// A finite `Float` in the inclusive range `min..=max`. Both bounds must
    /// be finite and `min <= max`.
    Float {
        /// Inclusive lower bound.
        min: f64,
        /// Inclusive upper bound.
        max: f64,
    },
    /// A `Text` whose UTF-8 byte length is at most `max_bytes` (and at most
    /// [`MAX_STRING_BYTES`], which `ComponentValue::validate` enforces).
    Text {
        /// Maximum UTF-8 byte length.
        max_bytes: usize,
    },
    /// A `Vec3i` whose three axes each lie in the unified inclusive range
    /// `min..=max` (an absent bound leaves that side open per axis).
    Vec3i {
        /// Inclusive lower bound applied to every axis, or `None`.
        min: Option<i64>,
        /// Inclusive upper bound applied to every axis, or `None`.
        max: Option<i64>,
    },
    /// A value accepted by [`Transform::from_component_value`].
    Transform,
    /// Any [`ComponentValue`] that passes `ComponentValue::validate`.
    Any,
}

impl ValueKind {
    /// `ValueKind::Bool`.
    #[must_use]
    pub const fn bool() -> Self {
        Self::Bool
    }

    /// `ValueKind::Int { min, max }`.
    #[must_use]
    pub const fn int(min: i64, max: i64) -> Self {
        Self::Int { min, max }
    }

    /// `ValueKind::Float { min, max }`.
    #[must_use]
    pub const fn float(min: f64, max: f64) -> Self {
        Self::Float { min, max }
    }

    /// `ValueKind::Text { max_bytes }`.
    #[must_use]
    pub const fn text(max_bytes: usize) -> Self {
        Self::Text { max_bytes }
    }

    /// `ValueKind::Vec3i { min, max }` with one unified range for all axes.
    #[must_use]
    pub const fn vec3i(min: Option<i64>, max: Option<i64>) -> Self {
        Self::Vec3i { min, max }
    }

    /// `ValueKind::Transform`.
    #[must_use]
    pub const fn transform() -> Self {
        Self::Transform
    }

    /// `ValueKind::Any`.
    #[must_use]
    pub const fn any() -> Self {
        Self::Any
    }

    /// Short lowercase kind name used in the text format.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Int { .. } => "int",
            Self::Float { .. } => "float",
            Self::Text { .. } => "text",
            Self::Vec3i { .. } => "vec3i",
            Self::Transform => "transform",
            Self::Any => "any",
        }
    }

    /// Human-readable description of the accepted values, used in errors.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Bool => "Bool".to_owned(),
            Self::Int { min, max } => format!("Int in {min}..={max}"),
            Self::Float { min, max } => format!("Float in {min}..={max}"),
            Self::Text { max_bytes } => format!("Text up to {max_bytes} bytes"),
            Self::Vec3i { min, max } => match (min, max) {
                (Some(min), Some(max)) => format!("Vec3i with every axis in {min}..={max}"),
                (Some(min), None) => format!("Vec3i with every axis >= {min}"),
                (None, Some(max)) => format!("Vec3i with every axis <= {max}"),
                (None, None) => "Vec3i with unbounded axes".to_owned(),
            },
            Self::Transform => "Transform".to_owned(),
            Self::Any => "Any valid component value".to_owned(),
        }
    }

    /// Checks that the kind's own bounds are well formed.
    fn bounds_error(&self) -> Option<String> {
        match self {
            Self::Bool | Self::Text { .. } | Self::Transform | Self::Any => None,
            Self::Int { min, max } => {
                if min > max {
                    Some(format!("int min {min} exceeds max {max}"))
                } else {
                    None
                }
            }
            Self::Float { min, max } => {
                if !min.is_finite() || !max.is_finite() {
                    Some("float bounds must be finite".to_owned())
                } else if min > max {
                    Some(format!("float min {min} exceeds max {max}"))
                } else {
                    None
                }
            }
            Self::Vec3i { min, max } => match (min, max) {
                (Some(min), Some(max)) if min > max => {
                    Some(format!("vec3i min {min} exceeds max {max}"))
                }
                _ => None,
            },
        }
    }

    /// Checks one already generically validated value against this kind.
    fn check(&self, value: &ComponentValue) -> Result<(), String> {
        match self {
            Self::Bool => match value {
                ComponentValue::Bool(_) => Ok(()),
                other => Err(format!("expected Bool, found {}", other.kind())),
            },
            Self::Int { min, max } => match value {
                ComponentValue::Int(number) => {
                    if number < min || number > max {
                        Err(format!(
                            "int {number} is outside {min}..={max} (expected {})",
                            self.describe()
                        ))
                    } else {
                        Ok(())
                    }
                }
                other => Err(format!(
                    "expected Int in {min}..={max}, found {}",
                    other.kind()
                )),
            },
            Self::Float { min, max } => match value {
                ComponentValue::Float(number) => {
                    if number < min || number > max {
                        Err(format!(
                            "float {number} is outside {min}..={max} (expected {})",
                            self.describe()
                        ))
                    } else {
                        Ok(())
                    }
                }
                other => Err(format!(
                    "expected Float in {min}..={max}, found {}",
                    other.kind()
                )),
            },
            Self::Text { max_bytes } => match value {
                ComponentValue::Text(text) => {
                    if text.len() > *max_bytes {
                        Err(format!(
                            "text of {} bytes exceeds max_bytes {max_bytes}",
                            text.len()
                        ))
                    } else {
                        Ok(())
                    }
                }
                other => Err(format!("expected Text, found {}", other.kind())),
            },
            Self::Vec3i { min, max } => match value {
                ComponentValue::Vec3i(axes) => {
                    for (axis, &number) in axes.iter().enumerate() {
                        if let Some(min) = min {
                            if number < *min {
                                return Err(format!(
                                    "vec3i axis {axis} value {number} is below min {min}"
                                ));
                            }
                        }
                        if let Some(max) = max {
                            if number > *max {
                                return Err(format!(
                                    "vec3i axis {axis} value {number} exceeds max {max}"
                                ));
                            }
                        }
                    }
                    Ok(())
                }
                other => Err(format!("expected Vec3i, found {}", other.kind())),
            },
            Self::Transform => Transform::from_component_value(value)
                .map(|_| ())
                .map_err(|error| error.to_string()),
            Self::Any => Ok(()),
        }
    }
}

/// The schema of one component: name, accepted kind, optional default value
/// and an advisory `required` flag.
///
/// Fields are public for inspection and literal construction; every
/// constructor and [`ComponentRegistry::register`] validate the definition, so
/// `default` always satisfies `kind` for schemas obtained through them.
#[derive(Clone, Debug, PartialEq)]
pub struct ComponentSchema {
    /// Component name (lowercase `[a-z0-9_.-]`, 1..=64 bytes).
    pub name: String,
    /// Accepted value shape and bounds.
    pub kind: ValueKind,
    /// Optional default value; when present it must satisfy `kind`.
    pub default: Option<ComponentValue>,
    /// Advisory flag for authoring tools; never enforced by scene validation.
    pub required: bool,
}

impl ComponentSchema {
    /// Builds a schema with no default and `required == false`.
    ///
    /// Fails when `name` is not a valid component name or `kind` has invalid
    /// bounds (for example `min > max` or non-finite float bounds).
    pub fn new(name: &str, kind: ValueKind) -> Result<Self, SchemaError> {
        validate_component_name(name).map_err(|_| SchemaError::InvalidName(name.to_owned()))?;
        if let Some(message) = kind.bounds_error() {
            return Err(SchemaError::InvalidSchema {
                name: name.to_owned(),
                message,
            });
        }
        Ok(Self {
            name: name.to_owned(),
            kind,
            default: None,
            required: false,
        })
    }

    /// Schema for a `Bool` component.
    pub fn bool(name: &str) -> Result<Self, SchemaError> {
        Self::new(name, ValueKind::bool())
    }

    /// Schema for an `Int` component in `min..=max`.
    pub fn int(name: &str, min: i64, max: i64) -> Result<Self, SchemaError> {
        Self::new(name, ValueKind::int(min, max))
    }

    /// Schema for a finite `Float` component in `min..=max`.
    pub fn float(name: &str, min: f64, max: f64) -> Result<Self, SchemaError> {
        Self::new(name, ValueKind::float(min, max))
    }

    /// Schema for a `Text` component of at most `max_bytes` UTF-8 bytes.
    pub fn text(name: &str, max_bytes: usize) -> Result<Self, SchemaError> {
        Self::new(name, ValueKind::text(max_bytes))
    }

    /// Schema for a `Vec3i` component with one unified range for every axis.
    pub fn vec3i(name: &str, min: Option<i64>, max: Option<i64>) -> Result<Self, SchemaError> {
        Self::new(name, ValueKind::vec3i(min, max))
    }

    /// Schema for a valid `Transform` component.
    pub fn transform(name: &str) -> Result<Self, SchemaError> {
        Self::new(name, ValueKind::transform())
    }

    /// Schema accepting any valid [`ComponentValue`].
    pub fn any(name: &str) -> Result<Self, SchemaError> {
        Self::new(name, ValueKind::any())
    }

    /// Attaches a default value, validating it against this schema.
    ///
    /// Fails without changing `self` when the value breaks the kind's bounds or
    /// the generic `ComponentValue::validate` rules.
    pub fn with_default(mut self, value: impl Into<ComponentValue>) -> Result<Self, SchemaError> {
        let value = value.into();
        self.validate(&value)?;
        self.default = Some(value);
        Ok(self)
    }

    /// Sets the advisory `required` flag.
    #[must_use]
    pub fn required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    /// The default value, when one is set.
    #[must_use]
    pub fn default_value(&self) -> Option<&ComponentValue> {
        self.default.as_ref()
    }

    /// Checks the whole definition: name rule, kind bounds and default value.
    pub fn validate_definition(&self) -> Result<(), SchemaError> {
        validate_component_name(&self.name)
            .map_err(|_| SchemaError::InvalidName(self.name.clone()))?;
        if let Some(message) = self.kind.bounds_error() {
            return Err(SchemaError::InvalidSchema {
                name: self.name.clone(),
                message,
            });
        }
        if let Some(default) = &self.default {
            self.validate(default)?;
        }
        Ok(())
    }

    /// Validates `value` against the kind's bounds and the generic value rules.
    ///
    /// The generic [`ComponentValue::validate`] checks run first, then the
    /// kind-specific check. Errors name the component; `entity` is `None` here
    /// and filled in by [`ComponentRegistry::validate_scene`].
    pub fn validate(&self, value: &ComponentValue) -> Result<(), SchemaError> {
        self.validate_for(value, None)
    }

    fn validate_for(
        &self,
        value: &ComponentValue,
        entity: Option<EntityId>,
    ) -> Result<(), SchemaError> {
        let fail = |message: String| SchemaError::InvalidValue {
            entity,
            component: self.name.clone(),
            message,
        };
        if let Some(message) = self.kind.bounds_error() {
            return Err(SchemaError::InvalidSchema {
                name: self.name.clone(),
                message,
            });
        }
        value.validate().map_err(|error| fail(error.to_string()))?;
        self.kind.check(value).map_err(fail)
    }
}

/// A name-sorted collection of component schemas.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComponentRegistry {
    schemas: BTreeMap<String, ComponentSchema>,
}

impl ComponentRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            schemas: BTreeMap::new(),
        }
    }

    /// Creates a registry pre-populated with the built-in component schemas:
    ///
    /// - `name`: `Text` up to [`MAX_STRING_BYTES`] (4096) bytes,
    /// - `visible`: `Bool`,
    /// - `transform`: `Transform`.
    ///
    /// The built-ins have no default value and `required == false`.
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut schemas = BTreeMap::new();
        for (name, kind) in [
            (COMPONENT_NAME, ValueKind::text(MAX_STRING_BYTES)),
            (COMPONENT_VISIBLE, ValueKind::bool()),
            (COMPONENT_TRANSFORM, ValueKind::transform()),
        ] {
            schemas.insert(
                name.to_owned(),
                ComponentSchema {
                    name: name.to_owned(),
                    kind,
                    default: None,
                    required: false,
                },
            );
        }
        Self { schemas }
    }

    /// Registers a schema under its name.
    ///
    /// Fails without changing the registry when the definition is invalid
    /// (name rule, kind bounds, or a default value that fails its own schema),
    /// when the name is already registered, or when the registry is full
    /// ([`MAX_COMPONENT_SCHEMAS`]).
    pub fn register(&mut self, schema: ComponentSchema) -> Result<(), SchemaError> {
        schema.validate_definition()?;
        if self.schemas.contains_key(&schema.name) {
            return Err(SchemaError::Duplicate(schema.name));
        }
        if self.schemas.len() >= MAX_COMPONENT_SCHEMAS {
            return Err(SchemaError::LimitExceeded {
                what: "component schemas",
                limit: MAX_COMPONENT_SCHEMAS,
            });
        }
        self.schemas.insert(schema.name.clone(), schema);
        Ok(())
    }

    /// Removes a schema by name, returning it when it was present.
    pub fn remove(&mut self, name: &str) -> Option<ComponentSchema> {
        self.schemas.remove(name)
    }

    /// Borrows the schema registered under `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ComponentSchema> {
        self.schemas.get(name)
    }

    /// Whether a schema is registered under `name`.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.schemas.contains_key(name)
    }

    /// Number of registered schemas.
    #[must_use]
    pub fn len(&self) -> usize {
        self.schemas.len()
    }

    /// Whether no schema is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.schemas.is_empty()
    }

    /// Registered schema names in ascending order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.schemas.keys().map(String::as_str).collect()
    }

    /// Iterates `(name, schema)` pairs in ascending name order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ComponentSchema)> {
        self.schemas
            .iter()
            .map(|(name, schema)| (name.as_str(), schema))
    }

    /// Validates one value against the schema registered under `name`.
    ///
    /// An unregistered name yields [`SchemaError::Unregistered`] (with
    /// `entity: None`); a known schema applies its kind bounds and the generic
    /// value rules.
    pub fn validate_value(&self, name: &str, value: &ComponentValue) -> Result<(), SchemaError> {
        match self.schemas.get(name) {
            Some(schema) => schema.validate(value),
            None => Err(SchemaError::Unregistered {
                component: name.to_owned(),
                entity: None,
            }),
        }
    }

    /// Validates every component of every entity in `scene` in ascending
    /// entity-id and component-name order, without modifying the scene.
    ///
    /// Components with a registered schema are checked against it; errors
    /// carry the entity id and component name. Components without a schema are
    /// skipped when `allow_unknown` is `true` and reported as
    /// [`SchemaError::Unregistered`] (with the entity id) otherwise. Known
    /// components are always validated, even when `allow_unknown` is `true`.
    pub fn validate_scene(&self, scene: &Scene, allow_unknown: bool) -> Result<(), SchemaError> {
        for entity in scene.iter_entities() {
            for (name, value) in entity.components() {
                match self.schemas.get(name) {
                    Some(schema) => schema.validate_for(value, Some(entity.id()))?,
                    None if allow_unknown => {}
                    None => {
                        return Err(SchemaError::Unregistered {
                            component: name.clone(),
                            entity: Some(entity.id()),
                        })
                    }
                }
            }
        }
        Ok(())
    }

    /// Serializes the registry deterministically as `trit-component-schema 1`
    /// text.
    ///
    /// Schemas are written in ascending name order and the document always
    /// ends with a newline. An empty registry is exactly the header line plus
    /// newline. This method cannot fail; use [`ComponentRegistry::try_to_text`]
    /// to enforce [`MAX_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(COMPONENT_SCHEMA_HEADER);
        out.push('\n');
        for schema in self.schemas.values() {
            out.push_str("component ");
            out.push_str(&schema.name);
            out.push('\n');
            out.push_str("kind ");
            encode_kind(&schema.kind, &mut out);
            out.push('\n');
            out.push_str("default ");
            match &schema.default {
                Some(value) => encode_value(value, &mut out),
                None => out.push_str("none"),
            }
            out.push('\n');
            let _ = writeln!(out, "required {}", schema.required);
            out.push_str("end\n");
        }
        out
    }

    /// Like [`ComponentRegistry::to_text`], but rejects a document above
    /// [`MAX_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, SchemaError> {
        let text = self.to_text();
        if text.len() > MAX_TEXT_BYTES {
            return Err(SchemaError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a registry from `trit-component-schema 1` text.
    ///
    /// Parsing is strict: header, block structure (`component`, `kind`,
    /// `default`, `required`, `end`), valid and canonically written bounds,
    /// defaults that satisfy their own schema, ascending unique names, the
    /// schema count limit and trailing data are all validated before a
    /// registry is built.
    pub fn from_text(text: &str) -> Result<ComponentRegistry, SchemaError> {
        if text.len() > MAX_TEXT_BYTES {
            return Err(SchemaError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_TEXT_BYTES,
            });
        }
        let lines = document_lines(text).map_err(map_codec_error)?;
        if lines.first().copied() != Some(COMPONENT_SCHEMA_HEADER) {
            return Err(schema_parse_error(
                1,
                format!("expected header {COMPONENT_SCHEMA_HEADER:?}"),
            ));
        }
        let mut registry = ComponentRegistry::new();
        let mut index = 1usize;
        let mut previous_name: Option<String> = None;
        while index < lines.len() {
            let component_line_no = index + 1;
            let line = lines[index];
            let Some(name) = line.strip_prefix("component ") else {
                return Err(schema_parse_error(
                    component_line_no,
                    format!("expected `component <name>`, found {line:?}"),
                ));
            };
            if registry.schemas.len() >= MAX_COMPONENT_SCHEMAS {
                return Err(schema_parse_error(
                    component_line_no,
                    format!("schema count exceeds the limit of {MAX_COMPONENT_SCHEMAS}"),
                ));
            }
            validate_component_name(name).map_err(|_| {
                schema_parse_error(
                    component_line_no,
                    format!("invalid component name {name:?}"),
                )
            })?;
            if let Some(previous) = &previous_name {
                if previous == name {
                    return Err(schema_parse_error(
                        component_line_no,
                        format!("duplicate component schema {name:?}"),
                    ));
                }
                if name < previous.as_str() {
                    return Err(schema_parse_error(
                        component_line_no,
                        format!(
                            "component schema names must be in ascending order; {name:?} follows {previous:?}"
                        ),
                    ));
                }
            }
            index += 1;

            let kind_line_no = index + 1;
            let kind_line = lines.get(index).copied().ok_or_else(|| {
                schema_parse_error(kind_line_no, format!("missing kind line for {name:?}"))
            })?;
            let kind_rest = kind_line.strip_prefix("kind ").ok_or_else(|| {
                schema_parse_error(
                    kind_line_no,
                    format!("expected `kind ...`, found {kind_line:?}"),
                )
            })?;
            let kind = parse_kind(kind_rest, kind_line_no)?;
            index += 1;

            let default_line_no = index + 1;
            let default_line = lines.get(index).copied().ok_or_else(|| {
                schema_parse_error(
                    default_line_no,
                    format!("missing default line for {name:?}"),
                )
            })?;
            let default_rest = default_line.strip_prefix("default ").ok_or_else(|| {
                schema_parse_error(
                    default_line_no,
                    format!("expected `default none|<value>`, found {default_line:?}"),
                )
            })?;
            let default = if default_rest == "none" {
                None
            } else {
                if default_rest.is_empty() {
                    return Err(schema_parse_error(default_line_no, "missing default value"));
                }
                let value =
                    parse_value_full(default_rest, default_line_no).map_err(map_codec_error)?;
                Some(value)
            };
            index += 1;

            let required_line_no = index + 1;
            let required_line = lines.get(index).copied().ok_or_else(|| {
                schema_parse_error(
                    required_line_no,
                    format!("missing required line for {name:?}"),
                )
            })?;
            let required = match required_line.strip_prefix("required ") {
                Some("true") => true,
                Some("false") => false,
                _ => {
                    return Err(schema_parse_error(
                        required_line_no,
                        format!(
                            "expected `required true` or `required false`, found {required_line:?}"
                        ),
                    ))
                }
            };
            index += 1;

            let end_line_no = index + 1;
            match lines.get(index).copied() {
                Some("end") => index += 1,
                Some(other) => {
                    return Err(schema_parse_error(
                        end_line_no,
                        format!("expected `end` to close schema {name:?}, found {other:?}"),
                    ))
                }
                None => {
                    return Err(schema_parse_error(
                        end_line_no,
                        format!("unterminated schema block for {name:?} (missing end)"),
                    ))
                }
            }

            let schema = ComponentSchema {
                name: name.to_owned(),
                kind,
                default,
                required,
            };
            if let Some(value) = &schema.default {
                schema.validate(value).map_err(|error| {
                    schema_parse_error(
                        default_line_no,
                        format!("default value does not satisfy its schema: {error}"),
                    )
                })?;
            }
            previous_name = Some(schema.name.clone());
            registry.schemas.insert(schema.name.clone(), schema);
        }
        Ok(registry)
    }
}

fn schema_parse_error(line: usize, message: impl Into<String>) -> SchemaError {
    SchemaError::Parse {
        line,
        message: message.into(),
    }
}

fn map_codec_error(error: SceneError) -> SchemaError {
    match error {
        SceneError::TextTooLarge { bytes, limit } => SchemaError::TextTooLarge { bytes, limit },
        SceneError::Parse { line, message } => SchemaError::Parse { line, message },
        other => SchemaError::Parse {
            line: 0,
            message: other.to_string(),
        },
    }
}

fn encode_kind(kind: &ValueKind, out: &mut String) {
    match kind {
        ValueKind::Bool => out.push_str("bool"),
        ValueKind::Int { min, max } => {
            let _ = write!(out, "int {min} {max}");
        }
        ValueKind::Float { min, max } => {
            let _ = write!(out, "float {min} {max}");
        }
        ValueKind::Text { max_bytes } => {
            let _ = write!(out, "text {max_bytes}");
        }
        ValueKind::Vec3i { min, max } => {
            out.push_str("vec3i ");
            match min {
                Some(value) => {
                    let _ = write!(out, "{value}");
                }
                None => out.push_str("none"),
            }
            out.push(' ');
            match max {
                Some(value) => {
                    let _ = write!(out, "{value}");
                }
                None => out.push_str("none"),
            }
        }
        ValueKind::Transform => out.push_str("transform"),
        ValueKind::Any => out.push_str("any"),
    }
}

fn parse_canonical_u64_token(token: &str, line: usize, what: &str) -> Result<u64, SchemaError> {
    if token.is_empty() {
        return Err(schema_parse_error(line, format!("{what} is missing")));
    }
    let value: u64 = token
        .parse()
        .map_err(|_| schema_parse_error(line, format!("{what} {token:?} is not a u64")))?;
    if value.to_string() != token {
        return Err(schema_parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(value)
}

fn parse_canonical_i64_token(token: &str, line: usize, what: &str) -> Result<i64, SchemaError> {
    if token.is_empty() {
        return Err(schema_parse_error(line, format!("{what} is missing")));
    }
    let value: i64 = token
        .parse()
        .map_err(|_| schema_parse_error(line, format!("{what} {token:?} is not an i64")))?;
    if value.to_string() != token {
        return Err(schema_parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(value)
}

fn parse_canonical_f64_token(token: &str, line: usize, what: &str) -> Result<f64, SchemaError> {
    if token.is_empty()
        || token
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(schema_parse_error(
            line,
            format!("invalid {what} {token:?}"),
        ));
    }
    let value: f64 = token
        .parse()
        .map_err(|_| schema_parse_error(line, format!("invalid {what} {token:?}")))?;
    if !value.is_finite() {
        return Err(schema_parse_error(
            line,
            format!("{what} {token:?} is not finite"),
        ));
    }
    if value.to_string() != token {
        return Err(schema_parse_error(
            line,
            format!("{what} {token:?} is not written canonically"),
        ));
    }
    Ok(value)
}

fn parse_optional_i64_token(
    token: &str,
    line: usize,
    what: &str,
) -> Result<Option<i64>, SchemaError> {
    if token == "none" {
        Ok(None)
    } else {
        parse_canonical_i64_token(token, line, what).map(Some)
    }
}

fn parse_kind(rest: &str, line: usize) -> Result<ValueKind, SchemaError> {
    let tokens: Vec<&str> = rest.split(' ').collect();
    if tokens.iter().any(|token| token.is_empty()) {
        return Err(schema_parse_error(line, "kind line has an empty field"));
    }
    let head = tokens.first().copied().unwrap_or("");
    let kind = match (head, tokens.len()) {
        ("bool", 1) => ValueKind::Bool,
        ("int", 3) => ValueKind::Int {
            min: parse_canonical_i64_token(tokens[1], line, "int min")?,
            max: parse_canonical_i64_token(tokens[2], line, "int max")?,
        },
        ("float", 3) => ValueKind::Float {
            min: parse_canonical_f64_token(tokens[1], line, "float min")?,
            max: parse_canonical_f64_token(tokens[2], line, "float max")?,
        },
        ("text", 2) => {
            let raw = parse_canonical_u64_token(tokens[1], line, "text max_bytes")?;
            let max_bytes = usize::try_from(raw).map_err(|_| {
                schema_parse_error(line, format!("text max_bytes {raw} is outside usize range"))
            })?;
            ValueKind::Text { max_bytes }
        }
        ("vec3i", 3) => ValueKind::Vec3i {
            min: parse_optional_i64_token(tokens[1], line, "vec3i min")?,
            max: parse_optional_i64_token(tokens[2], line, "vec3i max")?,
        },
        ("transform", 1) => ValueKind::Transform,
        ("any", 1) => ValueKind::Any,
        _ => return Err(schema_parse_error(line, format!("invalid kind {rest:?}"))),
    };
    if let Some(message) = kind.bounds_error() {
        return Err(schema_parse_error(
            line,
            format!("invalid {} bounds: {message}", kind.name()),
        ));
    }
    Ok(kind)
}
