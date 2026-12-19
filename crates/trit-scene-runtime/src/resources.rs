//! Validated named resources stored in a deterministic `BTreeMap`.

use std::collections::BTreeMap;

use trit_scene::{validate_component_name, ComponentValue};

use crate::error::SceneRuntimeError;

/// Maximum number of named resources held by one [`Resources`] store.
pub const MAX_RESOURCES: usize = 4096;

/// Named, validated resources keyed by `[a-z0-9_.-]`, 1..=64 byte names.
///
/// Every value passes [`ComponentValue::validate`] on insertion, so the store
/// never contains non-finite floats or over-limit values. There is no mutable
/// accessor: updating a resource means inserting a new validated value (which
/// returns the previous one), so the invariant cannot be bypassed.
/// Iteration is ordered by resource name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resources {
    entries: BTreeMap<String, ComponentValue>,
}

impl Resources {
    /// Creates an empty resource store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a resource, returning the previous value.
    ///
    /// The name must satisfy the component-name rule (`[a-z0-9_.-]`,
    /// 1..=64 bytes) and the value must pass
    /// [`trit_scene::ComponentValue::validate`]. Adding a new name when
    /// [`MAX_RESOURCES`] entries are already stored fails. All validation
    /// happens before mutation, so a failed call changes nothing; replacing an
    /// existing resource is always allowed, even at capacity.
    pub fn insert(
        &mut self,
        name: &str,
        value: impl Into<ComponentValue>,
    ) -> Result<Option<ComponentValue>, SceneRuntimeError> {
        validate_component_name(name)
            .map_err(|_| SceneRuntimeError::InvalidResourceName(name.to_owned()))?;
        let value = value.into();
        value
            .validate()
            .map_err(SceneRuntimeError::InvalidResourceValue)?;
        if !self.entries.contains_key(name) && self.entries.len() >= MAX_RESOURCES {
            return Err(SceneRuntimeError::LimitExceeded {
                what: "resources",
                limit: MAX_RESOURCES,
            });
        }
        Ok(self.entries.insert(name.to_owned(), value))
    }

    /// Borrows a resource value.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ComponentValue> {
        self.entries.get(name)
    }

    /// Removes a resource, returning its previous value.
    pub fn remove(&mut self, name: &str) -> Option<ComponentValue> {
        self.entries.remove(name)
    }

    /// Removes every resource.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Whether a resource with this name exists.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    /// Number of stored resources.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no resource is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterates `(name, value)` pairs in ascending name order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ComponentValue)> + '_ {
        self.entries
            .iter()
            .map(|(name, value)| (name.as_str(), value))
    }

    /// Typed getter for [`ComponentValue::Int`].
    #[must_use]
    pub fn get_i64(&self, name: &str) -> Option<i64> {
        self.get(name).and_then(ComponentValue::as_i64)
    }

    /// Typed getter for [`ComponentValue::Float`].
    #[must_use]
    pub fn get_f64(&self, name: &str) -> Option<f64> {
        self.get(name).and_then(ComponentValue::as_f64)
    }

    /// Typed getter for [`ComponentValue::Bool`].
    #[must_use]
    pub fn get_bool(&self, name: &str) -> Option<bool> {
        self.get(name).and_then(ComponentValue::as_bool)
    }

    /// Typed getter for [`ComponentValue::Text`].
    #[must_use]
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(ComponentValue::as_str)
    }

    /// Typed getter for [`ComponentValue::Vec3i`].
    #[must_use]
    pub fn get_vec3i(&self, name: &str) -> Option<[i64; 3]> {
        self.get(name).and_then(ComponentValue::as_vec3i)
    }
}

impl<'a> IntoIterator for &'a Resources {
    type Item = (&'a str, &'a ComponentValue);
    type IntoIter = Box<dyn Iterator<Item = (&'a str, &'a ComponentValue)> + 'a>;

    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}
