mod common;

use trit_assets::{AssetIdIndex, AssetLibraryError, RuntimeAssetLibrary};
use trit_cook::CookCache;

#[test]
fn library_numeric_mapping_helpers_cover_both_directions() {
    let temp = common::TempDir::new("mapping-library");
    let root = temp.join("cache");
    let cache = CookCache::open(&root).expect("open cache");
    let a = common::guid(0xa1);
    let b = common::guid(0xa2);
    let c = common::guid(0xa3);
    let d = common::guid(0xa4);
    let manifest = common::manifest_with(vec![
        common::numeric_entry(&cache, a, "30", &[("text", b"asset-a")]),
        common::numeric_entry(&cache, b, "10\n", &[("text", b"asset-b")]),
        common::make_entry(&cache, c, Vec::new(), &[("text", b"asset-c")]),
        common::numeric_entry(&cache, d, "20\n", &[("text", b"asset-d")]),
    ]);
    let library = RuntimeAssetLibrary::new(&root, manifest).expect("verified library");

    // Existing accessors.
    assert_eq!(library.resolve_numeric_asset(10), Some(b));
    assert_eq!(library.numeric_ids().len(), 3);

    // Sorted (u64, AssetGuid) listing.
    assert_eq!(library.numeric_asset_ids(), vec![(10, b), (20, d), (30, a)]);
    assert_eq!(library.guid_for_numeric(10), Some(b));
    assert_eq!(library.guid_for_numeric(20), Some(d));
    assert_eq!(library.guid_for_numeric(30), Some(a));
    assert_eq!(library.guid_for_numeric(0), None);
    assert_eq!(library.guid_for_numeric(99), None);

    // Reverse direction: a GUID has at most one numeric id.
    assert_eq!(library.numeric_id_for_guid(a), Some(30));
    assert_eq!(library.numeric_id_for_guid(b), Some(10));
    assert_eq!(library.numeric_id_for_guid(d), Some(20));
    assert_eq!(library.numeric_id_for_guid(c), None);
    assert_eq!(library.numeric_ids_for_guid(a), vec![30]);
    assert_eq!(library.numeric_ids_for_guid(b), vec![10]);
    assert_eq!(library.numeric_ids_for_guid(c), Vec::<u64>::new());
    assert_eq!(library.numeric_ids_for_guid(common::guid(0xff)), Vec::new());
}

#[test]
fn asset_id_index_snapshot_matches_library_and_is_immutable() {
    let temp = common::TempDir::new("mapping-index");
    let root = temp.join("cache");
    let cache = CookCache::open(&root).expect("open cache");
    let a = common::guid(0xb1);
    let b = common::guid(0xb2);
    let c = common::guid(0xb3);
    let manifest = common::manifest_with(vec![
        common::numeric_entry(&cache, a, "7", &[("text", b"a")]),
        common::numeric_entry(&cache, b, "3", &[("text", b"b")]),
        common::make_entry(&cache, c, Vec::new(), &[("text", b"c")]),
    ]);
    let mut library = RuntimeAssetLibrary::new(&root, manifest).expect("library");
    let index = AssetIdIndex::from_library(&library);
    assert_eq!(index.len(), 2);
    assert!(!index.is_empty());
    assert_eq!(index.entries(), vec![(3, b), (7, a)]);
    assert_eq!(index.guid_for_numeric(3), Some(b));
    assert_eq!(index.guid_for_numeric(7), Some(a));
    assert_eq!(index.guid_for_numeric(4), None);
    assert_eq!(index.numeric_for_guid(a), Some(7));
    assert_eq!(index.numeric_for_guid(b), Some(3));
    assert_eq!(index.numeric_for_guid(c), None);
    assert_eq!(index.numeric_ids_for_guid(a), vec![7]);
    assert_eq!(index.numeric_ids_for_guid(c), Vec::<u64>::new());
    assert!(index.contains_numeric(3));
    assert!(!index.contains_numeric(4));
    assert!(index.contains_guid(a));
    assert!(!index.contains_guid(c));
    // Clone and equality.
    assert_eq!(index.clone(), index);

    // Reloading the library with changed asset_id artifacts updates the
    // library accessors; a previously taken snapshot stays unchanged.
    let new_manifest = common::manifest_with(vec![
        common::numeric_entry(&cache, a, "8", &[("text", b"a")]),
        common::numeric_entry(&cache, b, "3", &[("text", b"b")]),
        common::numeric_entry(&cache, c, "9", &[("text", b"c")]),
    ]);
    let report = library.reload(new_manifest).expect("reload");
    assert_eq!(report.updated, vec![a, c]);
    assert_eq!(library.numeric_asset_ids(), vec![(3, b), (8, a), (9, c)]);
    assert_eq!(library.numeric_id_for_guid(a), Some(8));
    assert_eq!(library.numeric_id_for_guid(c), Some(9));
    assert_eq!(library.guid_for_numeric(7), None);
    assert_eq!(library.guid_for_numeric(8), Some(a));
    assert_eq!(library.guid_for_numeric(9), Some(c));
    // Old snapshot is immutable.
    assert_eq!(index.entries(), vec![(3, b), (7, a)]);
    assert_eq!(index.numeric_for_guid(a), Some(7));
    assert_eq!(index.guid_for_numeric(9), None);
    // New snapshot reflects the reload.
    let updated = AssetIdIndex::from_library(&library);
    assert_eq!(updated.entries(), vec![(3, b), (8, a), (9, c)]);
    assert_eq!(updated.numeric_ids_for_guid(c), vec![9]);
    assert_eq!(updated.guid_for_numeric(7), None);
}

#[test]
fn empty_index_and_empty_library_have_no_mappings() {
    let empty = AssetIdIndex::default();
    assert_eq!(empty.len(), 0);
    assert!(empty.is_empty());
    assert!(empty.entries().is_empty());
    assert_eq!(empty.guid_for_numeric(1), None);
    assert_eq!(empty.numeric_for_guid(common::guid(1)), None);
    assert!(empty.numeric_ids_for_guid(common::guid(1)).is_empty());
    assert!(!empty.contains_numeric(1));
    assert!(!empty.contains_guid(common::guid(1)));

    let temp = common::TempDir::new("mapping-empty");
    let root = temp.join("cache");
    let _cache = CookCache::open(&root).expect("open cache");
    let library = RuntimeAssetLibrary::new(&root, trit_cook::CookManifest::new()).expect("library");
    assert!(library.numeric_asset_ids().is_empty());
    assert!(library.numeric_id_for_guid(common::guid(1)).is_none());
    let index = AssetIdIndex::from_library(&library);
    assert_eq!(index, AssetIdIndex::default());
}

#[test]
fn duplicate_numeric_ids_are_still_rejected_by_library_construction() {
    let temp = common::TempDir::new("mapping-duplicate");
    let root = temp.join("cache");
    let cache = CookCache::open(&root).expect("open cache");
    let a = common::guid(0xc1);
    let b = common::guid(0xc2);
    let manifest = common::manifest_with(vec![
        common::numeric_entry(&cache, a, "5", &[]),
        common::numeric_entry(&cache, b, "5", &[]),
    ]);
    match RuntimeAssetLibrary::new(&root, manifest) {
        Err(AssetLibraryError::DuplicateNumericId { id, first, second }) => {
            assert_eq!(id, 5);
            assert_eq!((first, second), (a, b));
        }
        other => panic!("expected duplicate numeric id error, got {other:?}"),
    }
}
