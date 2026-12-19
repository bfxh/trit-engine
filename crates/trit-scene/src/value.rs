//! Component values, validation, and equality/ordering rules.
//!
//! `Float` values must be finite whenever they enter a scene or are parsed.
//! Equality, ordering and hashing treat `-0.0` and `+0.0` as the same value
//! (the float's bits are canonicalised to `+0.0` before comparison or hashing).
//! Non-finite floats are rejected by validation, so stored values are totally
//! ordered; a manually constructed non-finite variant still has deterministic
//! bitwise ordering, but can never be inserted into a [`crate::Scene`].

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};

use crate::limits::{
    MAX_COLLECTION_LEN, MAX_COMPONENT_NAME_BYTES, MAX_STRING_BYTES, MAX_VALUE_DEPTH,
    MAX_VALUE_NODES, MAX_VALUE_TEXT_BYTES,
};
use crate::SceneError;

/// The data stored under one component name.
#[derive(Clone, Debug)]
pub enum ComponentValue {
    /// No value.
    Null,
    /// Boolean.
    Bool(bool),
    /// Signed 64-bit integer.
    Int(i64),
    /// Finite 64-bit float.
    Float(f64),
    /// UTF-8 text.
    Text(String),
    /// Three signed 64-bit integers.
    Vec3i([i64; 3]),
    /// Ordered list of values.
    List(Vec<ComponentValue>),
    /// Key-ordered map of values.
    Map(BTreeMap<String, ComponentValue>),
}

impl ComponentValue {
    /// Builds a finite float or rejects `NaN`/infinity.
    pub fn float(value: f64) -> Result<Self, SceneError> {
        if value.is_finite() {
            Ok(Self::Float(value))
        } else {
            Err(SceneError::InvalidComponentValue(
                "float must be finite".to_owned(),
            ))
        }
    }

    /// Borrows the boolean, if this is `Bool`.
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the integer, if this is `Int`.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the float, if this is `Float`.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the text, if this is `Text`.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            _ => None,
        }
    }

    /// Borrows the vector, if this is `Vec3i`.
    #[must_use]
    pub fn as_vec3i(&self) -> Option<[i64; 3]> {
        match self {
            Self::Vec3i(value) => Some(*value),
            _ => None,
        }
    }

    /// Borrows the list, if this is `List`.
    #[must_use]
    pub fn as_list(&self) -> Option<&[ComponentValue]> {
        match self {
            Self::List(value) => Some(value),
            _ => None,
        }
    }

    /// Borrows the map, if this is `Map`.
    #[must_use]
    pub fn as_map(&self) -> Option<&BTreeMap<String, ComponentValue>> {
        match self {
            Self::Map(value) => Some(value),
            _ => None,
        }
    }

    /// A short variant name for diagnostics.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Text(_) => "text",
            Self::Vec3i(_) => "vec3i",
            Self::List(_) => "list",
            Self::Map(_) => "map",
        }
    }

    /// Checks every invariant required of a stored value.
    ///
    /// Rejects non-finite floats, strings or map keys over
    /// [`MAX_STRING_BYTES`], lists/maps over [`MAX_COLLECTION_LEN`], nesting
    /// deeper than [`MAX_VALUE_DEPTH`], more than [`MAX_VALUE_NODES`] nodes, and
    /// more than [`MAX_VALUE_TEXT_BYTES`] total text bytes.
    pub fn validate(&self) -> Result<(), SceneError> {
        let mut nodes = 0usize;
        let mut text_bytes = 0usize;
        validate_value(self, 0, &mut nodes, &mut text_bytes)
    }
}

fn validate_value(
    value: &ComponentValue,
    depth: usize,
    nodes: &mut usize,
    text_bytes: &mut usize,
) -> Result<(), SceneError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(SceneError::ValueTooDeep {
            limit: MAX_VALUE_DEPTH,
        });
    }
    *nodes = nodes.saturating_add(1);
    if *nodes > MAX_VALUE_NODES {
        return Err(SceneError::ValueTooManyNodes {
            limit: MAX_VALUE_NODES,
        });
    }
    match value {
        ComponentValue::Null | ComponentValue::Bool(_) | ComponentValue::Int(_) => Ok(()),
        ComponentValue::Float(number) => {
            if number.is_finite() {
                Ok(())
            } else {
                Err(SceneError::InvalidComponentValue(
                    "float must be finite".to_owned(),
                ))
            }
        }
        ComponentValue::Text(text) => check_text_bytes(text, text_bytes),
        ComponentValue::Vec3i(_) => Ok(()),
        ComponentValue::List(items) => {
            if items.len() > MAX_COLLECTION_LEN {
                return Err(SceneError::ValueTooLong {
                    len: items.len(),
                    limit: MAX_COLLECTION_LEN,
                });
            }
            for item in items {
                validate_value(item, depth + 1, nodes, text_bytes)?;
            }
            Ok(())
        }
        ComponentValue::Map(entries) => {
            if entries.len() > MAX_COLLECTION_LEN {
                return Err(SceneError::ValueTooLong {
                    len: entries.len(),
                    limit: MAX_COLLECTION_LEN,
                });
            }
            for (key, item) in entries {
                check_text_bytes(key, text_bytes)?;
                validate_value(item, depth + 1, nodes, text_bytes)?;
            }
            Ok(())
        }
    }
}

fn check_text_bytes(text: &str, total: &mut usize) -> Result<(), SceneError> {
    if text.len() > MAX_STRING_BYTES {
        return Err(SceneError::StringTooLong {
            bytes: text.len(),
            limit: MAX_STRING_BYTES,
        });
    }
    *total = total.saturating_add(text.len());
    if *total > MAX_VALUE_TEXT_BYTES {
        return Err(SceneError::ValueTextTooLong {
            limit: MAX_VALUE_TEXT_BYTES,
        });
    }
    Ok(())
}

/// Returns whether `name` satisfies the component-name rule: 1 to 64 bytes of
/// ASCII lowercase letters, digits, `_`, `-`, or `.`.
#[must_use]
pub fn is_valid_component_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_COMPONENT_NAME_BYTES
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-' | b'.')
        })
}

/// Validates a component name against [`is_valid_component_name`].
pub fn validate_component_name(name: &str) -> Result<(), SceneError> {
    if is_valid_component_name(name) {
        Ok(())
    } else {
        Err(SceneError::InvalidComponentName(name.to_owned()))
    }
}

fn canonical_bits(value: f64) -> u64 {
    if value == 0.0 {
        0.0f64.to_bits()
    } else {
        value.to_bits()
    }
}

fn canonical_float(value: f64) -> f64 {
    if value == 0.0 {
        0.0
    } else {
        value
    }
}

fn rank(value: &ComponentValue) -> u8 {
    match value {
        ComponentValue::Null => 0,
        ComponentValue::Bool(_) => 1,
        ComponentValue::Int(_) => 2,
        ComponentValue::Float(_) => 3,
        ComponentValue::Text(_) => 4,
        ComponentValue::Vec3i(_) => 5,
        ComponentValue::List(_) => 6,
        ComponentValue::Map(_) => 7,
    }
}

fn cmp_slices(left: &[ComponentValue], right: &[ComponentValue]) -> Ordering {
    for (a, b) in left.iter().zip(right) {
        let ordering = a.cmp(b);
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

impl PartialEq for ComponentValue {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for ComponentValue {}

impl PartialOrd for ComponentValue {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ComponentValue {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (ComponentValue::Null, ComponentValue::Null) => Ordering::Equal,
            (ComponentValue::Bool(a), ComponentValue::Bool(b)) => a.cmp(b),
            (ComponentValue::Int(a), ComponentValue::Int(b)) => a.cmp(b),
            (ComponentValue::Float(a), ComponentValue::Float(b)) => {
                canonical_float(*a).total_cmp(&canonical_float(*b))
            }
            (ComponentValue::Text(a), ComponentValue::Text(b)) => a.cmp(b),
            (ComponentValue::Vec3i(a), ComponentValue::Vec3i(b)) => a.cmp(b),
            (ComponentValue::List(a), ComponentValue::List(b)) => cmp_slices(a, b),
            (ComponentValue::Map(a), ComponentValue::Map(b)) => {
                for ((ka, va), (kb, vb)) in a.iter().zip(b.iter()) {
                    let ordering = ka.cmp(kb).then_with(|| va.cmp(vb));
                    if ordering != Ordering::Equal {
                        return ordering;
                    }
                }
                a.len().cmp(&b.len())
            }
            _ => rank(self).cmp(&rank(other)),
        }
    }
}

impl Hash for ComponentValue {
    fn hash<H: Hasher>(&self, state: &mut H) {
        rank(self).hash(state);
        match self {
            ComponentValue::Null => {}
            ComponentValue::Bool(value) => value.hash(state),
            ComponentValue::Int(value) => value.hash(state),
            ComponentValue::Float(value) => canonical_bits(*value).hash(state),
            ComponentValue::Text(value) => value.hash(state),
            ComponentValue::Vec3i(value) => value.hash(state),
            ComponentValue::List(items) => {
                items.len().hash(state);
                for item in items {
                    item.hash(state);
                }
            }
            ComponentValue::Map(entries) => {
                entries.len().hash(state);
                for (key, item) in entries {
                    key.hash(state);
                    item.hash(state);
                }
            }
        }
    }
}

impl From<bool> for ComponentValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for ComponentValue {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<f64> for ComponentValue {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<String> for ComponentValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<&str> for ComponentValue {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<[i64; 3]> for ComponentValue {
    fn from(value: [i64; 3]) -> Self {
        Self::Vec3i(value)
    }
}

impl From<Vec<ComponentValue>> for ComponentValue {
    fn from(value: Vec<ComponentValue>) -> Self {
        Self::List(value)
    }
}

impl From<BTreeMap<String, ComponentValue>> for ComponentValue {
    fn from(value: BTreeMap<String, ComponentValue>) -> Self {
        Self::Map(value)
    }
}
