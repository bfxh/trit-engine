mod common;

use std::fs;
use std::path::PathBuf;

use trit_assets::cli::{run, CliError, CliOutcome};
use trit_assets::{ProjectAsset, ProjectConfig};
use trit_cook::{AssetGuid, CookCache, CookManifest};
use trit_scene::{ComponentValue, Scene};

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_string()).collect()
}

fn invoke(args: &[&str]) -> Result<CliOutcome, CliError> {
    run(&strings(args))
}

fn project_path(temp: &common::TempDir) -> PathBuf {
    temp.join("proj/project.trit")
}

fn manifest_path(temp: &common::TempDir) -> PathBuf {
    // Matches `ProjectConfig::resolve_paths_for_file`: the project directory is
    // `proj`, and the configured manifest path is `cache/manifest.txt`.
    temp.join("proj").join("cache/manifest.txt")
}

fn save_project(temp: &common::TempDir, assets: Vec<ProjectAsset>) -> PathBuf {
    let config = ProjectConfig::new("assets", "cache/manifest.txt", "cache", assets)
        .expect("valid project config");
    let path = project_path(temp);
    config.save(&path).expect("save project");
    path
}

fn asset(guid: AssetGuid, importer: &str, path: &str) -> ProjectAsset {
    ProjectAsset::new(guid, common::importer_id(importer), path)
}

fn cook_args(project: &str) -> Vec<String> {
    strings(&["cook", "--project", project])
}

fn expect_usage(result: Result<CliOutcome, CliError>) -> String {
    match result {
        Err(error @ CliError::Usage(_)) => {
            assert_eq!(error.exit_code(), 2);
            let text = error.to_string();
            assert!(text.starts_with("usage error: "), "{text}");
            text
        }
        other => panic!("expected usage error, got {other:?}"),
    }
}

fn expect_operation(result: Result<CliOutcome, CliError>) -> String {
    match result {
        Err(error @ CliError::Operation(_)) => {
            assert_eq!(error.exit_code(), 1);
            let text = error.to_string();
            assert!(text.starts_with("error: "), "{text}");
            text
        }
        other => panic!("expected operation error, got {other:?}"),
    }
}

#[test]
fn help_usage_and_flag_errors() {
    let help = invoke(&["help"]).expect("help");
    assert_eq!(help.exit_code, 0);
    assert!(help.stdout.contains("USAGE:"));
    assert!(help.stdout.contains("validate-scene"));
    assert!(help.stdout.ends_with('\n'));
    assert_eq!(invoke(&["--help"]).expect("--help"), help);
    assert_eq!(invoke(&["-h"]).expect("-h"), help);
    expect_usage(invoke(&["help", "extra"]));

    let message = expect_usage(run(&[]));
    assert!(message.contains("missing subcommand"), "{message}");
    let error = run(&[]).expect_err("no args");
    assert_eq!(error.exit_code(), 2);
    assert!(std::error::Error::source(&error).is_none());
    expect_usage(invoke(&["unknown"]));
    expect_usage(invoke(&["cook"]));
    expect_usage(invoke(&["cook", "--project"]));
    expect_usage(invoke(&["cook", "--project="]));
    expect_usage(invoke(&["cook", "--project", "a", "--project", "b"]));
    expect_usage(invoke(&["cook", "--project", "a", "--bogus"]));
    expect_usage(invoke(&["cook", "--project", "a", "extra"]));
    expect_usage(invoke(&["check", "--project", "a", "--fail-on-change=yes"]));
    expect_usage(invoke(&["bundle", "--project", "a"]));
    expect_usage(invoke(&["bundle", "--project", "a", "--out", "x"]));
    expect_usage(invoke(&[
        "bundle",
        "--project",
        "a",
        "--out",
        "x",
        "not-a-guid",
    ]));
    expect_usage(invoke(&[
        "bundle",
        "--project",
        "a",
        "--out",
        "x",
        "--out",
        "y",
        "not-a-guid",
    ]));
    expect_usage(invoke(&["verify"]));
    expect_usage(invoke(&["verify", "--project", "a", "--out", "x"]));
    expect_usage(invoke(&["validate-scene", "--project", "a"]));
    expect_usage(invoke(&[
        "validate-scene",
        "--project",
        "a",
        "--scene",
        "s",
        "--component",
        "Bad Name",
    ]));
    expect_usage(invoke(&[
        "validate-scene",
        "--project",
        "a",
        "--scene",
        "s",
        "--component=",
    ]));
}

#[test]
fn cook_first_and_second_run_reused() {
    let temp = common::TempDir::new("cli-cook");
    let guid = common::guid(0xa1);
    let project = save_project(&temp, vec![asset(guid, "text", "notes/hello.txt")]);
    let project_str = project.to_str().expect("utf-8 path");
    temp.write("proj/assets/notes/hello.txt", b"hello\r\nworld\r\n");

    let first = run(&cook_args(project_str)).expect("first cook");
    assert_eq!(first.exit_code, 0);
    let expected_first = format!(
        "cook: cooked=1 reused=0 artifacts_written=1 bytes_written=12 manifest={}\n",
        manifest_path(&temp).display()
    );
    assert_eq!(first.stdout, expected_first);
    let manifest_bytes = fs::read(manifest_path(&temp)).expect("manifest exists");
    let manifest = CookManifest::load(&manifest_path(&temp)).expect("manifest parses");
    assert_eq!(manifest.len(), 1);
    let entry = manifest.get(guid).expect("entry");
    assert_eq!(entry.artifacts.len(), 1);
    assert_eq!(entry.artifacts[0].label, "text");
    assert_eq!(entry.artifacts[0].bytes, 12);
    let cache = CookCache::new(temp.join("proj/cache"));
    assert_eq!(
        cache.get(&entry.artifacts[0].hash).expect("read artifact"),
        Some(b"hello\nworld\n".to_vec())
    );

    // Second run reuses the cached entry and leaves the manifest untouched.
    let second = run(&cook_args(project_str)).expect("second cook");
    assert_eq!(second.exit_code, 0);
    assert_eq!(
        second.stdout,
        format!(
            "cook: cooked=0 reused=1 artifacts_written=0 bytes_written=0 manifest={}\n",
            manifest_path(&temp).display()
        )
    );
    assert_eq!(
        fs::read(manifest_path(&temp)).expect("manifest"),
        manifest_bytes
    );

    // Modifying the source re-cooks only that asset.
    temp.write("proj/assets/notes/hello.txt", b"hello\nworld\nagain\n");
    let third = run(&cook_args(project_str)).expect("third cook");
    assert_eq!(third.exit_code, 0);
    assert_eq!(
        third.stdout,
        format!(
            "cook: cooked=1 reused=0 artifacts_written=1 bytes_written=18 manifest={}\n",
            manifest_path(&temp).display()
        )
    );

    // `--flag=value` syntax works too.
    let fourth =
        run(&strings(&["cook", &format!("--project={project_str}")])).expect("fourth cook");
    assert_eq!(fourth.exit_code, 0);
    assert_eq!(
        fourth.stdout,
        format!(
            "cook: cooked=0 reused=1 artifacts_written=0 bytes_written=0 manifest={}\n",
            manifest_path(&temp).display()
        )
    );
}

#[test]
fn cook_rejects_bad_projects_missing_sources_and_bad_imports() {
    let temp = common::TempDir::new("cli-cook-errors");

    // Missing project file.
    let missing = expect_operation(run(&cook_args(
        temp.join("missing.trit").to_str().expect("utf8"),
    )));
    assert!(missing.contains("load project"), "{missing}");

    // Malformed project file.
    let bad_project = temp.join("proj/bad.trit");
    temp.write_str("proj/bad.trit", "garbage\n");
    let bad = expect_operation(run(&cook_args(bad_project.to_str().expect("utf8"))));
    assert!(bad.contains("load project"), "{bad}");

    // Missing source file.
    let project = save_project(
        &temp,
        vec![asset(common::guid(0x01), "text", "missing.txt")],
    );
    let project_str = project.to_str().expect("utf8");
    let error = expect_operation(run(&cook_args(project_str)));
    assert!(error.contains("does not exist"), "{error}");
    assert!(!manifest_path(&temp).exists());

    // Unknown importer: valid project text, no registered importer.
    let text = format!(
        "trit-cook-project 1\nroot \"assets\"\nmanifest \"cache/manifest.txt\"\ncache \"cache\"\nasset {} nope \"note.txt\"\nend\n",
        common::guid(0x09).to_hex()
    );
    save_project(&temp, Vec::new());
    temp.write_str("proj/project.trit", &text);
    temp.write("proj/assets/note.txt", b"hello");
    let error = expect_operation(run(&cook_args(project_str)));
    assert!(error.contains("nope"), "{error}");

    // A failing importer leaves the previous manifest untouched.
    save_project(
        &temp,
        vec![
            asset(common::guid(0x01), "text", "a.txt"),
            asset(common::guid(0x02), "json", "b.json"),
        ],
    );
    temp.write("proj/assets/a.txt", b"hello");
    temp.write("proj/assets/b.json", br#"{"k":1}"#);
    let ok = run(&cook_args(project_str)).expect("cook ok");
    assert_eq!(ok.exit_code, 0);
    let previous_manifest = fs::read(manifest_path(&temp)).expect("manifest");
    temp.write_str("proj/assets/b.json", "{");
    let error = expect_operation(run(&cook_args(project_str)));
    assert!(error.contains("cook failed"), "{error}");
    assert_eq!(
        fs::read(manifest_path(&temp)).expect("manifest unchanged"),
        previous_manifest
    );

    // Unknown dependency is rejected by the cook pipeline.
    temp.write_str("proj/assets/b.json", r#"{"k":1}"#);
    let project = save_project(
        &temp,
        vec![
            asset(common::guid(0x01), "text", "a.txt"),
            asset(common::guid(0x02), "json", "b.json").with_dependency(common::guid(0xee)),
        ],
    );
    let project_str = project.to_str().expect("utf8");
    let error = expect_operation(run(&cook_args(project_str)));
    assert!(error.contains("unknown asset"), "{error}");
}

#[test]
fn check_clean_changed_fail_on_change_and_added_removed() {
    let temp = common::TempDir::new("cli-check");
    let a = common::guid(0x01);
    let b = common::guid(0x02);
    let c = common::guid(0x03);
    let project = save_project(
        &temp,
        vec![
            asset(a, "text", "a.txt"),
            asset(b, "json", "b.json").with_dependency(a),
        ],
    );
    let project_str = project.to_str().expect("utf-8 path");
    temp.write("proj/assets/a.txt", b"hello");
    temp.write("proj/assets/b.json", br#"{"k":1}"#);

    // check requires an existing manifest.
    let error = expect_operation(run(&strings(&["check", "--project", project_str])));
    assert!(error.contains("load manifest"), "{error}");

    run(&cook_args(project_str)).expect("cook");
    let clean = run(&strings(&["check", "--project", project_str])).expect("clean check");
    assert_eq!(clean.exit_code, 0);
    assert_eq!(
        clean.stdout,
        "check: added=0 modified=0 removed=0 affected=0\n"
    );

    // Modifying a.txt marks a modified and b affected through the dependency.
    temp.write("proj/assets/a.txt", b"hello again");
    let changed = run(&strings(&["check", "--project", project_str])).expect("check changed");
    assert_eq!(changed.exit_code, 0);
    let expected_changed = format!(
        "check: added=0 modified=1 removed=0 affected=2\n  modified {a}\n  affected {a}\n  affected {b}\n"
    );
    assert_eq!(changed.stdout, expected_changed);

    let failed = run(&strings(&[
        "check",
        "--project",
        project_str,
        "--fail-on-change",
    ]))
    .expect("fail-on-change is a benign outcome");
    assert_eq!(failed.exit_code, 1);
    assert_eq!(failed.stdout, expected_changed);

    // Re-cooking clears the pending changes.
    run(&cook_args(project_str)).expect("cook again");
    let clean_fail = run(&strings(&[
        "check",
        "--project",
        project_str,
        "--fail-on-change",
    ]))
    .expect("clean fail-on-change");
    assert_eq!(clean_fail.exit_code, 0);
    assert_eq!(
        clean_fail.stdout,
        "check: added=0 modified=0 removed=0 affected=0\n"
    );

    // Adding an asset reports it as added.
    let project = save_project(
        &temp,
        vec![
            asset(a, "text", "a.txt"),
            asset(b, "json", "b.json").with_dependency(a),
            asset(c, "text", "c.txt"),
        ],
    );
    let project_str = project.to_str().expect("utf-8 path");
    temp.write("proj/assets/c.txt", b"c");
    let added = run(&strings(&["check", "--project", project_str])).expect("check added");
    assert_eq!(added.exit_code, 0);
    assert_eq!(
        added.stdout,
        format!("check: added=1 modified=0 removed=0 affected=1\n  added {c}\n  affected {c}\n")
    );

    run(&cook_args(project_str)).expect("cook with c");
    let manifest = CookManifest::load(&manifest_path(&temp)).expect("manifest");
    assert_eq!(manifest.len(), 3);

    // Removing the asset reports it as removed.
    let project = save_project(
        &temp,
        vec![
            asset(a, "text", "a.txt"),
            asset(b, "json", "b.json").with_dependency(a),
        ],
    );
    let project_str = project.to_str().expect("utf-8 path");
    let removed = run(&strings(&["check", "--project", project_str])).expect("check removed");
    assert_eq!(removed.exit_code, 0);
    assert_eq!(
        removed.stdout,
        format!("check: added=0 modified=0 removed=1 affected=1\n  removed {c}\n  affected {c}\n")
    );
    let recooked = run(&cook_args(project_str)).expect("cook after removal");
    assert_eq!(recooked.exit_code, 0);
    let manifest = CookManifest::load(&manifest_path(&temp)).expect("manifest");
    assert_eq!(manifest.len(), 2);
    assert!(!manifest.contains_key(c));
}

#[test]
fn bundle_and_verify_commands() {
    let temp = common::TempDir::new("cli-bundle");
    let a = common::guid(0x11);
    let b = common::guid(0x12);
    let project = save_project(
        &temp,
        vec![
            asset(a, "text", "a.txt"),
            asset(b, "json", "b.json").with_dependency(a),
        ],
    );
    let project_str = project.to_str().expect("utf-8 path");
    temp.write("proj/assets/a.txt", b"hello");
    temp.write("proj/assets/b.json", br#"{"x":1}"#);
    run(&cook_args(project_str)).expect("cook");

    let verify = run(&strings(&["verify", "--project", project_str])).expect("verify");
    assert_eq!(verify.exit_code, 0);
    assert_eq!(
        verify.stdout,
        "verify: assets=2 artifacts=2 total_bytes=12\n"
    );

    let out = temp.join("bundles/game.bundle");
    let out_str = out.to_str().expect("utf-8 path");
    let bundle_outcome = run(&strings(&[
        "bundle",
        &format!("--project={project_str}"),
        &format!("--out={out_str}"),
        &b.to_string(),
    ]))
    .expect("bundle");
    assert_eq!(bundle_outcome.exit_code, 0);
    assert_eq!(
        bundle_outcome.stdout,
        format!("bundle: roots=1 assets=2 blobs=2 total_bytes=12 out={out_str}\n")
    );
    let bundle_text = fs::read_to_string(&out).expect("bundle file");
    let parsed = trit_cook::CookBundle::from_text(&bundle_text).expect("bundle parses");
    let guids: Vec<AssetGuid> = parsed.entries().iter().map(|entry| entry.guid).collect();
    assert_eq!(guids, vec![a, b]);
    assert_eq!(parsed.total_bytes(), 12);

    // Unknown root is an operation error and does not create the output file.
    let missing_out = temp.join("bundles/missing.bundle");
    let missing_out_str = missing_out.to_str().expect("utf8");
    let error = expect_operation(run(&strings(&[
        "bundle",
        "--project",
        project_str,
        "--out",
        missing_out_str,
        &common::guid(0xee).to_hex(),
    ])));
    assert!(error.contains("build bundle"), "{error}");
    assert!(!missing_out.exists());

    // A cache failure aborts bundle writing and preserves an existing file.
    let manifest = CookManifest::load(&manifest_path(&temp)).expect("manifest");
    let entry_a = manifest.get(a).expect("entry a");
    let text_hash = entry_a
        .artifacts
        .iter()
        .find(|artifact| artifact.label == "text")
        .expect("text artifact")
        .hash;
    let cache = CookCache::new(temp.join("proj/cache"));
    let artifact_file = cache.artifact_path(&text_hash);
    let old_bundle = fs::read(&out).expect("old bundle");
    fs::remove_file(&artifact_file).expect("remove cached artifact");

    let error = expect_operation(run(&strings(&["verify", "--project", project_str])));
    assert!(error.contains("missing from the cache"), "{error}");
    let error = expect_operation(run(&strings(&[
        "bundle",
        "--project",
        project_str,
        "--out",
        out_str,
        &b.to_hex(),
    ])));
    assert!(error.contains("verify bundle against cache"), "{error}");
    assert_eq!(fs::read(&out).expect("old bundle preserved"), old_bundle);

    // Missing manifest and malformed manifest are operation errors.
    let empty_temp = common::TempDir::new("cli-bundle-missing");
    let empty_project = save_project(&empty_temp, Vec::new());
    let empty_project_str = empty_project.to_str().expect("utf8");
    let missing_out2 = empty_temp.join("out.bundle");
    let error = expect_operation(run(&strings(&["verify", "--project", empty_project_str])));
    assert!(error.contains("load manifest"), "{error}");
    let error = expect_operation(run(&strings(&[
        "bundle",
        "--project",
        empty_project_str,
        "--out",
        missing_out2.to_str().expect("utf8"),
        &a.to_hex(),
    ])));
    assert!(error.contains("load manifest"), "{error}");
    assert!(!missing_out2.exists());

    temp.write_str("proj/cache/manifest.txt", "not a manifest\n");
    let error = expect_operation(run(&strings(&["verify", "--project", project_str])));
    assert!(error.contains("load manifest"), "{error}");
}

fn scene_file(temp: &common::TempDir, name: &str, scene: &Scene) -> PathBuf {
    let path = temp.join("scenes").join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create scene dir");
    }
    fs::write(&path, scene.to_text()).expect("write scene");
    path
}

#[test]
fn validate_scene_command_ok_and_issues() {
    let temp = common::TempDir::new("cli-validate-scene");
    let a = common::guid(0x21);
    let project = save_project(&temp, vec![asset(a, "text", "a.txt")]);
    let project_str = project.to_str().expect("utf-8 path");
    temp.write("proj/assets/a.txt", b"hi");
    run(&cook_args(project_str)).expect("cook");

    // Valid GUID text references in both rules components.
    let mut scene = Scene::new();
    let first = scene.try_spawn().expect("spawn");
    scene
        .set_component(first, "asset", ComponentValue::Text(a.to_hex()))
        .expect("set");
    let second = scene.try_spawn().expect("spawn");
    scene
        .set_component(second, "render.asset", ComponentValue::Text(a.to_string()))
        .expect("set");
    let ok_scene = scene_file(&temp, "ok.scene", &scene);
    let ok_scene_str = ok_scene.to_str().expect("utf8");

    let ok = run(&strings(&[
        "validate-scene",
        "--project",
        project_str,
        "--scene",
        ok_scene_str,
    ]))
    .expect("validate ok");
    assert_eq!(ok.exit_code, 0);
    assert_eq!(ok.stdout, "validate-scene: ok entities=2 components=2\n");

    let one = run(&strings(&[
        "validate-scene",
        &format!("--project={project_str}"),
        &format!("--scene={ok_scene_str}"),
        "--component=asset",
    ]))
    .expect("validate one component");
    assert_eq!(one.exit_code, 0);
    assert_eq!(one.stdout, "validate-scene: ok entities=2 components=1\n");

    // Repeated --component flags are allowed; duplicates are removed.
    let deduped = run(&strings(&[
        "validate-scene",
        "--project",
        project_str,
        "--scene",
        ok_scene_str,
        "--component",
        "asset",
        "--component",
        "asset",
    ]))
    .expect("validate deduped");
    assert_eq!(
        deduped.stdout,
        "validate-scene: ok entities=2 components=1\n"
    );
    let both = run(&strings(&[
        "validate-scene",
        "--project",
        project_str,
        "--scene",
        ok_scene_str,
        "--component",
        "asset",
        "--component",
        "render.asset",
    ]))
    .expect("validate both");
    assert_eq!(both.stdout, "validate-scene: ok entities=2 components=2\n");

    // Issues: unknown numeric id, invalid text, wrong type.
    let mut issues_scene = Scene::new();
    let e1 = issues_scene.try_spawn().expect("spawn");
    issues_scene
        .set_component(e1, "asset", ComponentValue::Int(999))
        .expect("set");
    let e2 = issues_scene.try_spawn().expect("spawn");
    issues_scene
        .set_component(
            e2,
            "render.asset",
            ComponentValue::Text("not-a-guid".to_string()),
        )
        .expect("set");
    let e3 = issues_scene.try_spawn().expect("spawn");
    issues_scene
        .set_component(e3, "asset", ComponentValue::Bool(true))
        .expect("set");
    issues_scene
        .set_component(e3, "render.asset", ComponentValue::Text(a.to_hex()))
        .expect("set");
    let issues_file = scene_file(&temp, "issues.scene", &issues_scene);
    let issues_str = issues_file.to_str().expect("utf8");

    let outcome = run(&strings(&[
        "validate-scene",
        "--project",
        project_str,
        "--scene",
        issues_str,
    ]))
    .expect("issues are a benign outcome");
    assert_eq!(outcome.exit_code, 1);
    let expected = "\
scene asset issue: entity=1 component=asset problem=unknown numeric asset id 999
scene asset issue: entity=2 component=render.asset problem=invalid asset reference \"not-a-guid\" (expected a GUID or canonical decimal asset id)
scene asset issue: entity=3 component=asset problem=invalid component value type bool (expected an integer asset id or GUID text)
";
    assert_eq!(outcome.stdout, expected);

    // Custom --component selects only that component.
    let custom_ok = run(&strings(&[
        "validate-scene",
        "--project",
        project_str,
        "--scene",
        issues_str,
        "--component",
        "custom.asset",
    ]))
    .expect("custom component absent");
    assert_eq!(custom_ok.exit_code, 0);
    assert_eq!(
        custom_ok.stdout,
        "validate-scene: ok entities=3 components=1\n"
    );

    let mut custom_scene = Scene::new();
    let custom = custom_scene.try_spawn().expect("spawn");
    custom_scene
        .set_component(custom, "custom.asset", ComponentValue::Int(7))
        .expect("set");
    let custom_file = scene_file(&temp, "custom.scene", &custom_scene);
    let custom_outcome = run(&strings(&[
        "validate-scene",
        "--project",
        project_str,
        "--scene",
        custom_file.to_str().expect("utf8"),
        "--component",
        "custom.asset",
    ]))
    .expect("custom component issue");
    assert_eq!(custom_outcome.exit_code, 1);
    assert_eq!(
        custom_outcome.stdout,
        "scene asset issue: entity=1 component=custom.asset problem=unknown numeric asset id 7\n"
    );

    // Failure modes.
    let error = expect_operation(run(&strings(&[
        "validate-scene",
        "--project",
        project_str,
        "--scene",
        temp.join("scenes/missing.scene").to_str().expect("utf8"),
    ])));
    assert!(error.contains("does not exist"), "{error}");

    temp.write_str("scenes/bad.scene", "not a scene\n");
    let error = expect_operation(run(&strings(&[
        "validate-scene",
        "--project",
        project_str,
        "--scene",
        temp.join("scenes/bad.scene").to_str().expect("utf8"),
    ])));
    assert!(error.contains("parse scene"), "{error}");

    let other = common::TempDir::new("cli-validate-nomanifest");
    let other_project = save_project(&other, Vec::new());
    let error = expect_operation(run(&strings(&[
        "validate-scene",
        "--project",
        other_project.to_str().expect("utf8"),
        "--scene",
        ok_scene_str,
    ])));
    assert!(error.contains("load asset library"), "{error}");
}

#[test]
fn validate_scene_uses_numeric_asset_id_index() {
    let temp = common::TempDir::new("cli-validate-numeric");
    let project = save_project(&temp, Vec::new());
    let project_str = project.to_str().expect("utf8");
    let cache_root = temp.join("proj/cache");
    let cache = CookCache::open(&cache_root).expect("open cache");
    let guid = common::guid(0x31);
    let manifest = common::manifest_with(vec![common::numeric_entry(
        &cache,
        guid,
        "10\n",
        &[("output", b"hello")],
    )]);
    manifest.save(&manifest_path(&temp)).expect("save manifest");

    // verify works on the handcrafted manifest as well.
    let verify = run(&strings(&["verify", "--project", project_str])).expect("verify");
    assert_eq!(
        verify.stdout,
        "verify: assets=1 artifacts=2 total_bytes=8\n"
    );

    let mut scene = Scene::new();
    let first = scene.try_spawn().expect("spawn");
    scene
        .set_component(first, "render.asset", ComponentValue::Int(10))
        .expect("set");
    let second = scene.try_spawn().expect("spawn");
    scene
        .set_component(second, "asset", ComponentValue::Int(11))
        .expect("set");
    let file = scene_file(&temp, "numeric.scene", &scene);
    let outcome = run(&strings(&[
        "validate-scene",
        "--project",
        project_str,
        "--scene",
        file.to_str().expect("utf8"),
    ]))
    .expect("numeric validation");
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        outcome.stdout,
        "scene asset issue: entity=2 component=asset problem=unknown numeric asset id 11\n"
    );

    // Rule order: render.asset is checked before asset.
    let mut ordered = Scene::new();
    let entity = ordered.try_spawn().expect("spawn");
    ordered
        .set_component(entity, "asset", ComponentValue::Int(12))
        .expect("set");
    ordered
        .set_component(entity, "render.asset", ComponentValue::Int(11))
        .expect("set");
    let ordered_file = scene_file(&temp, "ordered.scene", &ordered);
    let outcome = run(&strings(&[
        "validate-scene",
        "--project",
        project_str,
        "--scene",
        ordered_file.to_str().expect("utf8"),
    ]))
    .expect("ordered validation");
    assert_eq!(outcome.exit_code, 1);
    assert_eq!(
        outcome.stdout,
        "\
scene asset issue: entity=1 component=render.asset problem=unknown numeric asset id 11
scene asset issue: entity=1 component=asset problem=unknown numeric asset id 12
"
    );
}

#[test]
fn cli_usage_error_exit_codes_and_error_display() {
    let usage = CliError::Usage("bad args".to_string());
    assert_eq!(usage.exit_code(), 2);
    assert_eq!(usage.to_string(), "usage error: bad args");
    let operation = CliError::Operation("failed".to_string());
    assert_eq!(operation.exit_code(), 1);
    assert_eq!(operation.to_string(), "error: failed");
    assert!(std::error::Error::source(&usage).is_none());
    assert!(std::error::Error::source(&operation).is_none());

    let outcome = CliOutcome {
        exit_code: 1,
        stdout: "line\n".to_string(),
    };
    assert_eq!(outcome.clone().exit_code, 1);
    assert_eq!(outcome.stdout, "line\n");
}
