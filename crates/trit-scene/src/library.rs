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

/// Version number in the version 1 prefab-library text header.
pub const PREFAB_LIBRARY_FORMAT_VERSION: u32 = 1;
/// Exact version 1 prefab-library header line.
pub const PREFAB_LIBRARY_HEADER: &str = "trit-prefab-lib 1";
/// Version number in the version 2 prefab-library text header.
pub const PREFAB_LIBRARY_FORMAT_VERSION_V2: u32 = 2;
/// Exact version 2 prefab-library header line.
pub const PREFAB_LIBRARY_HEADER_V2: &str = "trit-prefab-lib 2";

static SAVE_COUNTER: AtomicU64 = AtomicU64::new(0);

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
enum LibraryEntry {
    Flat(Prefab),
    Nested(NestedPrefabDef),
}

/// A name-sorted collection of validated prefabs and nested definitions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrefabLibrary {
    entries: BTreeMap<String, LibraryEntry>,
}

impl PrefabLibrary {
    /// Creates an empty library.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    /// Adds a flat prefab, keyed by its own name.
    ///
    /// Fails without changing the library when the prefab name or structure is
    /// invalid, when any entry (flat or nested) already uses the name, or when
    /// the library is full ([`MAX_PREFAB_LIBRARY_ENTRIES`]).
    pub fn add(&mut self, prefab: Prefab) -> Result<(), SceneError> {
        validate_prefab_name(&prefab.name)?;
        validate_structure(&prefab.entities)?;
        if self.entries.contains_key(&prefab.name) {
            return Err(SceneError::InvalidPrefab(format!(
                "prefab {:?} is already in the library",
                prefab.name
            )));
        }
        if self.entries.len() >= MAX_PREFAB_LIBRARY_ENTRIES {
            return Err(SceneError::LimitExceeded {
                what: "prefab library entries",
                limit: MAX_PREFAB_LIBRARY_ENTRIES,
            });
        }
        self.entries
            .insert(prefab.name.clone(), LibraryEntry::Flat(prefab));
        Ok(())
    }

    /// Inserts a flat prefab, replacing any existing entry (flat or nested)
    /// with the same name and returning the previous flat prefab (`None` when
    /// the name was new or previously held a nested definition).
    ///
    /// A new name requires free capacity; replacing an existing entry never
    /// does. Invalid prefabs are rejected without changing the library.
    pub fn replace(&mut self, prefab: Prefab) -> Result<Option<Prefab>, SceneError> {
        validate_prefab_name(&prefab.name)?;
        validate_structure(&prefab.entities)?;
        if !self.entries.contains_key(&prefab.name)
            && self.entries.len() >= MAX_PREFAB_LIBRARY_ENTRIES
        {
            return Err(SceneError::LimitExceeded {
                what: "prefab library entries",
                limit: MAX_PREFAB_LIBRARY_ENTRIES,
            });
        }
        let previous = self
            .entries
            .insert(prefab.name.clone(), LibraryEntry::Flat(prefab));
        Ok(match previous {
            Some(LibraryEntry::Flat(old)) => Some(old),
            Some(LibraryEntry::Nested(_)) | None => None,
        })
    }

    /// Removes a library entry by name.
    ///
    /// Returns the removed flat prefab when the entry was flat, and `None`
    /// when the name was absent or held a nested definition (use
    /// [`PrefabLibrary::remove_nested`] to remove and return a nested
    /// definition). The entry is removed either way.
    pub fn remove(&mut self, name: &str) -> Option<Prefab> {
        match self.entries.remove(name) {
            Some(LibraryEntry::Flat(prefab)) => Some(prefab),
            Some(LibraryEntry::Nested(_)) | None => None,
        }
    }

    /// Removes a nested definition by name, returning it when present; flat
    /// prefabs are left untouched.
    pub fn remove_nested(&mut self, name: &str) -> Option<NestedPrefabDef> {
        if !matches!(self.entries.get(name), Some(LibraryEntry::Nested(_))) {
            return None;
        }
        match self.entries.remove(name) {
            Some(LibraryEntry::Nested(def)) => Some(def),
            _ => None,
        }
    }

    /// Borrows the flat prefab registered under `name`.
    ///
    /// Nested definitions are not flattened here; they return `None`. Use
    /// [`PrefabLibrary::nested`] to borrow a definition or
    /// [`PrefabLibrary::expand`] to resolve any entry into a flat prefab.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Prefab> {
        match self.entries.get(name) {
            Some(LibraryEntry::Flat(prefab)) => Some(prefab),
            Some(LibraryEntry::Nested(_)) | None => None,
        }
    }

    /// Borrows the nested definition registered under `name`, or `None` when
    /// the name is absent or holds a flat prefab.
    #[must_use]
    pub fn nested(&self, name: &str) -> Option<&NestedPrefabDef> {
        match self.entries.get(name) {
            Some(LibraryEntry::Nested(def)) => Some(def),
            Some(LibraryEntry::Flat(_)) | None => None,
        }
    }

    /// Whether any entry (flat or nested) is registered under `name`.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    /// All registered names (flat and nested) in ascending order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.entries.keys().map(String::as_str).collect()
    }

    /// Number of registered entries (flat prefabs plus nested definitions).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no entry is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterates `(name, prefab)` pairs of flat prefabs in ascending name order.
    ///
    /// Nested definitions are visited by [`PrefabLibrary::nested_iter`].
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Prefab)> {
        self.entries.iter().filter_map(|(name, entry)| match entry {
            LibraryEntry::Flat(prefab) => Some((name.as_str(), prefab)),
            LibraryEntry::Nested(_) => None,
        })
    }

    /// Iterates `(name, definition)` pairs of nested definitions in ascending
    /// name order.
    pub fn nested_iter(&self) -> impl Iterator<Item = (&str, &NestedPrefabDef)> {
        self.entries.iter().filter_map(|(name, entry)| match entry {
            LibraryEntry::Nested(def) => Some((name.as_str(), def)),
            LibraryEntry::Flat(_) => None,
        })
    }

    /// Adds a nested definition, keyed by `def.name`.
    ///
    /// Fails without changing the library when the definition is structurally
    /// invalid (`InvalidPrefab` / `InvalidPrefabName` / `InvalidComponentName`
    /// / value or transform errors), when the name is already used by any
    /// entry, when the library is full, when a referenced prefab is not in the
    /// library, when a reference would create a cycle, or when the expanded
    /// result exceeds nesting, entity, component or hierarchy limits.
    /// `MAX_NESTED_PREFAB_REFS` and `MAX_PREFAB_OVERRIDES_PER_REF` apply per
    /// definition/reference.
    pub fn add_nested_def(&mut self, def: NestedPrefabDef) -> Result<(), SceneError> {
        validate_nested_def_local(&def)?;
        if self.entries.contains_key(&def.name) {
            return Err(SceneError::InvalidPrefab(format!(
                "prefab {:?} is already in the library",
                def.name
            )));
        }
        if self.entries.len() >= MAX_PREFAB_LIBRARY_ENTRIES {
            return Err(SceneError::LimitExceeded {
                what: "prefab library entries",
                limit: MAX_PREFAB_LIBRARY_ENTRIES,
            });
        }
        // Semantic validation: references exist, no cycles, nesting depth,
        // expanded limits and override ranges.
        self.flatten_prefab(&def.name, Some(&def), &mut Vec::new())?;
        self.entries
            .insert(def.name.clone(), LibraryEntry::Nested(def));
        Ok(())
    }

    /// Builds and adds a nested definition under a new name, rejecting a name
    /// that already exists (any entry kind). `base` is renamed to `name`.
    /// See [`NestedPrefabDef::new`] and [`PrefabLibrary::add_nested_def`] for
    /// validation.
    pub fn define_nested(
        &mut self,
        name: &str,
        base: Prefab,
        instances: Vec<NestedPrefabRef>,
    ) -> Result<(), SceneError> {
        let def = NestedPrefabDef::new(name, base, instances)?;
        self.add_nested_def(def)
    }

    /// Inserts or replaces the nested definition `name`, built from `base`
    /// (renamed to `name`) and `instances`.
    ///
    /// Replacing an existing entry (flat or nested) never needs free capacity;
    /// inserting a new name requires free capacity and fails without changing
    /// the library when the definition is invalid, references are missing,
    /// cycles are introduced or expanded limits are exceeded.
    pub fn set_nested(
        &mut self,
        name: &str,
        base: Prefab,
        instances: Vec<NestedPrefabRef>,
    ) -> Result<(), SceneError> {
        let def = NestedPrefabDef::new(name, base, instances)?;
        if !self.entries.contains_key(&def.name) && self.entries.len() >= MAX_PREFAB_LIBRARY_ENTRIES
        {
            return Err(SceneError::LimitExceeded {
                what: "prefab library entries",
                limit: MAX_PREFAB_LIBRARY_ENTRIES,
            });
        }
        self.flatten_prefab(&def.name, Some(&def), &mut Vec::new())?;
        self.entries
            .insert(def.name.clone(), LibraryEntry::Nested(def));
        Ok(())
    }

    /// Resolves any library entry (flat prefab or nested definition) into a
    /// self-contained flat [`Prefab`].
    ///
    /// A flat entry is cloned unchanged. A nested definition is expanded
    /// recursively: base entities keep local ids `0..base.len()`; each
    /// reference's expanded entities are appended in reference order with
    /// contiguous local ids, its root attached under `parent_local`, its
    /// optional root transform override applied, then its component overrides
    /// applied relative to the child's expanded local ids. Reference
    /// definitions are read fresh from the library, so edits to a referenced
    /// prefab are reflected immediately. An unknown name yields
    /// [`SceneError::InvalidPrefab`].
    pub fn expand(&self, name: &str) -> Result<Prefab, SceneError> {
        let mut stack = Vec::new();
        self.flatten_prefab(name, None, &mut stack)
    }

    fn flatten_prefab(
        &self,
        name: &str,
        overlay: Option<&NestedPrefabDef>,
        stack: &mut Vec<String>,
    ) -> Result<Prefab, SceneError> {
        if let Some(def) = overlay {
            if def.name == name {
                return self.flatten_nested(def, overlay, stack);
            }
        }
        match self.entries.get(name) {
            Some(LibraryEntry::Flat(prefab)) => Ok(prefab.clone()),
            Some(LibraryEntry::Nested(def)) => self.flatten_nested(def, overlay, stack),
            None => Err(unknown_prefab(name)),
        }
    }

    fn flatten_nested(
        &self,
        def: &NestedPrefabDef,
        overlay: Option<&NestedPrefabDef>,
        stack: &mut Vec<String>,
    ) -> Result<Prefab, SceneError> {
        validate_nested_def_local(def)?;
        if stack.iter().any(|current| current == &def.name) {
            return Err(SceneError::InvalidPrefab(format!(
                "prefab nesting cycle detected at {:?}",
                def.name
            )));
        }
        if stack.len() >= MAX_PREFAB_NESTING_DEPTH {
            return Err(SceneError::LimitExceeded {
                what: "prefab nesting depth",
                limit: MAX_PREFAB_NESTING_DEPTH,
            });
        }
        stack.push(def.name.clone());
        let result = self.flatten_nested_inner(def, overlay, stack);
        stack.pop();
        result
    }

    fn flatten_nested_inner(
        &self,
        def: &NestedPrefabDef,
        overlay: Option<&NestedPrefabDef>,
        stack: &mut Vec<String>,
    ) -> Result<Prefab, SceneError> {
        let base_len = def.base.entities.len();
        let mut entities = def.base.entities.clone();
        for (index, reference) in def.instances.iter().enumerate() {
            if reference.parent_local as usize >= base_len {
                return Err(SceneError::InvalidPrefab(format!(
                    "nested prefab {:?} instance {index} parent local id {} does not exist in the base prefab",
                    def.name, reference.parent_local
                )));
            }
            let child = self.flatten_prefab(&reference.prefab, overlay, stack)?;
            let child_len = child.entities.len();
            let base_offset = entities.len();
            let total = base_offset
                .checked_add(child_len)
                .ok_or(SceneError::LimitExceeded {
                    what: "prefab entities",
                    limit: MAX_ENTITIES,
                })?;
            if total > MAX_ENTITIES {
                return Err(SceneError::LimitExceeded {
                    what: "prefab entities",
                    limit: MAX_ENTITIES,
                });
            }
            let offset_u32 = u32::try_from(base_offset).map_err(|_| SceneError::LimitExceeded {
                what: "prefab entities",
                limit: MAX_ENTITIES,
            })?;
            let root_override_value = match &reference.root_local_override {
                Some(transform) => {
                    transform.validate()?;
                    Some(transform.to_component_value()?)
                }
                None => None,
            };
            for (child_index, child_entity) in child.entities.into_iter().enumerate() {
                let parent =
                    if child_index == 0 {
                        Some(reference.parent_local)
                    } else {
                        let child_parent = child_entity.parent.ok_or_else(|| {
                            SceneError::InvalidPrefab(format!(
                                "nested prefab {:?} child entity {child_index} has no parent",
                                reference.prefab
                            ))
                        })?;
                        Some(offset_u32.checked_add(child_parent).ok_or(
                            SceneError::LimitExceeded {
                                what: "prefab entities",
                                limit: MAX_ENTITIES,
                            },
                        )?)
                    };
                let mut components = child_entity.components;
                if child_index == 0 {
                    if let Some(value) = &root_override_value {
                        components.insert(COMPONENT_TRANSFORM.to_owned(), value.clone());
                    }
                }
                entities.push(PrefabEntity { parent, components });
            }
            for component_override in &reference.overrides {
                if component_override.local as usize >= child_len {
                    return Err(SceneError::InvalidPrefab(format!(
                        "nested prefab {:?} instance {index} override local id {} is outside prefab {:?} with {child_len} expanded entities",
                        def.name, component_override.local, reference.prefab
                    )));
                }
                let target_index = base_offset
                    .checked_add(component_override.local as usize)
                    .ok_or(SceneError::LimitExceeded {
                        what: "prefab entities",
                        limit: MAX_ENTITIES,
                    })?;
                let Some(target) = entities.get_mut(target_index) else {
                    return Err(SceneError::InvalidPrefab(format!(
                        "nested prefab {:?} instance {index} override target {target_index} is out of range",
                        def.name
                    )));
                };
                target.components.insert(
                    component_override.component.clone(),
                    component_override.value.clone(),
                );
            }
        }
        validate_structure(&entities)?;
        Ok(Prefab {
            name: def.name.clone(),
            entities,
        })
    }

    /// Embeds one resolved library entry (`child_name`) into another resolved
    /// entry (`base_name`) under `parent_local` (optionally overriding the
    /// child root's transform) and returns the combined flat prefab, leaving
    /// the library unchanged.
    ///
    /// Both names are resolved with [`PrefabLibrary::expand`], so flat
    /// prefabs and nested definitions can be mixed. The result keeps
    /// `base_name` as its prefab name; use [`PrefabLibrary::add_nested`] to
    /// store a renamed flat copy. Unknown names (and every error of
    /// [`Prefab::embed`]) fail without changing anything.
    pub fn build_nested(
        &self,
        base_name: &str,
        child_name: &str,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<Prefab, SceneError> {
        let base = self.expand(base_name)?;
        let child = self.expand(child_name)?;
        base.embed(&child, parent_local, root_local_override)
    }

    /// Alias for [`PrefabLibrary::build_nested`]: returns `base_name` with the
    /// resolved `child_name` embedded under `parent_local`.
    pub fn nest(
        &self,
        base_name: &str,
        child_name: &str,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<Prefab, SceneError> {
        self.build_nested(base_name, child_name, parent_local, root_local_override)
    }

    /// Replaces the stored entry `name` with the flat result of embedding the
    /// resolved entry `child_name` into it, and returns the new flat prefab.
    ///
    /// Both prefabs must already be stored; unknown names, invalid parent
    /// locals, overrides and limit violations fail without changing the
    /// library. Embedding a prefab into itself is allowed and duplicates its
    /// hierarchy under the requested parent local. The replaced entry becomes a
    /// flat prefab even when `name` previously held a nested definition.
    pub fn embed_into(
        &mut self,
        name: &str,
        child_name: &str,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<Prefab, SceneError> {
        let nested = self.build_nested(name, child_name, parent_local, root_local_override)?;
        self.entries
            .insert(name.to_owned(), LibraryEntry::Flat(nested.clone()));
        Ok(nested)
    }

    /// Builds the resolved `base_name` with the resolved `child_name` embedded
    /// and stores the flat result under the new name `new_name`, returning the
    /// stored prefab.
    ///
    /// Fails without changing the library when `new_name` is not a valid
    /// prefab name, is already present (any entry kind), when the library is
    /// full, or when nesting fails.
    pub fn add_nested(
        &mut self,
        new_name: &str,
        base_name: &str,
        child_name: &str,
        parent_local: u32,
        root_local_override: Option<Transform>,
    ) -> Result<Prefab, SceneError> {
        validate_prefab_name(new_name)?;
        let nested = self.build_nested(base_name, child_name, parent_local, root_local_override)?;
        let renamed = Prefab {
            name: new_name.to_owned(),
            entities: nested.entities,
        };
        self.add(renamed.clone())?;
        Ok(renamed)
    }

    /// Instantiates the library entry `name` into `scene`, forwarding to
    /// [`Prefab::instantiate_at`] with the same `parent` and `root_override`.
    ///
    /// Flat entries are instantiated directly; nested definitions are expanded
    /// with [`PrefabLibrary::expand`] first, so `PrefabInstance::map` contains
    /// every expanded local id (base entities followed by each reference's
    /// entities in reference order) and all events, atomicity and limit
    /// guarantees of [`Prefab::instantiate_at`] apply. An unknown name is
    /// reported as [`SceneError::InvalidPrefab`] with the name in the message,
    /// and leaves `scene` untouched.
    pub fn instantiate(
        &self,
        name: &str,
        scene: &mut Scene,
        parent: Option<EntityId>,
        root_override: Option<Transform>,
    ) -> Result<PrefabInstance, SceneError> {
        let prefab = self.expand(name)?;
        prefab.instantiate_at(scene, parent, root_override)
    }

    /// Serializes the library deterministically.
    ///
    /// A library without nested definitions serializes as `trit-prefab-lib 1`
    /// text, byte-identical to earlier versions. A library with at least one
    /// nested definition serializes as `trit-prefab-lib 2` text with flat and
    /// nested entries in ascending name order. Entries always end with a
    /// newline; an empty library is exactly `trit-prefab-lib 1\n`. This method
    /// cannot fail; use [`PrefabLibrary::try_to_text`] to enforce
    /// [`MAX_PREFAB_LIBRARY_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let has_nested = self
            .entries
            .values()
            .any(|entry| matches!(entry, LibraryEntry::Nested(_)));
        if has_nested {
            out.push_str(PREFAB_LIBRARY_HEADER_V2);
        } else {
            out.push_str(PREFAB_LIBRARY_HEADER);
        }
        out.push('\n');
        for entry in self.entries.values() {
            match entry {
                LibraryEntry::Flat(prefab) => {
                    out.push_str("prefab\n");
                    prefab.encode_prefab_body(&mut out);
                    out.push_str("end\n");
                }
                LibraryEntry::Nested(def) => encode_nested_def(def, &mut out),
            }
        }
        out
    }

    /// Like [`PrefabLibrary::to_text`], but rejects a document above
    /// [`MAX_PREFAB_LIBRARY_BYTES`].
    pub fn try_to_text(&self) -> Result<String, SceneError> {
        let text = self.to_text();
        if text.len() > MAX_PREFAB_LIBRARY_BYTES {
            return Err(SceneError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_PREFAB_LIBRARY_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a library from `trit-prefab-lib 1` or `trit-prefab-lib 2` text.
    ///
    /// Parsing is strict: the header, per-entry `prefab` blocks (a full prefab
    /// body and terminating `end`) and version 2 `nested` blocks (`name`,
    /// `base` prefab body, `instance` lines with canonical root overrides and
    /// strictly ascending `override` lines), strictly ascending unique names
    /// across both entry kinds, the entry count limit, the text size limit,
    /// reference existence, cycles and expansion limits are all validated
    /// before the library is built. Version 2 documents must contain at least
    /// one `nested` block; flat-only libraries use version 1. Unsorted or
    /// duplicate names, malformed prefabs or references, trailing data, blank
    /// lines and raw carriage returns are rejected.
    pub fn from_text(text: &str) -> Result<PrefabLibrary, SceneError> {
        if text.len() > MAX_PREFAB_LIBRARY_BYTES {
            return Err(SceneError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_PREFAB_LIBRARY_BYTES,
            });
        }
        let lines = document_lines(text)?;
        let version_two = match lines.first().copied() {
            Some(PREFAB_LIBRARY_HEADER) => false,
            Some(PREFAB_LIBRARY_HEADER_V2) => true,
            _ => {
                return Err(SceneError::Parse {
                    line: 1,
                    message: format!(
                        "expected header {PREFAB_LIBRARY_HEADER:?} or {PREFAB_LIBRARY_HEADER_V2:?}"
                    ),
                })
            }
        };
        let mut library = PrefabLibrary::new();
        let mut index = 1usize;
        let mut previous_name: Option<String> = None;
        let mut nested_entries: Vec<(usize, String)> = Vec::new();
        while index < lines.len() {
            let line_no = index + 1;
            let kind = lines[index];
            let is_nested = kind == "nested";
            if kind != "prefab" && !(version_two && is_nested) {
                return Err(SceneError::Parse {
                    line: line_no,
                    message: format!("expected `prefab`, found {:?}", lines[index]),
                });
            }
            if library.entries.len() >= MAX_PREFAB_LIBRARY_ENTRIES {
                return Err(SceneError::Parse {
                    line: line_no,
                    message: format!(
                        "prefab count exceeds the limit of {MAX_PREFAB_LIBRARY_ENTRIES}"
                    ),
                });
            }
            let name_line_no = line_no + 1;
            if is_nested {
                let (def, next) = parse_nested_body(&lines, index + 1, line_no)?;
                check_entry_order(&mut previous_name, &def.name, name_line_no)?;
                nested_entries.push((line_no, def.name.clone()));
                library
                    .entries
                    .insert(def.name.clone(), LibraryEntry::Nested(def));
                index = next;
            } else {
                let (name, entities, next) = parse_prefab_body(&lines, index + 1, true)?;
                check_entry_order(&mut previous_name, &name, name_line_no)?;
                library
                    .entries
                    .insert(name.clone(), LibraryEntry::Flat(Prefab { name, entities }));
                index = next;
            }
        }
        if version_two && nested_entries.is_empty() {
            return Err(SceneError::Parse {
                line: 1,
                message: format!(
                    "{PREFAB_LIBRARY_HEADER_V2} requires at least one nested entry; use {PREFAB_LIBRARY_HEADER} for flat libraries"
                ),
            });
        }
        // Semantic validation after all entries are present so references may
        // point forward in name order.
        for (line_no, name) in &nested_entries {
            if let Err(error) = library.flatten_prefab(name, None, &mut Vec::new()) {
                return Err(SceneError::Parse {
                    line: *line_no,
                    message: error.to_string(),
                });
            }
        }
        Ok(library)
    }

    /// Atomically saves the canonical text of this library to `path`.
    ///
    /// The text is written to a uniquely named temporary file in the same
    /// directory, flushed and synced, then renamed over `path`; on failure the
    /// temporary file is removed and `path` is left untouched. Text above
    /// [`MAX_PREFAB_LIBRARY_BYTES`] is rejected before touching the filesystem.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), SceneError> {
        let path = path.as_ref();
        let text = self.try_to_text()?;
        let file_name = path
            .file_name()
            .ok_or_else(|| SceneError::Io(format!("path {} has no file name", path.display())))?;
        let mut temp_name = std::ffi::OsString::from(".");
        temp_name.push(file_name);
        temp_name.push(format!(
            ".{}.{}.tmp",
            std::process::id(),
            SAVE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let temp_path = path.with_file_name(temp_name);
        let result = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temp_path, path)
        })();
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = std::fs::remove_file(&temp_path);
                Err(SceneError::Io(format!(
                    "failed to save prefab library to {}: {error}",
                    path.display()
                )))
            }
        }
    }

    /// Loads and strictly parses a library from `path`.
    ///
    /// Files larger than [`MAX_PREFAB_LIBRARY_BYTES`] are rejected from their
    /// metadata before being read. A missing or unreadable file is reported as
    /// [`SceneError::Io`]. Because [`PrefabLibrary::save`] replaces files
    /// atomically, a load observes either the old or the new complete library.
    pub fn load(path: impl AsRef<Path>) -> Result<PrefabLibrary, SceneError> {
        let path = path.as_ref();
        let metadata = std::fs::metadata(path).map_err(|error| {
            SceneError::Io(format!("failed to read {}: {error}", path.display()))
        })?;
        let bytes = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
        if bytes > MAX_PREFAB_LIBRARY_BYTES {
            return Err(SceneError::TextTooLarge {
                bytes,
                limit: MAX_PREFAB_LIBRARY_BYTES,
            });
        }
        let text = std::fs::read_to_string(path).map_err(|error| {
            SceneError::Io(format!("failed to read {}: {error}", path.display()))
        })?;
        PrefabLibrary::from_text(&text)
    }
}

impl std::fmt::Display for PrefabLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "PrefabLibrary({} prefabs: {})",
            self.entries.len(),
            self.names().join(", ")
        )
    }
}

fn unknown_prefab(name: &str) -> SceneError {
    SceneError::InvalidPrefab(format!("prefab {name:?} is not in the library"))
}

fn parse_error(line: usize, message: impl Into<String>) -> SceneError {
    SceneError::Parse {
        line,
        message: message.into(),
    }
}

/// Validates everything about a nested definition that does not require the
/// surrounding library (structure, local parent ids, references' shape,
/// override ordering and limits).
pub(crate) fn validate_nested_def_local(def: &NestedPrefabDef) -> Result<(), SceneError> {
    validate_prefab_name(&def.name)?;
    validate_prefab_name(&def.base.name)?;
    if def.base.name != def.name {
        return Err(SceneError::InvalidPrefab(format!(
            "nested prefab definition name {:?} does not match its base prefab name {:?}",
            def.name, def.base.name
        )));
    }
    validate_structure(&def.base.entities)?;
    if def.instances.len() > MAX_NESTED_PREFAB_REFS {
        return Err(SceneError::LimitExceeded {
            what: "nested prefab refs",
            limit: MAX_NESTED_PREFAB_REFS,
        });
    }
    let base_len = def.base.entities.len();
    for (index, reference) in def.instances.iter().enumerate() {
        validate_prefab_name(&reference.prefab)?;
        if reference.prefab == def.name {
            return Err(SceneError::InvalidPrefab(format!(
                "nested prefab {:?} cannot reference itself",
                def.name
            )));
        }
        if reference.parent_local as usize >= base_len {
            return Err(SceneError::InvalidPrefab(format!(
                "nested prefab {:?} instance {index} parent local id {} does not exist in the base prefab with {base_len} entities",
                def.name, reference.parent_local
            )));
        }
        if let Some(transform) = &reference.root_local_override {
            transform.validate()?;
        }
        if reference.overrides.len() > MAX_PREFAB_OVERRIDES_PER_REF {
            return Err(SceneError::LimitExceeded {
                what: "prefab overrides",
                limit: MAX_PREFAB_OVERRIDES_PER_REF,
            });
        }
        let mut previous: Option<(u32, &str)> = None;
        for component_override in &reference.overrides {
            if let Some((previous_local, previous_component)) = previous {
                if (
                    component_override.local,
                    component_override.component.as_str(),
                ) <= (previous_local, previous_component)
                {
                    return Err(SceneError::InvalidPrefab(format!(
                        "nested prefab {:?} instance {index} overrides must be strictly ascending by (local id, component) with no duplicates",
                        def.name
                    )));
                }
            }
            previous = Some((
                component_override.local,
                component_override.component.as_str(),
            ));
            validate_component_name(&component_override.component)?;
            component_override.value.validate()?;
        }
    }
    Ok(())
}

fn check_entry_order(
    previous: &mut Option<String>,
    name: &str,
    line: usize,
) -> Result<(), SceneError> {
    if let Some(previous) = previous {
        if previous == name {
            return Err(parse_error(line, format!("duplicate prefab name {name:?}")));
        }
        if name < previous.as_str() {
            return Err(parse_error(
                line,
                format!("prefab names must be in ascending order; {name:?} follows {previous:?}"),
            ));
        }
    }
    *previous = Some(name.to_owned());
    Ok(())
}

fn encode_nested_def(def: &NestedPrefabDef, out: &mut String) {
    out.push_str("nested\n");
    out.push_str("name ");
    encode_escaped_string(&def.name, out);
    out.push('\n');
    out.push_str("base\n");
    def.base.encode_prefab_body(out);
    out.push_str("end\n");
    for reference in &def.instances {
        out.push_str("instance ");
        let _ = write!(out, "{} ", reference.parent_local);
        encode_escaped_string(&reference.prefab, out);
        out.push(' ');
        match &reference.root_local_override {
            None => out.push_str("none"),
            Some(transform) => match transform.to_component_value() {
                Ok(value) => encode_value(&value, out),
                Err(_) => out.push_str("none"),
            },
        }
        out.push('\n');
        for component_override in &reference.overrides {
            let _ = write!(
                out,
                "override {} {} ",
                component_override.local, component_override.component
            );
            encode_value(&component_override.value, out);
            out.push('\n');
        }
    }
    out.push_str("end\n");
}

fn parse_nested_body(
    lines: &[&str],
    start: usize,
    block_line: usize,
) -> Result<(NestedPrefabDef, usize), SceneError> {
    let name_line_no = start + 1;
    let Some(name_line) = lines.get(start).copied() else {
        return Err(parse_error(name_line_no, "missing name line"));
    };
    let name_text = name_line
        .strip_prefix("name ")
        .ok_or_else(|| parse_error(name_line_no, "expected `name \"...\"`"))?;
    let name = parse_quoted_string_full(name_text, name_line_no)?;
    validate_prefab_name(&name).map_err(|error| parse_error(name_line_no, error.to_string()))?;
    let mut index = start + 1;
    let base_line_no = index + 1;
    if lines.get(index).copied() != Some("base") {
        return Err(parse_error(base_line_no, "expected `base`"));
    }
    index += 1;
    let (base_name, base_entities, next) =
        parse_prefab_body(lines, index, true).map_err(|error| match error {
            SceneError::Parse { .. } => error,
            other => parse_error(base_line_no + 1, other.to_string()),
        })?;
    let base = Prefab {
        name: base_name,
        entities: base_entities,
    };
    index = next;
    let mut instances: Vec<NestedPrefabRef> = Vec::new();
    let mut current: Option<NestedPrefabRef> = None;
    loop {
        if index >= lines.len() {
            return Err(parse_error(
                lines.len() + 1,
                "unterminated nested block (missing end)",
            ));
        }
        let line_no = index + 1;
        let line = lines[index];
        if line == "end" {
            index += 1;
            break;
        }
        if let Some(rest) = line.strip_prefix("instance ") {
            if let Some(reference) = current.take() {
                instances.push(reference);
            }
            if instances.len() >= MAX_NESTED_PREFAB_REFS {
                return Err(parse_error(
                    line_no,
                    format!(
                        "nested prefab ref count exceeds the limit of {MAX_NESTED_PREFAB_REFS}"
                    ),
                ));
            }
            current = Some(parse_instance_line(rest, line_no)?);
            index += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix("override ") {
            let Some(reference) = current.as_mut() else {
                return Err(parse_error(
                    line_no,
                    "override line before any instance line",
                ));
            };
            if reference.overrides.len() >= MAX_PREFAB_OVERRIDES_PER_REF {
                return Err(parse_error(
                    line_no,
                    format!("override count exceeds the limit of {MAX_PREFAB_OVERRIDES_PER_REF}"),
                ));
            }
            let component_override = parse_override_line(rest, line_no)?;
            if let Some(previous) = reference.overrides.last() {
                if (
                    component_override.local,
                    component_override.component.as_str(),
                ) <= (previous.local, previous.component.as_str())
                {
                    return Err(parse_error(
                        line_no,
                        "overrides must be strictly ascending by (local id, component) with no duplicates",
                    ));
                }
            }
            reference.overrides.push(component_override);
            index += 1;
            continue;
        }
        return Err(parse_error(
            line_no,
            format!("unknown field {line:?} in nested prefab block"),
        ));
    }
    if let Some(reference) = current.take() {
        instances.push(reference);
    }
    let def = NestedPrefabDef {
        name,
        base,
        instances,
    };
    validate_nested_def_local(&def).map_err(|error| match error {
        SceneError::InvalidPrefabName(invalid) => {
            parse_error(name_line_no, format!("invalid prefab name {invalid:?}"))
        }
        other => parse_error(block_line, other.to_string()),
    })?;
    Ok((def, index))
}

fn parse_instance_line(rest: &str, line: usize) -> Result<NestedPrefabRef, SceneError> {
    let Some((parent_token, remainder)) = rest.split_once(' ') else {
        return Err(parse_error(
            line,
            "instance line needs a parent local id, a quoted prefab name and an override",
        ));
    };
    let raw_parent = parse_canonical_u64_token(parent_token, line, "instance parent local id")?;
    let parent_local = u32::try_from(raw_parent).map_err(|_| {
        parse_error(
            line,
            format!("instance parent local id {raw_parent} is outside u32 range"),
        )
    })?;
    let mut parser = ValueParser::new(remainder, line);
    let prefab = parser.parse_string()?;
    validate_prefab_name(&prefab).map_err(|error| parse_error(line, error.to_string()))?;
    let remaining = parser.rest();
    let Some(override_text) = remaining.strip_prefix(' ') else {
        return Err(parse_error(
            line,
            "instance line needs `none` or a transform value after the quoted prefab name",
        ));
    };
    let root_local_override = if override_text == "none" {
        None
    } else {
        if override_text.is_empty() {
            return Err(parse_error(
                line,
                "missing instance root transform override",
            ));
        }
        let value = parse_value_full(override_text, line)?;
        let transform = Transform::from_component_value(&value).map_err(|error| {
            parse_error(
                line,
                format!("invalid instance root transform override: {error}"),
            )
        })?;
        Some(transform)
    };
    Ok(NestedPrefabRef {
        parent_local,
        prefab,
        root_local_override,
        overrides: Vec::new(),
    })
}

fn parse_override_line(rest: &str, line: usize) -> Result<PrefabComponentOverride, SceneError> {
    let Some((local_token, remainder)) = rest.split_once(' ') else {
        return Err(parse_error(
            line,
            "override line needs a local id, a component name and a value",
        ));
    };
    let raw_local = parse_canonical_u64_token(local_token, line, "override local id")?;
    let local = u32::try_from(raw_local).map_err(|_| {
        parse_error(
            line,
            format!("override local id {raw_local} is outside u32 range"),
        )
    })?;
    let Some((component, value_text)) = remainder.split_once(' ') else {
        return Err(parse_error(
            line,
            "override line needs a component name and a value",
        ));
    };
    validate_component_name(component)
        .map_err(|_| parse_error(line, format!("invalid component name {component:?}")))?;
    if value_text.is_empty() {
        return Err(parse_error(line, "missing override value"));
    }
    let value = parse_value_full(value_text, line)?;
    Ok(PrefabComponentOverride {
        local,
        component: component.to_owned(),
        value,
    })
}
