mod common;

use std::fs;
use std::path::PathBuf;

use trit_assets::cli::{run, CliError, CliOutcome};
use trit_assets::{ProjectAsset, ProjectConfig};

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_string()).collect()
}

fn invoke<S: AsRef<str>>(args: &[S]) -> Result<CliOutcome, CliError> {
    let args: Vec<String> = args.iter().map(|arg| arg.as_ref().to_string()).collect();
    run(&args)
}

fn save_project(temp: &common::TempDir, assets: Vec<ProjectAsset>) -> PathBuf {
    let config = ProjectConfig::new("assets", "cache/manifest.txt", "cache", assets)
        .expect("valid project config");
    let path = temp.join("proj/project.trit");
    config.save(&path).expect("save project");
    path
}

fn asset(guid_byte: u8, importer: &str, path: &str) -> ProjectAsset {
    ProjectAsset::new(common::guid(guid_byte), common::importer_id(importer), path)
}

fn usage_message(result: Result<CliOutcome, CliError>) -> String {
    match result {
        Err(error @ CliError::Usage(_)) => {
            assert_eq!(error.exit_code(), 2);
            error.to_string()
        }
        other => panic!("expected usage error, got {other:?}"),
    }
}

fn operation_message(result: Result<CliOutcome, CliError>) -> String {
    match result {
        Err(error @ CliError::Operation(_)) => {
            assert_eq!(error.exit_code(), 1);
            error.to_string()
        }
        other => panic!("expected operation error, got {other:?}"),
    }
}

#[test]
fn watch_once_default_and_polls_output() {
    let temp = common::TempDir::new("watch-cli-basic");
    let a = common::guid(0x01);
    let b = common::guid(0x02);
    let project = save_project(
        &temp,
        vec![
            asset(0x01, "text", "a.txt"),
            asset(0x02, "json", "b.json").with_dependency(a),
        ],
    );
    let project_str = project.to_str().expect("utf-8 path");
    temp.write("proj/assets/a.txt", b"hello");
    temp.write("proj/assets/b.json", br#"{"k":1}"#);
    let manifest_path = temp.join("proj/cache/manifest.txt");

    // `--once`: one poll that cooks both assets.
    let once = invoke(&["watch", "--project", project_str, "--once"]).expect("watch once");
    assert_eq!(once.exit_code, 0);
    let expected_first = format!(
        "watch: poll=1 changed=2 added=2 modified=0 removed=0 affected=2 cooked=2 reused=0 reload_added=2 reload_updated=0 reload_removed=0 manifest_saved=true\n  added {a}\n  added {b}\n  affected {a}\n  affected {b}\n  cooked {a}\n  cooked {b}\n"
    );
    assert_eq!(once.stdout, expected_first);
    assert!(manifest_path.is_file());

    // Default is a single poll too; nothing changed so it reports no changes.
    let default = invoke(&["watch", "--project", project_str]).expect("watch default");
    assert_eq!(default.exit_code, 0);
    assert_eq!(default.stdout, "watch: poll=1 no changes\n");

    // `--polls 2` reports both rounds; `--sleep-ms` sleeps between polls.
    let two = invoke(&strings(&[
        "watch",
        "--project",
        project_str,
        "--polls",
        "2",
        "--sleep-ms",
        "2",
    ]))
    .expect("watch two polls");
    assert_eq!(two.exit_code, 0);
    assert_eq!(
        two.stdout,
        "watch: poll=1 no changes\nwatch: poll=2 no changes\n"
    );

    // Modify a.txt: only a and its dependent b are re-cooked in round 1.
    temp.write("proj/assets/a.txt", b"hello again");
    let changed = invoke(&strings(&[
        "watch",
        "--project",
        project_str,
        "--polls",
        "2",
    ]))
    .expect("watch changed");
    assert_eq!(changed.exit_code, 0);
    let expected_changed = format!(
        "watch: poll=1 changed=1 added=0 modified=1 removed=0 affected=2 cooked=2 reused=0 reload_added=0 reload_updated=2 reload_removed=0 manifest_saved=true\n  modified {a}\n  affected {a}\n  affected {b}\n  cooked {a}\n  cooked {b}\nwatch: poll=2 no changes\n"
    );
    assert_eq!(changed.stdout, expected_changed);
    let manifest = trit_cook::CookManifest::load(&manifest_path).expect("manifest");
    assert_eq!(manifest.len(), 2);

    // `--flag=value` syntax works for watch options too.
    let inline = invoke(&strings(&[
        "watch",
        &format!("--project={project_str}"),
        "--polls=1",
        "--sleep-ms=0",
    ]))
    .expect("watch inline");
    assert_eq!(inline.exit_code, 0);
    assert_eq!(inline.stdout, "watch: poll=1 no changes\n");
}

#[test]
fn watch_option_validation_is_a_usage_error() {
    let temp = common::TempDir::new("watch-cli-usage");
    let project = save_project(&temp, vec![asset(0x01, "text", "a.txt")]);
    let project_str = project.to_str().expect("utf-8 path");

    expect_usage(invoke(&["watch"]));
    expect_usage(invoke(&["watch", "--project"]));
    expect_usage(invoke(&["watch", "--project", project_str, "--polls"]));
    expect_usage(invoke(&["watch", "--project", project_str, "--polls", "0"]));
    expect_usage(invoke(&[
        "watch",
        "--project",
        project_str,
        "--polls",
        "abc",
    ]));
    expect_usage(invoke(&[
        "watch",
        "--project",
        project_str,
        "--polls",
        "-1",
    ]));
    expect_usage(invoke(&[
        "watch",
        "--project",
        project_str,
        "--polls",
        "1000001",
    ]));
    expect_usage(invoke(&[
        "watch",
        "--project",
        project_str,
        "--once",
        "--polls",
        "1",
    ]));
    expect_usage(invoke(&["watch", "--project", project_str, "--once=yes"]));
    expect_usage(invoke(&[
        "watch",
        "--project",
        project_str,
        "--polls",
        "1",
        "--polls",
        "2",
    ]));
    expect_usage(invoke(&[
        "watch",
        "--project",
        project_str,
        "--sleep-ms",
        "abc",
    ]));
    expect_usage(invoke(&[
        "watch",
        "--project",
        project_str,
        "--sleep-ms",
        "3600001",
    ]));
    expect_usage(invoke(&[
        "watch",
        "--project",
        project_str,
        "--sleep-ms",
        "1",
        "--sleep-ms",
        "2",
    ]));
    expect_usage(invoke(&["watch", "--project", project_str, "extra"]));
    expect_usage(invoke(&["watch", "--project", project_str, "--bogus"]));
}

fn expect_usage(result: Result<CliOutcome, CliError>) {
    let message = usage_message(result);
    assert!(message.starts_with("usage error: "), "{message}");
}

#[test]
fn watch_reports_bad_project_missing_source_and_corrupt_manifest_as_operation_errors() {
    let temp = common::TempDir::new("watch-cli-errors");

    // Missing project file.
    let missing = temp.join("missing.trit");
    let message = operation_message(invoke(&[
        "watch",
        "--project",
        missing.to_str().expect("utf8"),
        "--once",
    ]));
    assert!(message.contains("watch: open project"), "{message}");
    assert!(message.contains("project error"), "{message}");

    // Malformed project file.
    temp.write_str("bad/project.trit", "garbage\n");
    let message = operation_message(invoke(&[
        "watch",
        "--project",
        temp.join("bad/project.trit").to_str().expect("utf8"),
        "--once",
    ]));
    assert!(message.contains("watch: open project"), "{message}");

    // Missing source file fails on the first poll and writes no manifest.
    let project = save_project(&temp, vec![asset(0x01, "text", "missing.txt")]);
    let project_str = project.to_str().expect("utf-8 path");
    let message = operation_message(invoke(&["watch", "--project", project_str, "--polls", "2"]));
    assert!(message.contains("watch: poll 1 failed"), "{message}");
    assert!(message.contains("does not exist"), "{message}");
    assert!(!temp.join("proj/cache/manifest.txt").exists());

    // A corrupt manifest file present at startup is reported when opening.
    temp.write("proj/assets/missing.txt", b"now present");
    temp.write_str("proj/cache/manifest.txt", "garbage\n");
    let message = operation_message(invoke(&["watch", "--project", project_str, "--once"]));
    assert!(message.contains("watch: open project"), "{message}");
    assert!(message.contains("invalid cook manifest"), "{message}");

    // A failing importer during watch is also an operation error.
    fs::remove_file(temp.join("proj/cache/manifest.txt")).expect("remove corrupt manifest");
    let json_project = save_project(&temp, vec![asset(0x02, "json", "bad.json")]);
    temp.write_str("proj/assets/bad.json", "{");
    let message = operation_message(invoke(&[
        "watch",
        "--project",
        json_project.to_str().expect("utf8"),
        "--once",
    ]));
    assert!(message.contains("watch: poll 1 failed"), "{message}");
    assert!(message.contains("cook error"), "{message}");
    assert!(!temp.join("proj/cache/manifest.txt").exists());
}
