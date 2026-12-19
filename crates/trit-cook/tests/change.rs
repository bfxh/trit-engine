mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use common::{call_count, counter, guid, record, TempDir, TestImporter};
use trit_cook::{
    cook, detect_changes, detect_changes_with_registry, AssetDatabase, AssetGuid, ChangeSet,
    CookCache, CookError, CookManifest, ImporterRegistry,
};

struct Env {
    dir: TempDir,
    root: std::path::PathBuf,
    cache: CookCache,
}

impl Env {
    fn new(label: &str) -> Self {
        let dir = TempDir::new(label);
        let root = dir.join("src");
        fs::create_dir_all(&root).unwrap();
        let cache = CookCache::open(dir.join("cache")).unwrap();
        Self { dir, root, cache }
    }

    fn write(&self, relative: &str, bytes: &[u8]) {
        self.dir.write(&format!("src/{relative}"), bytes);
    }
}

fn echo_registry(version: u32, calls: &Arc<std::sync::atomic::AtomicUsize>) -> ImporterRegistry {
    let mut registry = ImporterRegistry::new();
    registry
        .register(Box::new(TestImporter::echo("echo", version, calls)))
        .unwrap();
    registry
}

fn empty_changes() -> ChangeSet {
    ChangeSet {
        added: Vec::new(),
        modified: Vec::new(),
        removed: Vec::new(),
        affected: Vec::new(),
    }
}

#[test]
fn detect_changes_reports_added_modified_removed_and_affected() {
    let env = Env::new("change-sets");
    for name in ["a", "b", "c", "d"] {
        env.write(name, name.as_bytes());
    }
    let a = guid(1);
    let b = guid(2);
    let c = guid(3);
    let d = guid(4);
    let mut db = AssetDatabase::new();
    db.register(record(a, "a", "echo")).unwrap();
    db.register(record(b, "b", "echo").with_dependencies(&[a]))
        .unwrap();
    db.register(record(c, "c", "echo")).unwrap();
    db.register(record(d, "d", "echo")).unwrap();
    let calls = counter();
    let registry = echo_registry(1, &calls);
    let report = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    let previous = report.manifest.clone();

    // Nothing changed.
    assert_eq!(
        detect_changes(&env.root, &db, &previous).unwrap(),
        empty_changes()
    );

    // Modify b's source, remove c, add e, change d's settings.
    env.write("b", b"B-modified");
    assert!(db.remove(c).is_some());
    env.write("e", b"E");
    let e = guid(5);
    db.register(record(e, "e", "echo")).unwrap();
    db.update(record(d, "d", "echo").with_setting("k", "v"))
        .unwrap();

    let changes = detect_changes(&env.root, &db, &previous).unwrap();
    assert_eq!(changes.added, vec![e]);
    assert_eq!(changes.modified, vec![b, d]);
    assert_eq!(changes.removed, vec![c]);
    assert_eq!(changes.affected, vec![b, c, d, e]);
    assert!(!changes.affected.contains(&a));
}

#[test]
fn detect_changes_propagates_through_reverse_dependencies() {
    let env = Env::new("change-chain");
    for name in ["a", "b", "c", "d", "e"] {
        env.write(name, name.as_bytes());
    }
    let a = guid(1);
    let b = guid(2);
    let c = guid(3);
    let d = guid(4);
    let e = guid(5);
    let mut db = AssetDatabase::new();
    db.register(record(a, "a", "echo")).unwrap();
    db.register(record(b, "b", "echo").with_dependencies(&[a]))
        .unwrap();
    db.register(record(c, "c", "echo").with_dependencies(&[b]))
        .unwrap();
    db.register(record(d, "d", "echo").with_dependencies(&[c]))
        .unwrap();
    db.register(record(e, "e", "echo")).unwrap();
    let calls = counter();
    let registry = echo_registry(1, &calls);
    let first = cook(&env.root, &db, &registry, &env.cache, None).unwrap();
    assert_eq!(call_count(&calls), 5);

    // Upstream source change reaches every transitive dependent.
    env.write("a", b"A-modified");
    let changes = detect_changes(&env.root, &db, &first.manifest).unwrap();
    assert_eq!(changes.added, Vec::<AssetGuid>::new());
    assert_eq!(changes.modified, vec![a]);
    assert_eq!(changes.removed, Vec::<AssetGuid>::new());
    assert_eq!(changes.affected, vec![a, b, c, d]);
    assert!(!changes.affected.contains(&e));

    let second = cook(&env.root, &db, &registry, &env.cache, Some(&first.manifest)).unwrap();
    assert_eq!(second.cooked, vec![a, b, c, d]);
    assert_eq!(second.reused, vec![e]);

    // Adding a new dependency marks the dependent modified and still reaches
    // the unchanged downstream chain.
    env.write("f", b"F");
    let f = guid(6);
    db.register(record(f, "f", "echo")).unwrap();
    db.update(record(b, "b", "echo").with_dependencies(&[a, f]))
        .unwrap();
    let changes = detect_changes(&env.root, &db, &second.manifest).unwrap();
    assert_eq!(changes.added, vec![f]);
    assert_eq!(changes.modified, vec![b]);
    assert_eq!(changes.removed, Vec::<AssetGuid>::new());
    assert_eq!(changes.affected, vec![b, c, d, f]);
    assert!(!changes.affected.contains(&a));
    assert!(!changes.affected.contains(&e));
}

#[test]
fn detect_changes_combines_previous_and_current_dependency_edges() {
    let env = Env::new("change-removed");
    for name in ["a", "b", "c", "d", "e"] {
        env.write(name, name.as_bytes());
    }
    let a = guid(1);
    let b = guid(2);
    let c = guid(3);
    let d = guid(4);
    let e = guid(5);
    let mut db = AssetDatabase::new();
    db.register(record(a, "a", "echo")).unwrap();
    db.register(record(b, "b", "echo").with_dependencies(&[a]))
        .unwrap();
    db.register(record(c, "c", "echo").with_dependencies(&[b]))
        .unwrap();
    db.register(record(d, "d", "echo").with_dependencies(&[c]))
        .unwrap();
    db.register(record(e, "e", "echo")).unwrap();
    let calls = counter();
    let registry = echo_registry(1, &calls);
    let first = cook(&env.root, &db, &registry, &env.cache, None).unwrap();

    // Remove a (dropping b's dependency on it) and remove d.
    db.update(record(b, "b", "echo")).unwrap();
    assert!(db.remove(a).is_some());
    assert!(db.remove(d).is_some());
    db.validate().unwrap();

    let changes = detect_changes(&env.root, &db, &first.manifest).unwrap();
    assert!(changes.added.is_empty());
    assert_eq!(changes.modified, vec![b]);
    assert_eq!(changes.removed, vec![a, d]);
    // b is modified; c is reached through current edges; d is reached through
    // the previous manifest's edge c <- d even though d is already removed.
    assert_eq!(changes.affected, vec![a, b, c, d]);
    assert!(!changes.affected.contains(&e));
}

#[test]
fn detect_changes_checks_sources_graph_and_importer_versions() {
    let env = Env::new("change-errors");
    env.write("x", b"X");
    let x = guid(1);
    let mut db = AssetDatabase::new();
    db.register(record(x, "x", "echo")).unwrap();
    let v1_calls = counter();
    let registry_v1 = echo_registry(1, &v1_calls);
    let v2_calls = counter();
    let registry_v2 = echo_registry(2, &v2_calls);
    let first = cook(&env.root, &db, &registry_v1, &env.cache, None).unwrap();
    let previous = first.manifest.clone();

    // Without a registry, version bumps are invisible.
    assert_eq!(
        detect_changes(&env.root, &db, &previous).unwrap(),
        empty_changes()
    );
    assert_eq!(
        detect_changes_with_registry(&env.root, &db, &registry_v1, &previous).unwrap(),
        empty_changes()
    );
    assert_eq!(
        detect_changes_with_registry(&env.root, &db, &registry_v2, &previous).unwrap(),
        ChangeSet {
            added: Vec::new(),
            modified: vec![x],
            removed: Vec::new(),
            affected: vec![x],
        }
    );
    let mut without_echo = ImporterRegistry::new();
    without_echo
        .register(Box::new(TestImporter::echo("other", 9, &counter())))
        .unwrap();
    assert_eq!(
        detect_changes_with_registry(&env.root, &db, &without_echo, &previous).unwrap(),
        empty_changes()
    );

    // Added assets are reported even when their importer is not registered.
    env.write("y", b"Y");
    let y = guid(2);
    db.register(record(y, "y", "ghost")).unwrap();
    let changes = detect_changes_with_registry(&env.root, &db, &registry_v1, &previous).unwrap();
    assert_eq!(changes.added, vec![y]);
    assert_eq!(changes.affected, vec![y]);
    assert!(changes.modified.is_empty());
    assert!(db.remove(y).is_some());

    // Missing source.
    db.update(record(x, "gone", "echo")).unwrap();
    assert_eq!(
        detect_changes(&env.root, &db, &previous),
        Err(CookError::MissingSource {
            guid: x,
            path: "gone".to_string()
        })
    );
    let absent_root = env.dir.join("no-such-root");
    assert_eq!(
        detect_changes(&absent_root, &db, &previous),
        Err(CookError::MissingSource {
            guid: x,
            path: "gone".to_string()
        })
    );

    // Source path is a directory.
    fs::create_dir_all(env.root.join("adir")).unwrap();
    db.update(record(x, "adir", "echo")).unwrap();
    assert_eq!(
        detect_changes(&env.root, &db, &previous),
        Err(CookError::SourceNotFile {
            guid: x,
            path: "adir".to_string()
        })
    );

    // Empty root is rejected.
    assert!(matches!(
        detect_changes(Path::new(""), &db, &previous),
        Err(CookError::InvalidOption { name: "root", .. })
    ));

    // Graph errors are reported before reading sources.
    let mut staged = AssetDatabase::new();
    staged
        .register(record(x, "x", "echo").with_dependencies(&[guid(9)]))
        .unwrap();
    assert_eq!(
        detect_changes(&env.root, &staged, &previous),
        Err(CookError::UnknownDependency {
            asset: x,
            dependency: guid(9)
        })
    );
    let mut cyclic = AssetDatabase::new();
    cyclic
        .register(record(guid(1), "1", "echo").with_dependencies(&[guid(2)]))
        .unwrap();
    cyclic
        .register(record(guid(2), "2", "echo").with_dependencies(&[guid(1)]))
        .unwrap();
    assert_eq!(
        detect_changes(&env.root, &cyclic, &previous),
        Err(CookError::DependencyCycle(vec![guid(1), guid(2)]))
    );

    // detect_changes reads sources with the same missing-file semantics even
    // when the previous manifest is empty.
    let empty_previous = CookManifest::new();
    let mut missing = AssetDatabase::new();
    missing.register(record(x, "missing", "echo")).unwrap();
    assert_eq!(
        detect_changes(&env.root, &missing, &empty_previous),
        Err(CookError::MissingSource {
            guid: x,
            path: "missing".to_string()
        })
    );
}
