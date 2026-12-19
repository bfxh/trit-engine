//! Change detection between the asset database and a previous cook manifest.
//!
//! [`detect_changes`] reads every registered asset's source (with the same
//! size and root-escape rules as [`crate::cook`]) and compares the result with
//! a previous [`crate::CookManifest`]:
//!
//! - `added`: assets in the database with no previous manifest entry.
//! - `modified`: assets whose previous entry differs in `source_hash`,
//!   `importer`, `settings_digest` or `dependencies`. With
//!   [`detect_changes_with_registry`] a difference in the importer's current
//!   version also marks the asset as modified.
//! - `removed`: GUIDs present in the previous manifest but absent from the
//!   database.
//! - `affected`: every GUID that needs attention. It is the union of `added`,
//!   `modified`, `removed` and every asset reachable from `added ∪ modified`
//!   by zero or more reverse-dependency steps in the graph formed by the union
//!   of the database's current dependency edges and the previous manifest's
//!   dependency edges. Two assets are listed as affected when their direct or
//!   transitive dependency changed, even if their own source and settings did
//!   not.
//!
//! All four lists are sorted ascending and contain no duplicates. A missing
//! source file is reported as [`CookError::MissingSource`]; unknown
//! dependencies and cycles in the database are reported before any source is
//! read, exactly as in the cook pipeline.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use crate::database::AssetDatabase;
use crate::error::CookError;
use crate::guid::AssetGuid;
use crate::hash::ContentHash;
use crate::importer::ImporterRegistry;
use crate::manifest::CookManifest;
use crate::pipeline::{canonical_source_root, read_source, settings_digest, MAX_SOURCE_BYTES};

/// Sorted sets describing how the database differs from a previous manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeSet {
    /// Assets that are new in the database (sorted ascending).
    pub added: Vec<AssetGuid>,
    /// Assets whose source, importer, settings or dependencies changed
    /// (sorted ascending).
    pub modified: Vec<AssetGuid>,
    /// Assets present in the previous manifest but removed from the database
    /// (sorted ascending).
    pub removed: Vec<AssetGuid>,
    /// All added, modified and removed assets plus their transitive dependents
    /// (sorted ascending).
    pub affected: Vec<AssetGuid>,
}

/// Detects changes using the default [`MAX_SOURCE_BYTES`] source limit.
///
/// Importer versions cannot be observed without a registry, so version bumps
/// are not reported as modifications here; use
/// [`detect_changes_with_registry`] when the registry is available. (The cook
/// pipeline still detects version bumps through the cache key.)
pub fn detect_changes(
    root: &Path,
    db: &AssetDatabase,
    previous: &CookManifest,
) -> Result<ChangeSet, CookError> {
    detect_changes_inner(root, db, None, previous)
}

/// Detects changes like [`detect_changes`] and also compares each existing
/// entry's `importer_version` with the version reported by the registered
/// importer.
///
/// When an importer is not registered, the version comparison is skipped for
/// its assets (the cook pipeline reports [`CookError::MissingImporter`] when
/// such an asset is actually cooked).
pub fn detect_changes_with_registry(
    root: &Path,
    db: &AssetDatabase,
    registry: &ImporterRegistry,
    previous: &CookManifest,
) -> Result<ChangeSet, CookError> {
    detect_changes_inner(root, db, Some(registry), previous)
}

fn detect_changes_inner(
    root: &Path,
    db: &AssetDatabase,
    registry: Option<&ImporterRegistry>,
    previous: &CookManifest,
) -> Result<ChangeSet, CookError> {
    if root.as_os_str().is_empty() {
        return Err(CookError::InvalidOption {
            name: "root",
            message: "source root must not be empty".to_string(),
        });
    }
    db.topological_order()?;
    let canonical_root = canonical_source_root(root)?;
    let mut added: Vec<AssetGuid> = Vec::new();
    let mut modified: Vec<AssetGuid> = Vec::new();

    for record in db.iter() {
        let guid = record.guid;
        let source = read_source(
            root,
            canonical_root.as_deref(),
            guid,
            &record.path,
            MAX_SOURCE_BYTES,
        )?;
        let source_hash = ContentHash::of(&source);
        let current_settings = settings_digest(&record.settings);
        let Some(entry) = previous.get(guid) else {
            added.push(guid);
            continue;
        };
        let mut changed = entry.source_hash != source_hash
            || entry.importer != record.importer
            || entry.settings_digest != current_settings
            || entry.dependencies != record.dependencies;
        if !changed {
            if let Some(importer) = registry.and_then(|reg| reg.get(record.importer.as_str())) {
                if entry.importer_version != importer.version() {
                    changed = true;
                }
            }
        }
        if changed {
            modified.push(guid);
        }
    }

    let mut removed: Vec<AssetGuid> = previous
        .entries()
        .map(|entry| entry.guid)
        .filter(|guid| !db.contains(*guid))
        .collect();

    added.sort_unstable();
    modified.sort_unstable();
    removed.sort_unstable();

    // Union of reverse dependency edges from the current database and the
    // previous manifest.
    let mut reverse: BTreeMap<AssetGuid, BTreeSet<AssetGuid>> = BTreeMap::new();
    for record in db.iter() {
        for &dependency in &record.dependencies {
            reverse.entry(dependency).or_default().insert(record.guid);
        }
    }
    for entry in previous.entries() {
        for &dependency in &entry.dependencies {
            reverse.entry(dependency).or_default().insert(entry.guid);
        }
    }

    let mut visited: BTreeSet<AssetGuid> = BTreeSet::new();
    let mut queue: VecDeque<AssetGuid> = VecDeque::new();
    for &guid in added.iter().chain(modified.iter()) {
        if visited.insert(guid) {
            queue.push_back(guid);
        }
    }
    while let Some(guid) = queue.pop_front() {
        let Some(dependents) = reverse.get(&guid) else {
            continue;
        };
        for &dependent in dependents {
            if visited.insert(dependent) {
                queue.push_back(dependent);
            }
        }
    }

    let mut affected: BTreeSet<AssetGuid> = visited;
    affected.extend(added.iter().copied());
    affected.extend(modified.iter().copied());
    affected.extend(removed.iter().copied());

    Ok(ChangeSet {
        added,
        modified,
        removed,
        affected: affected.into_iter().collect(),
    })
}
