//! `PrefabLibrary`: registry accessors and basic add/remove.
//!
//! Split out of `library.rs` in round 107; same code, own module.

use super::*;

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
}
