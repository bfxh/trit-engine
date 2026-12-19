use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use trit_config::{
    ArchiveReport, ConfigIoError, Console, ConsoleCommand, ConsoleContext, ConsoleError,
    CvarAccess, CvarDef, CvarError, CvarRange, CvarRegistry, CvarValue, CvarValueError,
    ARCHIVE_HEADER, MAX_CVARS, MAX_CVAR_TEXT_BYTES,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "trit-config-test-{}-{}-{}",
            tag,
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn ok<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    result.expect("expected Ok")
}

fn bool_cvar(name: &str, default: bool) -> CvarDef {
    CvarDef::new(name, CvarValue::Bool(default), "a bool").with_archive()
}

fn int_cvar(name: &str, default: i64) -> CvarDef {
    CvarDef::new(name, CvarValue::Int(default), "an int").with_archive()
}

#[test]
fn value_parse_and_format_roundtrip() {
    assert_eq!(CvarValue::parse("true"), Ok(CvarValue::Bool(true)));
    assert_eq!(CvarValue::parse("false"), Ok(CvarValue::Bool(false)));
    assert_eq!(CvarValue::parse("42"), Ok(CvarValue::Int(42)));
    assert_eq!(CvarValue::parse("-7"), Ok(CvarValue::Int(-7)));
    assert_eq!(CvarValue::parse("1.5"), Ok(CvarValue::Float(1.5)));
    assert_eq!(CvarValue::parse("2.0"), Ok(CvarValue::Float(2.0)));
    assert_eq!(CvarValue::parse("1e3"), Ok(CvarValue::Float(1000.0)));
    assert_eq!(CvarValue::parse(".5"), Ok(CvarValue::Float(0.5)));
    assert_eq!(CvarValue::parse("-0.0"), Ok(CvarValue::Float(0.0)));
    assert_eq!(
        CvarValue::parse("hello"),
        Ok(CvarValue::Text("hello".into()))
    );
    assert_eq!(CvarValue::parse("\"\""), Ok(CvarValue::Text(String::new())));
    let decoded = CvarValue::parse("\"a\\nb\\t\\\"q\\\" \\\\ \\u{1f600}\"").unwrap();
    assert_eq!(decoded, CvarValue::Text("a\nb\t\"q\" \\ \u{1f600}".into()));

    assert_eq!(CvarValue::Bool(true).to_text(), "true");
    assert_eq!(CvarValue::Int(-12).to_text(), "-12");
    assert_eq!(CvarValue::Float(2.0).to_text(), "2.0");
    assert_eq!(CvarValue::Float(0.5).to_text(), "0.5");
    assert_eq!(
        CvarValue::Text("a\nb\t\"q\" \\".into()).to_text(),
        "\"a\\nb\\t\\\"q\\\" \\\\\""
    );

    let samples = [
        CvarValue::Bool(false),
        CvarValue::Int(i64::MIN),
        CvarValue::Int(i64::MAX),
        CvarValue::Float(0.1),
        CvarValue::Float(-2.5e-9),
        CvarValue::Float(1e300),
        CvarValue::Float(0.0),
        CvarValue::Text("line1\nline2\r\t\"quoted\" \\ \u{7f} \u{1}".into()),
        CvarValue::Text(String::new()),
        CvarValue::Text("日本語 🎮".into()),
    ];
    for value in samples {
        let text = value.to_text();
        let parsed = CvarValue::parse(&text).unwrap_or_else(|e| panic!("{text:?}: {e}"));
        assert_eq!(parsed, value, "roundtrip of {text:?}");
        assert_eq!(parsed.to_text(), text, "canonical text of {text:?}");
    }

    assert_eq!(CvarValue::parse(""), Err(CvarValueError::Empty));
    for bad in ["nan", "NaN", "inf", "-inf", "infinity", "1e999"] {
        assert_eq!(
            CvarValue::parse(bad),
            Err(CvarValueError::NonFiniteFloat),
            "{bad}"
        );
    }
    assert_eq!(
        CvarValue::parse("99999999999999999999"),
        Err(CvarValueError::BadInt)
    );
    assert_eq!(CvarValue::parse("1.2.3"), Err(CvarValueError::BadFloat));
    assert_eq!(CvarValue::parse("\"abc"), Err(CvarValueError::BadText));
    assert_eq!(CvarValue::parse("\"abc\"x"), Err(CvarValueError::BadText));
    assert_eq!(CvarValue::parse("\"a\\q\""), Err(CvarValueError::BadEscape));
    assert_eq!(
        CvarValue::parse("\"\\u{110000}\""),
        Err(CvarValueError::BadEscape)
    );
    assert_eq!(
        CvarValue::parse("\"\\u{D800}\""),
        Err(CvarValueError::BadEscape)
    );
    assert_eq!(
        CvarValue::parse("\"\\u{}\""),
        Err(CvarValueError::BadEscape)
    );
    assert_eq!(CvarValue::parse(" 1"), Err(CvarValueError::Whitespace));
    assert_eq!(CvarValue::parse("1 "), Err(CvarValueError::Whitespace));
    assert_eq!(CvarValue::parse(" x"), Err(CvarValueError::Whitespace));
}

#[test]
fn value_equality_folds_negative_zero_and_compares_bits() {
    assert_eq!(CvarValue::Float(-0.0), CvarValue::Float(0.0));
    assert_ne!(CvarValue::Float(1.5), CvarValue::Float(1.5000000000000002));
    assert_ne!(CvarValue::Bool(true), CvarValue::Int(1));
    assert_ne!(CvarValue::Text("1".into()), CvarValue::Int(1));

    let mut registry = CvarRegistry::new();
    registry
        .register(CvarDef::new("x", CvarValue::Float(1.0), "float"))
        .unwrap();
    let outcome = registry
        .set("x", CvarValue::Float(-0.0), CvarAccess::Normal)
        .unwrap();
    assert!(outcome.changed);
    assert_eq!(outcome.old, CvarValue::Float(1.0));
    assert_eq!(outcome.new, CvarValue::Float(0.0));
    match registry.get_value("x") {
        Some(CvarValue::Float(value)) => assert_eq!(value.to_bits(), 0),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(registry.format_value("x").as_deref(), Some("0.0"));
    assert_eq!(registry.format_value("missing"), None);
}

#[test]
fn register_validates_names_descriptions_and_duplicates() {
    let mut registry = CvarRegistry::new();
    let longest = "a".repeat(64);
    for name in ["a", longest.as_str(), "a.b-c_0", "0"] {
        ok(registry.register(bool_cvar(name, false)));
    }
    assert_eq!(registry.len(), 4);
    assert!(!registry.is_empty());
    let names = registry.names();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "names are sorted");

    let too_long = "b".repeat(65);
    for bad in ["", "Upper", "sp ace", "a/b", "a:b", too_long.as_str()] {
        let err = registry.register(bool_cvar(bad, false)).unwrap_err();
        assert_eq!(
            err,
            CvarError::InvalidName {
                name: bad.to_string()
            }
        );
    }
    assert_eq!(
        registry.register(bool_cvar("a", true)).unwrap_err(),
        CvarError::DuplicateName { name: "a".into() }
    );
    let long_desc = "d".repeat(257);
    assert_eq!(
        registry
            .register(CvarDef::new("desc.long", CvarValue::Bool(false), long_desc))
            .unwrap_err(),
        CvarError::InvalidDescription {
            name: "desc.long".into()
        }
    );
    assert!(registry
        .register(CvarDef::new(
            "desc.max",
            CvarValue::Bool(false),
            "d".repeat(256)
        ))
        .is_ok());
    assert_eq!(
        registry
            .register(CvarDef::new("desc.ctl", CvarValue::Bool(false), "a\nb"))
            .unwrap_err(),
        CvarError::InvalidDescription {
            name: "desc.ctl".into()
        }
    );
    let mut def = bool_cvar("mismatch", false);
    def.value = CvarValue::Bool(true);
    assert_eq!(
        registry.register(def).unwrap_err(),
        CvarError::ValueNotDefault {
            name: "mismatch".into()
        }
    );

    let mut full = CvarRegistry::new();
    for index in 0..MAX_CVARS {
        ok(full.register(bool_cvar(&format!("c{index}"), false)));
    }
    assert_eq!(
        full.register(bool_cvar("overflow", false)).unwrap_err(),
        CvarError::TooManyCvars { limit: MAX_CVARS }
    );
    assert_eq!(full.len(), MAX_CVARS);
}

#[test]
fn register_validates_ranges_and_defaults() {
    let mut registry = CvarRegistry::new();

    let int_bad_range =
        CvarDef::new("i", CvarValue::Int(0), "").with_range(CvarRange::Int { min: 5, max: 1 });
    assert_eq!(
        registry.register(int_bad_range).unwrap_err(),
        CvarError::InvalidRange { name: "i".into() }
    );
    let int_mismatch =
        CvarDef::new("i", CvarValue::Float(1.0), "").with_range(CvarRange::Int { min: 0, max: 5 });
    assert_eq!(
        registry.register(int_mismatch).unwrap_err(),
        CvarError::RangeTypeMismatch { name: "i".into() }
    );
    let float_nan = CvarDef::new("f", CvarValue::Float(1.0), "").with_range(CvarRange::Float {
        min: f64::NAN,
        max: 2.0,
    });
    assert_eq!(
        registry.register(float_nan).unwrap_err(),
        CvarError::InvalidRange { name: "f".into() }
    );
    let float_order = CvarDef::new("f", CvarValue::Float(1.0), "")
        .with_range(CvarRange::Float { min: 2.0, max: 1.0 });
    assert_eq!(
        registry.register(float_order).unwrap_err(),
        CvarError::InvalidRange { name: "f".into() }
    );
    let int_default_out =
        CvarDef::new("i", CvarValue::Int(6), "").with_range(CvarRange::Int { min: 0, max: 5 });
    assert!(matches!(
        registry.register(int_default_out).unwrap_err(),
        CvarError::InvalidDefault { .. }
    ));
    let float_default_nan = CvarDef::new("f", CvarValue::Float(f64::NAN), "");
    assert!(matches!(
        registry.register(float_default_nan).unwrap_err(),
        CvarError::InvalidDefault { .. }
    ));
    let nan_range = CvarDef::new("f", CvarValue::Float(0.5), "");
    assert!(registry.register(nan_range).is_ok());
    let nan_set = registry.set("f", CvarValue::Float(f64::INFINITY), CvarAccess::Normal);
    assert_eq!(
        nan_set.unwrap_err(),
        CvarError::NonFiniteFloat { name: "f".into() }
    );

    let enum_mismatch =
        CvarDef::new("e", CvarValue::Int(1), "").with_range(CvarRange::Enum(vec!["a".into()]));
    assert_eq!(
        registry.register(enum_mismatch).unwrap_err(),
        CvarError::RangeTypeMismatch { name: "e".into() }
    );
    let enum_empty =
        CvarDef::new("e", CvarValue::Text("a".into()), "").with_range(CvarRange::Enum(vec![]));
    assert_eq!(
        registry.register(enum_empty).unwrap_err(),
        CvarError::InvalidRange { name: "e".into() }
    );
    let enum_dup = CvarDef::new("e", CvarValue::Text("a".into()), "")
        .with_range(CvarRange::Enum(vec!["a".into(), "a".into()]));
    assert_eq!(
        registry.register(enum_dup).unwrap_err(),
        CvarError::InvalidRange { name: "e".into() }
    );
    let enum_default = CvarDef::new("e", CvarValue::Text("z".into()), "")
        .with_range(CvarRange::Enum(vec!["a".into(), "b".into()]));
    assert!(matches!(
        registry.register(enum_default).unwrap_err(),
        CvarError::InvalidDefault { .. }
    ));
    let text_zero = CvarDef::new("t", CvarValue::Text(String::new()), "")
        .with_range(CvarRange::Text { max_len: 0 });
    assert_eq!(
        registry.register(text_zero).unwrap_err(),
        CvarError::InvalidRange { name: "t".into() }
    );
    let text_over =
        CvarDef::new("t", CvarValue::Text(String::new()), "").with_range(CvarRange::Text {
            max_len: MAX_CVAR_TEXT_BYTES + 1,
        });
    assert_eq!(
        registry.register(text_over).unwrap_err(),
        CvarError::InvalidRange { name: "t".into() }
    );
    let text_default = CvarDef::new("t", CvarValue::Text("abcd".into()), "")
        .with_range(CvarRange::Text { max_len: 3 });
    assert!(matches!(
        registry.register(text_default).unwrap_err(),
        CvarError::InvalidDefault { .. }
    ));
}

#[test]
fn set_rejects_mismatch_range_and_enum_without_mutation() {
    let mut registry = CvarRegistry::new();
    ok(registry.register(
        CvarDef::new("i", CvarValue::Int(0), "int")
            .with_range(CvarRange::Int { min: -10, max: 10 }),
    ));
    ok(registry.register(
        CvarDef::new("f", CvarValue::Float(0.5), "float")
            .with_range(CvarRange::Float { min: 0.0, max: 1.0 }),
    ));
    ok(registry.register(
        CvarDef::new("e", CvarValue::Text("a".into()), "enum")
            .with_range(CvarRange::Enum(vec!["a".into(), "b".into()])),
    ));
    ok(registry.register(
        CvarDef::new("t", CvarValue::Text(String::new()), "text")
            .with_range(CvarRange::Text { max_len: 3 }),
    ));

    let err = registry
        .set("i", CvarValue::Int(11), CvarAccess::Normal)
        .unwrap_err();
    assert_eq!(
        err,
        CvarError::IntOutOfRange {
            name: "i".into(),
            value: 11,
            min: -10,
            max: 10
        }
    );
    assert_eq!(registry.get_int("i"), Some(0));
    let outcome = registry
        .set("i", CvarValue::Int(-10), CvarAccess::Normal)
        .unwrap();
    assert!(outcome.changed);
    assert_eq!(outcome.old, CvarValue::Int(0));
    assert_eq!(outcome.new, CvarValue::Int(-10));
    let same = registry
        .set("i", CvarValue::Int(-10), CvarAccess::Normal)
        .unwrap();
    assert!(!same.changed);
    assert_eq!(same.old, CvarValue::Int(-10));
    assert_eq!(same.new, CvarValue::Int(-10));

    let mismatch = registry
        .set("i", CvarValue::Float(1.0), CvarAccess::Normal)
        .unwrap_err();
    assert_eq!(
        mismatch,
        CvarError::TypeMismatch {
            name: "i".into(),
            expected: "int",
            got: "float"
        }
    );
    assert_eq!(registry.get_int("i"), Some(-10));

    let float_err = registry
        .set("f", CvarValue::Float(1.5), CvarAccess::Normal)
        .unwrap_err();
    assert_eq!(
        float_err,
        CvarError::FloatOutOfRange {
            name: "f".into(),
            value: 1.5,
            min: 0.0,
            max: 1.0
        }
    );
    assert_eq!(registry.get_float("f"), Some(0.5));
    assert_eq!(
        registry
            .set("f", CvarValue::Float(f64::NAN), CvarAccess::Normal)
            .unwrap_err(),
        CvarError::NonFiniteFloat { name: "f".into() }
    );
    assert_eq!(registry.get_float("f"), Some(0.5));

    assert_eq!(
        registry
            .set("e", CvarValue::Text("c".into()), CvarAccess::Normal)
            .unwrap_err(),
        CvarError::NotInEnum {
            name: "e".into(),
            value: "c".into()
        }
    );
    assert_eq!(registry.get_text("e"), Some("a"));
    assert_eq!(
        registry
            .set("t", CvarValue::Text("abcd".into()), CvarAccess::Normal)
            .unwrap_err(),
        CvarError::TextTooLong {
            name: "t".into(),
            len: 4,
            max: 3
        }
    );
    ok(registry.set("t", CvarValue::Text("abc".into()), CvarAccess::Normal));
    assert_eq!(registry.get_text("t"), Some("abc"));
    assert_eq!(
        registry
            .set("missing", CvarValue::Int(1), CvarAccess::Normal)
            .unwrap_err(),
        CvarError::UnknownCvar {
            name: "missing".into()
        }
    );
}

#[test]
fn cheat_and_readonly_flags_are_enforced() {
    let mut registry = CvarRegistry::new();
    ok(registry.register(
        CvarDef::new("sv.god", CvarValue::Bool(false), "cheat")
            .with_cheat()
            .with_archive(),
    ));
    ok(registry
        .register(CvarDef::new("ro.version", CvarValue::Int(1), "readonly").with_readonly()));
    ok(registry.register(
        CvarDef::new("ro.cheat", CvarValue::Int(1), "both")
            .with_readonly()
            .with_cheat(),
    ));

    let denied = registry
        .set("sv.god", CvarValue::Bool(true), CvarAccess::Normal)
        .unwrap_err();
    assert_eq!(
        denied,
        CvarError::CheatRequired {
            name: "sv.god".into()
        }
    );
    assert_eq!(
        registry.get_bool("sv.god"),
        Some(false),
        "failed set is ignored"
    );
    let denied_text = registry
        .set_from_text("sv.god", "not a bool", CvarAccess::Normal)
        .unwrap_err();
    assert_eq!(
        denied_text,
        CvarError::CheatRequired {
            name: "sv.god".into()
        },
        "permission is checked before parsing"
    );
    let allowed = registry
        .set("sv.god", CvarValue::Bool(true), CvarAccess::Cheat)
        .unwrap();
    assert!(allowed.changed);
    assert_eq!(registry.get_bool("sv.god"), Some(true));
    assert!(registry
        .set_from_text("sv.god", "false", CvarAccess::Cheat)
        .is_ok());
    assert_eq!(registry.get_bool("sv.god"), Some(false));

    for access in [CvarAccess::Normal, CvarAccess::Cheat] {
        assert_eq!(
            registry
                .set("ro.version", CvarValue::Int(2), access)
                .unwrap_err(),
            CvarError::Readonly {
                name: "ro.version".into()
            }
        );
        assert_eq!(
            registry
                .set_from_text("ro.version", "2", access)
                .unwrap_err(),
            CvarError::Readonly {
                name: "ro.version".into()
            }
        );
    }
    assert_eq!(
        registry.get_int("ro.version"),
        Some(1),
        "readonly value fixed"
    );
    assert_eq!(
        registry
            .set("ro.cheat", CvarValue::Int(2), CvarAccess::Normal)
            .unwrap_err(),
        CvarError::CheatRequired {
            name: "ro.cheat".into()
        }
    );
    assert_eq!(
        registry
            .set("ro.cheat", CvarValue::Int(2), CvarAccess::Cheat)
            .unwrap_err(),
        CvarError::Readonly {
            name: "ro.cheat".into()
        }
    );

    assert_eq!(
        registry.reset("ro.version").unwrap(),
        trit_config::SetOutcome {
            changed: false,
            old: CvarValue::Int(1),
            new: CvarValue::Int(1),
        }
    );
}

#[test]
fn typed_getters_and_set_from_text_parse_by_declared_type() {
    let mut registry = CvarRegistry::new();
    ok(registry.register(CvarDef::new("b", CvarValue::Bool(false), "bool")));
    ok(registry.register(CvarDef::new("i", CvarValue::Int(0), "int")));
    ok(registry.register(CvarDef::new("f", CvarValue::Float(0.0), "float")));
    ok(registry.register(CvarDef::new("t", CvarValue::Text("hi".into()), "text")));
    ok(registry.register(
        CvarDef::new("e", CvarValue::Text("a".into()), "enum")
            .with_range(CvarRange::Enum(vec!["a".into(), "b".into()])),
    ));

    assert!(
        registry
            .set_from_text("b", "true", CvarAccess::Normal)
            .unwrap()
            .changed
    );
    assert_eq!(registry.get_bool("b"), Some(true));
    for bad in ["True", "1", "", " true", "false "] {
        assert_eq!(
            registry
                .set_from_text("b", bad, CvarAccess::Normal)
                .unwrap_err(),
            CvarError::BadValueText {
                name: "b".into(),
                text: bad.into()
            }
        );
    }
    assert_eq!(registry.get_bool("b"), Some(true));

    ok(registry.set_from_text("i", "-42", CvarAccess::Normal));
    assert_eq!(registry.get_int("i"), Some(-42));
    for bad in ["+5", "1.0", " 1", "", "1 ", "99999999999999999999", "0x10"] {
        assert!(matches!(
            registry.set_from_text("i", bad, CvarAccess::Normal),
            Err(CvarError::BadValueText { .. })
        ));
    }
    assert_eq!(registry.get_int("i"), Some(-42));

    ok(registry.set_from_text("f", "2", CvarAccess::Normal));
    assert_eq!(registry.get_float("f"), Some(2.0));
    ok(registry.set_from_text("f", "1e3", CvarAccess::Normal));
    assert_eq!(registry.get_float("f"), Some(1000.0));
    for bad in ["nan", "NaN", "inf", "-inf", "1e999"] {
        assert_eq!(
            registry
                .set_from_text("f", bad, CvarAccess::Normal)
                .unwrap_err(),
            CvarError::NonFiniteFloat { name: "f".into() }
        );
    }
    for bad in ["abc", "", "1.2.3", "1 2"] {
        assert!(matches!(
            registry.set_from_text("f", bad, CvarAccess::Normal),
            Err(CvarError::BadValueText { .. })
        ));
    }
    assert_eq!(registry.get_float("f"), Some(1000.0));

    ok(registry.set_from_text("t", "  spaced text {x}  ", CvarAccess::Normal));
    assert_eq!(registry.get_text("t"), Some("  spaced text {x}  "));
    ok(registry.set_from_text("t", "", CvarAccess::Normal));
    assert_eq!(registry.get_text("t"), Some(""));

    ok(registry.set_from_text("e", "b", CvarAccess::Normal));
    assert_eq!(registry.get_text("e"), Some("b"));
    assert_eq!(
        registry
            .set_from_text("e", "c", CvarAccess::Normal)
            .unwrap_err(),
        CvarError::NotInEnum {
            name: "e".into(),
            value: "c".into()
        }
    );

    assert_eq!(registry.get_int("b"), None);
    assert_eq!(registry.get_bool("i"), None);
    assert_eq!(registry.get_float("i"), None);
    assert_eq!(registry.get_text("f"), None);
    assert_eq!(registry.get_bool("missing"), None);
    assert_eq!(registry.get_text("missing"), None);
    assert_eq!(registry.get("missing"), None);
    assert_eq!(registry.get_value("missing"), None);
}

#[test]
fn reset_and_reset_archive_restore_defaults() {
    let mut registry = CvarRegistry::new();
    ok(registry.register(bool_cvar("a", false).with_cheat()));
    ok(registry.register(int_cvar("b", 1)));
    ok(registry.register(CvarDef::new("c", CvarValue::Int(1), "not archived")));

    ok(registry.set("a", CvarValue::Bool(true), CvarAccess::Cheat));
    ok(registry.set("b", CvarValue::Int(9), CvarAccess::Normal));
    ok(registry.set("c", CvarValue::Int(9), CvarAccess::Normal));

    let outcome = registry.reset("b").unwrap();
    assert!(outcome.changed);
    assert_eq!(outcome.old, CvarValue::Int(9));
    assert_eq!(outcome.new, CvarValue::Int(1));
    assert!(!registry.reset("b").unwrap().changed);
    assert_eq!(
        registry.reset("missing").unwrap_err(),
        CvarError::UnknownCvar {
            name: "missing".into()
        }
    );

    assert_eq!(registry.get_bool("a"), Some(true));
    assert_eq!(registry.reset_archive(), 1, "only archived `a` differs");
    assert_eq!(registry.get_bool("a"), Some(false));
    assert_eq!(registry.get_int("b"), Some(1));
    assert_eq!(
        registry.get_int("c"),
        Some(9),
        "non-archived value untouched"
    );
    assert_eq!(registry.reset_archive(), 0);
    assert_eq!(registry.archive_dump(), format!("{ARCHIVE_HEADER}\n"));
}

#[test]
fn archive_dump_is_sorted_deterministic_and_non_default_only() {
    let mut registry = CvarRegistry::new();
    ok(registry.register(CvarDef::new("z.text", CvarValue::Text("d".into()), "").with_archive()));
    ok(registry.register(bool_cvar("a.bool", false)));
    ok(registry.register(CvarDef::new("b.float", CvarValue::Float(0.0), "").with_archive()));
    ok(registry.register(int_cvar("c.int", 0)));
    ok(registry.register(int_cvar("default.int", 5)));
    ok(registry.register(CvarDef::new("plain.int", CvarValue::Int(0), "")));
    ok(registry.register(bool_cvar("cheat.bool", false).with_cheat()));

    assert_eq!(registry.archive_dump(), format!("{ARCHIVE_HEADER}\n"));

    ok(registry.set("a.bool", CvarValue::Bool(true), CvarAccess::Normal));
    ok(registry.set("b.float", CvarValue::Float(2.5), CvarAccess::Normal));
    ok(registry.set("c.int", CvarValue::Int(-3), CvarAccess::Normal));
    ok(registry.set(
        "z.text",
        CvarValue::Text("line\n\"q\"".into()),
        CvarAccess::Normal,
    ));
    ok(registry.set("plain.int", CvarValue::Int(9), CvarAccess::Normal));
    ok(registry.set("cheat.bool", CvarValue::Bool(true), CvarAccess::Cheat));
    ok(registry.set("default.int", CvarValue::Int(5), CvarAccess::Normal));

    let dump = registry.archive_dump();
    assert_eq!(
        dump,
        format!(
            "{ARCHIVE_HEADER}\n\
             a.bool bool true\n\
             b.float float 2.5\n\
             c.int int -3\n\
             cheat.bool bool true\n\
             z.text text \"line\\n\\\"q\\\"\"\n"
        )
    );
    assert_eq!(dump, registry.archive_dump(), "deterministic");
}

#[test]
fn archive_apply_roundtrip_and_strict_atomicity() {
    let mut source = CvarRegistry::new();
    ok(source.register(bool_cvar("a.bool", false)));
    ok(source.register(int_cvar("b.int", 0)));
    ok(source.register(CvarDef::new("c.float", CvarValue::Float(0.5), "").with_archive()));
    ok(source.register(CvarDef::new("d.text", CvarValue::Text("x".into()), "").with_archive()));
    ok(source.register(
        CvarDef::new("e.cheat", CvarValue::Int(0), "")
            .with_archive()
            .with_cheat(),
    ));
    ok(source.register(CvarDef::new("f.ro", CvarValue::Int(1), "").with_readonly()));
    ok(source.register(int_cvar("g.range", 0).with_range(CvarRange::Int { min: 0, max: 5 })));
    ok(source.set("a.bool", CvarValue::Bool(true), CvarAccess::Normal));
    ok(source.set("b.int", CvarValue::Int(-8), CvarAccess::Normal));
    ok(source.set("c.float", CvarValue::Float(1.25), CvarAccess::Normal));
    ok(source.set(
        "d.text",
        CvarValue::Text("hello world".into()),
        CvarAccess::Normal,
    ));
    ok(source.set("e.cheat", CvarValue::Int(7), CvarAccess::Cheat));
    let dump = source.archive_dump();
    assert!(
        !dump.contains("f.ro"),
        "readonly never differs from default"
    );
    assert!(!dump.contains("g.range"), "default values are omitted");

    let mut target = CvarRegistry::new();
    ok(target.register(bool_cvar("a.bool", false)));
    ok(target.register(int_cvar("b.int", 0)));
    ok(target.register(CvarDef::new("c.float", CvarValue::Float(0.5), "").with_archive()));
    ok(target.register(CvarDef::new("d.text", CvarValue::Text("x".into()), "").with_archive()));
    ok(target.register(
        CvarDef::new("e.cheat", CvarValue::Int(0), "")
            .with_archive()
            .with_cheat(),
    ));
    ok(target.register(CvarDef::new("f.ro", CvarValue::Int(1), "").with_readonly()));
    ok(target.register(int_cvar("g.range", 0).with_range(CvarRange::Int { min: 0, max: 5 })));

    let report = target.apply_archive(&dump, CvarAccess::Cheat).unwrap();
    assert_eq!(
        report,
        ArchiveReport {
            applied: vec![
                "a.bool".into(),
                "b.int".into(),
                "c.float".into(),
                "d.text".into(),
                "e.cheat".into()
            ],
            ignored_unknown: vec![],
            rejected: vec![],
        }
    );
    assert_eq!(target.archive_dump(), dump);

    let snapshot = |registry: &CvarRegistry| registry.archive_dump();
    let before = snapshot(&target);
    let cases: Vec<(String, &str)> = vec![
        ("missing header\n".to_string(), "bad header"),
        ("trit-cvar-archive 2\n".to_string(), "bad header"),
        (
            format!("{ARCHIVE_HEADER}\na.bool bool maybe\n"),
            "bad value",
        ),
        (
            format!("{ARCHIVE_HEADER}\na.bool bool true extra\n"),
            "trailing token",
        ),
        (format!("{ARCHIVE_HEADER}\na.bool bool\n"), "missing value"),
        (
            format!("{ARCHIVE_HEADER}\na.bool bytes 1\n"),
            "unknown type token",
        ),
        (
            format!("{ARCHIVE_HEADER}\n a.bool bool true\n"),
            "leading whitespace",
        ),
        (
            format!("{ARCHIVE_HEADER}\na.bool bool true \n"),
            "trailing whitespace",
        ),
        (format!("{ARCHIVE_HEADER}\nUnknown Name\n"), "bad name"),
    ];
    for (text, label) in &cases {
        let err = target.apply_archive(text, CvarAccess::Cheat).unwrap_err();
        assert!(
            matches!(err, CvarError::ArchiveSyntax { .. }),
            "{label}: {err:?}"
        );
        assert_eq!(snapshot(&target), before, "{label} must be atomic");
    }

    let wrong_type = format!("{ARCHIVE_HEADER}\na.bool text \"true\"\n");
    assert_eq!(
        target
            .apply_archive(&wrong_type, CvarAccess::Cheat)
            .unwrap_err(),
        CvarError::TypeMismatch {
            name: "a.bool".into(),
            expected: "bool",
            got: "text"
        }
    );
    assert_eq!(snapshot(&target), before, "type mismatch is atomic");

    let duplicate = format!("{ARCHIVE_HEADER}\na.bool bool true\na.bool bool false\n");
    assert_eq!(
        target
            .apply_archive(&duplicate, CvarAccess::Cheat)
            .unwrap_err(),
        CvarError::ArchiveDuplicate {
            line: 3,
            name: "a.bool".into()
        }
    );
    assert_eq!(snapshot(&target), before);

    // Semantic errors: valid first entry must not be applied when a later fails.
    let unknown = format!("{ARCHIVE_HEADER}\na.bool bool false\nnope bool true\n");
    assert_eq!(
        target
            .apply_archive(&unknown, CvarAccess::Cheat)
            .unwrap_err(),
        CvarError::UnknownCvar {
            name: "nope".into()
        }
    );
    assert_eq!(
        snapshot(&target),
        before,
        "unknown name is atomic in strict mode"
    );

    let range = format!("{ARCHIVE_HEADER}\na.bool bool false\ng.range int 99\n");
    assert_eq!(
        target.apply_archive(&range, CvarAccess::Cheat).unwrap_err(),
        CvarError::IntOutOfRange {
            name: "g.range".into(),
            value: 99,
            min: 0,
            max: 5
        }
    );
    assert_eq!(snapshot(&target), before);

    let cheat = format!("{ARCHIVE_HEADER}\na.bool bool false\ne.cheat int 9\n");
    assert_eq!(
        target
            .apply_archive(&cheat, CvarAccess::Normal)
            .unwrap_err(),
        CvarError::CheatRequired {
            name: "e.cheat".into()
        }
    );
    assert_eq!(snapshot(&target), before);

    let readonly = format!("{ARCHIVE_HEADER}\na.bool bool false\nf.ro int 1\n");
    assert_eq!(
        target
            .apply_archive(&readonly, CvarAccess::Cheat)
            .unwrap_err(),
        CvarError::Readonly {
            name: "f.ro".into()
        }
    );
    assert_eq!(snapshot(&target), before);

    // Comments, blank lines and CRLF are accepted.
    let friendly = format!(
        "{ARCHIVE_HEADER}\r\n\r\n# a comment\r\na.bool bool false\r\n\r\ng.range int 4\r\n"
    );
    let report = target.apply_archive(&friendly, CvarAccess::Normal).unwrap();
    assert_eq!(
        report.applied,
        vec!["a.bool".to_string(), "g.range".to_string()]
    );
    assert_eq!(target.get_bool("a.bool"), Some(false));
    assert_eq!(target.get_int("g.range"), Some(4));
}

#[test]
fn archive_lenient_ignores_unknown_and_reports_rejected() {
    let mut registry = CvarRegistry::new();
    ok(registry.register(bool_cvar("a.bool", false)));
    ok(registry.register(
        CvarDef::new("b.int", CvarValue::Int(0), "")
            .with_archive()
            .with_range(CvarRange::Int { min: 0, max: 5 }),
    ));
    ok(registry.register(CvarDef::new("c.ro", CvarValue::Int(1), "").with_readonly()));

    let text = format!(
        "{ARCHIVE_HEADER}\n\
         a.bool bool true\n\
         unknown.one int 3\n\
         b.int int 99\n\
         c.ro int 1\n\
         unknown.two bool false\n\
         b.int int 4\n"
    );
    // Duplicate `b.int` makes the document syntactically invalid.
    assert_eq!(
        registry
            .apply_archive_lenient(&text, CvarAccess::Normal)
            .unwrap_err(),
        CvarError::ArchiveDuplicate {
            line: 7,
            name: "b.int".into()
        }
    );
    assert_eq!(
        registry.get_bool("a.bool"),
        Some(false),
        "syntax errors are atomic"
    );

    let text = format!(
        "{ARCHIVE_HEADER}\n\
         a.bool bool true\n\
         unknown.one int 3\n\
         b.int int 99\n\
         c.ro int 1\n\
         unknown.two bool false\n\
         missing.type\n"
    );
    assert!(matches!(
        registry
            .apply_archive_lenient(&text, CvarAccess::Normal)
            .unwrap_err(),
        CvarError::ArchiveSyntax { .. }
    ));
    assert_eq!(registry.get_bool("a.bool"), Some(false));

    let text = format!(
        "{ARCHIVE_HEADER}\n\
         a.bool bool true\n\
         unknown.one int 3\n\
         b.int int 99\n\
         c.ro int 1\n\
         unknown.two bool false\n"
    );
    let report = registry
        .apply_archive_lenient(&text, CvarAccess::Normal)
        .unwrap();
    assert_eq!(
        report,
        ArchiveReport {
            applied: vec!["a.bool".into()],
            ignored_unknown: vec!["unknown.one".into(), "unknown.two".into()],
            rejected: vec!["b.int".into(), "c.ro".into()],
        }
    );
    assert_eq!(registry.get_bool("a.bool"), Some(true));
    assert_eq!(
        registry.get_int("b.int"),
        Some(0),
        "rejected range untouched"
    );
    assert_eq!(registry.get_int("c.ro"), Some(1));

    let text = format!("{ARCHIVE_HEADER}\nb.int int 5\n");
    let report = registry
        .apply_archive_lenient(&text, CvarAccess::Normal)
        .unwrap();
    assert_eq!(report.applied, vec!["b.int".to_string()]);
    assert_eq!(registry.get_int("b.int"), Some(5));
}

#[test]
fn archive_text_escapes_roundtrip_unicode_and_control_chars() {
    let tricky =
        "quote \" backslash \\ newline \n cr \r tab \t bell \u{7} emoji 🎮 中文".to_string();
    let mut source = CvarRegistry::new();
    ok(source.register(CvarDef::new("t", CvarValue::Text(String::new()), "").with_archive()));
    ok(source.set("t", CvarValue::Text(tricky.clone()), CvarAccess::Normal));
    let dump = source.archive_dump();
    assert!(dump.contains("\\\""));
    assert!(dump.contains("\\\\"));
    assert!(dump.contains("\\n"));
    assert!(dump.contains("\\r"));
    assert!(dump.contains("\\t"));
    assert!(dump.contains("\\u{7}"));
    assert!(dump.contains("🎮"), "unicode stays readable");
    assert_eq!(dump.lines().count(), 2, "single entry line");

    let mut target = CvarRegistry::new();
    ok(target.register(CvarDef::new("t", CvarValue::Text(String::new()), "").with_archive()));
    ok(target.apply_archive(&dump, CvarAccess::Normal));
    assert_eq!(target.get_text("t"), Some(tricky.as_str()));

    let mut max = CvarRegistry::new();
    ok(max.register(CvarDef::new("big", CvarValue::Text(String::new()), "").with_archive()));
    let big = "x".repeat(MAX_CVAR_TEXT_BYTES);
    ok(max.set("big", CvarValue::Text(big.clone()), CvarAccess::Normal));
    let dump = max.archive_dump();
    ok(max.reset("big"));
    ok(max.apply_archive(&dump, CvarAccess::Normal));
    assert_eq!(max.get_text("big"), Some(big.as_str()));
    assert_eq!(
        max.set(
            "big",
            CvarValue::Text("y".repeat(MAX_CVAR_TEXT_BYTES + 1)),
            CvarAccess::Normal
        )
        .unwrap_err(),
        CvarError::TextTooLong {
            name: "big".into(),
            len: MAX_CVAR_TEXT_BYTES + 1,
            max: MAX_CVAR_TEXT_BYTES
        }
    );
}

struct JoinCommand;

impl ConsoleCommand for JoinCommand {
    fn name(&self) -> &str {
        "join"
    }

    fn usage(&self) -> &str {
        "join <args...>"
    }

    fn run(&self, _ctx: &mut ConsoleContext<'_>, args: &[String]) -> Result<String, String> {
        Ok(args.join("|"))
    }
}

struct FailCommand;

impl ConsoleCommand for FailCommand {
    fn name(&self) -> &str {
        "fail"
    }

    fn usage(&self) -> &str {
        "fail"
    }

    fn run(&self, _ctx: &mut ConsoleContext<'_>, _args: &[String]) -> Result<String, String> {
        Err("always fails".to_string())
    }
}

struct SettingsCommand;

impl ConsoleCommand for SettingsCommand {
    fn name(&self) -> &str {
        "settings"
    }

    fn usage(&self) -> &str {
        "settings"
    }

    fn run(&self, _ctx: &mut ConsoleContext<'_>, args: &[String]) -> Result<String, String> {
        Ok(format!("{} args\nsecond line", args.len()))
    }
}

#[test]
fn console_tokenizes_quotes_escapes_comments_and_reports_syntax_errors() {
    let mut console = Console::new();
    ok(console.registry_mut().register(CvarDef::new(
        "p.name",
        CvarValue::Text(String::new()),
        "player name",
    )));
    ok(console.register_command(Box::new(JoinCommand)));
    ok(console.register_command(Box::new(SettingsCommand)));

    let out = console
        .execute("join a \"b c\" d", CvarAccess::Normal)
        .unwrap();
    assert_eq!(out.lines, vec!["a|b c|d"]);
    let out = console
        .execute(r#"join "a\nb\t\"c\" \\ \u{1f600}""#, CvarAccess::Normal)
        .unwrap();
    assert_eq!(out.lines, vec!["a", "b\t\"c\" \\ \u{1f600}"]);
    let out = console
        .execute(r#"join "x\ty \\ \u{41}""#, CvarAccess::Normal)
        .unwrap();
    assert_eq!(out.lines, vec!["x\ty \\ A"]);
    let out = console.execute("join \"\" x", CvarAccess::Normal).unwrap();
    assert_eq!(out.lines, vec!["|x"]);
    assert_eq!(out.text(), "|x");

    assert_eq!(
        console.execute("", CvarAccess::Normal).unwrap(),
        trit_config::ConsoleOutput::new()
    );
    assert_eq!(
        console
            .execute("   \t ", CvarAccess::Normal)
            .unwrap()
            .lines
            .len(),
        0
    );
    assert_eq!(
        console
            .execute("  # comment # not args", CvarAccess::Normal)
            .unwrap()
            .lines
            .len(),
        0
    );
    assert!(console
        .execute("join a # not comment", CvarAccess::Normal)
        .unwrap()
        .lines[0]
        .contains('#'));
    assert!(console
        .execute("   # indented comment", CvarAccess::Normal)
        .unwrap()
        .is_empty());

    for (line, what) in [
        ("join \"unterminated", "unterminated quoted string"),
        ("join \"a\"b", "quoted string must end at whitespace"),
        ("join ab\"cd\"", "unexpected quote inside token"),
        (r#"join "bad \q escape""#, "invalid escape in quoted string"),
        ("join \"dangling \\", "dangling escape in quoted string"),
        (r#"join "bad \u{zz}""#, "invalid escape in quoted string"),
    ] {
        assert_eq!(
            console.execute(line, CvarAccess::Normal).unwrap_err(),
            ConsoleError::BadSyntax { what },
            "{line}"
        );
    }

    let out = console
        .execute(r#"cvar p.name "hello world""#, CvarAccess::Normal)
        .unwrap();
    assert_eq!(out.lines, vec![r#"p.name = "hello world""#]);
    ok(console.execute(r#"cvar p.name "a\nb""#, CvarAccess::Normal));
    assert_eq!(console.registry().get_text("p.name"), Some("a\nb"));
    ok(console.execute(r#"p.name "line with spaces & # hash""#, CvarAccess::Normal));
    assert_eq!(
        console.registry().get_text("p.name"),
        Some("line with spaces & # hash")
    );
    ok(console.execute(r#"cvar p.name """#, CvarAccess::Normal));
    assert_eq!(console.registry().get_text("p.name"), Some(""));

    let out = console.execute("settings x y", CvarAccess::Normal).unwrap();
    assert_eq!(out.lines, vec!["2 args", "second line"]);
}

#[test]
fn console_cvar_cvarlist_and_implicit_access() {
    let mut console = Console::new();
    ok(console.registry_mut().register(bool_cvar("b.flag", false)));
    ok(console.registry_mut().register(
        CvarDef::new("i.speed", CvarValue::Int(5), "speed")
            .with_range(CvarRange::Int { min: 0, max: 10 })
            .with_archive(),
    ));
    ok(console
        .registry_mut()
        .register(CvarDef::new("c.god", CvarValue::Bool(false), "cheat").with_cheat()));
    ok(console
        .registry_mut()
        .register(CvarDef::new("r.fixed", CvarValue::Int(1), "readonly").with_readonly()));

    assert_eq!(
        console
            .execute("cvar i.speed", CvarAccess::Normal)
            .unwrap()
            .lines,
        vec!["i.speed = 5"]
    );
    assert_eq!(
        console
            .execute("i.speed", CvarAccess::Normal)
            .unwrap()
            .lines,
        vec!["i.speed = 5"]
    );
    assert_eq!(
        console
            .execute("cvar i.speed 7", CvarAccess::Normal)
            .unwrap()
            .lines,
        vec!["i.speed = 7"]
    );
    assert_eq!(console.registry().get_int("i.speed"), Some(7));
    assert_eq!(
        console
            .execute("i.speed 8", CvarAccess::Normal)
            .unwrap()
            .lines,
        vec!["i.speed = 8"]
    );
    assert_eq!(console.registry().get_int("i.speed"), Some(8));
    assert_eq!(
        console
            .execute("b.flag true", CvarAccess::Normal)
            .unwrap()
            .lines,
        vec!["b.flag = true"]
    );
    assert_eq!(console.registry().get_bool("b.flag"), Some(true));

    assert_eq!(
        console
            .execute("cvarlist", CvarAccess::Normal)
            .unwrap()
            .lines,
        vec![
            "b.flag = true",
            "c.god = false",
            "i.speed = 8",
            "r.fixed = 1"
        ]
    );
    assert_eq!(
        console.command_names(),
        vec!["cvar", "cvarlist"],
        "built-ins are listed sorted"
    );
    assert_eq!(console.usage("cvar"), Some("cvar <name> [value]"));
    assert_eq!(console.usage("cvarlist"), Some("cvarlist"));
    assert_eq!(console.usage("missing"), None);

    assert_eq!(
        console.execute("bogus", CvarAccess::Normal).unwrap_err(),
        ConsoleError::UnknownCommand {
            name: "bogus".into()
        }
    );
    for bad in ["cvar", "cvar i.speed 1 2", "cvarlist extra"] {
        assert!(matches!(
            console.execute(bad, CvarAccess::Normal).unwrap_err(),
            ConsoleError::CommandFailed { .. }
        ));
    }
    assert_eq!(
        console
            .execute("cvar nope", CvarAccess::Normal)
            .unwrap_err(),
        ConsoleError::Cvar(CvarError::UnknownCvar {
            name: "nope".into()
        })
    );
    assert_eq!(
        console
            .execute("cvar i.speed 99", CvarAccess::Normal)
            .unwrap_err(),
        ConsoleError::Cvar(CvarError::IntOutOfRange {
            name: "i.speed".into(),
            value: 99,
            min: 0,
            max: 10
        })
    );
    assert_eq!(
        console.registry().get_int("i.speed"),
        Some(8),
        "failed set atomic"
    );
    assert_eq!(
        console
            .execute("c.god true", CvarAccess::Normal)
            .unwrap_err(),
        ConsoleError::Cvar(CvarError::CheatRequired {
            name: "c.god".into()
        })
    );
    assert_eq!(console.registry().get_bool("c.god"), Some(false));
    assert_eq!(
        console
            .execute("c.god true", CvarAccess::Cheat)
            .unwrap()
            .lines,
        vec!["c.god = true"]
    );
    assert_eq!(console.registry().get_bool("c.god"), Some(true));
    assert_eq!(
        console
            .execute("r.fixed 2", CvarAccess::Normal)
            .unwrap_err(),
        ConsoleError::Cvar(CvarError::Readonly {
            name: "r.fixed".into()
        })
    );
    assert_eq!(console.registry().get_int("r.fixed"), Some(1));
    assert_eq!(
        console
            .execute("i.speed abc", CvarAccess::Normal)
            .unwrap_err(),
        ConsoleError::Cvar(CvarError::BadValueText {
            name: "i.speed".into(),
            text: "abc".into()
        })
    );
}

#[test]
fn console_custom_commands_aliases_and_cycles() {
    let mut console = Console::new();
    ok(console.registry_mut().register(int_cvar("speed", 1)));
    ok(console.registry_mut().register(bool_cvar("quiet", false)));
    ok(console.register_command(Box::new(JoinCommand)));
    ok(console.register_command(Box::new(FailCommand)));
    assert_eq!(
        console.command_names(),
        vec!["cvar", "cvarlist", "fail", "join"]
    );

    assert_eq!(
        console.execute("fail", CvarAccess::Normal).unwrap_err(),
        ConsoleError::CommandFailed {
            command: "fail".into(),
            message: "always fails".into()
        }
    );
    for (name, expected) in [
        ("Bad", ConsoleError::InvalidName { name: "Bad".into() }),
        (
            "cvar",
            ConsoleError::DuplicateName {
                name: "cvar".into(),
            },
        ),
        (
            "join",
            ConsoleError::DuplicateName {
                name: "join".into(),
            },
        ),
        (
            "",
            ConsoleError::InvalidName {
                name: String::new(),
            },
        ),
    ] {
        let err = console
            .register_command(Box::new(NamedCommand(name)))
            .unwrap_err();
        assert_eq!(err, expected);
    }
    assert_eq!(
        console
            .register_command(Box::new(NamedCommand("sp ace")))
            .unwrap_err(),
        ConsoleError::InvalidName {
            name: "sp ace".into()
        }
    );

    ok(console.alias("resetall", "cvar speed 1"));
    ok(console.alias("setspeed", "cvar speed"));
    ok(console.alias("fast", "setspeed 9"));
    assert_eq!(console.alias_names(), vec!["fast", "resetall", "setspeed"]);
    assert_eq!(console.alias_expansion("setspeed"), Some("cvar speed"));
    assert_eq!(console.alias_expansion("missing"), None);

    ok(console.execute("setspeed 7", CvarAccess::Normal));
    assert_eq!(console.registry().get_int("speed"), Some(7));
    ok(console.execute("fast", CvarAccess::Normal));
    assert_eq!(console.registry().get_int("speed"), Some(9));
    ok(console.execute("resetall", CvarAccess::Normal));
    assert_eq!(console.registry().get_int("speed"), Some(1));
    ok(console.execute("setspeed 4", CvarAccess::Normal));
    assert_eq!(console.registry().get_int("speed"), Some(4));

    let out = console.execute("fast", CvarAccess::Normal).unwrap();
    assert_eq!(out.lines, vec!["speed = 9"]);

    ok(console.alias("q", "quiet true"));
    ok(console.execute("q", CvarAccess::Normal));
    assert_eq!(console.registry().get_bool("quiet"), Some(true));

    ok(console.alias("loop", "loop"));
    assert_eq!(
        console.execute("loop", CvarAccess::Normal).unwrap_err(),
        ConsoleError::AliasCycle {
            name: "loop".into()
        }
    );
    // Indirect cycle: ping -> pong -> ping.
    ok(console.alias("ping", "pong"));
    ok(console.alias("pong", "ping"));
    assert_eq!(
        console.execute("ping", CvarAccess::Normal).unwrap_err(),
        ConsoleError::AliasCycle {
            name: "ping".into()
        }
    );
    // A long acyclic chain exceeds MAX_ALIAS_DEPTH.
    ok(console.alias("chain0", "cvar speed 1"));
    for index in 1..=9 {
        ok(console.alias(&format!("chain{index}"), &format!("chain{}", index - 1)));
    }
    assert!(console.execute("chain0", CvarAccess::Normal).is_ok());
    assert_eq!(
        console.execute("chain8", CvarAccess::Normal).unwrap_err(),
        ConsoleError::AliasCycle {
            name: "chain0".into()
        }
    );
    assert!(console.execute("chain7", CvarAccess::Normal).is_ok());

    assert_eq!(
        console.alias("Bad", "cvar speed 1").unwrap_err(),
        ConsoleError::InvalidName { name: "Bad".into() }
    );
    assert_eq!(
        console.alias("cvar", "cvar speed 1").unwrap_err(),
        ConsoleError::DuplicateName {
            name: "cvar".into()
        }
    );
    assert_eq!(
        console.alias("resetall", "cvar speed 2").unwrap_err(),
        ConsoleError::DuplicateName {
            name: "resetall".into()
        }
    );
    ok(console.alias("dup", "join a"));
    assert_eq!(
        console.alias("dup", "cvar speed 2").unwrap_err(),
        ConsoleError::DuplicateName { name: "dup".into() }
    );
    assert!(matches!(
        console
            .alias("badquote", "join \"unterminated")
            .unwrap_err(),
        ConsoleError::BadSyntax { .. }
    ));
    assert!(matches!(
        console.alias("empty", "  # only comment").unwrap_err(),
        ConsoleError::BadSyntax { .. }
    ));
    assert!(console.remove_alias("dup"));
    assert!(!console.remove_alias("dup"));
    assert_eq!(
        console.execute("dup", CvarAccess::Normal).unwrap_err(),
        ConsoleError::UnknownCommand { name: "dup".into() }
    );
    assert_eq!(
        console.alias("huge", &"x".repeat(600)).unwrap_err(),
        ConsoleError::LimitReached {
            what: "alias bytes",
            limit: trit_config::MAX_ALIAS_EXPANSION_BYTES
        }
    );

    let mut full = Console::new();
    for index in 0..trit_config::MAX_ALIASES {
        ok(full.alias(&format!("a{index}"), "cvarlist"));
    }
    assert_eq!(
        full.alias("overflow", "cvarlist").unwrap_err(),
        ConsoleError::LimitReached {
            what: "aliases",
            limit: trit_config::MAX_ALIASES
        }
    );

    let mut full_commands = Console::new();
    for index in 0..(trit_config::MAX_CONSOLE_COMMANDS - 2) {
        let name: &'static str = Box::leak(format!("cmd{index}").into_boxed_str());
        ok(full_commands.register_command(Box::new(NamedCommand(name))));
    }
    let overflow: &'static str = "overflow";
    assert_eq!(
        full_commands
            .register_command(Box::new(NamedCommand(overflow)))
            .unwrap_err(),
        ConsoleError::LimitReached {
            what: "commands",
            limit: trit_config::MAX_CONSOLE_COMMANDS
        }
    );
}

struct NamedCommand(&'static str);

impl ConsoleCommand for NamedCommand {
    fn name(&self) -> &str {
        self.0
    }

    fn usage(&self) -> &str {
        "named"
    }

    fn run(&self, _ctx: &mut ConsoleContext<'_>, _args: &[String]) -> Result<String, String> {
        Ok(String::new())
    }
}

#[test]
fn archive_files_save_load_atomically() {
    let dir = TempDir::new("archive");
    let path = dir.path.join("settings.cfg");

    let mut registry = CvarRegistry::new();
    ok(registry.register(bool_cvar("a.bool", false)));
    ok(registry.register(CvarDef::new("b.text", CvarValue::Text("x".into()), "").with_archive()));
    ok(registry.set("a.bool", CvarValue::Bool(true), CvarAccess::Normal));
    ok(registry.set(
        "b.text",
        CvarValue::Text("hello \"file\"\nline2".into()),
        CvarAccess::Normal,
    ));

    ok(registry.save_archive(&path));
    let written = fs::read_to_string(&path).unwrap();
    assert_eq!(written, registry.archive_dump());
    let leftovers: Vec<_> = fs::read_dir(&dir.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "no temp files remain: {leftovers:?}");

    // Overwriting an existing file succeeds and stays atomic.
    ok(registry.set("a.bool", CvarValue::Bool(false), CvarAccess::Normal));
    ok(registry.set(
        "b.text",
        CvarValue::Text("second".into()),
        CvarAccess::Normal,
    ));
    ok(registry.save_archive(&path));
    assert_eq!(fs::read_to_string(&path).unwrap(), registry.archive_dump());

    let mut loaded = CvarRegistry::new();
    ok(loaded.register(bool_cvar("a.bool", false)));
    ok(loaded.register(CvarDef::new("b.text", CvarValue::Text("x".into()), "").with_archive()));
    let report = loaded.load_archive(&path, CvarAccess::Normal).unwrap();
    assert_eq!(report.applied, vec!["b.text".to_string()]);
    assert_eq!(loaded.get_bool("a.bool"), Some(false));
    assert_eq!(loaded.get_text("b.text"), Some("second"));

    // Loading a malformed file leaves the registry unchanged.
    ok(loaded.set("a.bool", CvarValue::Bool(true), CvarAccess::Normal));
    let bad_path = dir.path.join("bad.cfg");
    fs::write(
        &bad_path,
        format!("{ARCHIVE_HEADER}\na.bool bool true\nbogus int 1\n"),
    )
    .unwrap();
    let err = loaded
        .load_archive(&bad_path, CvarAccess::Normal)
        .unwrap_err();
    assert!(matches!(
        err,
        ConfigIoError::Archive(CvarError::UnknownCvar { .. })
    ));
    assert_eq!(
        loaded.get_bool("a.bool"),
        Some(true),
        "failed load is atomic"
    );

    let report = loaded
        .load_archive_lenient(&bad_path, CvarAccess::Normal)
        .unwrap();
    assert_eq!(report.applied, vec!["a.bool".to_string()]);
    assert_eq!(report.ignored_unknown, vec!["bogus".to_string()]);

    let missing = loaded.load_archive(dir.path.join("missing.cfg"), CvarAccess::Normal);
    assert!(matches!(missing, Err(ConfigIoError::Io(_))));

    let missing_parent = dir.path.join("no-such-dir").join("out.cfg");
    let save_err = loaded.save_archive(&missing_parent).unwrap_err();
    assert!(matches!(save_err, ConfigIoError::Io(_)));
    assert!(!dir.path.join("no-such-dir").exists());

    // Oversized files are rejected before reading.
    let huge_path = dir.path.join("huge.cfg");
    fs::write(&huge_path, vec![b'x'; trit_config::MAX_ARCHIVE_BYTES + 1]).unwrap();
    let err = loaded
        .load_archive(&huge_path, CvarAccess::Normal)
        .unwrap_err();
    assert!(matches!(
        err,
        ConfigIoError::Archive(CvarError::ArchiveSyntax { .. })
    ));

    // No stray temp files after failed or successful saves.
    let leftovers: Vec<_> = fs::read_dir(&dir.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temp cleanup: {leftovers:?}");
}
