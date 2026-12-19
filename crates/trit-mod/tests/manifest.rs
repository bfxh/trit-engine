//! Manifest parsing, IDs, SemVer constraints, API ranges and stable load order.

use std::collections::BTreeSet;

use trit_mod::{
    parse_manifest, stable_load_order, ApiReq, ApiVersion, Authority, Determinism, DiagCode, Entry,
    Kind, LoadPhase, Manifest, ManifestErrorCode, ModId, Side, Version, VersionReq,
};

const BASE: &str = r#"
id = "example:door"
version = "1.2.3"
kind = "script"
api = "trit-1.0"
side = "both"
authority = "server"
determinism = "D1"
load_phase = "world"
entry = "scripts/door.trit"
"#;

fn with_entry(entry: &str) -> String {
    BASE.replace("entry = \"scripts/door.trit\"", &format!("entry = {entry}"))
}

fn manifest_text(
    kind: &str,
    side: &str,
    authority: &str,
    determinism: &str,
    phase: &str,
    entry: &str,
) -> String {
    format!(
        "id = \"example:thing\"\nversion = \"1.0.0\"\nkind = \"{kind}\"\napi = \"trit-1.0\"\nside = \"{side}\"\nauthority = \"{authority}\"\ndeterminism = \"{determinism}\"\nload_phase = \"{phase}\"\nentry = {entry}\n"
    )
}

fn code(text: &str) -> ManifestErrorCode {
    parse_manifest(text).unwrap_err().code
}

#[test]
fn parses_minimal_manifest_with_scalar_entry() {
    let manifest = parse_manifest(BASE).unwrap();
    assert_eq!(manifest.id.as_str(), "example:door");
    assert_eq!(manifest.version, Version::new(1, 2, 3));
    assert_eq!(manifest.kind, Kind::Script);
    assert_eq!(manifest.api, ApiReq::parse("trit-1.0").unwrap());
    assert_eq!(manifest.side, Side::Both);
    assert_eq!(manifest.authority, Authority::Server);
    assert_eq!(manifest.determinism, Determinism::D1);
    assert_eq!(manifest.load_phase, LoadPhase::World);
    assert_eq!(
        manifest.entry,
        Entry {
            script: Some("scripts/door.trit".to_owned()),
            data: None,
        }
    );
    assert!(manifest.dependencies.is_empty());
    assert!(manifest.optional.is_empty());
    assert!(manifest.conflicts.is_empty());
    assert!(manifest.capabilities.is_empty());
}

#[test]
fn parses_inline_entry_and_all_sections() {
    let text = r#"
# leading comment
id = "example:door" # trailing comment
version = "1.2.3"
kind = "script"
api = "trit-1.0"
side = "both"
authority = "server"
determinism = "D1"
load_phase = "runtime"
entry = { script = "scripts/door.trit", data = "data/" }

[dependencies]
"lib:core" = ">=1.0,<2.0"
"lib:math" = "^1.0"

[optional]
"extra:ui" = "^0.3"

[conflicts]
"old:planets" = "*"

[capabilities]
read = ["world.celestial", "assets.read"]
write = ["world.celestial.define"]
"#;
    let manifest = parse_manifest(text).unwrap();
    assert_eq!(
        manifest.entry,
        Entry {
            script: Some("scripts/door.trit".to_owned()),
            data: Some("data/".to_owned()),
        }
    );
    assert_eq!(manifest.dependencies.len(), 2);
    let core = ModId::parse("lib:core").unwrap();
    let math = ModId::parse("lib:math").unwrap();
    assert!(manifest.dependencies[&core].matches(Version::new(1, 5, 0)));
    assert!(!manifest.dependencies[&core].matches(Version::new(2, 0, 0)));
    assert!(manifest.dependencies[&math].matches(Version::new(1, 9, 9)));
    assert!(!manifest.dependencies[&math].matches(Version::new(2, 0, 0)));
    assert_eq!(
        manifest.dependencies[&core],
        VersionReq::parse(">=1.0,<2.0").unwrap()
    );
    assert_eq!(manifest.dependencies[&core].to_string(), ">=1.0, <2.0");
    assert_eq!(
        manifest
            .optional
            .keys()
            .map(ModId::as_str)
            .collect::<Vec<_>>(),
        vec!["extra:ui"]
    );
    assert_eq!(
        manifest.optional[&ModId::parse("extra:ui").unwrap()],
        VersionReq::parse("^0.3").unwrap()
    );
    assert_eq!(
        manifest.conflicts[&ModId::parse("old:planets").unwrap()],
        VersionReq::any()
    );
    assert_eq!(
        manifest.capabilities.read,
        BTreeSet::from(["world.celestial".to_owned(), "assets.read".to_owned()])
    );
    assert_eq!(
        manifest.capabilities.write,
        BTreeSet::from(["world.celestial.define".to_owned()])
    );
}

#[test]
fn parses_capability_allocation_table_and_section() {
    let inline = r#"
id = "example:door"
version = "1.0.0"
kind = "script"
api = "trit-1.0"
side = "both"
authority = "server"
determinism = "D1"
load_phase = "runtime"
entry = "scripts/door.trit"

[capabilities]
read = { "world.zone" = true, "world.entity" = true }

[capabilities.write]
"world.entity.command" = true
"signals.emit" = true
"#;
    let manifest = parse_manifest(inline).unwrap();
    assert_eq!(
        manifest.capabilities.read,
        BTreeSet::from(["world.zone".to_owned(), "world.entity".to_owned()])
    );
    assert_eq!(
        manifest.capabilities.write,
        BTreeSet::from(["world.entity.command".to_owned(), "signals.emit".to_owned()])
    );

    let array_plus_section = r#"
id = "example:door"
version = "1.0.0"
kind = "script"
api = "trit-1.0"
side = "both"
authority = "server"
determinism = "D1"
load_phase = "runtime"
entry = "scripts/door.trit"

[capabilities]
read = [
    "world.zone", # comments and newlines inside arrays are fine
    "world.entity",
]
write = ["world.entity.command"]
"#;
    let manifest = parse_manifest(array_plus_section).unwrap();
    assert_eq!(manifest.capabilities.read.len(), 2);
    assert_eq!(manifest.capabilities.write.len(), 1);
}

#[test]
fn rejects_unknown_keys_everywhere() {
    assert_eq!(
        code(&format!("{BASE}\nextra = \"x\"\n")),
        ManifestErrorCode::UnknownKey
    );
    assert_eq!(
        code(&format!("{BASE}\n[hashes]\ndata = \"x\"\n")),
        ManifestErrorCode::UnknownKey
    );
    assert_eq!(
        code(&with_entry(
            "{ script = \"scripts/door.trit\", hash = \"x\" }"
        )),
        ManifestErrorCode::UnknownKey
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[capabilities]\ncall = [\"math.deterministic\"]\n"
        )),
        ManifestErrorCode::UnknownKey
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[capabilities]\nread = [\"world.zone\"]\nfoo = 1\n"
        )),
        ManifestErrorCode::Syntax
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[capabilities]\nread = {{}}\nread = [\"world.zone\"]\n"
        )),
        ManifestErrorCode::Duplicate
    );
}

#[test]
fn rejects_unsupported_toml_and_syntax_errors() {
    // literal strings, numbers, array-of-tables, dotted keys, multi-line strings
    assert_eq!(
        code(&BASE.replace("id = \"example:door\"", "id = 'example:door'")),
        ManifestErrorCode::Syntax
    );
    assert_eq!(
        code(&BASE.replace("entry = \"scripts/door.trit\"", "entry = 5")),
        ManifestErrorCode::Syntax
    );
    assert_eq!(
        code(&format!("{BASE}\n[[dependencies]]\nid = \"a:b\"\n")),
        ManifestErrorCode::Syntax
    );
    assert_eq!(
        code(&format!("{BASE}\ndependencies.a = \"1.0.0\"\n")),
        ManifestErrorCode::Syntax
    );
    assert_eq!(
        code(&format!("{BASE}\n[mod]\nid = \"a:b\"\n")),
        ManifestErrorCode::UnknownKey
    );
    assert_eq!(
        code(&BASE.replace("id = \"example:door\"", "id = \"\"\"example:door\"\"\"")),
        ManifestErrorCode::Syntax
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[capabilities]\nread = [\"a.b\" \"c.d\"]\n"
        )),
        ManifestErrorCode::Syntax
    );
    assert_eq!(
        code(&BASE.replace("id = \"example:door\"", "id = \"example:door")),
        ManifestErrorCode::Syntax
    );
}

#[test]
fn rejects_missing_fields_and_bad_values() {
    for field in [
        "id = \"example:door\"\n",
        "version = \"1.2.3\"\n",
        "kind = \"script\"\n",
        "api = \"trit-1.0\"\n",
        "side = \"both\"\n",
        "authority = \"server\"\n",
        "determinism = \"D1\"\n",
        "load_phase = \"world\"\n",
        "entry = \"scripts/door.trit\"\n",
    ] {
        let text = BASE.replacen(field, "", 1);
        assert_eq!(
            code(&text),
            ManifestErrorCode::MissingField,
            "removing {field:?}"
        );
    }
    assert_eq!(
        code(&BASE.replace("kind = \"script\"", "kind = \"plugin\"")),
        ManifestErrorCode::InvalidValue
    );
    assert_eq!(
        code(&BASE.replace("side = \"both\"", "side = \"serverish\"")),
        ManifestErrorCode::InvalidValue
    );
    assert_eq!(
        code(&BASE.replace("authority = \"server\"", "authority = \"god\"")),
        ManifestErrorCode::InvalidValue
    );
    assert_eq!(
        code(&BASE.replace("determinism = \"D1\"", "determinism = \"D3\"")),
        ManifestErrorCode::InvalidValue
    );
    assert_eq!(
        code(&BASE.replace("load_phase = \"world\"", "load_phase = \"init\"")),
        ManifestErrorCode::InvalidValue
    );
    // Bad values for entry shapes and capability names.
    assert_eq!(code(&with_entry("{ }")), ManifestErrorCode::InvalidEntry);
    assert_eq!(code(&with_entry("true")), ManifestErrorCode::InvalidEntry);
    assert_eq!(code(&with_entry("[1, 2]")), ManifestErrorCode::Syntax);
    assert_eq!(
        code(&with_entry("{ script = true }")),
        ManifestErrorCode::InvalidValue
    );
    assert_eq!(
        code(&with_entry(
            "{ script = \"scripts/door.trit\", data = true }"
        )),
        ManifestErrorCode::InvalidValue
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[capabilities]\nread = [\"World.Zone\"]\n"
        )),
        ManifestErrorCode::InvalidValue
    );
    assert_eq!(
        code(&format!("{BASE}\n[capabilities]\nread = \"world.zone\"\n")),
        ManifestErrorCode::InvalidValue
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[capabilities]\nread = {{ \"world.zone\" = false }}\n"
        )),
        ManifestErrorCode::InvalidValue
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[capabilities.read]\n\"world.zone\" = 1\n"
        )),
        ManifestErrorCode::Syntax
    );
    assert_eq!(
        code(&format!("{BASE}\n[capabilities]\nread = [true]\n")),
        ManifestErrorCode::InvalidValue
    );
    assert_eq!(
        code(&format!("{BASE}\n[capabilities]\nread = [1]\n")),
        ManifestErrorCode::Syntax
    );
}

#[test]
fn rejects_duplicates() {
    let dup_root = format!("{BASE}\nversion = \"2.0.0\"\n");
    assert_eq!(code(&dup_root), ManifestErrorCode::Duplicate);
    assert_eq!(
        code(&BASE.replace(
            "entry = \"scripts/door.trit\"",
            "entry = { script = \"a.trit\", script = \"b.trit\" }"
        )),
        ManifestErrorCode::Duplicate
    );
    assert_eq!(
        code(&with_entry(
            "{ script = \"a.trit\", data = \"d/\", data = \"e/\" }"
        )),
        ManifestErrorCode::Duplicate
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[dependencies]\n\"a:b\" = \"1.0.0\"\n[dependencies]\n\"c:d\" = \"1.0.0\"\n"
        )),
        ManifestErrorCode::Duplicate
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[dependencies]\n\"a:b\" = \"1.0.0\"\n\"a:b\" = \"1.0.0\"\n"
        )),
        ManifestErrorCode::Duplicate
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[capabilities]\nread = [\"world.zone\", \"world.zone\"]\n"
        )),
        ManifestErrorCode::Duplicate
    );
    assert_eq!(
        code(&format!("{BASE}\n[capabilities]\nread = [\"world.zone\"]\n[capabilities.read]\n\"world.entity\" = true\n")),
        ManifestErrorCode::Duplicate
    );
    // The same id in two dependency tables is ambiguous.
    assert_eq!(
        code(&format!(
            "{BASE}\n[dependencies]\n\"a:b\" = \"1.0.0\"\n[optional]\n\"a:b\" = \"1.0.0\"\n"
        )),
        ManifestErrorCode::Duplicate
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[conflicts]\n\"a:b\" = \"*\"\n[dependencies]\n\"a:b\" = \"1.0.0\"\n"
        )),
        ManifestErrorCode::Duplicate
    );
    assert_eq!(
        code(&format!(
            "{BASE}\n[optional]\n\"example:door\" = \"1.0.0\"\n"
        )),
        ManifestErrorCode::BadSemantics
    );
}

#[test]
fn validates_ids() {
    for raw in [
        "a:b",
        "sc:planet/earth",
        "example:ship/frigate",
        "a-b:c_d/e-1",
        "x0:y0/z_9",
    ] {
        assert_eq!(ModId::parse(raw).unwrap().as_str(), raw);
    }
    let long = format!("ns:{}", "a".repeat(126));
    assert!(ModId::parse(&long).is_err());
    for raw in [
        "",
        "nocolon",
        "A:b",
        "a:B",
        "a:",
        ":b",
        "a:b/",
        "a:/b",
        "a:b//c",
        "a:b/../c",
        "a:..",
        "a.b:c",
        "a:b.c",
        "a: b",
        "a:b c",
        "a:b:c",
        "a/b:c",
        "a:b/c-d_e/",
        "ns:path/",
        "ns:path?",
    ] {
        assert_eq!(
            ModId::parse(raw).unwrap_err().code,
            ManifestErrorCode::InvalidId,
            "{raw:?}"
        );
    }
}

#[test]
fn validates_entry_paths_lexically() {
    for good in ["scripts/main.trit", "data/", "a/b/c.t", "file-name_1.trit"] {
        let entry = format!("\"{good}\"");
        assert!(parse_manifest(&with_entry(&entry)).is_ok(), "{good}");
    }
    for bad in [
        "\"\"",
        "\"/abs/main.trit\"",
        "\"../outside.trit\"",
        "\"a/../b.trit\"",
        "\"a/./b.trit\"",
        "\"./a.trit\"",
        "\"a//b.trit\"",
        "\"a\\\\b.trit\"",
        "\"C:/x.trit\"",
        "\"a:b.trit\"",
        "\".\"",
        "\"..\"",
        "\"/\"",
    ] {
        assert_eq!(
            code(&with_entry(bad)),
            ManifestErrorCode::InvalidPath,
            "{bad}"
        );
        assert_eq!(
            code(&with_entry(&format!("{{ script = {bad} }}"))),
            ManifestErrorCode::InvalidPath,
            "inline {bad}"
        );
    }
}

#[test]
fn semver_parsing_and_ordering() {
    let v = Version::parse("1.2.3").unwrap();
    assert_eq!(v, Version::new(1, 2, 3));
    assert_eq!(v.to_string(), "1.2.3");
    assert!(Version::parse("1.2.3").unwrap() < Version::parse("1.10.0").unwrap());
    assert!(Version::parse("1.2.3").unwrap() < Version::parse("1.2.4").unwrap());
    assert!(Version::parse("0.9.9").unwrap() < Version::parse("1.0.0").unwrap());
    for bad in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "01.2.3",
        "1.02.3",
        "1.2.3-rc.1",
        "1.2.3+build",
        "v1.2.3",
        " 1.2.3",
        "1.2.x",
        "1.2.3 ",
    ] {
        assert_eq!(
            Version::parse(bad).unwrap_err().code,
            ManifestErrorCode::InvalidVersion,
            "{bad:?}"
        );
    }
}

#[test]
fn version_constraints_follow_documented_semantics() {
    let cases: &[(&str, &[(&str, bool)])] = &[
        (
            "*",
            &[
                ("0.0.0", true),
                ("0.0.1", true),
                ("1.2.3", true),
                ("99.0.0", true),
            ],
        ),
        (
            "1.2.3",
            &[
                ("1.2.3", true),
                ("1.2.4", false),
                ("1.2.2", false),
                ("2.0.0", false),
            ],
        ),
        (
            "=1.2.3",
            &[("1.2.3", true), ("1.2.4", false), ("1.1.9", false)],
        ),
        (
            "^1.0",
            &[
                ("1.0.0", true),
                ("1.0.9", true),
                ("1.9.9", true),
                ("2.0.0", false),
                ("0.9.9", false),
            ],
        ),
        (
            "^1.2.3",
            &[
                ("1.2.3", true),
                ("1.9.0", true),
                ("1.2.2", false),
                ("2.0.0", false),
            ],
        ),
        (
            "^0.2",
            &[
                ("0.2.0", true),
                ("0.2.9", true),
                ("0.3.0", false),
                ("0.1.9", false),
            ],
        ),
        (
            "^0.2.3",
            &[
                ("0.2.3", true),
                ("0.2.9", true),
                ("0.3.0", false),
                ("0.2.2", false),
            ],
        ),
        (
            "^0.0.3",
            &[("0.0.3", true), ("0.0.4", false), ("0.0.2", false)],
        ),
        (
            "^0.0",
            &[("0.0.0", true), ("0.0.9", true), ("0.1.0", false)],
        ),
        ("^0", &[("0.0.0", true), ("0.9.9", true), ("1.0.0", false)]),
        (
            "~1.2.3",
            &[
                ("1.2.3", true),
                ("1.2.9", true),
                ("1.3.0", false),
                ("1.2.2", false),
            ],
        ),
        (
            "~1.2",
            &[
                ("1.2.0", true),
                ("1.2.9", true),
                ("1.3.0", false),
                ("1.1.9", false),
            ],
        ),
        ("~1", &[("1.0.0", true), ("1.9.9", true), ("2.0.0", false)]),
        (
            ">=1.0,<2.0",
            &[
                ("1.0.0", true),
                ("1.9.9", true),
                ("2.0.0", false),
                ("0.9.9", false),
            ],
        ),
        (
            ">=1.2.3, <1.2.5",
            &[
                ("1.2.2", false),
                ("1.2.3", true),
                ("1.2.4", true),
                ("1.2.5", false),
            ],
        ),
        (">1.0", &[("1.0.0", false), ("1.0.1", true)]),
        (
            "<=1.2,>=1.1",
            &[
                ("1.0.9", false),
                ("1.1.0", true),
                ("1.2.0", true),
                ("1.2.1", false),
            ],
        ),
    ];
    for (req_text, versions) in cases {
        let req = VersionReq::parse(req_text).unwrap_or_else(|err| panic!("{req_text}: {err}"));
        for (version, expected) in *versions {
            let parsed = Version::parse(version).unwrap();
            assert_eq!(req.matches(parsed), *expected, "{req_text} vs {version}");
        }
    }
    assert_eq!(VersionReq::parse("*").unwrap().to_string(), "*");
    assert_eq!(VersionReq::parse("^1.0").unwrap().to_string(), "^1.0");
    assert_eq!(
        VersionReq::parse(">=1.0,<2.0").unwrap(),
        VersionReq::parse(">=1.0, <2.0").unwrap()
    );
    for bad in [
        "",
        "  ",
        "^",
        "~",
        "1.x",
        "1.*",
        ">=1.0,",
        ",>=1.0",
        "*, >=1.0",
        ">=1.0,*",
        "=1.2",
        "1.2",
        "==1.2.3",
        "~>1.0",
        "1.2.3.4",
        "01.2.3",
        "1.2.3 || 2.0.0",
        ">= 1.0 1.2",
    ] {
        assert_eq!(
            VersionReq::parse(bad).unwrap_err().code,
            ManifestErrorCode::InvalidConstraint,
            "{bad:?}"
        );
    }
}

#[test]
fn api_range_is_explicit() {
    let host = |major, minor, patch| ApiVersion::new(major, minor, patch);
    assert_eq!(host(1, 0, 0).to_string(), "trit-1.0.0");

    let req = ApiReq::parse("trit-1.0").unwrap();
    assert_eq!(req.to_string(), "trit-1.0");
    assert_eq!((req.major, req.minor, req.patch), (1, 0, None));
    assert!(req.matches(host(1, 0, 0)));
    assert!(req.matches(host(1, 0, 7)));
    assert!(req.matches(host(1, 1, 0)));
    assert!(req.matches(host(1, 9, 9)));
    assert!(!req.matches(host(2, 0, 0)));
    assert!(!req.matches(host(0, 9, 0)));

    let req = ApiReq::parse("trit-1.2.3").unwrap();
    assert_eq!(req.to_string(), "trit-1.2.3");
    assert!(req.matches(host(1, 2, 3)));
    assert!(req.matches(host(1, 2, 9)));
    assert!(req.matches(host(1, 3, 0)));
    assert!(!req.matches(host(1, 2, 2)));
    assert!(!req.matches(host(1, 1, 9)));
    assert!(!req.matches(host(2, 0, 0)));

    for bad in [
        "1.0",
        "trit-1",
        "trit-1.0.0.0",
        "trit-01.0",
        "trit-1.x",
        "trit-1.0-rc",
        "trit-",
        "trit-4294967296.0",
    ] {
        assert_eq!(
            ApiReq::parse(bad).unwrap_err().code,
            ManifestErrorCode::InvalidVersion,
            "{bad:?}"
        );
    }
}

#[test]
fn rejects_bad_field_semantics() {
    let script_entry = "{ script = \"scripts/main.trit\" }";
    for (kind, side, authority, determinism, phase, entry) in [
        ("script", "both", "server", "D1", "data", script_entry),
        ("script", "both", "server", "D1", "registry", script_entry),
        (
            "script",
            "both",
            "server",
            "D1",
            "world",
            "{ data = \"data/\" }",
        ),
        ("script", "client", "server", "D1", "runtime", script_entry),
        ("script", "both", "server", "D0", "runtime", script_entry),
        ("script", "server", "client", "D0", "runtime", script_entry),
        ("script", "server", "shared", "D1", "runtime", script_entry),
        (
            "script",
            "both",
            "server",
            "D1",
            "data",
            "{ data = \"data/\" }",
        ),
    ] {
        let text = manifest_text(kind, side, authority, determinism, phase, entry);
        assert_eq!(code(&text), ManifestErrorCode::BadSemantics, "{text}");
    }

    // Valid combinations parse.
    for (kind, side, authority, determinism, phase, entry) in [
        ("script", "both", "server", "D1", "world", script_entry),
        ("script", "both", "server", "D2", "runtime", script_entry),
        ("script", "server", "server", "D1", "runtime", script_entry),
        ("script", "client", "client", "D0", "runtime", script_entry),
        ("script", "both", "client", "D0", "runtime", script_entry),
        ("script", "both", "shared", "D0", "runtime", script_entry),
        (
            "data",
            "server",
            "server",
            "D1",
            "data",
            "{ data = \"data/\" }",
        ),
        (
            "data",
            "both",
            "client",
            "D0",
            "registry",
            "{ data = \"data/\" }",
        ),
        (
            "native",
            "server",
            "server",
            "D1",
            "runtime",
            "\"lib/thing.dll\"",
        ),
        (
            "asset",
            "both",
            "client",
            "D0",
            "data",
            "{ data = \"assets/\" }",
        ),
        (
            "game",
            "both",
            "shared",
            "D1",
            "world",
            "{ data = \"data/\" }",
        ),
    ] {
        let text = manifest_text(kind, side, authority, determinism, phase, entry);
        assert!(parse_manifest(&text).is_ok(), "{text}");
    }
}

#[test]
fn errors_carry_line_numbers() {
    let text = "id = \"example:door\"\nversion = \"1.0.0\"\nkind = \"bogus\"\napi = \"trit-1.0\"\nside = \"both\"\nauthority = \"server\"\ndeterminism = \"D1\"\nload_phase = \"runtime\"\nentry = \"scripts/main.trit\"\n";
    let err = parse_manifest(text).unwrap_err();
    assert_eq!(err.code, ManifestErrorCode::InvalidValue);
    assert_eq!(err.line, Some(3));
    assert!(
        err.to_string().starts_with("line 3: invalid_value:"),
        "{err}"
    );

    let text = "id = \"example:door\"\nversion = \"1.0.0\"\nkind = \"script\"\napi = \"trit-1.0\"\nside = \"both\"\nauthority = \"server\"\ndeterminism = \"D1\"\nload_phase = \"runtime\"\nentry = { script = true }\n";
    let err = parse_manifest(text).unwrap_err();
    assert_eq!(err.code, ManifestErrorCode::InvalidValue);
    assert_eq!(err.line, Some(9));

    let text = "id = \"example:door\"\nversion = \"1.0.0\"\nkind = \"script\"\napi = \"trit-1.0\"\nside = \"both\"\nauthority = \"server\"\ndeterminism = \"D1\"\nload_phase = \"runtime\"\nentry = { script = 5 }\n";
    let err = parse_manifest(text).unwrap_err();
    assert_eq!(err.code, ManifestErrorCode::Syntax);
    assert_eq!(err.line, Some(9));
}

// ---------------------------------------------------------------------------------------------
// Stable load order
// ---------------------------------------------------------------------------------------------

fn script_with(id: &str, version: &str, phase: &str, sections: &str) -> Manifest {
    let text = format!(
        "id = \"{id}\"\nversion = \"{version}\"\nkind = \"script\"\napi = \"trit-1.0\"\nside = \"both\"\nauthority = \"server\"\ndeterminism = \"D1\"\nload_phase = \"{phase}\"\nentry = {{ script = \"scripts/main.trit\" }}\n{sections}"
    );
    parse_manifest(&text).unwrap()
}

fn data_mod(id: &str, version: &str, phase: &str, sections: &str) -> Manifest {
    let text = format!(
        "id = \"{id}\"\nversion = \"{version}\"\nkind = \"data\"\napi = \"trit-1.0\"\nside = \"server\"\nauthority = \"server\"\ndeterminism = \"D1\"\nload_phase = \"{phase}\"\nentry = {{ data = \"data/\" }}\n{sections}"
    );
    parse_manifest(&text).unwrap()
}

fn ids(order: &[ModId]) -> Vec<&str> {
    order.iter().map(ModId::as_str).collect()
}

#[test]
fn stable_order_uses_phase_then_id_among_ready_mods() {
    let manifests = vec![
        script_with("d:rt", "1.0.0", "runtime", ""),
        data_mod("z:data", "1.0.0", "data", ""),
        script_with("c:world", "1.0.0", "world", ""),
        data_mod("a:data", "1.0.0", "data", ""),
        data_mod("b:reg", "1.0.0", "registry", ""),
    ];
    let order = stable_load_order(&manifests).unwrap();
    assert_eq!(
        ids(&order),
        vec!["a:data", "z:data", "b:reg", "c:world", "d:rt"]
    );
}

#[test]
fn stable_order_puts_dependencies_before_dependents_even_across_phases() {
    let manifests = vec![
        script_with(
            "a:world",
            "1.0.0",
            "world",
            "[dependencies]\n\"z:rt\" = \"^1.0\"\n",
        ),
        script_with("z:rt", "1.2.0", "runtime", ""),
        script_with("m:world", "1.0.0", "world", ""),
    ];
    let order = stable_load_order(&manifests).unwrap();
    // Initial ready set: m:world (world) and z:rt (runtime). m:world has the earlier phase.
    // a:world only becomes ready after z:rt, its dependency, was placed.
    assert_eq!(ids(&order), vec!["m:world", "z:rt", "a:world"]);
}

#[test]
fn stable_order_is_deterministic_for_multiple_dependents() {
    let manifests = vec![
        script_with(
            "b:user",
            "1.0.0",
            "runtime",
            "[dependencies]\n\"z:lib\" = \"*\"\n",
        ),
        script_with(
            "a:user",
            "1.0.0",
            "runtime",
            "[dependencies]\n\"z:lib\" = \"*\"\n",
        ),
        script_with("z:lib", "1.0.0", "runtime", ""),
    ];
    let first = stable_load_order(&manifests).unwrap();
    assert_eq!(ids(&first), vec!["z:lib", "a:user", "b:user"]);
    let mut reversed = manifests.clone();
    reversed.reverse();
    assert_eq!(stable_load_order(&reversed).unwrap(), first);
}

#[test]
fn optional_dependency_orders_only_when_present_and_compatible() {
    let user = script_with(
        "aa:user",
        "1.0.0",
        "runtime",
        "[optional]\n\"zz:lib\" = \"^1.0\"\n",
    );
    // Compatible optional dependency present: it is an edge, so zz:lib loads first.
    let order =
        stable_load_order(&[user.clone(), script_with("zz:lib", "1.4.0", "runtime", "")]).unwrap();
    assert_eq!(ids(&order), vec!["zz:lib", "aa:user"]);
    // Present but incompatible: optional is inactive, so plain (phase, id) order applies.
    let order =
        stable_load_order(&[user.clone(), script_with("zz:lib", "2.0.0", "runtime", "")]).unwrap();
    assert_eq!(ids(&order), vec!["aa:user", "zz:lib"]);
    // Absent: no error, no edge.
    let order = stable_load_order(std::slice::from_ref(&user)).unwrap();
    assert_eq!(ids(&order), vec!["aa:user"]);
}

#[test]
fn stable_order_reports_missing_dependencies_and_version_mismatch() {
    let manifests = vec![
        script_with(
            "a:needy",
            "1.0.0",
            "runtime",
            "[dependencies]\n\"missing:lib\" = \"^1.0\"\n\"b:lib\" = \">=2.0,<3.0\"\n",
        ),
        script_with("b:lib", "1.2.0", "runtime", ""),
    ];
    let err = stable_load_order(&manifests).unwrap_err();
    let codes: Vec<DiagCode> = err.diagnostics.iter().map(|d| d.code).collect();
    assert!(codes.contains(&DiagCode::MissingDependency), "{err}");
    assert!(codes.contains(&DiagCode::VersionMismatch), "{err}");
    let missing = err
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::MissingDependency)
        .unwrap();
    assert_eq!(missing.mod_id.as_ref().unwrap().as_str(), "a:needy");
    assert!(missing.message.contains("missing:lib"), "{missing}");
    let mismatch = err
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::VersionMismatch)
        .unwrap();
    assert!(
        mismatch.message.contains("b:lib") && mismatch.message.contains("1.2.0"),
        "{mismatch}"
    );
}

#[test]
fn conflicts_trigger_only_on_matching_versions() {
    let with_conflict = script_with(
        "a:mod",
        "1.0.0",
        "runtime",
        "[conflicts]\n\"b:old\" = \"^1.0\"\n",
    );
    let err = stable_load_order(&[
        with_conflict.clone(),
        script_with("b:old", "1.5.0", "runtime", ""),
    ])
    .unwrap_err();
    assert_eq!(err.diagnostics.len(), 1);
    assert_eq!(err.diagnostics[0].code, DiagCode::Conflict);
    assert_eq!(
        err.diagnostics[0].mod_id.as_ref().unwrap().as_str(),
        "a:mod"
    );
    assert!(err.diagnostics[0].message.contains("b:old"), "{err}");

    // Version outside the conflict constraint: loads fine.
    let order = stable_load_order(&[
        with_conflict.clone(),
        script_with("b:old", "2.0.0", "runtime", ""),
    ])
    .unwrap();
    assert_eq!(ids(&order), vec!["a:mod", "b:old"]);

    // Absent target: loads fine.
    assert_eq!(
        ids(&stable_load_order(&[with_conflict]).unwrap()),
        vec!["a:mod"]
    );

    // Wildcard conflict against self also triggers.
    let self_conflict = script_with(
        "a:mod",
        "1.0.0",
        "runtime",
        "[conflicts]\n\"a:mod\" = \"*\"\n",
    );
    let err = stable_load_order(&[self_conflict]).unwrap_err();
    assert_eq!(err.diagnostics[0].code, DiagCode::Conflict);
}

#[test]
fn detects_cycles_and_self_dependencies() {
    let a = script_with(
        "a:one",
        "1.0.0",
        "runtime",
        "[dependencies]\n\"b:two\" = \"*\"\n",
    );
    let b = script_with(
        "b:two",
        "1.0.0",
        "runtime",
        "[dependencies]\n\"a:one\" = \"*\"\n",
    );
    let err = stable_load_order(&[a.clone(), b.clone()]).unwrap_err();
    let cycle = err
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::Cycle)
        .expect("cycle diagnostic");
    assert!(cycle.message.contains("a:one -> b:two -> a:one"), "{cycle}");
    assert_eq!(cycle.mod_id.as_ref().unwrap().as_str(), "a:one");

    // An unrelated mod does not hide the cycle.
    let c = script_with("c:fine", "1.0.0", "runtime", "");
    let err = stable_load_order(&[b, a, c]).unwrap_err();
    assert!(
        err.diagnostics.iter().any(|d| d.code == DiagCode::Cycle),
        "{err}"
    );

    // Self dependency is a cycle of length one.
    let self_dep = script_with(
        "s:self",
        "1.0.0",
        "runtime",
        "[dependencies]\n\"s:self\" = \"*\"\n",
    );
    let err = stable_load_order(&[self_dep]).unwrap_err();
    let cycle = err
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::Cycle)
        .unwrap();
    assert!(cycle.message.contains("s:self -> s:self"), "{cycle}");
}

#[test]
fn stable_order_detects_duplicate_ids() {
    let dup = script_with("a:dup", "1.0.0", "runtime", "");
    let other = script_with("a:dup", "2.0.0", "runtime", "");
    let err = stable_load_order(&[dup, other]).unwrap_err();
    assert!(
        err.diagnostics
            .iter()
            .all(|d| d.code == DiagCode::DuplicateId),
        "{err}"
    );
    assert_eq!(err.diagnostics.len(), 1);
}
