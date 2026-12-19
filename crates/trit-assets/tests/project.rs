mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use trit_assets::project::{
    ProjectAsset, ProjectConfig, ProjectError, MAX_PROJECT_BYTES, MAX_PROJECT_LINE_BYTES,
    PROJECT_HEADER,
};
use trit_cook::{AssetGuid, CookError};

fn sample_config() -> ProjectConfig {
    let first = ProjectAsset::new(
        common::guid(0x01),
        common::importer_id("json"),
        "data/a.json",
    )
    .with_setting("format", "auto")
    .with_dependency(common::guid(0x02))
    .with_label("level");
    let second = ProjectAsset::new(
        common::guid(0x02),
        common::importer_id("text"),
        "maps/readme.txt",
    );
    ProjectConfig::new("assets", "cache/manifest.txt", "cache", vec![first, second])
        .expect("valid sample config")
}

const SAMPLE_TEXT: &str = "\
trit-cook-project 1
root \"assets\"
manifest \"cache/manifest.txt\"
cache \"cache\"
asset 01010101010101010101010101010101 json \"data/a.json\"
setting 01010101010101010101010101010101 format \"auto\"
dep 01010101010101010101010101010101 02020202020202020202020202020202
label 01010101010101010101010101010101 level
asset 02020202020202020202020202020202 text \"maps/readme.txt\"
end
";

#[test]
fn project_text_roundtrip_is_byte_stable() {
    let config = sample_config();
    let text = config.try_to_text().expect("render");
    assert_eq!(text, SAMPLE_TEXT);
    let parsed = ProjectConfig::from_text(&text).expect("parse");
    assert_eq!(parsed, config);
    assert_eq!(parsed.to_text(), text);
    assert_eq!(parsed.try_to_text().expect("render again"), text);

    // Rendering orders assets by GUID and normalizes dependencies even when
    // constructed unsorted with duplicates.
    let unsorted_first =
        ProjectAsset::new(common::guid(0x02), common::importer_id("text"), "b.txt");
    let second = ProjectAsset::new(common::guid(0x01), common::importer_id("json"), "a.json")
        .with_dependency(common::guid(0x02))
        .with_dependency(common::guid(0x03))
        .with_dependency(common::guid(0x02));
    let config = ProjectConfig::new("r", "m", "c", vec![unsorted_first, second]).expect("valid");
    let text = config.to_text();
    let a_pos = text
        .find("01010101010101010101010101010101 json")
        .expect("asset 01");
    let b_pos = text
        .find("02020202020202020202020202020202 text")
        .expect("asset 02");
    assert!(a_pos < b_pos, "assets sorted by GUID");
    let dep_lines: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("dep "))
        .collect();
    assert_eq!(
        dep_lines,
        vec![
            "dep 01010101010101010101010101010101 02020202020202020202020202020202",
            "dep 01010101010101010101010101010101 03030303030303030303030303030303",
        ]
    );
    let parsed = ProjectConfig::from_text(&text).expect("parse normalized");
    assert_eq!(parsed.to_text(), text);
}

#[test]
fn project_parse_rejects_malformed_and_non_canonical_text() {
    let base = SAMPLE_TEXT.to_string();
    let hex01 = common::guid(0x01).to_hex();
    let hex02 = common::guid(0x02).to_hex();

    let mut cases: Vec<(String, String, &str)> = Vec::new();
    let mut add = |name: &str, text: String, needle: &'static str| {
        cases.push((name.to_string(), text, needle));
    };

    add(
        "wrong header",
        base.replacen(PROJECT_HEADER, "trit-cook-project 2", 1),
        "expected header",
    );
    add("crlf", base.replace('\n', "\r\n"), "carriage return");
    add(
        "missing final newline",
        base.trim_end_matches('\n').to_string(),
        "final newline",
    );
    add(
        "empty line",
        base.replacen("end\n", "\nend\n", 1),
        "empty line",
    );
    add(
        "trailing after end",
        format!("{base}extra\n"),
        "trailing content",
    );
    add(
        "unknown field",
        base.replacen("end\n", "bogus x\nend\n", 1),
        "unknown field",
    );
    add(
        "missing root",
        base.replacen("root \"assets\"\n", "", 1),
        "expected root line",
    );
    add(
        "missing manifest",
        base.replacen("manifest \"cache/manifest.txt\"\n", "", 1),
        "expected manifest line",
    );
    add(
        "missing cache",
        base.replacen("cache \"cache\"\n", "", 1),
        "asset line must follow",
    );
    add(
        "root/manifest order",
        base.replacen(
            "root \"assets\"\nmanifest \"cache/manifest.txt\"\n",
            "manifest \"cache/manifest.txt\"\nroot \"assets\"\n",
            1,
        ),
        "expected root",
    );
    add(
        "duplicate root",
        base.replacen("cache \"cache\"\n", "cache \"cache\"\nroot \"assets\"\n", 1),
        "duplicate root",
    );
    add(
        "missing end",
        base.replacen("end\n", "", 1),
        "missing 'end'",
    );
    add(
        "asset before paths",
        base.replacen("root \"assets\"\n", "", 1).replacen(
            "manifest ",
            "asset 01010101010101010101010101010101 text \"x.txt\"\nmanifest ",
            1,
        ),
        "asset line must follow",
    );
    add(
        "invalid asset path",
        base.replacen("maps/readme.txt", "../escape.txt", 1),
        "'..'",
    );
    add(
        "invalid importer id",
        base.replacen(" text \"maps/readme.txt\"", " Bad \"maps/readme.txt\"", 1),
        "invalid importer id",
    );
    add(
        "non-canonical guid",
        format!(
            "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset ABABABABABABABABABABABABABABABAB text \"a.txt\"\nend\n"
        ),
        "not in canonical",
    );
    add(
        "descending assets",
        format!(
            "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset {hex02} text \"b.txt\"\nasset {hex01} text \"a.txt\"\nend\n"
        ),
        "ascending GUID order",
    );
    add(
        "duplicate asset guid",
        format!(
            "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset {hex01} text \"a.txt\"\nasset {hex01} text \"b.txt\"\nend\n"
        ),
        "duplicate asset GUID",
    );
    add(
        "unsorted settings",
        format!(
            "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset {hex01} text \"a.txt\"\nsetting {hex01} b \"1\"\nsetting {hex01} a \"2\"\nend\n"
        ),
        "ascending key order",
    );
    add(
        "duplicate setting",
        format!(
            "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset {hex01} text \"a.txt\"\nsetting {hex01} a \"1\"\nsetting {hex01} a \"2\"\nend\n"
        ),
        "ascending key order",
    );
    add(
        "unsorted dependencies",
        format!(
            "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset {hex01} text \"a.txt\"\ndep {hex01} {hex02}\ndep {hex01} {hex01}\nend\n"
        ),
        "ascending GUID order",
    );
    add(
        "duplicate dependency",
        format!(
            "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset {hex01} text \"a.txt\"\ndep {hex01} {hex02}\ndep {hex01} {hex02}\nend\n"
        ),
        "ascending GUID order",
    );
    add(
        "unsorted labels",
        format!(
            "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset {hex01} text \"a.txt\"\nlabel {hex01} b\nlabel {hex01} a\nend\n"
        ),
        "ascending order",
    );
    add(
        "duplicate label",
        format!(
            "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset {hex01} text \"a.txt\"\nlabel {hex01} a\nlabel {hex01} a\nend\n"
        ),
        "ascending order",
    );
    add(
        "setting after dep",
        base.replacen(
            &format!("setting {hex01} format \"auto\"\ndep {hex01} {hex02}"),
            &format!("dep {hex01} {hex02}\nsetting {hex01} format \"auto\""),
            1,
        ),
        "setting lines must precede",
    );
    add(
        "dep after label",
        base.replacen(
            &format!("dep {hex01} {hex02}\nlabel {hex01} level"),
            &format!("label {hex01} level\ndep {hex01} {hex02}"),
            1,
        ),
        "dep lines must precede",
    );
    add(
        "setting wrong asset",
        base.replacen(
            &format!("setting {hex01} format"),
            &format!("setting {hex02} format"),
            1,
        ),
        "does not belong",
    );
    add(
        "dep wrong asset",
        base.replacen(
            &format!("dep {hex01} {hex02}"),
            &format!("dep {hex02} {hex02}"),
            1,
        ),
        "does not belong",
    );
    add(
        "label wrong asset",
        base.replacen(
            &format!("label {hex01} level"),
            &format!("label {hex02} level"),
            1,
        ),
        "does not belong",
    );
    add(
        "setting before asset",
        format!(
            "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nsetting {hex01} a \"1\"\nasset {hex01} text \"a.txt\"\nend\n"
        ),
        "setting line must follow an asset line",
    );
    add(
        "extra token after path",
        base.replacen("\"maps/readme.txt\"", "\"maps/readme.txt\" extra", 1),
        "trailing characters",
    );
    add(
        "single quotes",
        base.replacen("root \"assets\"", "root 'assets'", 1),
        "double-quoted",
    );
    add(
        "extra spaces",
        base.replacen("root \"assets\"", "root  \"assets\"", 1),
        "double-quoted",
    );
    add(
        "non-canonical escape",
        base.replacen("\"maps/readme.txt\"", "\"maps/readme\\u{2e}txt\"", 1),
        "not in canonical form",
    );
    add(
        "invalid escape",
        base.replacen("\"assets\"", "\"ass\\qets\"", 1),
        "illegal escape",
    );

    for (name, text, needle) in cases {
        let error =
            ProjectConfig::from_text(&text).expect_err(&format!("case {name:?} must be rejected"));
        match &error {
            ProjectError::Parse { message, .. } => {
                assert!(
                    message.contains(needle),
                    "case {name:?}: expected {needle:?} in {message:?}"
                );
            }
            other => panic!("case {name:?}: expected Parse error, got {other:?}"),
        }
    }
}

#[test]
fn project_validation_checks_paths_and_assets() {
    let base = sample_config();

    let mut bad = base.clone();
    bad.root = PathBuf::new();
    assert!(matches!(bad.validate(), Err(ProjectError::Validation(_))));

    let mut bad = base.clone();
    bad.manifest = PathBuf::from("bad\nmanifest");
    let error = bad.validate().expect_err("control char in manifest path");
    assert!(
        matches!(&error, ProjectError::Validation(message) if message.contains("control character"))
    );

    let mut bad = base.clone();
    bad.cache = PathBuf::from("bad\tcache");
    assert!(matches!(bad.validate(), Err(ProjectError::Validation(_))));

    let mut bad = sample_config();
    bad.assets[0].path = "../escape.txt".to_string();
    assert!(matches!(
        bad.validate(),
        Err(ProjectError::Cook(CookError::InvalidPath { .. }))
    ));

    let mut bad = sample_config();
    bad.assets[0].path = "maps/readme.txt".to_string();
    assert!(matches!(
        bad.validate(),
        Err(ProjectError::Cook(CookError::DuplicatePath { .. }))
    ));

    let mut bad = sample_config();
    bad.assets[1].guid = bad.assets[0].guid;
    assert!(matches!(
        bad.validate(),
        Err(ProjectError::Cook(CookError::DuplicateGuid { .. }))
    ));

    let mut bad = sample_config();
    bad.assets[0]
        .settings
        .insert("Bad Key".to_string(), "1".to_string());
    assert!(matches!(
        bad.validate(),
        Err(ProjectError::Cook(CookError::InvalidSettingKey { .. }))
    ));

    let mut bad = sample_config();
    bad.assets[0]
        .settings
        .insert("format".to_string(), "line\nbreak".to_string());
    assert!(matches!(
        bad.validate(),
        Err(ProjectError::Cook(CookError::InvalidSettingValue { .. }))
    ));

    let mut bad = sample_config();
    bad.assets[0]
        .settings
        .insert("format".to_string(), "x".repeat(1025));
    assert!(matches!(
        bad.validate(),
        Err(ProjectError::Cook(CookError::InvalidSettingValue { .. }))
    ));

    let mut bad = sample_config();
    bad.assets[0].labels.insert("Bad Label".to_string());
    assert!(matches!(
        bad.validate(),
        Err(ProjectError::Cook(CookError::InvalidSourceLabel { .. }))
    ));

    let mut bad = sample_config();
    for index in 0..65u8 {
        bad.assets[0].labels.insert(format!("label{index}"));
    }
    assert!(matches!(
        bad.validate(),
        Err(ProjectError::Cook(CookError::TooManySourceLabels { .. }))
    ));

    let mut bad = sample_config();
    for index in 0..65u8 {
        bad.assets[0]
            .settings
            .insert(format!("key{index}"), "value".to_string());
    }
    assert!(matches!(
        bad.validate(),
        Err(ProjectError::Cook(CookError::TooManySettings { .. }))
    ));

    let mut bad = sample_config();
    bad.assets[0].dependencies = (0..=1024u32)
        .map(|index| {
            let mut bytes = [0u8; 16];
            bytes[..4].copy_from_slice(&index.to_be_bytes());
            AssetGuid::from_bytes(bytes)
        })
        .collect();
    assert!(matches!(
        bad.validate(),
        Err(ProjectError::Cook(CookError::TooManyDependencies { .. }))
    ));

    // An empty project is valid.
    let empty = ProjectConfig::new("assets", "m", "c", Vec::new()).expect("empty project");
    assert!(empty.validate().is_ok());
}

#[test]
fn project_to_database_normalizes_and_allows_unknown_dependencies() {
    let first = ProjectAsset::new(common::guid(0x01), common::importer_id("json"), "a.json")
        .with_dependency(common::guid(0x03))
        .with_dependency(common::guid(0x02))
        .with_dependency(common::guid(0x02));
    let second = ProjectAsset::new(common::guid(0x02), common::importer_id("text"), "b.txt");
    let config = ProjectConfig::new("assets", "manifest.txt", "cache", vec![first, second])
        .expect("valid config");
    // Unknown dependency is accepted at database level.
    assert!(config.validate().is_ok());
    let db = config.to_database().expect("database");
    assert_eq!(db.len(), 2);
    let record = db.get(common::guid(0x01)).expect("first record");
    assert_eq!(
        record.dependencies,
        vec![common::guid(0x02), common::guid(0x03)]
    );
    assert!(matches!(
        db.topological_order(),
        Err(CookError::UnknownDependency {
            asset,
            dependency
        }) if asset == common::guid(0x01) && dependency == common::guid(0x03)
    ));
    let guids: Vec<AssetGuid> = db.iter().map(|record| record.guid).collect();
    assert_eq!(guids, vec![common::guid(0x01), common::guid(0x02)]);
}

#[test]
fn project_save_load_roundtrip_and_atomic_protection() {
    let temp = common::TempDir::new("project-save");
    let config = sample_config();
    let path = temp.join("proj/sub/project.trit");
    config.save(&path).expect("save creates parent dirs");
    let text = std::fs::read_to_string(&path).expect("read saved project");
    assert_eq!(text, SAMPLE_TEXT);
    let loaded = ProjectConfig::load(&path).expect("load");
    assert_eq!(loaded, config);

    // Saving an invalid configuration fails and leaves the old file untouched.
    let old = std::fs::read(&path).expect("read old");
    let mut invalid = config.clone();
    invalid.root = PathBuf::new();
    assert!(invalid.save(&path).is_err());
    assert_eq!(std::fs::read(&path).expect("read after failed save"), old);

    // Missing, directory and non-UTF-8 files.
    let missing = ProjectConfig::load(&temp.join("missing.trit")).expect_err("missing");
    assert!(matches!(missing, ProjectError::Io { .. }));
    std::fs::create_dir_all(temp.join("adir")).expect("create dir");
    let directory = ProjectConfig::load(&temp.join("adir")).expect_err("directory");
    assert!(matches!(directory, ProjectError::Io { .. }));
    temp.write("bad-utf8.trit", b"\xFF\xFE");
    let utf8 = ProjectConfig::load(&temp.join("bad-utf8.trit")).expect_err("non-utf8");
    assert!(matches!(utf8, ProjectError::Parse { line: 0, .. }));

    // Oversized project files are rejected before parsing.
    let huge = vec![b' '; MAX_PROJECT_BYTES + 1];
    temp.write("huge.trit", &huge);
    let too_large = ProjectConfig::load(&temp.join("huge.trit")).expect_err("huge");
    assert_eq!(
        too_large,
        ProjectError::TooLarge {
            limit: MAX_PROJECT_BYTES
        }
    );
    let too_large_text = " ".repeat(MAX_PROJECT_BYTES + 1);
    assert_eq!(
        ProjectConfig::from_text(&too_large_text).expect_err("huge text"),
        ProjectError::TooLarge {
            limit: MAX_PROJECT_BYTES
        }
    );
}

#[test]
fn project_resolves_relative_paths_against_project_directory() {
    let temp = common::TempDir::new("project-paths");
    let base = temp.path();
    let config = sample_config();
    let resolved = config.resolve_paths(base);
    assert_eq!(resolved.root, base.join("assets"));
    assert_eq!(resolved.manifest, base.join("cache/manifest.txt"));
    assert_eq!(resolved.cache, base.join("cache"));

    let project_file = base.join("proj/sub/project.trit");
    let resolved = config.resolve_paths_for_file(&project_file);
    assert_eq!(resolved.root, base.join("proj/sub/assets"));
    assert_eq!(resolved.manifest, base.join("proj/sub/cache/manifest.txt"));
    assert_eq!(resolved.cache, base.join("proj/sub/cache"));

    let top_level = base.join("project.trit");
    let resolved = config.resolve_paths_for_file(&top_level);
    assert_eq!(resolved.root, base.join("assets"));

    // Absolute configuration paths are kept as-is.
    let abs_root = base.join("abs-assets");
    let abs_manifest = base.join("abs-cache/manifest.txt");
    let abs_cache = base.join("abs-cache");
    let config = ProjectConfig::new(
        abs_root.clone(),
        abs_manifest.clone(),
        abs_cache.clone(),
        Vec::new(),
    )
    .expect("valid absolute config");
    let resolved = config.resolve_paths_for_file(&project_file);
    assert_eq!(resolved.root, abs_root);
    assert_eq!(resolved.manifest, abs_manifest);
    assert_eq!(resolved.cache, abs_cache);

    // Mixed: relative root, absolute manifest.
    let config = ProjectConfig::new("assets", abs_manifest.clone(), "cache", Vec::new())
        .expect("valid mixed config");
    let resolved = config.resolve_paths_for_file(&project_file);
    assert_eq!(resolved.root, base.join("proj/sub/assets"));
    assert_eq!(resolved.manifest, abs_manifest);
    assert_eq!(resolved.cache, base.join("proj/sub/cache"));
}

#[test]
fn project_text_escapes_quotes_backslashes_and_spaces() {
    let root = PathBuf::from("D:\\my assets\\\"quoted\"");
    let manifest = PathBuf::from("cache dir/my \"manifest\".txt");
    let cache = PathBuf::from("c\\ache");
    let asset = ProjectAsset::new(
        common::guid(0x07),
        common::importer_id("text"),
        "dir with space/file name.txt",
    )
    .with_setting("note", "value with spaces \"and quotes\" \\ slash");
    let config = ProjectConfig::new(root.clone(), manifest.clone(), cache.clone(), vec![asset])
        .expect("valid config");
    let text = config.try_to_text().expect("render");
    assert!(text.contains("root \"D:\\\\my assets\\\\\\\"quoted\\\"\"\n"));
    assert!(text.contains("dir with space/file name.txt"));
    assert!(text.contains("\\\"and quotes\\\" \\\\ slash"));
    let parsed = ProjectConfig::from_text(&text).expect("parse");
    assert_eq!(parsed.root, root);
    assert_eq!(parsed.manifest, manifest);
    assert_eq!(parsed.cache, cache);
    assert_eq!(parsed.assets[0].path, "dir with space/file name.txt");
    assert_eq!(
        parsed.assets[0].settings.get("note").map(String::as_str),
        Some("value with spaces \"and quotes\" \\ slash")
    );
    assert_eq!(parsed.to_text(), text);
}

#[test]
fn project_limits_lines_and_builders() {
    // Overlong rendered line is rejected on save/render.
    let mut bad = sample_config();
    bad.root = PathBuf::from("r".repeat(MAX_PROJECT_LINE_BYTES + 10));
    let error = bad.try_to_text().expect_err("overlong rendered line");
    assert!(matches!(error, ProjectError::Validation(_)));

    // Overlong line in text is rejected by the parser.
    let line = format!("root \"{}\"", "a".repeat(MAX_PROJECT_LINE_BYTES));
    let text = format!("{PROJECT_HEADER}\n{line}\nmanifest \"m\"\ncache \"c\"\nend\n");
    let error = ProjectConfig::from_text(&text).expect_err("overlong input line");
    assert!(matches!(
        &error,
        ProjectError::Parse { message, .. } if message.contains("line exceeds")
    ));

    // Invalid setting keys/labels in text are caught by validation.
    let hex = common::guid(0x01).to_hex();
    let bad_key = format!(
        "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset {hex} text \"a.txt\"\nsetting {hex} Bad!Key \"1\"\nend\n"
    );
    assert!(matches!(
        ProjectConfig::from_text(&bad_key),
        Err(ProjectError::Cook(CookError::InvalidSettingKey { .. }))
    ));
    let bad_label = format!(
        "{PROJECT_HEADER}\nroot \"r\"\nmanifest \"m\"\ncache \"c\"\nasset {hex} text \"a.txt\"\nlabel {hex} Bad!Label\nend\n"
    );
    assert!(matches!(
        ProjectConfig::from_text(&bad_label),
        Err(ProjectError::Cook(CookError::InvalidSourceLabel { .. }))
    ));

    // Builder helpers populate settings, dependencies and labels.
    let asset = ProjectAsset::new(common::guid(0x05), common::importer_id("text"), "x.txt")
        .with_setting("k", "v")
        .with_dependency(common::guid(0x06))
        .with_label("tag");
    assert_eq!(asset.settings.len(), 1);
    assert_eq!(asset.dependencies, vec![common::guid(0x06)]);
    assert!(asset.labels.contains("tag"));
    let mut settings = BTreeMap::new();
    settings.insert("k".to_string(), "v".to_string());
    let mut labels = BTreeSet::new();
    labels.insert("tag".to_string());
    assert_eq!(asset.settings, settings);
    assert_eq!(asset.labels, labels);
}

#[test]
fn project_error_display_and_source() {
    let cook: ProjectError = CookError::InvalidGuid {
        input: "x".to_string(),
    }
    .into();
    assert!(cook.to_string().contains("invalid project asset"));
    assert!(std::error::Error::source(&cook).is_some());
    assert_eq!(
        cook,
        ProjectError::Cook(CookError::InvalidGuid { input: "x".into() })
    );

    let parse = ProjectError::Parse {
        line: 3,
        message: "bad".to_string(),
    };
    assert_eq!(parse.to_string(), "invalid project at line 3: bad");
    assert!(std::error::Error::source(&parse).is_none());
    let whole = ProjectError::Parse {
        line: 0,
        message: "bad".to_string(),
    };
    assert_eq!(whole.to_string(), "invalid project: bad");
    let validation = ProjectError::Validation("nope".to_string());
    assert!(validation.to_string().contains("nope"));
    let io = ProjectError::Io {
        action: "read",
        path: Path::new("x").to_path_buf(),
        message: "denied".to_string(),
    };
    assert!(io.to_string().contains("denied"));
    assert!(std::error::Error::source(&io).is_none());
}
