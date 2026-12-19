//! Read-only numeric asset id mapping helpers.
//!
//! Scenes and other data often refer to assets by numeric id (for example the
//! `render.asset` component) while runtime libraries identify assets by GUID.
//! [`RuntimeAssetLibrary`] already exposes its numeric index
//! ([`RuntimeAssetLibrary::numeric_asset_ids`],
//! [`RuntimeAssetLibrary::guid_for_numeric`],
//! [`RuntimeAssetLibrary::numeric_id_for_guid`] and
//! [`RuntimeAssetLibrary::numeric_ids_for_guid`]); [`AssetIdIndex`] is a
//! standalone immutable snapshot of that one-to-one mapping with lookups in
//! both directions, convenient for bridging code that should not keep a
//! borrow of the whole library.
//!
//! The mappings are derived exclusively from `asset_id` artifacts: an entry
//! has at most one such artifact (labels are unique) and the library rejects
//! a numeric id claimed by two entries, so every mapped GUID has exactly one
//! numeric id and every numeric id has exactly one GUID.

use std::collections::BTreeMap;

use trit_cook::AssetGuid;

use crate::runtime_library::RuntimeAssetLibrary;

/// An immutable snapshot of the numeric asset id <-> GUID mapping of a
/// verified [`RuntimeAssetLibrary`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AssetIdIndex {
    by_numeric: BTreeMap<u64, AssetGuid>,
    by_guid: BTreeMap<AssetGuid, u64>,
}

impl AssetIdIndex {
    /// Builds an index snapshot from a verified library's `asset_id`
    /// mappings.
    pub fn from_library(library: &RuntimeAssetLibrary) -> Self {
        let mut by_numeric = BTreeMap::new();
        let mut by_guid = BTreeMap::new();
        for (id, guid) in library.numeric_asset_ids() {
            by_numeric.insert(id, guid);
            by_guid.insert(guid, id);
        }
        Self {
            by_numeric,
            by_guid,
        }
    }

    /// Number of mapped numeric asset ids.
    pub fn len(&self) -> usize {
        self.by_numeric.len()
    }

    /// Whether no numeric asset id is mapped.
    pub fn is_empty(&self) -> bool {
        self.by_numeric.is_empty()
    }

    /// All `(numeric_id, guid)` pairs sorted ascending by numeric id.
    pub fn entries(&self) -> Vec<(u64, AssetGuid)> {
        self.by_numeric
            .iter()
            .map(|(&id, &guid)| (id, guid))
            .collect()
    }

    /// Returns the GUID mapped to numeric asset id `id`, if any.
    pub fn guid_for_numeric(&self, id: u64) -> Option<AssetGuid> {
        self.by_numeric.get(&id).copied()
    }

    /// Returns the numeric asset id mapped to `guid`, if any.
    pub fn numeric_for_guid(&self, guid: AssetGuid) -> Option<u64> {
        self.by_guid.get(&guid).copied()
    }

    /// Returns the numeric asset ids mapped to `guid` as a vector: either an
    /// empty vector or a single-element vector containing the id returned by
    /// [`AssetIdIndex::numeric_for_guid`].
    pub fn numeric_ids_for_guid(&self, guid: AssetGuid) -> Vec<u64> {
        self.by_guid.get(&guid).copied().into_iter().collect()
    }

    /// Whether numeric asset id `id` is mapped.
    pub fn contains_numeric(&self, id: u64) -> bool {
        self.by_numeric.contains_key(&id)
    }

    /// Whether `guid` has a numeric asset id mapping.
    pub fn contains_guid(&self, guid: AssetGuid) -> bool {
        self.by_guid.contains_key(&guid)
    }
}
