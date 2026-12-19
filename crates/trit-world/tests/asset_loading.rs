//! Raw asset reads and package-relative file containment.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_world::{LevelPack, PackError, PackMeta, World};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        loop {
            let count = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "trit-asset-loading-{tag}-{}-{count}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create {}: {error}", path.display()),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Only a directory successfully created by this instance is ever removed.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    fs::write(path, bytes).expect("write fixture");
}

fn assert_io<T: std::fmt::Debug>(result: Result<T, PackError>) {
    let error = result.expect_err("file operation must fail");
    assert!(matches!(error, PackError::Io(_)), "{error}");
    assert!(!error.to_string().is_empty());
}

#[test]
fn ids_and_names_resolve_and_read_binary_assets_after_loading() {
    let temp = TempDir::new("binary");
    let root = temp.path().join("package");
    let mut pack = LevelPack::new("binary-assets");
    let id = pack.add_asset("blob", "assets/blob.bin").unwrap();
    let alias = pack.add_asset("alias", "assets/blob.bin").unwrap();
    assert_eq!(id, 1);
    assert_eq!(alias, 2);
    assert_eq!(pack.asset_by_id(id), pack.asset_by_name("blob"));
    pack.add_world(World::new(2_000)).unwrap();
    pack.save(&root).unwrap();
    assert!(
        !root.join("assets/blob.bin").exists(),
        "save only writes references"
    );

    let binary = [0, 0xff, 0x80, b'A', 0, 1];
    write(root.join("assets/blob.bin"), binary);
    let pack = LevelPack::load(&root).unwrap();
    let meta = pack.meta();
    assert_eq!(meta.asset_by_id(id), meta.asset_by_name("blob"));
    assert_eq!(meta.asset_by_id(id).unwrap().path, "assets/blob.bin");
    assert_eq!(meta.asset_by_name("alias").unwrap().id, alias);
    assert!(meta.asset_by_id(0).is_none());
    assert!(meta.asset_by_id(999).is_none());
    assert!(meta.asset_by_name("Blob").is_none());
    assert!(pack.asset_by_name("unknown").is_none());
    assert!(pack.asset_by_id(999).is_none());

    let canonical = fs::canonicalize(root.join("assets/blob.bin")).unwrap();
    assert_eq!(meta.resolve_asset(&root, "blob").unwrap(), canonical);
    assert_eq!(meta.resolve_asset_by_id(&root, id).unwrap(), canonical);
    assert_eq!(pack.resolve_asset(&root, "alias").unwrap(), canonical);
    assert_eq!(pack.resolve_asset_by_id(&root, id).unwrap(), canonical);
    assert_eq!(meta.read_asset(&root, "blob").unwrap(), binary);
    assert_eq!(meta.read_asset_by_id(&root, id).unwrap(), binary);
    assert_eq!(pack.read_asset(&root, "blob").unwrap(), binary);
    assert_eq!(pack.read_asset_by_id(&root, id).unwrap(), binary);
    assert_eq!(pack.read_asset_limited(&root, "blob", 6).unwrap(), binary);
    assert_eq!(pack.read_asset_by_id_limited(&root, id, 6).unwrap(), binary);
    assert!(pack.missing_assets(&root).is_empty());

    let noncanonical_root = root.join("..").join("package");
    assert_eq!(
        meta.resolve_asset_by_id(&noncanonical_root, id).unwrap(),
        canonical
    );
    write(root.join("assets/blob.bin"), [0xfe, 0, 0xfd]);
    assert_eq!(meta.read_asset_by_id(&root, id).unwrap(), [0xfe, 0, 0xfd]);
    assert_eq!(pack.read_asset(&root, "alias").unwrap(), [0xfe, 0, 0xfd]);
}

#[test]
fn asset_path_keeps_its_unchecked_join_semantics() {
    let mut pack = LevelPack::new("paths");
    let id = pack.add_asset("missing", "assets/missing.bin").unwrap();
    let relative_root = Path::new("not-an-absolute-package-root");
    let joined = relative_root.join("assets/missing.bin");
    assert_eq!(
        pack.asset_path(relative_root, "missing"),
        Some(joined.clone())
    );
    assert_eq!(pack.asset_path_by_id(relative_root, id), Some(joined));
    assert!(pack.asset_path(relative_root, "unknown").is_none());
    assert!(pack.asset_path_by_id(relative_root, 999).is_none());
}

#[test]
fn unknown_references_are_distinct_from_missing_files_and_roots() {
    let temp = TempDir::new("missing");
    let mut pack = LevelPack::new("missing");
    let id = pack.add_asset("missing", "assets/missing.bin").unwrap();
    let meta = pack.meta();
    let absent_root = temp.path().join("absent");

    for root in [temp.path(), absent_root.as_path()] {
        assert_io(meta.resolve_asset(root, "missing"));
        assert_io(meta.resolve_asset_by_id(root, id));
        assert_io(meta.read_asset(root, "missing"));
        assert_io(meta.read_asset_by_id_limited(root, id, 0));
        assert_io(pack.resolve_asset_by_id(root, id));
        assert_io(pack.read_asset_limited(root, "missing", 8));
        assert_eq!(pack.missing_assets(root).len(), 1);
        assert!(pack.asset_path_by_id(root, id).is_some());

        assert!(matches!(
            meta.resolve_asset_by_id(root, 999),
            Err(PackError::UnknownAsset(999))
        ));
        assert!(matches!(
            meta.read_asset_by_id(root, 999),
            Err(PackError::UnknownAsset(999))
        ));
        assert!(matches!(
            pack.read_asset_by_id_limited(root, 999, 0),
            Err(PackError::UnknownAsset(999))
        ));
        for result in [
            meta.resolve_asset(root, "unknown").map(|_| ()),
            meta.read_asset(root, "unknown").map(|_| ()),
            pack.read_asset_limited(root, "unknown", 0).map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(PackError::UnknownAssetName(ref name)) if name == "unknown")
            );
        }
    }

    let root_file = temp.path().join("root-file");
    write(&root_file, b"not a directory");
    assert_io(meta.resolve_asset_by_id(&root_file, id));
    assert_io(meta.read_asset_by_id(&root_file, id));
    assert!(PackMeta::new("empty").asset_by_id(id).is_none());
}

#[test]
fn directories_are_not_assets_even_with_a_zero_byte_limit() {
    let temp = TempDir::new("directory");
    fs::create_dir_all(temp.path().join("assets/folder")).unwrap();
    let mut pack = LevelPack::new("directories");
    let id = pack.add_asset("folder", "assets/folder").unwrap();
    let meta = pack.meta();
    assert_io(meta.resolve_asset(temp.path(), "folder"));
    assert_io(meta.resolve_asset_by_id(temp.path(), id));
    assert_io(meta.read_asset(temp.path(), "folder"));
    assert_io(meta.read_asset_by_id_limited(temp.path(), id, 0));
    assert_io(pack.read_asset_by_id(temp.path(), id));
    assert_eq!(pack.missing_assets(temp.path()).len(), 1);
}

#[test]
fn byte_limits_reject_oversize_without_returning_truncated_data() {
    let temp = TempDir::new("limits");
    let mut pack = LevelPack::new("limits");
    let id = pack.add_asset("blob", "blob.bin").unwrap();
    let meta = pack.meta();
    write(temp.path().join("blob.bin"), [0xff, 1, 2, 3, 4]);
    for limit in [5, 6, u64::MAX] {
        assert_eq!(
            meta.read_asset_by_id_limited(temp.path(), id, limit)
                .unwrap(),
            [0xff, 1, 2, 3, 4]
        );
        assert_eq!(
            meta.read_asset_limited(temp.path(), "blob", limit)
                .unwrap()
                .len(),
            5
        );
    }
    for limit in [0, 1, 4] {
        let error = meta
            .read_asset_by_id_limited(temp.path(), id, limit)
            .unwrap_err();
        assert!(
            matches!(error, PackError::AssetTooLarge { id: actual, size: 5, limit: actual_limit } if actual == id && actual_limit == limit),
            "{error}"
        );
        assert!(matches!(
            pack.read_asset_limited(temp.path(), "blob", limit),
            Err(PackError::AssetTooLarge { .. })
        ));
    }

    let size = 16 * 1024 * 1024;
    fs::File::create(temp.path().join("blob.bin"))
        .unwrap()
        .set_len(size)
        .unwrap();
    let error = meta.read_asset_limited(temp.path(), "blob", 3).unwrap_err();
    assert!(
        matches!(error, PackError::AssetTooLarge { id: actual, size: actual_size, limit: 3 } if actual == id && actual_size == size),
        "{error}"
    );
}

#[test]
fn empty_assets_can_be_read_repeatedly_with_a_zero_byte_limit() {
    let temp = TempDir::new("empty");
    let mut pack = LevelPack::new("empty");
    let id = pack.add_asset("empty", "empty.bin").unwrap();
    write(temp.path().join("empty.bin"), []);
    let meta = pack.meta();
    for _ in 0..2 {
        assert!(meta.read_asset(temp.path(), "empty").unwrap().is_empty());
        assert!(meta
            .read_asset_by_id_limited(temp.path(), id, 0)
            .unwrap()
            .is_empty());
        assert!(pack
            .read_asset_limited(temp.path(), "empty", 0)
            .unwrap()
            .is_empty());
    }
}

#[test]
fn lexical_paths_are_checked_the_same_way_on_all_platforms() {
    let temp = TempDir::new("lexical");
    for path in [
        "",
        "../outside.bin",
        "a/../b",
        "./a",
        "a/./b",
        "a/.",
        "..",
        "/absolute.bin",
        "//server/share/file",
        r"\root",
        r"..\file",
        r"a\file",
        r"\\server\share\file",
        "C:/outside.bin",
        "C:outside.bin",
        "assets/data.bin:stream",
        "level.manifest",
    ] {
        let mut pack = LevelPack::new("bad-path");
        assert!(
            matches!(pack.add_asset("blob", path), Err(PackError::Parse { .. })),
            "asset path {path:?}"
        );
        assert!(
            matches!(
                pack.add_scene_file(World::new(2_000), path),
                Err(PackError::Parse { .. })
            ),
            "scene path {path:?}"
        );
        for record in [format!("asset 1 blob {path}"), format!("scene {path}")] {
            write(
                temp.path().join("level.manifest"),
                format!("trit-pack 2\nname bad\nticks 0\n{record}\nend\n"),
            );
            let error = LevelPack::load(temp.path()).unwrap_err();
            assert!(
                matches!(error, PackError::Parse { .. }),
                "{path:?}: {error}"
            );
        }
    }
    let mut pack = LevelPack::new("valid-path");
    assert!(pack.add_asset("blob", "assets/nested/blob.bin").is_ok());
    assert!(pack
        .add_scene_file(World::new(2_000), "scenes/nested/world.trit")
        .is_ok());
}

#[test]
fn scene_loading_rejects_missing_files_and_directories_as_io_errors() {
    let temp = TempDir::new("scenes");
    for path in ["scenes/missing.trit", "scenes/folder"] {
        write(
            temp.path().join("level.manifest"),
            format!("trit-pack 2\nname scenes\nticks 0\nscene {path}\nend\n"),
        );
        if path.ends_with("folder") {
            fs::create_dir_all(temp.path().join(path)).unwrap();
        }
        assert_io(LevelPack::load(temp.path()));
    }
}

#[cfg(unix)]
#[test]
fn asset_symlinks_cannot_escape_through_files_or_parent_directories() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("asset-symlinks");
    let root = temp.path().join("package");
    let outside = temp.path().join("package-outside");
    write(outside.join("blob.bin"), [0xff, 0, 0xfe]);
    fs::create_dir_all(root.join("assets")).unwrap();
    symlink(outside.join("blob.bin"), root.join("assets/escape.bin")).unwrap();
    symlink(&outside, root.join("linked")).unwrap();
    let mut pack = LevelPack::new("escape");
    let file_id = pack.add_asset("file", "assets/escape.bin").unwrap();
    let dir_id = pack.add_asset("directory", "linked/blob.bin").unwrap();
    let meta = pack.meta();
    for id in [file_id, dir_id] {
        let error = meta.resolve_asset_by_id(&root, id).unwrap_err();
        assert!(matches!(error, PackError::Io(_)), "{error}");
        assert!(
            error.to_string().contains("outside package root"),
            "{error}"
        );
        assert_io(meta.read_asset_by_id(&root, id));
        assert_io(pack.read_asset_by_id_limited(&root, id, 3));
        assert!(pack.asset_path_by_id(&root, id).unwrap().is_file());
    }
    assert_eq!(pack.missing_assets(&root).len(), 2);
}

#[cfg(unix)]
#[test]
fn scene_symlinks_cannot_escape_through_files_or_parent_directories() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("scene-symlinks");
    let root = temp.path().join("package");
    let outside = temp.path().join("package-outside");
    write(
        outside.join("world.trit"),
        World::new(2_000).to_scene_text(),
    );
    fs::create_dir_all(root.join("scenes")).unwrap();
    symlink(outside.join("world.trit"), root.join("scenes/escape.trit")).unwrap();
    symlink(&outside, root.join("linked")).unwrap();
    for path in ["scenes/escape.trit", "linked/world.trit"] {
        write(
            root.join("level.manifest"),
            format!("trit-pack 2\nname escape\nticks 0\nscene {path}\nend\n"),
        );
        let error = LevelPack::load(&root).unwrap_err();
        assert!(matches!(error, PackError::Io(_)), "{error}");
        assert!(
            error.to_string().contains("outside package root"),
            "{error}"
        );
    }
}

#[cfg(unix)]
#[test]
fn in_package_symlinks_and_a_symlinked_package_root_are_allowed() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new("internal-symlinks");
    let root = temp.path().join("package");
    let alias = temp.path().join("package-alias");
    write(root.join("assets/blob.bin"), [0xff, 0]);
    write(
        root.join("scenes/world.trit"),
        World::new(2_000).to_scene_text(),
    );
    symlink("blob.bin", root.join("assets/alias.bin")).unwrap();
    symlink("world.trit", root.join("scenes/alias.trit")).unwrap();
    symlink(&root, &alias).unwrap();
    let mut pack = LevelPack::new("internal");
    let id = pack.add_asset("blob", "assets/alias.bin").unwrap();
    pack.add_scene_file(World::new(2_000), "scenes/alias.trit")
        .unwrap();
    write(root.join("level.manifest"), pack.manifest_text().unwrap());
    let loaded = LevelPack::load(&alias).unwrap();
    assert_eq!(loaded.worlds().len(), 1);
    assert_eq!(
        loaded.resolve_asset_by_id(&alias, id).unwrap(),
        fs::canonicalize(root.join("assets/blob.bin")).unwrap()
    );
    assert_eq!(
        loaded.read_asset_by_id_limited(&alias, id, 2).unwrap(),
        [0xff, 0]
    );
    assert!(loaded.missing_assets(&alias).is_empty());
}
