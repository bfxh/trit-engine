//! Prefab library constants, override/nested prefab records, entries and `PrefabLibrary`.
//!
//! Split out of `library.rs` in round 107; same code, own module.

use super::*;

/// Version number in the version 1 prefab-library text header.
pub const PREFAB_LIBRARY_FORMAT_VERSION: u32 = 1;

/// Exact version 1 prefab-library header line.
pub const PREFAB_LIBRARY_HEADER: &str = "trit-prefab-lib 1";

/// Version number in the version 2 prefab-library text header.
pub const PREFAB_LIBRARY_FORMAT_VERSION_V2: u32 = 2;

/// Exact version 2 prefab-library header line.
pub const PREFAB_LIBRARY_HEADER_V2: &str = "trit-prefab-lib 2";

pub(super) static SAVE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// One component override on an entity of a nested prefab reference.
///
/// `local` addresses an entity in the referenced prefab's *expanded* local
/// space (see [`PrefabLibrary::expand`]); `component` must be a valid component
/// name and `value` must pass [`ComponentValue::validate`]. The override
/// replaces an existing component or inserts an additional one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefabComponentOverride {
    /// Local entity id inside the referenced prefab's expanded local space.
    pub local: u32,
    /// Component name (lowercase `[a-z0-9_.-]`, 1..=64 bytes).
    pub component: String,
    /// Replacement or additional component value.
    pub value: ComponentValue,
}

impl PrefabComponentOverride {
    /// Builds an override value; validation happens when a definition is
    /// inserted into a [`PrefabLibrary`].
    #[must_use]
    pub fn new(local: u32, component: &str, value: ComponentValue) -> Self {
        Self {
            local,
            component: component.to_owned(),
            value,
        }
    }
}

/// A reference from a nested prefab definition to another library prefab.
///
/// The referenced prefab's root becomes a child of `parent_local` (a local id
/// of the referencing definition's base prefab), appended after its existing
/// children. `root_local_override` optionally replaces/inserts the referenced
/// root's `transform`; `overrides` applies component overrides in strictly
/// ascending `(local id, component)` order after the root override, so an
/// override on local `0` component `transform` wins over
/// `root_local_override`. Build references with [`NestedPrefabRef::new`] and
/// the `with_*` helpers to keep the override list canonical.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedPrefabRef {
    /// Local id of the base-prefab entity that becomes the parent of the
    /// referenced prefab's root.
    pub parent_local: u32,
    /// Name of the referenced library entry (flat prefab or nested definition).
    pub prefab: String,
    /// Optional replacement for the referenced root's local `transform`.
    pub root_local_override: Option<Transform>,
    /// Component overrides, strictly ascending by `(local, component)`.
    pub overrides: Vec<PrefabComponentOverride>,
}

impl NestedPrefabRef {
    /// Builds a reference without overrides.
    #[must_use]
    pub fn new(parent_local: u32, prefab: impl Into<String>) -> Self {
        Self {
            parent_local,
            prefab: prefab.into(),
            root_local_override: None,
            overrides: Vec::new(),
        }
    }

    /// Sets the referenced root's transform override.
    #[must_use]
    pub fn with_root_override(mut self, transform: Transform) -> Self {
        self.root_local_override = Some(transform);
        self
    }

    /// Adds or replaces one component override, keeping the override list
    /// sorted by `(local, component)`. The definition is validated when it is
    /// inserted into a library.
    #[must_use]
    pub fn with_override(mut self, local: u32, component: &str, value: ComponentValue) -> Self {
        let candidate = PrefabComponentOverride::new(local, component, value);
        if let Some(existing) = self
            .overrides
            .iter_mut()
            .find(|current| current.local == local && current.component == component)
        {
            *existing = candidate;
        } else {
            self.overrides.push(candidate);
        }
        self.overrides.sort_by(|left, right| {
            (left.local, left.component.as_str()).cmp(&(right.local, right.component.as_str()))
        });
        self
    }

    /// Number of component overrides.
    #[must_use]
    pub fn overrides_len(&self) -> usize {
        self.overrides.len()
    }
}

/// A stored nested prefab definition: a base prefab plus references to other
/// library prefabs that are expanded on instantiation instead of being
/// flattened on storage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedPrefabDef {
    /// Definition name (also the library key); must equal `base.name`.
    pub name: String,
    /// Base prefab whose entities form expanded locals `0..base.len()`.
    pub base: Prefab,
    /// References in application order; order decides sibling order when
    /// several references attach to the same parent local.
    pub instances: Vec<NestedPrefabRef>,
}

impl NestedPrefabDef {
    /// Builds and validates a definition, renaming `base` to `name`.
    ///
    /// Fails when `name` is not a valid prefab name, when `base` breaks prefab
    /// structure limits, when a reference has an invalid prefab name, a
    /// `parent_local` outside `base`, an invalid root override transform, or
    /// overrides that are not strictly ascending by `(local, component)`, have
    /// invalid component names/values or exceed [`MAX_NESTED_PREFAB_REFS`] /
    /// [`MAX_PREFAB_OVERRIDES_PER_REF`]. Reference existence, cycles and
    /// expanded limits are checked when the definition is inserted into a
    /// [`PrefabLibrary`].
    pub fn new(
        name: &str,
        mut base: Prefab,
        instances: Vec<NestedPrefabRef>,
    ) -> Result<Self, SceneError> {
        validate_prefab_name(name)?;
        base.name = name.to_owned();
        let def = Self {
            name: name.to_owned(),
            base,
            instances,
        };
        validate_nested_def_local(&def)?;
        Ok(def)
    }

    /// The definition name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The stored references in application order.
    #[must_use]
    pub fn instances(&self) -> &[NestedPrefabRef] {
        &self.instances
    }

    /// The base prefab.
    #[must_use]
    pub fn base(&self) -> &Prefab {
        &self.base
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LibraryEntry {
    Flat(Prefab),
    Nested(NestedPrefabDef),
}

/// A name-sorted collection of validated prefabs and nested definitions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrefabLibrary {
    pub(super) entries: BTreeMap<String, LibraryEntry>,
}
