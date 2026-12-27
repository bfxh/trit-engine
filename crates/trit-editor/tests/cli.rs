//! Headless CLI: validate, convert, diff, merge, refs, help and exit codes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use trit_editor::cli::{run, CliError, CliOutcome};
use trit_editor::diff_scenes;
use trit_scene::{ComponentValue, EntityId, Prefab, Scene};
use trit_world::{Aabb, World};

/// A unique directory per test under `D:/tmp` (or the system temp dir); removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = if Path::new("D:/tmp").is_dir() {
            PathBuf::from("D:/tmp")
        } else {
            std::env::temp_dir()
        };
        let path = root.join(format!(
            "trit-editor-cli-{tag}-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn s(path: &Path) -> &str {
    path.to_str().expect("utf-8 temp path")
}

fn run_args(args: &[&str]) -> Result<CliOutcome, CliError> {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    run(&owned)
}

fn eid(raw: u64) -> EntityId {
    EntityId::new(raw).expect("non-zero entity id")
}

fn text(value: &str) -> ComponentValue {
    ComponentValue::Text(value.to_owned())
}

fn int(value: i64) -> ComponentValue {
    ComponentValue::Int(value)
}

/// One fixture entity: optional name plus components.
type ScenePart<'a> = (Option<&'a str>, &'a [(&'a str, ComponentValue)]);

/// Build a flat scene: one entity per entry, in order, with the given components.
fn scene_with(parts: &[ScenePart<'_>]) -> Scene {
    let mut scene = Scene::new();
    for (name, components) in parts {
        let id = match name {
            Some(name) => scene.spawn_named(name).unwrap(),
            None => scene.spawn(),
        };
        for (component, value) in *components {
            scene.set_component(id, component, value.clone()).unwrap();
        }
    }
    scene
}

fn write_scene_file(path: &Path, scene: &Scene) {
    fs::write(path, scene.to_text()).unwrap();
}

fn sample_prefab() -> Prefab {
    let mut source = Scene::new();
    let root = source.spawn_named("turret").unwrap();
    let barrel = source.spawn_named("barrel").unwrap();
    let base = source.spawn_named("base").unwrap();
    source.set_parent(barrel, Some(root)).unwrap();
    source.set_parent(base, Some(root)).unwrap();
    source.set_component(root, "tag", text("v1")).unwrap();
    Prefab::capture(&source, root, "turret").unwrap()
}

fn sample_world() -> World {
    let mut world = World::new(2_000);
    world.zone_mut(1);
    world.add_static(
        1,
        Aabb {
            min: [-500, -10, -500],
            max: [500, 10, 500],
        },
    );
    world.spawn(
        1,
        Aabb {
            min: [-100, 0, -100],
            max: [100, 200, 100],
        },
        [0, 0, 0],
        1,
    );
    world
}

#[test]
fn help_and_usage_errors() {
    let help = run_args(&["help"]).unwrap();
    assert_eq!(help.exit_code, 0);
    for needle in [
        "USAGE:", "validate", "convert", "diff", "merge", "refs", "--prefer", "--kind",
    ] {
        assert!(help.stdout.contains(needle), "help is missing {needle:?}");
    }
    assert_eq!(run_args(&["--help"]).unwrap(), help);
    assert_eq!(run_args(&["-h"]).unwrap(), help);
    assert_eq!(run_args(&["validate", "--help"]).unwrap(), help);
    assert_eq!(run_args(&["merge", "-h"]).unwrap(), help);

    for args in [
        vec![],
        vec!["bogus"],
        vec!["--unknown"],
        vec!["validate"],
        vec!["validate", "--kind", "weird", "f"],
        vec!["validate", "--kinds", "scene", "f"],
        vec!["validate", "--kind"],
        vec!["validate", "--kind="],
        vec!["validate", "--kind", "scene", "--kind", "prefab", "f"],
        vec!["diff"],
        vec!["diff", "one"],
        vec!["diff", "one", "two", "three"],
        vec!["diff", "--bogus", "one", "two"],
        vec!["merge"],
        vec!["merge", "--base", "b"],
        vec!["merge", "--base", "b", "--ours", "o", "--theirs", "t"],
        vec![
            "merge", "--base", "b", "--ours", "o", "--theirs", "t", "--out", "x", "--prefer",
            "sideways",
        ],
        vec![
            "merge", "--base", "b", "--ours", "o", "--theirs", "t", "--out", "x", "--prefer",
            "ours", "--prefer", "theirs",
        ],
        vec![
            "merge", "extra", "--base", "b", "--ours", "o", "--theirs", "t", "--out", "x",
        ],
        vec!["convert", "file"],
        vec!["convert", "--out", "o", "--out-dir", "d", "file"],
        vec!["convert", "--out", "o", "one", "two"],
        vec!["convert", "--out-dir", "d"],
        vec!["convert", "--out-dir=", "file"],
        vec!["refs"],
        vec!["refs", "f", "--asset"],
        vec!["refs", "f", "--asset", "1", "--asset", "2"],
        vec!["refs", "f", "--component", "Bad Name"],
        vec!["refs", "f", "--bogus"],
    ] {
        let error = run_args(&args).expect_err(&format!("{args:?} must be a usage error"));
        assert!(
            matches!(error, CliError::Usage(_)),
            "{args:?} gave {error:?}"
        );
        assert_eq!(error.exit_code(), 2, "{args:?}");
        assert!(
            error.to_string().contains("usage error"),
            "{args:?}: {error}"
        );
    }
}

#[test]
fn validate_accepts_scene_prefab_and_world_files() {
    let dir = TempDir::new("validate-ok");
    let scene_path = dir.join("level.scene");
    let prefab_path = dir.join("turret.prefab");
    let world_path = dir.join("world.scene");
    let scene = scene_with(&[(Some("root"), &[("tag", text("a"))]), (Some("child"), &[])]);
    write_scene_file(&scene_path, &scene);
    fs::write(&prefab_path, sample_prefab().to_text()).unwrap();
    fs::write(&world_path, sample_world().to_scene_text()).unwrap();

    let outcome = run_args(&["validate", s(&scene_path), s(&prefab_path), s(&world_path)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "validate: ok files=3 entities=7\n");

    // explicit kinds and the --flag=value form
    let outcome = run_args(&["validate", "--kind", "scene", s(&scene_path)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "validate: ok files=1 entities=2\n");

    let outcome = run_args(&["validate", "--kind=prefab", s(&prefab_path)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "validate: ok files=1 entities=3\n");

    let outcome = run_args(&["validate", "--kind", "world", s(&world_path)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "validate: ok files=1 entities=2\n");
}

#[test]
fn validate_reports_every_bad_file_and_continues() {
    let dir = TempDir::new("validate-bad");
    let good_scene = dir.join("good.scene");
    let good_prefab = dir.join("good.prefab");
    let bad_text = dir.join("bad.txt");
    let wrong_body = dir.join("wrong.body");
    let bad_prefab = dir.join("bad.prefab");
    let bad_world = dir.join("bad.world");
    let missing = dir.join("missing.scene");

    write_scene_file(&good_scene, &scene_with(&[(Some("a"), &[])]));
    fs::write(&good_prefab, sample_prefab().to_text()).unwrap();
    fs::write(&bad_text, "not a scene at all\n").unwrap();
    fs::write(&wrong_body, "trit-scene 1\nnext_id 0\n").unwrap();
    fs::write(
        &bad_prefab,
        "trit-prefab 1\nname \"x\"\nentity 0\nparent none\n",
    )
    .unwrap();
    fs::write(&bad_world, "trit-world 10\nthis is not a world\n").unwrap();

    let files = [
        s(&good_scene),
        s(&bad_text),
        s(&bad_prefab),
        s(&missing),
        s(&wrong_body),
        s(&good_prefab),
        s(&bad_world),
    ];
    let mut args = vec!["validate"];
    args.extend(files);
    let outcome = run_args(&args).unwrap();
    assert_eq!(outcome.exit_code, 1);
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(
        lines.len(),
        6,
        "five invalid lines plus one summary: {lines:#?}"
    );
    for (line, file) in lines[..5]
        .iter()
        .zip([files[1], files[2], files[3], files[4], files[6]])
    {
        assert!(
            line.starts_with(&format!("invalid {file}: ")),
            "unexpected report line {line:?}"
        );
    }
    assert_eq!(lines[5], "validate: failed files=7 invalid=5 valid=2");
    assert!(!outcome.stdout.contains(&format!("invalid {}:", files[0])));
    assert!(!outcome.stdout.contains(&format!("invalid {}:", files[5])));

    // an explicit kind that does not match the file content is invalid too
    let outcome = run_args(&["validate", "--kind", "prefab", s(&good_scene)]).unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert!(
        outcome
            .stdout
            .starts_with(&format!("invalid {}: ", s(&good_scene))),
        "{}",
        outcome.stdout
    );
    assert!(outcome
        .stdout
        .contains("validate: failed files=1 invalid=1 valid=0"));
}

#[test]
fn convert_writes_canonical_files_for_every_input_kind() {
    let dir = TempDir::new("convert-batch");
    let inputs = dir.join("inputs");
    fs::create_dir_all(&inputs).unwrap();
    let scene_path = inputs.join("level.scene");
    let prefab_path = inputs.join("turret.prefab");
    let world_path = inputs.join("world.scene");

    // non-canonical scene and prefab: the final newline is missing
    let scene = scene_with(&[(Some("root"), &[("tag", int(1))]), (Some("child"), &[])]);
    let canonical_scene = scene.to_text();
    fs::write(&scene_path, canonical_scene.trim_end_matches('\n')).unwrap();
    let canonical_prefab = sample_prefab().to_text();
    fs::write(&prefab_path, canonical_prefab.trim_end_matches('\n')).unwrap();
    // an older world version is upgraded to version 11 by to_scene_text
    let canonical_world = sample_world().to_scene_text();
    let older_world = canonical_world.replacen("trit-world 19", "trit-world 10", 1);
    fs::write(&world_path, &older_world).unwrap();
    assert_ne!(older_world, canonical_world);

    let out_dir = dir.join("out").join("nested");
    let outcome = run_args(&[
        "convert",
        "--out-dir",
        s(&out_dir),
        s(&scene_path),
        s(&prefab_path),
        s(&world_path),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    let expected = [
        format!(
            "converted {} -> {}",
            s(&scene_path),
            out_dir.join("level.scene").display()
        ),
        format!(
            "converted {} -> {}",
            s(&prefab_path),
            out_dir.join("turret.prefab").display()
        ),
        format!(
            "converted {} -> {}",
            s(&world_path),
            out_dir.join("world.scene").display()
        ),
        "convert: ok files=3".to_owned(),
    ];
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(
        lines,
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("level.scene")).unwrap(),
        canonical_scene
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("turret.prefab")).unwrap(),
        canonical_prefab
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("world.scene")).unwrap(),
        canonical_world
    );
    // inputs are not modified
    assert_eq!(
        fs::read_to_string(&scene_path).unwrap(),
        canonical_scene.trim_end_matches('\n')
    );
    assert_eq!(fs::read_to_string(&world_path).unwrap(), older_world);
}

#[test]
fn convert_single_output_and_kind_override() {
    let dir = TempDir::new("convert-single");
    let input = dir.join("weird.name");
    let output = dir.join("deep").join("out.scene");
    let scene = scene_with(&[(Some("root"), &[])]);
    fs::write(&input, scene.to_text().trim_end_matches('\n')).unwrap();

    let out_arg = format!("--out={}", output.display());
    let outcome = run_args(&["convert", &out_arg, "--kind=scene", s(&input)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!(
            "converted {} -> {}\nconvert: ok files=1\n",
            s(&input),
            output.display()
        )
    );
    assert_eq!(fs::read_to_string(&output).unwrap(), scene.to_text());
    assert_eq!(
        fs::read_to_string(&input).unwrap(),
        scene.to_text().trim_end_matches('\n')
    );
}

#[test]
fn convert_refuses_to_overwrite_its_input() {
    let dir = TempDir::new("convert-guard");
    let input = dir.join("scene.trt");
    let scene = scene_with(&[(Some("root"), &[])]);
    let original = scene.to_text().trim_end_matches('\n').to_owned();
    fs::write(&input, &original).unwrap();

    // explicit --out equal to the input path
    let outcome = run_args(&["convert", "--out", s(&input), s(&input)]).unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert!(
        outcome.stdout.contains(&format!(
            "failed {}: refusing to overwrite input file",
            s(&input)
        )),
        "{}",
        outcome.stdout
    );
    assert!(outcome
        .stdout
        .contains("convert: failed files=1 converted=0 failed=1"));
    assert_eq!(
        fs::read_to_string(&input).unwrap(),
        original,
        "the input must stay untouched"
    );

    // a non-canonical spelling of the same path is still refused
    let dotted = format!("{}/./scene.trt", s(dir.path()));
    let outcome = run_args(&["convert", "--out", &dotted, s(&input)]).unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.stdout.contains("refusing to overwrite input file"));
    assert_eq!(fs::read_to_string(&input).unwrap(), original);

    // --out-dir pointing at the input's own directory would overwrite it too
    let outcome = run_args(&["convert", "--out-dir", s(dir.path()), s(&input)]).unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert!(outcome.stdout.contains("refusing to overwrite input file"));
    assert_eq!(fs::read_to_string(&input).unwrap(), original);
}

#[test]
fn convert_batch_continues_after_a_bad_input_and_writes_nothing_for_it() {
    let dir = TempDir::new("convert-partial");
    let good_a = dir.join("a.scene");
    let bad = dir.join("bad.scene");
    let good_b = dir.join("b.scene");
    let out_dir = dir.join("out");
    let scene_a = scene_with(&[(Some("a"), &[])]);
    let scene_b = scene_with(&[(Some("b"), &[])]);
    fs::write(&good_a, scene_a.to_text().trim_end_matches('\n')).unwrap();
    fs::write(&bad, "trit-scene 1\nnext_id 0\n").unwrap();
    fs::write(&good_b, scene_b.to_text().trim_end_matches('\n')).unwrap();

    let outcome = run_args(&[
        "convert",
        "--out-dir",
        s(&out_dir),
        s(&good_a),
        s(&bad),
        s(&good_b),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 1);
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(lines.len(), 4, "{lines:#?}");
    assert_eq!(
        lines[0],
        format!(
            "converted {} -> {}",
            s(&good_a),
            out_dir.join("a.scene").display()
        )
    );
    assert!(
        lines[1].starts_with(&format!("failed {}: ", s(&bad))),
        "{}",
        lines[1]
    );
    assert_eq!(
        lines[2],
        format!(
            "converted {} -> {}",
            s(&good_b),
            out_dir.join("b.scene").display()
        )
    );
    assert_eq!(lines[3], "convert: failed files=3 converted=2 failed=1");
    assert_eq!(
        fs::read_to_string(out_dir.join("a.scene")).unwrap(),
        scene_a.to_text()
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("b.scene")).unwrap(),
        scene_b.to_text()
    );
    assert!(
        !out_dir.join("bad.scene").exists(),
        "a failed input must not leave an output file"
    );
    let leftovers: Vec<String> = fs::read_dir(&out_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        leftovers.len(),
        2,
        "no staging files left behind: {leftovers:?}"
    );
}

#[test]
fn diff_prints_counts_for_changed_and_identical_files() {
    let dir = TempDir::new("diff");
    let old_path = dir.join("old.scene");
    let new_path = dir.join("new.scene");
    let mut old = scene_with(&[
        (Some("a"), &[("v", int(1)), ("gone", int(1))]),
        (Some("b"), &[]),
        (Some("c"), &[]),
        (Some("doomed"), &[]),
    ]);
    assert!(old.despawn(eid(2)));
    let new = scene_with(&[
        (
            Some("a"),
            &[("v", int(2)), ("added", ComponentValue::Bool(true))],
        ),
        (Some("b"), &[]),
        (Some("c"), &[]),
    ]);
    fs::write(&old_path, old.to_text()).unwrap();
    fs::write(&new_path, new.to_text()).unwrap();

    let expected = diff_scenes(&old, &new);
    let outcome = run_args(&["diff", s(&old_path), s(&new_path)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, format!("diff: {expected}\n"));
    assert_eq!(
        outcome.stdout,
        "diff: entities_added=1 entities_removed=1 components_added=1 components_modified=1 components_removed=1 parent_changes=0\n"
    );

    let same = run_args(&["diff", s(&old_path), s(&old_path)]).unwrap();
    assert_eq!(same.exit_code, 0);
    assert_eq!(
        same.stdout,
        "diff: entities_added=0 entities_removed=0 components_added=0 components_modified=0 components_removed=0 parent_changes=0\ndiff: identical\n"
    );
}

#[test]
fn diff_reports_unreadable_or_malformed_files_as_operation_errors() {
    let dir = TempDir::new("diff-err");
    let good = dir.join("good.scene");
    let bad = dir.join("bad.scene");
    let missing = dir.join("missing.scene");
    write_scene_file(&good, &scene_with(&[]));
    fs::write(&bad, "nope\n").unwrap();

    let error = run_args(&["diff", s(&good), s(&bad)]).unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("bad.scene"), "{error}");

    let error = run_args(&["diff", s(&missing), s(&good)]).unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("missing.scene"));
}

#[test]
fn merge_clean_writes_the_merged_scene_atomically() {
    let dir = TempDir::new("merge-clean");
    let base_path = dir.join("base.scene");
    let ours_path = dir.join("ours.scene");
    let theirs_path = dir.join("theirs.scene");
    let out_path = dir.join("out").join("merged.scene");
    let base = scene_with(&[
        (Some("e1"), &[("a", int(1)), ("b", int(1))]),
        (Some("e2"), &[("n", text("x"))]),
    ]);
    let ours = scene_with(&[
        (Some("e1"), &[("a", int(2)), ("b", int(1))]),
        (Some("e2"), &[("n", text("x"))]),
    ]);
    let theirs = scene_with(&[
        (Some("e1"), &[("a", int(1)), ("b", int(1))]),
        (Some("e2"), &[("n", text("y"))]),
    ]);
    write_scene_file(&base_path, &base);
    write_scene_file(&ours_path, &ours);
    write_scene_file(&theirs_path, &theirs);
    let base_text = base.to_text();
    let ours_text = ours.to_text();
    let theirs_text = theirs.to_text();

    let outcome = run_args(&[
        "merge",
        "--base",
        s(&base_path),
        "--ours",
        s(&ours_path),
        "--theirs",
        s(&theirs_path),
        "--out",
        s(&out_path),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "merge: ok conflicts=0 ours=1 theirs=1\n");
    let merged = Scene::from_text(&fs::read_to_string(&out_path).unwrap()).unwrap();
    assert_eq!(merged.get_component(eid(1), "a").unwrap(), Some(&int(2)));
    assert_eq!(merged.get_component(eid(1), "b").unwrap(), Some(&int(1)));
    assert_eq!(merged.get_component(eid(2), "n").unwrap(), Some(&text("y")));
    // inputs are untouched
    assert_eq!(fs::read_to_string(&base_path).unwrap(), base_text);
    assert_eq!(fs::read_to_string(&ours_path).unwrap(), ours_text);
    assert_eq!(fs::read_to_string(&theirs_path).unwrap(), theirs_text);

    // --prefer is harmless on a clean merge and uses the inline value form
    let clean_out = dir.join("clean-prefer.scene");
    let outcome = run_args(&[
        "merge",
        "--base",
        s(&base_path),
        "--ours",
        s(&ours_path),
        "--theirs",
        s(&theirs_path),
        &format!("--out={}", clean_out.display()),
        "--prefer=theirs",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "merge: ok conflicts=0 ours=1 theirs=1\n");
    assert_eq!(
        fs::read_to_string(&clean_out).unwrap(),
        fs::read_to_string(&out_path).unwrap()
    );
}

#[test]
fn merge_unresolved_conflict_exits_1_and_writes_nothing() {
    let dir = TempDir::new("merge-conflict");
    let base_path = dir.join("base.scene");
    let ours_path = dir.join("ours.scene");
    let theirs_path = dir.join("theirs.scene");
    let out_path = dir.join("merged.scene");
    write_scene_file(
        &base_path,
        &scene_with(&[(Some("e"), &[("tag", text("a"))])]),
    );
    write_scene_file(
        &ours_path,
        &scene_with(&[(Some("e"), &[("tag", text("b"))])]),
    );
    write_scene_file(
        &theirs_path,
        &scene_with(&[(Some("e"), &[("tag", text("c"))])]),
    );

    let outcome = run_args(&[
        "merge",
        "--base",
        s(&base_path),
        "--ours",
        s(&ours_path),
        "--theirs",
        s(&theirs_path),
        "--out",
        s(&out_path),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        outcome.stdout,
        "conflict entity=1 component=tag base=text:\"a\" ours=text:\"b\" theirs=text:\"c\"\nmerge: unresolved conflicts=1\n"
    );
    assert!(
        !out_path.exists(),
        "no file may be written while conflicts are unresolved"
    );

    // resolving with --prefer ours writes the ours value
    let outcome = run_args(&[
        "merge",
        "--base",
        s(&base_path),
        "--ours",
        s(&ours_path),
        "--theirs",
        s(&theirs_path),
        "--out",
        s(&out_path),
        "--prefer",
        "ours",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "merge: ok conflicts=1 ours=1 theirs=0\n");
    let merged = fs::read_to_string(&out_path).unwrap();
    assert!(merged.contains("component tag text:\"b\""), "{merged}");
    assert!(!merged.contains("text:\"c\""), "{merged}");

    // resolving with --prefer=theirs writes the theirs value
    let theirs_out = dir.join("merged-theirs.scene");
    let outcome = run_args(&[
        "merge",
        "--base",
        s(&base_path),
        "--ours",
        s(&ours_path),
        "--theirs",
        s(&theirs_path),
        "--out",
        s(&theirs_out),
        "--prefer=theirs",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "merge: ok conflicts=1 ours=0 theirs=1\n");
    let merged = fs::read_to_string(&theirs_out).unwrap();
    assert!(merged.contains("component tag text:\"c\""), "{merged}");
    assert!(!merged.contains("text:\"b\""), "{merged}");
}

#[test]
fn merge_conflict_lines_describe_parent_and_presence_conflicts() {
    let dir = TempDir::new("merge-kinds");
    let base_path = dir.join("base.scene");
    let ours_path = dir.join("ours.scene");
    let theirs_path = dir.join("theirs.scene");
    let out_path = dir.join("merged.scene");

    let mut base = Scene::new();
    let p1 = base.spawn_named("p1").unwrap();
    let p2 = base.spawn_named("p2").unwrap();
    let child = base.spawn_named("child").unwrap();
    base.set_parent(child, Some(p1)).unwrap();
    let doomed = base.spawn_named("doomed").unwrap();
    base.set_component(doomed, "tag", text("a")).unwrap();
    let mut ours = base.clone();
    ours.set_parent(child, Some(p2)).unwrap();
    ours.despawn(doomed);
    let mut theirs = base.clone();
    theirs.set_parent(child, None).unwrap();
    theirs.set_component(doomed, "tag", text("b")).unwrap();
    write_scene_file(&base_path, &base);
    write_scene_file(&ours_path, &ours);
    write_scene_file(&theirs_path, &theirs);

    let outcome = run_args(&[
        "merge",
        "--base",
        s(&base_path),
        "--ours",
        s(&ours_path),
        "--theirs",
        s(&theirs_path),
        "--out",
        s(&out_path),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        outcome.stdout,
        "conflict entity=3 parent base=1 ours=2 theirs=none\nconflict entity=4 presence base_exists=true ours_exists=false theirs_exists=true\nmerge: unresolved conflicts=2\n"
    );
    assert!(!out_path.exists());
}

#[test]
fn merge_refuses_to_write_over_an_input_file() {
    let dir = TempDir::new("merge-guard");
    let base_path = dir.join("base.scene");
    let ours_path = dir.join("ours.scene");
    let theirs_path = dir.join("theirs.scene");
    let base = scene_with(&[(Some("e"), &[("a", int(1))])]);
    let ours = scene_with(&[(Some("e"), &[("a", int(2))])]);
    write_scene_file(&base_path, &base);
    write_scene_file(&ours_path, &ours);
    write_scene_file(&theirs_path, &base);
    let ours_text = ours.to_text();

    let error = run_args(&[
        "merge",
        "--base",
        s(&base_path),
        "--ours",
        s(&ours_path),
        "--theirs",
        s(&theirs_path),
        "--out",
        s(&ours_path),
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("must differ"), "{error}");
    assert_eq!(fs::read_to_string(&ours_path).unwrap(), ours_text);

    // a non-canonical spelling of the same output path is refused too
    let dotted = format!("{}/./ours.scene", s(dir.path()));
    let error = run_args(&[
        "merge",
        "--base",
        s(&base_path),
        "--ours",
        s(&ours_path),
        "--theirs",
        s(&theirs_path),
        "--out",
        &dotted,
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert_eq!(fs::read_to_string(&ours_path).unwrap(), ours_text);
}

#[test]
fn merge_reports_missing_or_malformed_inputs() {
    let dir = TempDir::new("merge-err");
    let good = dir.join("good.scene");
    let bad = dir.join("bad.scene");
    let missing = dir.join("missing.scene");
    let out = dir.join("out.scene");
    write_scene_file(&good, &scene_with(&[(Some("a"), &[])]));
    fs::write(&bad, "garbage\n").unwrap();

    let error = run_args(&[
        "merge",
        "--base",
        s(&bad),
        "--ours",
        s(&good),
        "--theirs",
        s(&good),
        "--out",
        s(&out),
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("bad.scene"), "{error}");

    let error = run_args(&[
        "merge",
        "--base",
        s(&good),
        "--ours",
        s(&missing),
        "--theirs",
        s(&good),
        "--out",
        s(&out),
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("missing.scene"));
    assert!(!out.exists());
}

#[test]
fn refs_lists_all_references_sorted_with_default_rules() {
    let dir = TempDir::new("refs-list");
    let first = dir.join("a.scene");
    let second = dir.join("b.scene");
    let mut a = Scene::new();
    let a1 = a.spawn_named("a1").unwrap();
    let a2 = a.spawn_named("a2").unwrap();
    a.set_component(a1, "render.asset", int(7)).unwrap();
    a.set_component(a1, "asset", text("hero")).unwrap();
    a.set_component(a2, "texture", int(0)).unwrap();
    a.set_component(a2, "other", int(3)).unwrap();
    a.set_component(a2, "model", text("ship.glb")).unwrap();
    let mut b = Scene::new();
    let b1 = b.spawn_named("b1").unwrap();
    b.set_component(b1, "asset", int(7)).unwrap();
    b.set_component(b1, "texture", text("sky")).unwrap();
    write_scene_file(&first, &a);
    write_scene_file(&second, &b);

    // pass the files in reverse order: output is still sorted by file name
    let outcome = run_args(&["refs", s(&second), s(&first)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    let expected = format!(
        "{}:1:asset=hero\n{}:1:render.asset=7\n{}:2:model=ship.glb\n{}:1:asset=7\n{}:1:texture=sky\nrefs: matches=5\n",
        s(&first),
        s(&first),
        s(&first),
        s(&second),
        s(&second)
    );
    assert_eq!(outcome.stdout, expected);
}

#[test]
fn refs_component_flag_overrides_defaults_and_repeats() {
    let dir = TempDir::new("refs-components");
    let file = dir.join("scene.trt");
    let mut scene = Scene::new();
    let id = scene.spawn_named("e").unwrap();
    scene.set_component(id, "asset", int(1)).unwrap();
    scene.set_component(id, "custom.a", text("one")).unwrap();
    scene.set_component(id, "custom.b", int(2)).unwrap();
    write_scene_file(&file, &scene);

    let outcome = run_args(&[
        "refs",
        s(&file),
        "--component",
        "custom.a",
        "--component=custom.b",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!(
            "{}:1:custom.a=one\n{}:1:custom.b=2\nrefs: matches=2\n",
            s(&file),
            s(&file)
        )
    );

    // repeating the same component does not duplicate results
    let outcome = run_args(&[
        "refs",
        s(&file),
        "--component",
        "custom.a",
        "--component",
        "custom.a",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!("{}:1:custom.a=one\nrefs: matches=1\n", s(&file))
    );

    // invalid component names are usage errors
    let error = run_args(&["refs", s(&file), "--component", "Bad Name"]).unwrap_err();
    assert!(matches!(error, CliError::Usage(_)));
    assert_eq!(error.exit_code(), 2);
}

#[test]
fn refs_asset_filter_matches_numbers_and_text_exactly() {
    let dir = TempDir::new("refs-asset");
    let file = dir.join("scene.trt");
    let mut scene = Scene::new();
    let id = scene.spawn_named("e").unwrap();
    scene.set_component(id, "asset", int(7)).unwrap();
    scene.set_component(id, "texture", text("hero")).unwrap();
    scene.set_component(id, "model", text("7")).unwrap();
    write_scene_file(&file, &scene);

    // numeric filter: only the numeric reference matches, not the text "7"
    let outcome = run_args(&["refs", s(&file), "--asset", "7"]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!("{}:1:asset=7\nrefs: matches=1\n", s(&file))
    );

    // text filter: exact match only
    let outcome = run_args(&["refs", s(&file), "--asset=hero"]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!("{}:1:texture=hero\nrefs: matches=1\n", s(&file))
    );

    // no match still exits 0 and prints matches=0
    let outcome = run_args(&["refs", s(&file), "--asset", "999"]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "refs: matches=0\n");
    let outcome = run_args(&["refs", s(&file), "--asset", "Her"]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "refs: matches=0\n");

    // filter combined with --component
    let outcome = run_args(&[
        "refs",
        s(&file),
        "--component",
        "texture",
        "--component",
        "model",
        "--asset",
        "hero",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!("{}:1:texture=hero\nrefs: matches=1\n", s(&file))
    );
}

#[test]
fn refs_reports_parse_and_read_errors_as_operation_errors() {
    let dir = TempDir::new("refs-err");
    let bad = dir.join("bad.scene");
    let missing = dir.join("missing.scene");
    let empty = dir.join("empty.scene");
    fs::write(&bad, "trit-scene 1\nnext_id 0\n").unwrap();
    write_scene_file(&empty, &scene_with(&[(Some("a"), &[])]));

    let error = run_args(&["refs", s(&bad)]).unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("bad.scene"), "{error}");

    let error = run_args(&["refs", s(&missing)]).unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("missing.scene"));

    let outcome = run_args(&["refs", s(&empty), "--asset", "anything"]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "refs: matches=0\n");

    let outcome = run_args(&["refs", s(&empty)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "refs: matches=0\n");
}

#[test]
fn cli_error_and_outcome_fields() {
    let usage = CliError::usage("bad option");
    assert_eq!(usage.exit_code(), 2);
    assert_eq!(usage.to_string(), "usage error: bad option");
    let operation = CliError::operation("file broken");
    assert_eq!(operation.exit_code(), 1);
    assert_eq!(operation.to_string(), "file broken");
    let error: &dyn std::error::Error = &usage;
    assert!(error.source().is_none());

    let outcome = run_args(&["help"]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert!(!outcome.stdout.is_empty());
    let manual = CliOutcome {
        exit_code: 0,
        stdout: outcome.stdout.clone(),
    };
    assert_eq!(manual, outcome);
}

#[test]
fn binary_prints_help_and_uses_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_trit-editor");
    let output = Command::new(bin)
        .arg("--help")
        .output()
        .expect("run binary");
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.starts_with("trit-editor - headless scene tools"));
    assert!(stdout.contains("USAGE:"));
    assert!(output.stderr.is_empty());

    let output = Command::new(bin).output().expect("run binary");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("usage error"), "{stderr}");
    assert!(output.stdout.is_empty());

    let dir = TempDir::new("bin");
    let good = dir.join("good.scene");
    let bad = dir.join("bad.scene");
    write_scene_file(&good, &scene_with(&[(Some("root"), &[])]));
    fs::write(&bad, "no header\n").unwrap();

    let output = Command::new(bin)
        .args(["validate", s(&good)])
        .output()
        .expect("run binary");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "validate: ok files=1 entities=1\n"
    );

    let output = Command::new(bin)
        .args(["validate", s(&bad)])
        .output()
        .expect("run binary");
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.starts_with(&format!("invalid {}: ", s(&bad))),
        "{stdout}"
    );
    assert!(stdout.contains("validate: failed files=1 invalid=1 valid=0"));
}
