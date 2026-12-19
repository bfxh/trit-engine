//! Source asset database: records, validation, reverse edges and topological order.
//!
//! Records may be staged with dependencies that are not registered yet (for
//! example while an asset manifest is being loaded); only
//! [`AssetDatabase::topological_order`] and [`AssetDatabase::validate`] reject
//! unknown dependencies and cycles. `register` and `update` still validate all
//! other fields (path, settings, labels, limits, duplicates) before modifying
//! the database.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::CookError;
use crate::guid::{is_valid_token, AssetGuid, ImporterId};
use crate::path::validate_asset_path;

/// Maximum number of assets held by one [`AssetDatabase`].
pub const MAX_ASSETS: usize = 100_000;

/// Maximum number of settings entries on one source record.
pub const MAX_SETTINGS: usize = 64;

/// Maximum byte length of a settings key.
pub const MAX_SETTINGS_KEY_BYTES: usize = 128;

/// Maximum byte length of a settings value.
pub const MAX_SETTING_VALUE_BYTES: usize = 1024;

/// Maximum number of labels on one source record.
pub const MAX_LABELS: usize = 64;

/// Maximum number of unique dependencies on one source record.
pub const MAX_DEPENDENCIES: usize = 1024;

/// One source asset registered in an [`AssetDatabase`].
///
/// `settings` is a map (inherently key-sorted), `labels` is a set (inherently
/// sorted and unique). `dependencies` is a vector that [`AssetDatabase`]
/// normalizes by sorting ascending by GUID and removing duplicates whenever a
/// record is registered or updated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRecord {
    /// Stable asset identifier; also the database key.
    pub guid: AssetGuid,
    /// Relative source path; see [`crate::validate_asset_path`].
    pub path: String,
    /// Importer that cooks this asset.
    pub importer: ImporterId,
    /// Importer settings. Keys are 1..=128 bytes of `[A-Za-z0-9_.-]`; values
    /// are at most 1024 bytes and must not contain control characters.
    pub settings: BTreeMap<String, String>,
    /// Direct dependencies. Sorted ascending and deduplicated by the database.
    pub dependencies: Vec<AssetGuid>,
    /// Free-form classification labels, 1..=64 bytes of `[a-z0-9_.-]` each.
    pub labels: BTreeSet<String>,
}

impl SourceRecord {
    /// Creates a record with empty settings, dependencies and labels.
    pub fn new(guid: AssetGuid, path: impl Into<String>, importer: ImporterId) -> Self {
        Self {
            guid,
            path: path.into(),
            importer,
            settings: BTreeMap::new(),
            dependencies: Vec::new(),
            labels: BTreeSet::new(),
        }
    }

    /// Validates path, settings, labels and dependency count.
    ///
    /// Dependency ordering and duplicates are not checked here; use
    /// [`SourceRecord::normalized`] to obtain a canonical copy, which
    /// [`AssetDatabase::register`] and [`AssetDatabase::update`] do
    /// automatically.
    pub fn validate(&self) -> Result<(), CookError> {
        validate_asset_path(&self.path)?;
        if self.settings.len() > MAX_SETTINGS {
            return Err(CookError::TooManySettings {
                count: self.settings.len(),
                limit: MAX_SETTINGS,
            });
        }
        for (key, value) in &self.settings {
            if !is_valid_setting_key(key) {
                return Err(CookError::InvalidSettingKey { key: key.clone() });
            }
            if value.len() > MAX_SETTING_VALUE_BYTES || value.chars().any(char::is_control) {
                return Err(CookError::InvalidSettingValue { key: key.clone() });
            }
        }
        if self.labels.len() > MAX_LABELS {
            return Err(CookError::TooManySourceLabels {
                count: self.labels.len(),
                limit: MAX_LABELS,
            });
        }
        for label in &self.labels {
            if !is_valid_token(label) {
                return Err(CookError::InvalidSourceLabel {
                    label: label.clone(),
                });
            }
        }
        if self.dependencies.len() > MAX_DEPENDENCIES {
            return Err(CookError::TooManyDependencies {
                count: self.dependencies.len(),
                limit: MAX_DEPENDENCIES,
            });
        }
        Ok(())
    }

    /// Returns a copy whose dependencies are sorted ascending and deduplicated,
    /// after validating the other fields and the deduplicated dependency count.
    pub fn normalized(&self) -> Result<Self, CookError> {
        let mut record = self.clone();
        record.dependencies.sort_unstable();
        record.dependencies.dedup();
        record.validate()?;
        Ok(record)
    }

    /// Creates a normalized record with the given dependencies.
    pub fn with_dependencies(mut self, dependencies: &[AssetGuid]) -> Self {
        self.dependencies = dependencies.to_vec();
        self.dependencies.sort_unstable();
        self.dependencies.dedup();
        self
    }

    /// Inserts one label.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.labels.insert(label.into());
        self
    }

    /// Inserts one settings entry.
    pub fn with_setting(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.settings.insert(key.into(), value.into());
        self
    }
}

fn is_valid_setting_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_SETTINGS_KEY_BYTES
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// An in-memory database of source records.
///
/// The database keeps records sorted by GUID, indexes them by path (exact,
/// case-sensitive match) and maintains direct reverse dependency edges for
/// every declared dependency, including dependencies on GUIDs that are not
/// registered (those are reported later by [`AssetDatabase::topological_order`]).
#[derive(Clone, Debug)]
pub struct AssetDatabase {
    limit: usize,
    records: BTreeMap<AssetGuid, SourceRecord>,
    by_path: BTreeMap<String, AssetGuid>,
    dependents: BTreeMap<AssetGuid, BTreeSet<AssetGuid>>,
}

impl AssetDatabase {
    /// Creates an empty database with the [`MAX_ASSETS`] limit.
    pub fn new() -> Self {
        Self {
            limit: MAX_ASSETS,
            records: BTreeMap::new(),
            by_path: BTreeMap::new(),
            dependents: BTreeMap::new(),
        }
    }

    /// Creates an empty database with an explicit asset limit.
    ///
    /// The limit must be in `1..=MAX_ASSETS`.
    pub fn with_limit(limit: usize) -> Result<Self, CookError> {
        if limit == 0 || limit > MAX_ASSETS {
            return Err(CookError::InvalidLimit {
                name: "assets",
                value: limit,
                max: MAX_ASSETS,
            });
        }
        let mut database = Self::new();
        database.limit = limit;
        Ok(database)
    }

    /// Returns the configured maximum number of assets.
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Registers a new record.
    ///
    /// The record's dependencies are sorted and deduplicated first. All fields
    /// are validated before the database is modified. Dependencies on unknown
    /// GUIDs and dependency cycles are allowed at this stage; they are reported
    /// by [`AssetDatabase::topological_order`] and [`AssetDatabase::validate`].
    pub fn register(&mut self, record: SourceRecord) -> Result<(), CookError> {
        let record = record.normalized()?;
        if self.records.contains_key(&record.guid) {
            return Err(CookError::DuplicateGuid { guid: record.guid });
        }
        if self.by_path.contains_key(&record.path) {
            return Err(CookError::DuplicatePath {
                path: record.path.clone(),
            });
        }
        if self.records.len() >= self.limit {
            return Err(CookError::AssetLimit { limit: self.limit });
        }
        self.attach(record);
        Ok(())
    }

    /// Replaces an existing record with the same GUID.
    ///
    /// The record is validated and normalized first; the database is left
    /// untouched on any error. Returns [`CookError::AssetNotFound`] when the
    /// GUID is not registered and [`CookError::DuplicatePath`] when the new
    /// path belongs to a different asset.
    pub fn update(&mut self, record: SourceRecord) -> Result<(), CookError> {
        let record = record.normalized()?;
        if !self.records.contains_key(&record.guid) {
            return Err(CookError::AssetNotFound { guid: record.guid });
        }
        if let Some(&owner) = self.by_path.get(&record.path) {
            if owner != record.guid {
                return Err(CookError::DuplicatePath {
                    path: record.path.clone(),
                });
            }
        }
        let Some(old) = self.records.remove(&record.guid) else {
            return Err(CookError::AssetNotFound { guid: record.guid });
        };
        self.by_path.remove(&old.path);
        self.detach_edges(&old);
        self.attach(record);
        Ok(())
    }

    /// Removes a record and returns it, or `None` if the GUID is not registered.
    pub fn remove(&mut self, guid: AssetGuid) -> Option<SourceRecord> {
        let record = self.records.remove(&guid)?;
        self.by_path.remove(&record.path);
        self.detach_edges(&record);
        Some(record)
    }

    /// Returns the record for `guid`.
    pub fn get(&self, guid: AssetGuid) -> Option<&SourceRecord> {
        self.records.get(&guid)
    }

    /// Returns whether `guid` is registered.
    pub fn contains(&self, guid: AssetGuid) -> bool {
        self.records.contains_key(&guid)
    }

    /// Returns the number of registered assets.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns whether the database is empty.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Iterates records in ascending GUID order.
    pub fn iter(&self) -> impl Iterator<Item = &SourceRecord> + '_ {
        self.records.values()
    }

    /// Looks up a record by its exact, case-sensitive source path.
    pub fn get_by_path(&self, path: &str) -> Option<&SourceRecord> {
        let guid = self.by_path.get(path)?;
        self.records.get(guid)
    }

    /// Returns the direct dependents of `guid` in ascending GUID order.
    ///
    /// Only direct reverse edges are returned (assets that declare `guid` as a
    /// dependency), including edges to GUIDs that are not registered.
    pub fn dependents_of(&self, guid: AssetGuid) -> Vec<AssetGuid> {
        self.dependents
            .get(&guid)
            .map(|set| set.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Returns all assets in a deterministic topological order.
    ///
    /// Dependencies always appear before their dependents. Among assets whose
    /// dependencies are all satisfied, the smallest GUID is emitted first
    /// (Kahn's algorithm with a GUID-ascending tie-break).
    ///
    /// # Errors
    ///
    /// - [`CookError::UnknownDependency`] for the smallest asset (in GUID
    ///   order) that declares an unregistered dependency.
    /// - [`CookError::DependencyCycle`] when the graph contains a cycle.
    pub fn topological_order(&self) -> Result<Vec<AssetGuid>, CookError> {
        for record in self.records.values() {
            for &dependency in &record.dependencies {
                if !self.records.contains_key(&dependency) {
                    return Err(CookError::UnknownDependency {
                        asset: record.guid,
                        dependency,
                    });
                }
            }
        }

        let mut remaining: BTreeMap<AssetGuid, usize> = self
            .records
            .values()
            .map(|record| (record.guid, record.dependencies.len()))
            .collect();
        let mut ready: BTreeSet<AssetGuid> = remaining
            .iter()
            .filter(|(_, &count)| count == 0)
            .map(|(&guid, _)| guid)
            .collect();
        let mut order = Vec::with_capacity(self.records.len());
        while let Some(guid) = ready.iter().next().copied() {
            ready.remove(&guid);
            order.push(guid);
            remaining.remove(&guid);
            if let Some(dependents) = self.dependents.get(&guid) {
                for &dependent in dependents {
                    if let Some(count) = remaining.get_mut(&dependent) {
                        *count -= 1;
                        if *count == 0 {
                            ready.insert(dependent);
                        }
                    }
                }
            }
        }
        if order.len() == self.records.len() {
            return Ok(order);
        }
        let unresolved: BTreeSet<AssetGuid> = remaining.keys().copied().collect();
        Err(CookError::DependencyCycle(self.find_cycle(&unresolved)))
    }

    /// Validates every record and checks the dependency graph.
    ///
    /// Returns the first record validation error, or the unknown dependency or
    /// cycle error from [`AssetDatabase::topological_order`].
    pub fn validate(&self) -> Result<(), CookError> {
        for record in self.records.values() {
            record.validate()?;
        }
        self.topological_order()?;
        Ok(())
    }

    fn attach(&mut self, record: SourceRecord) {
        let guid = record.guid;
        self.by_path.insert(record.path.clone(), guid);
        for &dependency in &record.dependencies {
            self.dependents.entry(dependency).or_default().insert(guid);
        }
        self.records.insert(guid, record);
    }

    fn detach_edges(&mut self, record: &SourceRecord) {
        for &dependency in &record.dependencies {
            let empty = match self.dependents.get_mut(&dependency) {
                Some(set) => {
                    set.remove(&record.guid);
                    set.is_empty()
                }
                None => false,
            };
            if empty {
                self.dependents.remove(&dependency);
            }
        }
    }

    /// Finds the deterministic cycle described on [`CookError::DependencyCycle`].
    fn find_cycle(&self, unresolved: &BTreeSet<AssetGuid>) -> Vec<AssetGuid> {
        let Some(&start) = unresolved.iter().next() else {
            return Vec::new();
        };
        let mut position: BTreeMap<AssetGuid, usize> = BTreeMap::new();
        let mut walk: Vec<AssetGuid> = Vec::new();
        let mut current = start;
        loop {
            if let Some(&begin) = position.get(&current) {
                let mut cycle = walk[begin..].to_vec();
                if let Some((min_index, _)) =
                    cycle.iter().enumerate().min_by_key(|(_, guid)| **guid)
                {
                    cycle.rotate_left(min_index);
                }
                return cycle;
            }
            position.insert(current, walk.len());
            walk.push(current);
            let next = self
                .records
                .get(&current)
                .and_then(|record| {
                    record
                        .dependencies
                        .iter()
                        .copied()
                        .find(|dependency| unresolved.contains(dependency))
                })
                .unwrap_or(current);
            current = next;
        }
    }
}

impl Default for AssetDatabase {
    fn default() -> Self {
        Self::new()
    }
}
