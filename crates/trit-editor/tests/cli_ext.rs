//! CLI extensions: schema validation, cooked refs, prefab library commands,
//! script replay and diff/merge patch output.

mod common;

use std::fs;
use std::path::Path;

use common::{fnv1a_128_hex, s, scene_with, text, ArtifactSpec, CookedFixture, TempDir};
use trit_editor::cli::{run, CliError, CliOutcome};
use trit_editor::merge_scenes;
use trit_editor::MergePreference;
use trit_scene::{
    apply_patch, ComponentRegistry, ComponentSchema, ComponentValue, EntityId, Prefab,
    PrefabLibrary, Scene, SceneDiff,
};

fn run_args(args: &[&str]) -> Result<CliOutcome, CliError> {
    let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    run(&owned)
}

fn eid(raw: u64) -> EntityId {
    EntityId::new(raw).expect("non-zero entity id")
}

fn write_scene(path: &Path, scene: &Scene) {
    fs::write(path, scene.to_text()).unwrap();
}

/// Writes a `trit-component-schema 1` file with built-ins plus
/// `speed: int 0..=10`.
fn write_schema(path: &Path) {
    let mut registry = ComponentRegistry::with_builtins();
    registry
        .register(ComponentSchema::int("speed", 0, 10).unwrap())
        .unwrap();
    fs::write(path, registry.to_text()).unwrap();
}

fn write_library(path: &Path) -> PrefabLibrary {
    let mut source = Scene::new();
    let root = source.spawn_named("turret").unwrap();
    let barrel = source.spawn_named("barrel").unwrap();
    let base = source.spawn_named("base").unwrap();
    source.set_parent(barrel, Some(root)).unwrap();
    source.set_parent(base, Some(root)).unwrap();
    let mut library = PrefabLibrary::new();
    library
        .add(Prefab::capture(&source, root, "turret").unwrap())
        .unwrap();
    let mut crate_source = Scene::new();
    let crate_root = crate_source.spawn_named("crate").unwrap();
    library
        .add(Prefab::capture(&crate_source, crate_root, "crate").unwrap())
        .unwrap();
    library.save(path).unwrap();
    library
}

fn write_script(path: &Path, lines: &[&str]) {
    let mut text = String::from("trit-editor-script 1\n");
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    fs::write(path, text).unwrap();
}

#[test]
fn help_and_usage_errors_cover_new_commands() {
    let help = run_args(&["help"]).unwrap();
    assert_eq!(help.exit_code, 0);
    for needle in [
        "prefab",
        "apply-script",
        "--schema",
        "--schema-policy",
        "--patch-out",
        "--cook-manifest",
        "--cache",
        "--guid",
        "--library",
        "--parent",
    ] {
        assert!(help.stdout.contains(needle), "help is missing {needle:?}");
    }
    assert_eq!(run_args(&["prefab", "--help"]).unwrap(), help);
    assert_eq!(run_args(&["apply-script", "-h"]).unwrap(), help);

    for args in [
        vec!["prefab"],
        vec!["prefab", "bogus"],
        vec!["prefab", "list"],
        vec!["prefab", "list", "--library", "lib", "extra"],
        vec!["prefab", "list", "--bogus", "x"],
        vec!["prefab", "validate"],
        vec!["prefab", "instantiate", "--library", "l"],
        vec![
            "prefab",
            "instantiate",
            "--library",
            "l",
            "--scene",
            "s",
            "--prefab",
            "p",
        ],
        vec!["apply-script"],
        vec!["apply-script", "--scene", "s", "--script", "x"],
        vec![
            "apply-script",
            "--scene",
            "s",
            "--script",
            "x",
            "--out",
            "o",
            "extra",
        ],
        vec![
            "apply-script",
            "--scene",
            "s",
            "--script",
            "x",
            "--out",
            "o",
            "--bogus",
            "v",
        ],
        vec!["diff", "a", "b", "--patch-out="],
        vec!["diff", "a", "b", "--patch-out", "p", "--patch-out", "q"],
        vec!["validate", "f", "--schema-policy", "strict"],
        vec!["validate", "f", "--schema", "s", "--schema-policy", "weird"],
        vec!["validate", "f", "--schema="],
        vec!["convert", "--out", "o", "f", "--schema-policy", "strict"],
        vec!["refs", "f", "--guid", "x"],
        vec!["refs", "f", "--asset", "1", "--guid", "x"],
        vec!["refs", "f", "--cook-manifest", "m"],
        vec!["refs", "f", "--cache", "c"],
        vec![
            "refs",
            "f",
            "--cook-manifest",
            "m",
            "--cache",
            "c",
            "--guid",
            "not-a-guid",
        ],
        vec!["refs", "f", "--cook-manifest", "", "--cache", "c"],
    ] {
        let error = run_args(&args).expect_err(&format!("{args:?} must be a usage error"));
        assert!(
            matches!(error, CliError::Usage(_)),
            "{args:?} gave {error:?}"
        );
        assert_eq!(error.exit_code(), 2, "{args:?}");
    }
}

#[test]
fn validate_with_schema_checks_values_unknown_policy_and_kinds() {
    let dir = TempDir::new("cli-validate-schema");
    let schema = dir.join("schema.txt");
    write_schema(&schema);
    let good = dir.join("good.scene");
    let bad = dir.join("bad.scene");
    let unknown = dir.join("unknown.scene");
    let prefab = dir.join("thing.prefab");
    write_scene(
        &good,
        &scene_with(&[(Some("root"), &[("speed", ComponentValue::Int(5))])]),
    );
    write_scene(
        &bad,
        &scene_with(&[(Some("root"), &[("speed", ComponentValue::Int(50))])]),
    );
    write_scene(
        &unknown,
        &scene_with(&[(Some("root"), &[("custom", text("x"))])]),
    );
    let mut source = Scene::new();
    let root = source.spawn_named("p").unwrap();
    fs::write(
        &prefab,
        Prefab::capture(&source, root, "thing").unwrap().to_text(),
    )
    .unwrap();

    let outcome = run_args(&["validate", s(&good), "--schema", s(&schema)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "validate: ok files=1 entities=1\n");

    let outcome = run_args(&["validate", s(&good), s(&bad), "--schema", s(&schema)]).unwrap();
    assert_eq!(outcome.exit_code, 1);
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!("invalid {}: ", s(&bad))),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains("schema"), "{}", lines[0]);
    assert!(lines[0].contains("speed"), "{}", lines[0]);
    assert_eq!(lines[1], "validate: failed files=2 invalid=1 valid=1");

    // allow_unknown (default) accepts the unknown component
    let outcome = run_args(&["validate", s(&unknown), "--schema", s(&schema)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "validate: ok files=1 entities=1\n");
    let outcome = run_args(&[
        "validate",
        s(&unknown),
        "--schema",
        s(&schema),
        "--schema-policy",
        "allow-unknown",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);

    // strict rejects it but still accepts registered built-ins and values
    let outcome = run_args(&[
        "validate",
        s(&unknown),
        s(&good),
        "--schema",
        s(&schema),
        "--schema-policy",
        "strict",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 1);
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert!(lines[0].starts_with(&format!("invalid {}: ", s(&unknown))));
    assert!(lines[0].contains("not registered"), "{}", lines[0]);
    assert_eq!(lines[1], "validate: failed files=2 invalid=1 valid=1");

    // non-scene kinds are reported invalid when a schema is attached
    let outcome = run_args(&["validate", s(&prefab), "--schema", s(&schema)]).unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert!(
        outcome.stdout.contains("scene files only"),
        "{}",
        outcome.stdout
    );
    assert!(outcome
        .stdout
        .contains("validate: failed files=1 invalid=1 valid=0"));
}

#[test]
fn validate_schema_file_errors_are_operation_errors() {
    let dir = TempDir::new("cli-schema-err");
    let scene = dir.join("scene.scene");
    write_scene(&scene, &scene_with(&[(Some("root"), &[])]));
    let missing = dir.join("missing.schema");
    let bad = dir.join("bad.schema");
    fs::write(&bad, "trit-component-schema 1\ncomponent speed\n").unwrap();

    let error = run_args(&["validate", s(&scene), "--schema", s(&missing)]).unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("missing.schema"), "{error}");

    let error = run_args(&["validate", s(&scene), "--schema", s(&bad)]).unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("invalid schema"), "{error}");

    let error = run_args(&[
        "convert",
        "--out",
        "o.scene",
        s(&scene),
        "--schema",
        s(&bad),
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("bad.schema"), "{error}");
}

#[test]
fn convert_with_schema_validates_before_writing() {
    let dir = TempDir::new("cli-convert-schema");
    let schema = dir.join("schema.txt");
    write_schema(&schema);
    let good = dir.join("good.scene");
    let bad = dir.join("bad.scene");
    let unknown = dir.join("unknown.scene");
    let prefab = dir.join("thing.prefab");
    let good_scene = scene_with(&[(Some("root"), &[("speed", ComponentValue::Int(5))])]);
    fs::write(&good, good_scene.to_text().trim_end_matches('\n')).unwrap();
    write_scene(
        &bad,
        &scene_with(&[(Some("root"), &[("speed", ComponentValue::Int(50))])]),
    );
    write_scene(
        &unknown,
        &scene_with(&[(Some("root"), &[("custom", text("x"))])]),
    );
    let mut source = Scene::new();
    let root = source.spawn_named("p").unwrap();
    fs::write(
        &prefab,
        Prefab::capture(&source, root, "thing").unwrap().to_text(),
    )
    .unwrap();

    let out_dir = dir.join("out");
    let outcome = run_args(&[
        "convert",
        "--out-dir",
        s(&out_dir),
        s(&good),
        s(&bad),
        s(&unknown),
        "--schema",
        s(&schema),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 1);
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert!(lines[0].starts_with(&format!("converted {} -> ", s(&good))));
    assert!(lines[1].starts_with(&format!("failed {}: ", s(&bad))));
    assert!(lines[1].contains("schema"), "{}", lines[1]);
    assert!(lines[2].starts_with(&format!("converted {} -> ", s(&unknown))));
    assert_eq!(lines[3], "convert: failed files=3 converted=2 failed=1");
    assert_eq!(
        fs::read_to_string(out_dir.join("good.scene")).unwrap(),
        good_scene.to_text()
    );
    assert!(!out_dir.join("bad.scene").exists());
    assert!(out_dir.join("unknown.scene").exists());

    // strict rejects the unknown component and writes nothing for it
    let strict_out = dir.join("strict");
    let outcome = run_args(&[
        "convert",
        "--out-dir",
        s(&strict_out),
        s(&unknown),
        s(&good),
        "--schema",
        s(&schema),
        "--schema-policy=strict",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 1);
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert!(lines[0].contains("not registered"), "{}", lines[0]);
    assert!(lines[1].starts_with(&format!("converted {} -> ", s(&good))));
    assert_eq!(lines[2], "convert: failed files=2 converted=1 failed=1");
    assert!(!strict_out.join("unknown.scene").exists());
    assert!(strict_out.join("good.scene").exists());

    // non-scene inputs fail under --schema
    let prefab_out = dir.join("prefab-out");
    let outcome = run_args(&[
        "convert",
        "--out-dir",
        s(&prefab_out),
        s(&prefab),
        "--schema",
        s(&schema),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert!(
        outcome.stdout.contains("scene files only"),
        "{}",
        outcome.stdout
    );
    assert!(!prefab_out.join("thing.prefab").exists());
}

#[test]
fn merge_with_schema_validates_inputs_before_merging() {
    let dir = TempDir::new("cli-merge-schema");
    let schema = dir.join("schema.txt");
    write_schema(&schema);
    let base = dir.join("base.scene");
    let ours = dir.join("ours.scene");
    let theirs = dir.join("theirs.scene");
    let out = dir.join("merged.scene");
    let patch = dir.join("merged.patch");
    let base_scene = scene_with(&[
        (Some("e1"), &[("speed", ComponentValue::Int(1))]),
        (Some("e2"), &[("tag", text("x"))]),
    ]);
    let ours_scene = scene_with(&[
        (Some("e1"), &[("speed", ComponentValue::Int(2))]),
        (Some("e2"), &[("tag", text("x"))]),
    ]);
    let theirs_scene = scene_with(&[
        (Some("e1"), &[("speed", ComponentValue::Int(1))]),
        (Some("e2"), &[("tag", text("y"))]),
    ]);
    write_scene(&base, &base_scene);
    write_scene(&ours, &ours_scene);
    write_scene(&theirs, &theirs_scene);

    let outcome = run_args(&[
        "merge",
        "--base",
        s(&base),
        "--ours",
        s(&ours),
        "--theirs",
        s(&theirs),
        "--out",
        s(&out),
        "--patch-out",
        s(&patch),
        "--schema",
        s(&schema),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!(
            "merge: ok conflicts=0 ours=1 theirs=1\nmerge: patch written={}\n",
            s(&patch)
        )
    );
    let merged = Scene::from_text(&fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!(
        merged.get_component(eid(1), "speed").unwrap(),
        Some(&ComponentValue::Int(2))
    );
    assert_eq!(
        merged.get_component(eid(2), "tag").unwrap(),
        Some(&text("y"))
    );
    let diff = SceneDiff::from_text(&fs::read_to_string(&patch).unwrap()).unwrap();
    let mut check = ours_scene.clone();
    apply_patch(&mut check, &diff).unwrap();
    assert_eq!(check.to_text(), merged.to_text());

    // an input that violates the schema is rejected before anything is written
    let bad_base = dir.join("bad-base.scene");
    write_scene(
        &bad_base,
        &scene_with(&[(Some("e"), &[("speed", ComponentValue::Int(50))])]),
    );
    let bad_out = dir.join("bad-out.scene");
    let bad_patch = dir.join("bad.patch");
    let error = run_args(&[
        "merge",
        "--base",
        s(&bad_base),
        "--ours",
        s(&ours),
        "--theirs",
        s(&theirs),
        "--out",
        s(&bad_out),
        "--patch-out",
        s(&bad_patch),
        "--schema",
        s(&schema),
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert_eq!(error.exit_code(), 1);
    let message = error.to_string();
    assert!(message.contains("bad-base.scene"), "{message}");
    assert!(message.contains("schema"), "{message}");
    assert!(!bad_out.exists());
    assert!(!bad_patch.exists());

    // strict policy rejects an unknown component in an input
    let unknown = dir.join("unknown.scene");
    write_scene(
        &unknown,
        &scene_with(&[
            (Some("e1"), &[("speed", ComponentValue::Int(1))]),
            (Some("e2"), &[("tag", text("x"))]),
        ]),
    );
    let strict_out = dir.join("strict.scene");
    let error = run_args(&[
        "merge",
        "--base",
        s(&unknown),
        "--ours",
        s(&unknown),
        "--theirs",
        s(&unknown),
        "--out",
        s(&strict_out),
        "--schema",
        s(&schema),
        "--schema-policy",
        "strict",
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("not registered"));
    assert!(!strict_out.exists());
}

#[test]
fn diff_patch_out_writes_applicable_patch_and_guards_inputs() {
    let dir = TempDir::new("cli-diff-patch");
    let old_path = dir.join("old.scene");
    let new_path = dir.join("new.scene");
    let old = scene_with(&[
        (
            Some("a"),
            &[
                ("v", ComponentValue::Int(1)),
                ("gone", ComponentValue::Int(1)),
            ],
        ),
        (Some("b"), &[]),
    ]);
    let mut new = scene_with(&[
        (
            Some("a"),
            &[
                ("v", ComponentValue::Int(2)),
                ("added", ComponentValue::Bool(true)),
            ],
        ),
        (Some("b"), &[]),
        (Some("c"), &[("tag", text("new"))]),
    ]);
    new.set_parent(eid(3), Some(eid(1))).unwrap();
    write_scene(&old_path, &old);
    write_scene(&new_path, &new);

    // without --patch-out the output is byte-identical to the old summary
    let before = run_args(&["diff", s(&old_path), s(&new_path)]).unwrap();
    assert_eq!(before.exit_code, 0);
    assert!(before
        .stdout
        .starts_with("diff: entities_added=1 entities_removed=0"));
    let patch_path = dir.join("patches").join("old-new.patch");
    let mut args = vec![
        "diff",
        s(&old_path),
        s(&new_path),
        "--patch-out",
        s(&patch_path),
    ];
    let outcome = run_args(&args).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!("{}diff: patch written={}\n", before.stdout, s(&patch_path))
    );
    let patch_text = fs::read_to_string(&patch_path).unwrap();
    assert!(
        patch_text.starts_with("trit-scene-diff 1\n"),
        "{patch_text}"
    );
    let diff = SceneDiff::from_text(&patch_text).unwrap();
    let mut applied = old.clone();
    apply_patch(&mut applied, &diff).unwrap();
    assert_eq!(applied.to_text(), new.to_text());

    // identical scenes write an empty patch that applies as a no-op
    let same_patch = dir.join("same.patch");
    args = vec![
        "diff",
        s(&old_path),
        s(&old_path),
        "--patch-out",
        s(&same_patch),
    ];
    let outcome = run_args(&args).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert!(outcome.stdout.contains("diff: identical\n"));
    assert!(outcome
        .stdout
        .contains(&format!("diff: patch written={}\n", s(&same_patch))));
    let same_diff = SceneDiff::from_text(&fs::read_to_string(&same_patch).unwrap()).unwrap();
    assert!(same_diff.is_empty());
    let mut same_scene = old.clone();
    apply_patch(&mut same_scene, &same_diff).unwrap();
    assert_eq!(same_scene.to_text(), old.to_text());

    // patch-out may not overwrite an input file (including dotted spellings)
    let old_text = fs::read_to_string(&old_path).unwrap();
    let dotted = format!("{}/./old.scene", s(dir.path()));
    for target in [s(&old_path), s(&new_path), dotted.as_str()] {
        let error =
            run_args(&["diff", s(&old_path), s(&new_path), "--patch-out", target]).unwrap_err();
        assert!(matches!(error, CliError::Operation(_)));
        assert!(error.to_string().contains("must differ"), "{error}");
    }
    assert_eq!(fs::read_to_string(&old_path).unwrap(), old_text);
    assert_eq!(fs::read_to_string(&new_path).unwrap(), new.to_text());
}

#[test]
fn merge_patch_out_writes_ours_to_result_patch_and_handles_conflicts() {
    let dir = TempDir::new("cli-merge-patch");
    let base_path = dir.join("base.scene");
    let ours_path = dir.join("ours.scene");
    let theirs_path = dir.join("theirs.scene");
    let base = scene_with(&[
        (
            Some("e1"),
            &[("a", ComponentValue::Int(1)), ("b", ComponentValue::Int(1))],
        ),
        (Some("e2"), &[("n", text("x"))]),
    ]);
    let ours = scene_with(&[
        (
            Some("e1"),
            &[("a", ComponentValue::Int(2)), ("b", ComponentValue::Int(1))],
        ),
        (Some("e2"), &[("n", text("x"))]),
    ]);
    let theirs = scene_with(&[
        (
            Some("e1"),
            &[("a", ComponentValue::Int(1)), ("b", ComponentValue::Int(1))],
        ),
        (Some("e2"), &[("n", text("y"))]),
    ]);
    write_scene(&base_path, &base);
    write_scene(&ours_path, &ours);
    write_scene(&theirs_path, &theirs);

    let out_path = dir.join("out").join("merged.scene");
    let patch_path = dir.join("out").join("merged.patch");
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
        "--patch-out",
        s(&patch_path),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!(
            "merge: ok conflicts=0 ours=1 theirs=1\nmerge: patch written={}\n",
            s(&patch_path)
        )
    );
    let merged = Scene::from_text(&fs::read_to_string(&out_path).unwrap()).unwrap();
    let expected = merge_scenes(&base, &ours, &theirs, MergePreference::Unresolved)
        .unwrap()
        .scene;
    assert_eq!(merged.to_text(), expected.to_text());
    let patch_text = fs::read_to_string(&patch_path).unwrap();
    assert!(
        patch_text.starts_with("trit-scene-diff 1\n"),
        "{patch_text}"
    );
    let patch = SceneDiff::from_text(&patch_text).unwrap();
    let mut from_ours = ours.clone();
    apply_patch(&mut from_ours, &patch).unwrap();
    assert_eq!(from_ours.to_text(), merged.to_text());
    let base_patch = trit_editor::scene_patch(&base, &merged);
    let mut from_base = base.clone();
    apply_patch(&mut from_base, &base_patch).unwrap();
    assert_eq!(from_base.to_text(), merged.to_text());

    // conflict scenes
    let c_base = dir.join("c-base.scene");
    let c_ours = dir.join("c-ours.scene");
    let c_theirs = dir.join("c-theirs.scene");
    write_scene(&c_base, &scene_with(&[(Some("e"), &[("tag", text("a"))])]));
    write_scene(&c_ours, &scene_with(&[(Some("e"), &[("tag", text("b"))])]));
    write_scene(
        &c_theirs,
        &scene_with(&[(Some("e"), &[("tag", text("c"))])]),
    );
    let conflict_out = dir.join("conflict.scene");
    let conflict_patch = dir.join("conflict.patch");
    let outcome = run_args(&[
        "merge",
        "--base",
        s(&c_base),
        "--ours",
        s(&c_ours),
        "--theirs",
        s(&c_theirs),
        "--out",
        s(&conflict_out),
        "--patch-out",
        s(&conflict_patch),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        outcome.stdout,
        "conflict entity=1 component=tag base=text:\"a\" ours=text:\"b\" theirs=text:\"c\"\nmerge: unresolved conflicts=1\n"
    );
    assert!(
        !conflict_out.exists(),
        "unresolved conflicts write no scene"
    );
    assert!(
        !conflict_patch.exists(),
        "unresolved conflicts write no patch"
    );

    // resolving toward theirs writes the scene and the ours -> result patch
    let resolved_out = dir.join("resolved.scene");
    let resolved_patch = dir.join("resolved.patch");
    let outcome = run_args(&[
        "merge",
        "--base",
        s(&c_base),
        "--ours",
        s(&c_ours),
        "--theirs",
        s(&c_theirs),
        "--out",
        s(&resolved_out),
        "--patch-out",
        s(&resolved_patch),
        "--prefer",
        "theirs",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!(
            "merge: ok conflicts=1 ours=0 theirs=1\nmerge: patch written={}\n",
            s(&resolved_patch)
        )
    );
    let resolved = Scene::from_text(&fs::read_to_string(&resolved_out).unwrap()).unwrap();
    assert_eq!(
        resolved.get_component(eid(1), "tag").unwrap(),
        Some(&text("c"))
    );
    let patch = SceneDiff::from_text(&fs::read_to_string(&resolved_patch).unwrap()).unwrap();
    let mut from_ours = scene_with(&[(Some("e"), &[("tag", text("b"))])]);
    apply_patch(&mut from_ours, &patch).unwrap();
    assert_eq!(from_ours.to_text(), resolved.to_text());

    // patch-out may not collide with any input or with --out
    let guarded_out = dir.join("guarded.scene");
    for target in [
        s(&base_path),
        s(&ours_path),
        s(&theirs_path),
        s(&guarded_out),
    ] {
        let error = run_args(&[
            "merge",
            "--base",
            s(&base_path),
            "--ours",
            s(&ours_path),
            "--theirs",
            s(&theirs_path),
            "--out",
            s(&guarded_out),
            "--patch-out",
            target,
        ])
        .unwrap_err();
        assert!(matches!(error, CliError::Operation(_)));
        assert!(error.to_string().contains("must differ"), "{error}");
        assert!(!guarded_out.exists());
    }
}

#[test]
fn apply_script_cli_replays_with_library_and_schema() {
    let dir = TempDir::new("cli-script-ok");
    let schema = dir.join("schema.txt");
    write_schema(&schema);
    let library_path = dir.join("lib.prefabs");
    write_library(&library_path);
    let scene_path = dir.join("scene.scene");
    let root_scene = scene_with(&[(Some("root"), &[])]);
    write_scene(&scene_path, &root_scene);
    let script_path = dir.join("build.script");
    write_script(
        &script_path,
        &[
            "# build a child and a prefab instance",
            "begin \"batch\"",
            "spawn \"a\" 1 none",
            "set-component 2 speed int:5",
            "commit",
            "instantiate-library \"turret\" 1 none",
        ],
    );
    let out_path = dir.join("out").join("result.scene");
    let outcome = run_args(&[
        "apply-script",
        "--scene",
        s(&scene_path),
        "--script",
        s(&script_path),
        "--out",
        s(&out_path),
        "--library",
        s(&library_path),
        "--schema",
        s(&schema),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "apply-script: ok applied=3 entities=4\n");
    let text = fs::read_to_string(&out_path).unwrap();
    let scene = Scene::from_text(&text).unwrap();
    assert_eq!(scene.len(), 5);
    assert_eq!(scene.parent(eid(2)), Some(eid(1)));
    assert_eq!(
        scene.get_component(eid(2), "speed").unwrap(),
        Some(&ComponentValue::Int(5))
    );
    assert_eq!(scene.parent(eid(3)), Some(eid(1)));
    assert_eq!(scene.name(eid(3)), Some("turret"));
    assert_eq!(scene.parent(eid(4)), Some(eid(3)));
    assert_eq!(scene.parent(eid(5)), Some(eid(3)));
    // inputs untouched
    assert_eq!(
        fs::read_to_string(&scene_path).unwrap(),
        root_scene.to_text()
    );
    assert_eq!(
        fs::read_to_string(&script_path).unwrap(),
        "trit-editor-script 1\n# build a child and a prefab instance\nbegin \"batch\"\nspawn \"a\" 1 none\nset-component 2 speed int:5\ncommit\ninstantiate-library \"turret\" 1 none\n"
    );
}

#[test]
fn apply_script_cli_schema_failure_is_atomic_and_keeps_existing_output() {
    let dir = TempDir::new("cli-script-schema");
    let schema = dir.join("schema.txt");
    write_schema(&schema);
    let scene_path = dir.join("scene.scene");
    write_scene(&scene_path, &scene_with(&[(Some("root"), &[])]));
    let bad_script = dir.join("bad.script");
    write_script(
        &bad_script,
        &["spawn \"temp\" none none", "set-component 1 speed int:99"],
    );
    let out_path = dir.join("out.scene");
    fs::write(&out_path, "OLD").unwrap();
    let error = run_args(&[
        "apply-script",
        "--scene",
        s(&scene_path),
        "--script",
        s(&bad_script),
        "--out",
        s(&out_path),
        "--schema",
        s(&schema),
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert_eq!(error.exit_code(), 1);
    let message = error.to_string();
    assert!(message.contains("apply-script failed"), "{message}");
    assert!(message.contains("schema"), "{message}");
    assert!(message.contains("speed"), "{message}");
    assert_eq!(fs::read_to_string(&out_path).unwrap(), "OLD");

    // strict policy rejects unknown components in the script
    let unknown_script = dir.join("unknown.script");
    write_script(&unknown_script, &["set-component 1 custom int:1"]);
    let fresh_out = dir.join("fresh.scene");
    let error = run_args(&[
        "apply-script",
        "--scene",
        s(&scene_path),
        "--script",
        s(&unknown_script),
        "--out",
        s(&fresh_out),
        "--schema",
        s(&schema),
        "--schema-policy",
        "strict",
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("not registered"), "{error}");
    assert!(!fresh_out.exists());

    // without --schema the same value is accepted
    let outcome = run_args(&[
        "apply-script",
        "--scene",
        s(&scene_path),
        "--script",
        s(&bad_script),
        "--out",
        s(&out_path),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "apply-script: ok applied=2 entities=1\n");
    let scene = Scene::from_text(&fs::read_to_string(&out_path).unwrap()).unwrap();
    assert_eq!(
        scene.get_component(eid(1), "speed").unwrap(),
        Some(&ComponentValue::Int(99))
    );

    // a valid script with schema writes the output file
    let good_script = dir.join("good.script");
    write_script(
        &good_script,
        &["spawn \"a\" 1 none", "set-component 1 speed int:10"],
    );
    let ok_out = dir.join("ok.scene");
    let outcome = run_args(&[
        "apply-script",
        "--scene",
        s(&scene_path),
        "--script",
        s(&good_script),
        "--out",
        s(&ok_out),
        "--schema",
        s(&schema),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "apply-script: ok applied=2 entities=1\n");
    assert!(ok_out.is_file());
}

#[test]
fn apply_script_cli_protects_inputs_and_reports_errors() {
    let dir = TempDir::new("cli-script-errors");
    let scene_path = dir.join("scene.scene");
    write_scene(&scene_path, &scene_with(&[(Some("root"), &[])]));
    let script_path = dir.join("ok.script");
    write_script(&script_path, &["spawn \"a\" none none"]);
    let library_path = dir.join("lib.prefabs");
    write_library(&library_path);
    let schema_path = dir.join("schema.txt");
    write_schema(&schema_path);
    let out_path = dir.join("out.scene");

    let scene_text = fs::read_to_string(&scene_path).unwrap();
    let script_text = fs::read_to_string(&script_path).unwrap();
    let library_text = fs::read_to_string(&library_path).unwrap();
    let schema_text = fs::read_to_string(&schema_path).unwrap();
    let protected = [
        (s(&scene_path), false),
        (s(&script_path), false),
        (s(&library_path), true),
        (s(&schema_path), true),
    ];
    for (input, with_extras) in protected {
        let mut args = vec![
            "apply-script",
            "--scene",
            s(&scene_path),
            "--script",
            s(&script_path),
            "--out",
            input,
        ];
        if with_extras {
            args.extend(["--library", s(&library_path), "--schema", s(&schema_path)]);
        }
        let error = run_args(&args).unwrap_err();
        assert!(
            matches!(error, CliError::Operation(_)),
            "{input}: {error:?}"
        );
        assert!(
            error.to_string().contains("must differ"),
            "{input}: {error}"
        );
    }
    assert_eq!(fs::read_to_string(&scene_path).unwrap(), scene_text);
    assert_eq!(fs::read_to_string(&script_path).unwrap(), script_text);
    assert_eq!(fs::read_to_string(&library_path).unwrap(), library_text);
    assert_eq!(fs::read_to_string(&schema_path).unwrap(), schema_text);

    // missing script / missing scene / malformed script
    let missing = dir.join("missing.script");
    let error = run_args(&[
        "apply-script",
        "--scene",
        s(&scene_path),
        "--script",
        s(&missing),
        "--out",
        s(&out_path),
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("missing.script"), "{error}");

    let missing_scene = dir.join("missing.scene");
    let error = run_args(&[
        "apply-script",
        "--scene",
        s(&missing_scene),
        "--script",
        s(&script_path),
        "--out",
        s(&out_path),
    ])
    .unwrap_err();
    assert!(error.to_string().contains("missing.scene"), "{error}");

    let bad_script = dir.join("bad.script");
    write_script(&bad_script, &["bogus command"]);
    let error = run_args(&[
        "apply-script",
        "--scene",
        s(&scene_path),
        "--script",
        s(&bad_script),
        "--out",
        s(&out_path),
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("line 2"), "{error}");
    assert!(!out_path.exists());

    // missing library / unknown prefab
    let prefab_script = dir.join("prefab.script");
    write_script(
        &prefab_script,
        &["instantiate-library \"turret\" none none"],
    );
    let error = run_args(&[
        "apply-script",
        "--scene",
        s(&scene_path),
        "--script",
        s(&prefab_script),
        "--out",
        s(&out_path),
    ])
    .unwrap_err();
    assert!(error.to_string().contains("prefab library"), "{error}");
    let unknown_prefab = dir.join("unknown-prefab.script");
    write_script(&unknown_prefab, &["instantiate-library \"nope\" none none"]);
    let error = run_args(&[
        "apply-script",
        "--scene",
        s(&scene_path),
        "--script",
        s(&unknown_prefab),
        "--out",
        s(&out_path),
        "--library",
        s(&library_path),
    ])
    .unwrap_err();
    assert!(error.to_string().contains("nope"), "{error}");
    assert!(!out_path.exists());

    // a script leaving a transaction open cannot be saved and writes nothing
    let open_tx = dir.join("open-tx.script");
    write_script(&open_tx, &["begin \"tx\"", "spawn \"a\" none none"]);
    let tx_out = dir.join("tx.scene");
    fs::write(&tx_out, "KEEP").unwrap();
    let error = run_args(&[
        "apply-script",
        "--scene",
        s(&scene_path),
        "--script",
        s(&open_tx),
        "--out",
        s(&tx_out),
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(
        error.to_string().contains("transaction"),
        "unexpected error {error}"
    );
    assert_eq!(fs::read_to_string(&tx_out).unwrap(), "KEEP");
}

#[test]
fn prefab_cli_list_validate_and_instantiate() {
    let dir = TempDir::new("cli-prefab");
    let library_path = dir.join("lib.prefabs");
    write_library(&library_path);

    let outcome = run_args(&["prefab", "list", "--library", s(&library_path)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        "prefab crate entities=1\nprefab turret entities=3\nprefab: list count=2\n"
    );

    let outcome = run_args(&["prefab", "validate", "--library", s(&library_path)]).unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "prefab: ok prefabs=2 entities=4\n");

    let scene_path = dir.join("scene.scene");
    let scene = scene_with(&[(Some("root"), &[])]);
    write_scene(&scene_path, &scene);
    let out_path = dir.join("out").join("level.scene");
    let outcome = run_args(&[
        "prefab",
        "instantiate",
        "--library",
        s(&library_path),
        "--scene",
        s(&scene_path),
        "--prefab",
        "turret",
        "--out",
        s(&out_path),
        "--parent",
        "1",
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!(
            "prefab: ok prefab=turret root=2 entities=3 out={}\n",
            s(&out_path)
        )
    );
    let result = Scene::from_text(&fs::read_to_string(&out_path).unwrap()).unwrap();
    assert_eq!(result.len(), 4);
    assert_eq!(result.parent(eid(2)), Some(eid(1)));
    assert_eq!(result.parent(eid(3)), Some(eid(2)));
    assert_eq!(result.parent(eid(4)), Some(eid(2)));
    assert_eq!(result.name(eid(2)), Some("turret"));
    // input scene untouched
    assert_eq!(fs::read_to_string(&scene_path).unwrap(), scene.to_text());

    // without --parent the instance root is a root entity
    let rootless_out = dir.join("rootless.scene");
    let outcome = run_args(&[
        "prefab",
        "instantiate",
        "--library",
        s(&library_path),
        "--scene",
        s(&scene_path),
        "--prefab",
        "crate",
        "--out",
        s(&rootless_out),
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!(
            "prefab: ok prefab=crate root=2 entities=1 out={}\n",
            s(&rootless_out)
        )
    );
    let result = Scene::from_text(&fs::read_to_string(&rootless_out).unwrap()).unwrap();
    assert_eq!(result.parent(eid(2)), None);
    assert_eq!(result.len(), 2);
}

#[test]
fn prefab_cli_errors_bad_parent_and_input_protection() {
    let dir = TempDir::new("cli-prefab-err");
    let missing_lib = dir.join("missing.prefabs");
    for args in [
        vec!["prefab", "list", "--library", s(&missing_lib)],
        vec!["prefab", "validate", "--library", s(&missing_lib)],
    ] {
        let error = run_args(&args).unwrap_err();
        assert!(matches!(error, CliError::Operation(_)));
        assert_eq!(error.exit_code(), 1);
        assert!(error.to_string().contains("missing.prefabs"), "{error}");
    }
    let bad_lib = dir.join("bad.prefabs");
    fs::write(&bad_lib, "not a prefab library\n").unwrap();
    for sub in ["list", "validate"] {
        let error = run_args(&["prefab", sub, "--library", s(&bad_lib)]).unwrap_err();
        assert!(matches!(error, CliError::Operation(_)), "{sub}: {error:?}");
        assert!(error.to_string().contains("bad.prefabs"), "{sub}: {error}");
    }

    let library_path = dir.join("lib.prefabs");
    write_library(&library_path);
    let scene_path = dir.join("scene.scene");
    let scene = scene_with(&[(Some("root"), &[])]);
    write_scene(&scene_path, &scene);
    let out_path = dir.join("out.scene");
    fs::write(&out_path, "OLD").unwrap();

    // unknown prefab leaves an existing output untouched
    let error = run_args(&[
        "prefab",
        "instantiate",
        "--library",
        s(&library_path),
        "--scene",
        s(&scene_path),
        "--prefab",
        "nope",
        "--out",
        s(&out_path),
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("nope"), "{error}");
    assert_eq!(fs::read_to_string(&out_path).unwrap(), "OLD");

    // missing parent entity rejects the instantiation and keeps old output
    let error = run_args(&[
        "prefab",
        "instantiate",
        "--library",
        s(&library_path),
        "--scene",
        s(&scene_path),
        "--prefab",
        "turret",
        "--out",
        s(&out_path),
        "--parent",
        "99",
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(error.to_string().contains("99"), "{error}");
    assert_eq!(fs::read_to_string(&out_path).unwrap(), "OLD");

    // invalid --parent values are usage errors
    for bad in ["abc", "0", "01", "-1"] {
        let error = run_args(&[
            "prefab",
            "instantiate",
            "--library",
            s(&library_path),
            "--scene",
            s(&scene_path),
            "--prefab",
            "turret",
            "--out",
            s(&out_path),
            "--parent",
            bad,
        ])
        .unwrap_err();
        assert!(
            matches!(error, CliError::Usage(_)),
            "--parent {bad}: {error:?}"
        );
    }

    // output may not overwrite the scene or the library
    for input in [s(&scene_path), s(&library_path)] {
        let error = run_args(&[
            "prefab",
            "instantiate",
            "--library",
            s(&library_path),
            "--scene",
            s(&scene_path),
            "--prefab",
            "turret",
            "--out",
            input,
        ])
        .unwrap_err();
        assert!(matches!(error, CliError::Operation(_)));
        assert!(error.to_string().contains("must differ"), "{error}");
    }
    assert_eq!(fs::read_to_string(&scene_path).unwrap(), scene.to_text());
}

fn cooked_refs_fixture() -> (TempDir, CookedFixture) {
    let fixture_dir = TempDir::new("cli-cooked");
    let a = [
        ArtifactSpec {
            label: "asset_id",
            bytes: b"7\n",
        },
        ArtifactSpec {
            label: "level",
            bytes: b"lvl",
        },
    ];
    let b = [ArtifactSpec {
        label: "mesh",
        bytes: b"mesh",
    }];
    let fixture = CookedFixture::new(
        &fixture_dir,
        &[
            ("00000000000000000000000000000001", &a[..]),
            ("00000000000000000000000000000002", &b[..]),
        ],
    );
    (fixture_dir, fixture)
}

#[test]
fn refs_cooked_cli_resolves_and_reports_unresolved_with_exit_code() {
    let dir = TempDir::new("cli-refs-cooked");
    let (_fixture_dir, fixture) = cooked_refs_fixture();
    let file = dir.join("scene.scene");
    let guid_a = "00000000-0000-0000-0000-000000000001";
    let scene = scene_with(&[(
        Some("e"),
        &[
            ("asset", ComponentValue::Int(7)),
            ("texture", text("hero")),
            ("model", text(guid_a)),
        ],
    )]);
    write_scene(&file, &scene);
    let manifest = s(&fixture.manifest_path).to_owned();
    let cache = s(&fixture.cache_root).to_owned();
    let asset_hash = fnv1a_128_hex(b"7\n");
    let level_hash = fnv1a_128_hex(b"lvl");
    let artifacts_a = format!("asset_id:{asset_hash}:2,level:{level_hash}:3");

    // without cooked flags the output is unchanged
    let plain = run_args(&["refs", s(&file)]).unwrap();
    assert_eq!(plain.exit_code, 0);
    assert_eq!(
        plain.stdout,
        format!(
            "{}:1:asset=7\n{}:1:model={guid_a}\n{}:1:texture=hero\nrefs: matches=3\n",
            s(&file),
            s(&file),
            s(&file)
        )
    );

    // with manifest + cache resolved lines carry guid/artifacts, unresolved
    // lines are marked and the exit code is 1
    let outcome = run_args(&[
        "refs",
        s(&file),
        "--cook-manifest",
        &manifest,
        "--cache",
        &cache,
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        outcome.stdout,
        format!(
            "{}:1:asset=7 guid={guid_a} artifacts={artifacts_a}\n{}:1:model={guid_a} guid={guid_a} artifacts={artifacts_a}\n{}:1:texture=hero unresolved\nrefs: matches=3 resolved=2 unresolved=1\n",
            s(&file),
            s(&file),
            s(&file)
        )
    );

    // filtering to only resolved references exits 0
    let outcome = run_args(&[
        "refs",
        s(&file),
        "--asset",
        "7",
        "--cook-manifest",
        &manifest,
        "--cache",
        &cache,
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!(
            "{}:1:asset=7 guid={guid_a} artifacts={artifacts_a}\nrefs: matches=1 resolved=1 unresolved=0\n",
            s(&file)
        )
    );

    // filtering to an unresolved reference exits 1
    let outcome = run_args(&[
        "refs",
        s(&file),
        "--asset=hero",
        "--cook-manifest",
        &manifest,
        "--cache",
        &cache,
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        outcome.stdout,
        format!(
            "{}:1:texture=hero unresolved\nrefs: matches=1 resolved=0 unresolved=1\n",
            s(&file)
        )
    );

    // no matches exits 0 with zero counters
    let outcome = run_args(&[
        "refs",
        s(&file),
        "--asset",
        "999",
        "--cook-manifest",
        &manifest,
        "--cache",
        &cache,
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "refs: matches=0 resolved=0 unresolved=0\n");
}

#[test]
fn refs_cooked_cli_guid_reverse_lookup_and_bad_manifest() {
    let dir = TempDir::new("cli-refs-guid");
    let (_fixture_dir, fixture) = cooked_refs_fixture();
    let file = dir.join("scene.scene");
    let guid_a = "00000000-0000-0000-0000-000000000001";
    let guid_a_hex = "00000000000000000000000000000001";
    let guid_b = "00000000-0000-0000-0000-000000000002";
    let mut scene = scene_with(&[
        (
            Some("e"),
            &[
                ("asset", ComponentValue::Int(7)),
                ("texture", text(guid_a)),
                ("model", text(guid_b)),
                ("render.asset", ComponentValue::Int(9)),
            ],
        ),
        (Some("e2"), &[("texture", text("7"))]),
    ]);
    scene
        .set_component(eid(1), "custom", ComponentValue::Int(7))
        .unwrap();
    write_scene(&file, &scene);
    let manifest = s(&fixture.manifest_path).to_owned();
    let cache = s(&fixture.cache_root).to_owned();
    let artifacts_a = format!(
        "asset_id:{}:2,level:{}:3",
        fnv1a_128_hex(b"7\n"),
        fnv1a_128_hex(b"lvl")
    );

    // --guid finds numeric and textual references resolving to that GUID
    let outcome = run_args(&[
        "refs",
        s(&file),
        "--guid",
        guid_a_hex,
        "--cook-manifest",
        &manifest,
        "--cache",
        &cache,
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(
        lines[0],
        format!(
            "{}:1:asset=7 guid={guid_a} artifacts={artifacts_a}",
            s(&file)
        )
    );
    assert_eq!(
        lines[1],
        format!(
            "{}:1:texture={guid_a} guid={guid_a} artifacts={artifacts_a}",
            s(&file)
        )
    );
    assert_eq!(
        lines[2],
        format!(
            "{}:2:texture=7 guid={guid_a} artifacts={artifacts_a}",
            s(&file)
        )
    );
    assert_eq!(lines[3], "refs: matches=3 resolved=3 unresolved=0");

    let outcome = run_args(&[
        "refs",
        s(&file),
        "--guid",
        guid_b,
        "--cook-manifest",
        &manifest,
        "--cache",
        &cache,
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(
        outcome.stdout,
        format!(
            "{}:1:model={guid_b} guid={guid_b} artifacts=mesh:{}:4\nrefs: matches=1 resolved=1 unresolved=0\n",
            s(&file),
            fnv1a_128_hex(b"mesh")
        )
    );

    // a syntactically valid but unreferenced GUID matches nothing and exits 0
    let outcome = run_args(&[
        "refs",
        s(&file),
        "--guid",
        "00000000-0000-0000-0000-0000000000ff",
        "--cook-manifest",
        &manifest,
        "--cache",
        &cache,
    ])
    .unwrap();
    assert_eq!(outcome.exit_code, 0);
    assert_eq!(outcome.stdout, "refs: matches=0 resolved=0 unresolved=0\n");

    // bad manifest path and malformed manifest are operation errors
    let missing = dir.join("missing.manifest");
    let error = run_args(&[
        "refs",
        s(&file),
        "--cook-manifest",
        s(&missing),
        "--cache",
        &cache,
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert_eq!(error.exit_code(), 1);
    assert!(error.to_string().contains("missing.manifest"), "{error}");

    let bad_manifest = dir.join("bad.manifest");
    fs::write(&bad_manifest, "garbage\n").unwrap();
    let error = run_args(&[
        "refs",
        s(&file),
        "--cook-manifest",
        s(&bad_manifest),
        "--cache",
        &cache,
    ])
    .unwrap_err();
    assert!(matches!(error, CliError::Operation(_)));
    assert!(!error.to_string().is_empty());
}
