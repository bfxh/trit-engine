//! Schema error type, value kinds, component schema and registry structs.
//!
//! Split out of `schema.rs` in round 107; same code, own module.

use super::*;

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
    pub(super) fn bounds_error(&self) -> Option<String> {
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
    pub(super) fn check(&self, value: &ComponentValue) -> Result<(), String> {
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

    pub(super) fn validate_for(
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
    pub(super) schemas: BTreeMap<String, ComponentSchema>,
}
