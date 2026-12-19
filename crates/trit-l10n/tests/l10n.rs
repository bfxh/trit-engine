use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

use trit_l10n::{
    Args, Catalog, L10nError, L10nIoError, LocaleId, LocalizationTable, MergePolicy, MergeReport,
    MissingArgPolicy, PluralCategory, PluralRule, Translation, MAX_ARG_VALUE_BYTES, MAX_ENTRIES,
    MAX_FALLBACKS, MAX_KEY_LEN, MAX_TEXT_BYTES,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "trit-l10n-test-{}-{}-{}",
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

fn locale(tag: &str) -> LocaleId {
    LocaleId::parse(tag).expect("valid locale")
}

fn table(entries: &[(&str, &str)]) -> LocalizationTable {
    let mut table = LocalizationTable::new();
    for (key, text) in entries {
        ok(table.insert(*key, *text));
    }
    table
}

fn args<'a>(pairs: &[(&'a str, &'a str)]) -> Args<'a> {
    let mut map = BTreeMap::new();
    for (name, value) in pairs {
        map.insert(*name, *value);
    }
    map
}

#[test]
fn locale_parse_canonicalizes_and_rejects_bad_tags() {
    for (input, canonical) in [
        ("en", "en"),
        ("eng", "eng"),
        ("zh-cn", "zh-CN"),
        ("ZH_cn", "zh-CN"),
        ("pt_br", "pt-BR"),
        ("zh-hans-cn", "zh-Hans-CN"),
        ("SR-LATN-RS", "sr-Latn-RS"),
        ("es-419", "es-419"),
        ("en-US-posix", "en-US-posix"),
        ("de-CH-1996", "de-CH-1996"),
        ("en-Latn-US-x1", "en-Latn-US-x1"),
    ] {
        let parsed = locale(input);
        assert_eq!(parsed.as_str(), canonical, "{input}");
        assert_eq!(parsed.to_string(), canonical);
        assert_eq!(LocaleId::from_str(input).unwrap(), parsed);
        // Canonical form is idempotent.
        assert_eq!(locale(canonical), parsed);
    }
    assert_eq!(locale("zh-cn"), locale("ZH_CN"));
    assert_eq!(locale("zh-Hans-CN").language(), "zh");
    assert_eq!(locale("en").language(), "en");
    assert!(locale("fr") < locale("zh-CN"));

    for bad in [
        "",
        "e",
        "engl",
        "english",
        "en-",
        "-en",
        "en--US",
        "en-1",
        "en-A",
        "en-UUUUUUUUU",
        "en US",
        "en_US_",
        "en-中文",
        "en-Latn-US-x1-y2",
        "e1",
        "123",
        "en-US-",
        "en..US",
    ] {
        assert_eq!(
            LocaleId::parse(bad).unwrap_err(),
            L10nError::InvalidLocale {
                locale: bad.to_string()
            },
            "{bad:?}"
        );
        assert!(bad.parse::<LocaleId>().is_err());
    }
    let too_long = format!("en-{}", "a".repeat(33));
    assert!(matches!(
        LocaleId::parse(&too_long),
        Err(L10nError::InvalidLocale { .. })
    ));
}

#[test]
fn table_insert_validates_keys_text_and_capacity() {
    let mut table = LocalizationTable::new();
    assert!(table.is_empty());
    assert_eq!(table.len(), 0);
    for key in ["menu.file", "a.b-c_0", "item.count.one", "0"] {
        ok(table.insert(key, "v"));
    }
    let max_key = "k".repeat(MAX_KEY_LEN);
    ok(table.insert(max_key.as_str(), "v"));

    assert_eq!(ok(table.insert("a", "first")), None);
    assert_eq!(ok(table.insert("a", "second")), Some("first".to_string()));
    assert_eq!(table.get("a"), Some("second"));
    assert!(table.contains_key("a"));
    assert_eq!(table.get("missing"), None);
    assert!(!table.contains_key("missing"));
    assert_eq!(table.remove("a"), Some("second".to_string()));
    assert_eq!(table.remove("a"), None);

    for bad in ["", ".a", "a.", "a..b", "Upper", "a b", "a/b", "a.Ü", "a:b"] {
        let err = table.insert(bad, "v").unwrap_err();
        assert_eq!(
            err,
            L10nError::InvalidKey {
                key: bad.to_string()
            },
            "{bad:?}"
        );
    }
    let too_long = "k".repeat(MAX_KEY_LEN + 1);
    assert_eq!(
        table.insert(too_long.as_str(), "v").unwrap_err(),
        L10nError::InvalidKey { key: too_long }
    );

    let max_text = "x".repeat(MAX_TEXT_BYTES);
    ok(table.insert("big", max_text.as_str()));
    let over = "y".repeat(MAX_TEXT_BYTES + 1);
    assert_eq!(
        table.insert("big", over.as_str()).unwrap_err(),
        L10nError::TextTooLong {
            len: MAX_TEXT_BYTES + 1,
            max: MAX_TEXT_BYTES
        }
    );
    assert_eq!(
        table.get("big"),
        Some(max_text.as_str()),
        "failed insert unchanged"
    );
    ok(table.insert("empty", ""));

    let keys: Vec<&str> = table.keys().collect();
    let mut sorted = keys.clone();
    sorted.sort_unstable();
    assert_eq!(keys, sorted);
    let pairs: Vec<(&str, &str)> = table.iter().collect();
    assert_eq!(pairs.len(), table.len());

    let mut full = LocalizationTable::new();
    for index in 0..MAX_ENTRIES {
        ok(full.insert(format!("k{index}"), "v"));
    }
    assert_eq!(
        full.insert("overflow", "v").unwrap_err(),
        L10nError::TableFull { limit: MAX_ENTRIES }
    );
    // Overwriting an existing key at capacity is still allowed.
    ok(full.insert("k0", "updated"));
    assert_eq!(full.get("k0"), Some("updated"));
    assert_eq!(full.len(), MAX_ENTRIES);
}

#[test]
fn table_text_roundtrip_and_canonical_output() {
    let tricky = "line1\nline2\t\"quoted\" \\ \u{7} end 🎮 中文";
    let original = table(&[("b.key", "beta"), ("a.key", "alpha"), ("esc", tricky)]);
    let expected = "trit-l10n 1\n\
                    msg a.key \"alpha\"\n\
                    msg b.key \"beta\"\n\
                    msg esc \"line1\\nline2\\t\\\"quoted\\\" \\\\ \\u{7} end 🎮 中文\"\n";
    assert_eq!(original.to_text(), expected);
    assert_eq!(ok(original.try_to_text()), expected);
    let parsed = ok(LocalizationTable::from_text(&original.to_text()));
    assert_eq!(parsed, original);
    assert_eq!(parsed.to_text(), original.to_text());

    let empty = LocalizationTable::new();
    assert_eq!(empty.to_text(), "trit-l10n 1\n");
    assert_eq!(ok(LocalizationTable::from_text("trit-l10n 1\n")), empty);
    assert_eq!(ok(LocalizationTable::from_text("trit-l10n 1")), empty);

    let crlf = "trit-l10n 1\r\nmsg a.key \"alpha\"\r\nmsg empty \"\"\r\n";
    assert_eq!(
        ok(LocalizationTable::from_text(crlf)),
        table(&[("a.key", "alpha"), ("empty", "")])
    );
    assert_eq!(
        ok(LocalizationTable::from_text(
            "trit-l10n 1\nmsg a.key \"alpha\""
        )),
        table(&[("a.key", "alpha")])
    );

    let max_text = "ü".repeat(MAX_TEXT_BYTES / 2);
    assert_eq!(max_text.len(), MAX_TEXT_BYTES);
    let mut big = LocalizationTable::new();
    ok(big.insert("max", max_text.clone()));
    assert_eq!(
        ok(LocalizationTable::from_text(&ok(big.try_to_text()))),
        big
    );
    assert_eq!(big.get("max"), Some(max_text.as_str()));
}

#[test]
fn table_from_text_rejects_malformed_strictly() {
    let long_text = "x".repeat(MAX_TEXT_BYTES + 1);
    let cases: Vec<(String, usize, &str)> = vec![
        (String::new(), 1, "missing header"),
        (
            "trit-l10n 2\n".to_string(),
            1,
            "expected header `trit-l10n 1`",
        ),
        (
            "trit-l10n 1 extra\n".to_string(),
            1,
            "expected header `trit-l10n 1`",
        ),
        ("trit-l10n 1\n\nmsg a \"x\"\n".to_string(), 2, "empty line"),
        (
            "trit-l10n 1\nhello\n".to_string(),
            2,
            "expected `msg <key> \"<text>\"`",
        ),
        (
            "trit-l10n 1\nmsg\n".to_string(),
            2,
            "expected `msg <key> \"<text>\"`",
        ),
        ("trit-l10n 1\nmsg a\n".to_string(), 2, "missing text"),
        ("trit-l10n 1\nmsg Bad \"x\"\n".to_string(), 2, "invalid key"),
        ("trit-l10n 1\nmsg  a \"x\"\n".to_string(), 2, "invalid key"),
        (
            "trit-l10n 1\nmsg a x\n".to_string(),
            2,
            "text must be double-quoted",
        ),
        (
            "trit-l10n 1\nmsg a \"unterminated\n".to_string(),
            2,
            "unterminated text",
        ),
        (
            "trit-l10n 1\nmsg a \"x\" extra\n".to_string(),
            2,
            "trailing characters after text",
        ),
        (
            "trit-l10n 1\nmsg a \"x\"y\n".to_string(),
            2,
            "trailing characters after text",
        ),
        (
            "trit-l10n 1\nmsg a \"x\" \n".to_string(),
            2,
            "trailing characters after text",
        ),
        (
            "trit-l10n 1\nmsg a \"bad \\q\"\n".to_string(),
            2,
            "bad escape",
        ),
        (
            "trit-l10n 1\nmsg a \"bad \\\"\n".to_string(),
            2,
            "unterminated text",
        ),
        (
            "trit-l10n 1\nmsg a \"\\u{}\"\n".to_string(),
            2,
            "bad escape",
        ),
        (
            "trit-l10n 1\nmsg a \"\\u{zz}\"\n".to_string(),
            2,
            "bad escape",
        ),
        (
            "trit-l10n 1\nmsg a \"\\u{1234567}\"\n".to_string(),
            2,
            "bad escape",
        ),
        (
            "trit-l10n 1\nmsg a \"\\u{D800}\"\n".to_string(),
            2,
            "bad escape",
        ),
        (
            "trit-l10n 1\nmsg a \"\\u{110000}\"\n".to_string(),
            2,
            "bad escape",
        ),
        (
            "trit-l10n 1\nmsg a \"\\u41\"\n".to_string(),
            2,
            "bad escape",
        ),
        (
            "trit-l10n 1\nmsg a \"raw\ttab\"\n".to_string(),
            2,
            "control character in text",
        ),
        (
            "trit-l10n 1\nmsg a \"x\"\nmsg a \"y\"\n".to_string(),
            3,
            "duplicate key",
        ),
        (
            format!("trit-l10n 1\nmsg a \"{long_text}\"\n"),
            2,
            "text too long",
        ),
        (
            "trit-l10n 1\nmsg a \"ok\"\nmsg b \"ok\"\nmsg a \"again\"\n".to_string(),
            4,
            "duplicate key",
        ),
    ];
    for (text, line, what) in &cases {
        let err = LocalizationTable::from_text(text).unwrap_err();
        assert_eq!(
            err,
            L10nError::Parse { line: *line, what },
            "input: {text:?}"
        );
    }
    assert_eq!(
        LocalizationTable::from_text("trit-l10n 1\n").unwrap(),
        LocalizationTable::new()
    );
}

#[test]
fn table_merge_policies_are_atomic() {
    let base = table(&[("a", "1"), ("b", "2")]);
    let incoming = table(&[("b", "20"), ("c", "30")]);

    let mut keep = base.clone();
    let report = ok(keep.merge(&incoming, MergePolicy::KeepExisting));
    assert_eq!(
        report,
        MergeReport {
            added: 1,
            replaced: 0,
            kept: 1
        }
    );
    assert_eq!(keep, table(&[("a", "1"), ("b", "2"), ("c", "30")]));

    let mut overwrite = base.clone();
    let report = ok(overwrite.merge(&incoming, MergePolicy::Overwrite));
    assert_eq!(
        report,
        MergeReport {
            added: 1,
            replaced: 1,
            kept: 0
        }
    );
    assert_eq!(overwrite, table(&[("a", "1"), ("b", "20"), ("c", "30")]));

    let mut strict = base.clone();
    assert_eq!(
        strict.merge(&incoming, MergePolicy::Error).unwrap_err(),
        L10nError::DuplicateKey { key: "b".into() }
    );
    assert_eq!(strict, base, "error policy is atomic");

    let disjoint = table(&[("c", "30"), ("d", "40")]);
    let report = ok(strict.merge(&disjoint, MergePolicy::Error));
    assert_eq!(
        report,
        MergeReport {
            added: 2,
            replaced: 0,
            kept: 0
        }
    );
    assert_eq!(strict.len(), 4);

    let mut empty = LocalizationTable::new();
    let report = ok(empty.merge(&incoming, MergePolicy::Overwrite));
    assert_eq!(report.added, 2);
    assert_eq!(empty, incoming);

    // Capacity overflow is atomic for every policy.
    let mut nearly_full = LocalizationTable::new();
    for index in 0..(MAX_ENTRIES - 1) {
        ok(nearly_full.insert(format!("k{index}"), "v"));
    }
    let snapshot = nearly_full.clone();
    let two_new = table(&[("k0", "changed"), ("new.one", "1"), ("new.two", "2")]);
    for policy in [MergePolicy::KeepExisting, MergePolicy::Overwrite] {
        assert_eq!(
            nearly_full.merge(&two_new, policy).unwrap_err(),
            L10nError::TableFull { limit: MAX_ENTRIES }
        );
        assert_eq!(nearly_full, snapshot, "overflow atomic for {policy:?}");
    }
    let only_new = table(&[("new.one", "1"), ("new.two", "2")]);
    assert_eq!(
        nearly_full
            .merge(&only_new, MergePolicy::Error)
            .unwrap_err(),
        L10nError::TableFull { limit: MAX_ENTRIES }
    );
    assert_eq!(nearly_full, snapshot, "overflow atomic for Error");
    // An incoming table that only overwrites existing keys still fits.
    let one_existing = table(&[("k0", "changed")]);
    let report = ok(nearly_full.merge(&one_existing, MergePolicy::Overwrite));
    assert_eq!(report.replaced, 1);
    assert_eq!(nearly_full.len(), MAX_ENTRIES - 1);
}

#[test]
fn table_save_load_atomic() {
    let dir = TempDir::new("table");
    let path = dir.path.join("en.l10n");

    let original = table(&[
        ("menu.file", "File"),
        ("menu.quit", "Quit\nnow\tplease"),
        ("unicode", "日本語 🎮 \"quoted\" \\"),
    ]);
    ok(original.save(&path));
    assert_eq!(fs::read_to_string(&path).unwrap(), original.to_text());
    assert_eq!(ok(LocalizationTable::load(&path)), original);

    let leftovers: Vec<_> = fs::read_dir(&dir.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "no temp files remain: {leftovers:?}");

    // Overwriting works and stays atomic.
    let replacement = table(&[("menu.file", "Fichier")]);
    ok(replacement.save(&path));
    assert_eq!(fs::read_to_string(&path).unwrap(), replacement.to_text());
    assert_eq!(ok(LocalizationTable::load(&path)), replacement);

    // load_into leaves the table unchanged on parse errors.
    let mut target = table(&[("keep", "me")]);
    let bad_path = dir.path.join("bad.l10n");
    fs::write(&bad_path, "trit-l10n 1\nmsg broken\n").unwrap();
    let err = target.load_into(&bad_path).unwrap_err();
    assert!(matches!(
        err,
        L10nIoError::Parse(L10nError::Parse {
            line: 2,
            what: "missing text"
        })
    ));
    assert_eq!(target, table(&[("keep", "me")]));
    let expected = L10nError::Parse {
        line: 2,
        what: "missing text",
    };
    let err = LocalizationTable::load(&bad_path).unwrap_err();
    assert!(matches!(&err, L10nIoError::Parse(error) if *error == expected));
    assert!(err.to_string().contains("line 2"));

    // load_into replaces the table on success.
    ok(replacement.save(&path));
    ok(target.load_into(&path));
    assert_eq!(target, replacement);

    assert!(matches!(
        LocalizationTable::load(dir.path.join("missing.l10n")),
        Err(L10nIoError::Io(_))
    ));
    let missing_parent = dir.path.join("no-such-dir").join("out.l10n");
    assert!(matches!(
        target.save(&missing_parent),
        Err(L10nIoError::Io(_))
    ));
    assert!(!dir.path.join("no-such-dir").exists());

    let leftovers: Vec<_> = fs::read_dir(&dir.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temp cleanup: {leftovers:?}");
}

fn sample_catalog() -> Catalog {
    let mut catalog = Catalog::new(locale("en"));
    ok_add(
        &mut catalog,
        "en",
        &[("greet", "Hello {name}"), ("only.en", "EN only")],
    );
    ok_add(&mut catalog, "fr", &[("greet", "Bonjour {name}")]);
    ok_add(
        &mut catalog,
        "de",
        &[("greet", "Hallo {name}"), ("nur.de", "Nur Deutsch")],
    );
    catalog
}

fn ok_add(catalog: &mut Catalog, tag: &str, entries: &[(&str, &str)]) {
    catalog.add_table(locale(tag), table(entries));
}

#[test]
fn catalog_fallback_chain_and_translation_details() {
    let mut catalog = sample_catalog();
    let en = locale("en");
    let fr = locale("fr");
    let de = locale("de");
    let es = locale("es");
    assert_eq!(catalog.default_locale(), &en);
    assert_eq!(catalog.fallback_chain(&en), vec![en.clone()]);
    assert_eq!(catalog.fallback_chain(&es), vec![es.clone(), en.clone()]);

    let name = args(&[("name", "Ada")]);
    let translation = ok(catalog.translate(&en, "greet", &name));
    assert_eq!(
        translation,
        Translation {
            key: "greet".into(),
            requested_locale: en.clone(),
            locale_used: en.clone(),
            text: "Hello Ada".into(),
        }
    );
    assert!(!translation.used_fallback());

    let translation = ok(catalog.translate(&fr, "greet", &name));
    assert_eq!(translation.text, "Bonjour Ada");
    assert_eq!(translation.locale_used, fr);
    assert!(!translation.used_fallback());

    let translation = ok(catalog.translate(&fr, "only.en", &args(&[])));
    assert_eq!(translation.text, "EN only");
    assert_eq!(translation.locale_used, en);
    assert!(translation.used_fallback());

    let translation = ok(catalog.translate(&es, "greet", &name));
    assert_eq!(translation.text, "Hello Ada");
    assert_eq!(translation.locale_used, en);
    assert!(translation.used_fallback());

    ok(catalog.set_fallback(fr.clone(), &[de.clone(), en.clone()]));
    assert_eq!(
        catalog.fallback_chain(&fr),
        vec![fr.clone(), de.clone(), en.clone()]
    );
    let translation = ok(catalog.translate(&fr, "nur.de", &args(&[])));
    assert_eq!(translation.text, "Nur Deutsch");
    assert_eq!(translation.locale_used, de);
    assert_eq!(translation.requested_locale, fr);
    assert!(translation.used_fallback());
    let translation = ok(catalog.translate(&fr, "only.en", &args(&[])));
    assert_eq!(translation.locale_used, en);

    ok(catalog.set_fallback(es.clone(), &[fr.clone(), de.clone()]));
    assert_eq!(
        catalog.fallback_chain(&es),
        vec![es.clone(), fr.clone(), de.clone(), en.clone()]
    );

    assert_eq!(
        catalog.translate(&fr, "nope", &args(&[])).unwrap_err(),
        L10nError::MissingKey {
            key: "nope".into(),
            locale: "fr".into()
        }
    );
    assert_eq!(
        catalog.translate(&fr, "Bad Key", &args(&[])).unwrap_err(),
        L10nError::InvalidKey {
            key: "Bad Key".into()
        }
    );
    assert_eq!(catalog.translate_or_key(&fr, "greet", &name), "Bonjour Ada");
    assert_eq!(catalog.translate_or_key(&fr, "nope", &args(&[])), "nope");
    assert_eq!(catalog.translate_or_key(&fr, "greet", &args(&[])), "greet");
    assert!(catalog.has_key(&fr, "nur.de"));
    assert!(catalog.has_key(&fr, "only.en"));
    assert!(!catalog.has_key(&fr, "nope"));
}

#[test]
fn catalog_fallback_cycles_limits_and_clearing() {
    let mut catalog = sample_catalog();
    let en = locale("en");
    let fr = locale("fr");
    let de = locale("de");
    let es = locale("es");
    let aa = locale("aa");
    let bb = locale("bb");
    let cc = locale("cc");

    ok(catalog.set_fallback(es.clone(), &[fr.clone(), de.clone()]));
    // Direct cycle through stored chain: es -> fr, so fr -> es is rejected.
    assert_eq!(
        catalog
            .set_fallback(fr.clone(), std::slice::from_ref(&es))
            .unwrap_err(),
        L10nError::FallbackCycle {
            locale: "fr".into()
        }
    );
    assert_eq!(catalog.fallback_chain(&fr), vec![fr.clone(), en.clone()]);
    // es keeps its valid chain after the rejected attempt.
    assert_eq!(
        catalog.fallback_chain(&es),
        vec![es.clone(), fr.clone(), de.clone(), en.clone()]
    );

    ok(catalog.set_fallback(bb.clone(), std::slice::from_ref(&cc)));
    assert_eq!(
        catalog
            .set_fallback(cc.clone(), std::slice::from_ref(&bb))
            .unwrap_err(),
        L10nError::FallbackCycle {
            locale: "cc".into()
        }
    );
    // Self reference.
    assert_eq!(
        catalog
            .set_fallback(aa.clone(), std::slice::from_ref(&aa))
            .unwrap_err(),
        L10nError::FallbackCycle {
            locale: "aa".into()
        }
    );
    // The implicit fallback to the default locale participates in cycles.
    ok(catalog.set_fallback(aa.clone(), std::slice::from_ref(&en)));
    assert_eq!(
        catalog
            .set_fallback(en.clone(), std::slice::from_ref(&aa))
            .unwrap_err(),
        L10nError::FallbackCycle {
            locale: "en".into()
        }
    );
    // Transitive cycle: de -> fr is fine, then fr -> de is rejected.
    ok(catalog.set_fallback(de.clone(), std::slice::from_ref(&fr)));
    assert_eq!(
        catalog
            .set_fallback(fr.clone(), std::slice::from_ref(&de))
            .unwrap_err(),
        L10nError::FallbackCycle {
            locale: "fr".into()
        }
    );
    assert_eq!(
        catalog.fallback_chain(&de),
        vec![de.clone(), fr.clone(), en.clone()]
    );

    assert_eq!(
        catalog
            .set_fallback(locale("xx"), &[locale("yy"), locale("yy")])
            .unwrap_err(),
        L10nError::FallbackDuplicate {
            locale: "yy".into()
        }
    );
    let many: Vec<LocaleId> = ["la", "lb", "lc", "ld", "le", "lf", "lg", "lh", "li"]
        .into_iter()
        .map(locale)
        .collect();
    assert_eq!(
        catalog.set_fallback(fr.clone(), &many).unwrap_err(),
        L10nError::FallbackLimit {
            limit: MAX_FALLBACKS
        }
    );
    ok(catalog.set_fallback(locale("xx"), &many[..MAX_FALLBACKS]));
    assert_eq!(
        catalog.fallback_chain(&locale("xx")).len(),
        MAX_FALLBACKS + 2,
        "locale + explicit entries + default"
    );

    assert!(catalog.clear_fallback(&es));
    assert!(!catalog.clear_fallback(&es));
    assert_eq!(catalog.fallback_chain(&es), vec![es, en]);
}

#[test]
fn placeholders_substitution_escaping_and_no_recursive_expansion() {
    let mut catalog = Catalog::new(locale("en"));
    ok_add(
        &mut catalog,
        "en",
        &[
            ("greet", "Hello {name}!"),
            ("braces", "{{literal}} {name} {{{name}}} }} {{"),
            ("nested", "{a}"),
            ("empty", "x{empty}y"),
            ("multi", "{a}{b}{a}"),
            ("plain", "no placeholders"),
        ],
    );
    let en = locale("en");

    assert_eq!(
        ok(catalog.translate(&en, "greet", &args(&[("name", "Ada")]))).text,
        "Hello Ada!"
    );
    assert_eq!(
        ok(catalog.translate(&en, "braces", &args(&[("name", "Z")]))).text,
        "{literal} Z {Z} } {"
    );
    // Escaped braces never require an argument.
    assert_eq!(
        ok(catalog.translate(&en, "braces", &args(&[("name", "")]))).text,
        "{literal}  {} } {"
    );

    // Values are inserted verbatim and never rescanned.
    let nested = args(&[("a", "{name}"), ("name", "Ada")]);
    assert_eq!(ok(catalog.translate(&en, "nested", &nested)).text, "{name}");
    let nested = args(&[("a", "{{literal}}")]);
    assert_eq!(
        ok(catalog.translate(&en, "nested", &nested)).text,
        "{{literal}}"
    );
    let nested = args(&[("a", "{")]);
    assert_eq!(ok(catalog.translate(&en, "nested", &nested)).text, "{");

    assert_eq!(
        ok(catalog.translate(&en, "empty", &args(&[("empty", "")]))).text,
        "xy"
    );
    let multi = args(&[("a", "1"), ("b", "2")]);
    assert_eq!(ok(catalog.translate(&en, "multi", &multi)).text, "121");
    // Unused extra arguments are fine when valid.
    let extra = args(&[("a", "1"), ("b", "2"), ("unused", "ignored")]);
    assert_eq!(ok(catalog.translate(&en, "multi", &extra)).text, "121");
    assert_eq!(
        ok(catalog.translate(&en, "plain", &args(&[]))).text,
        "no placeholders"
    );
    assert!(!catalog
        .translate(&en, "plain", &args(&[]))
        .unwrap()
        .used_fallback());
}

#[test]
fn missing_arg_policies_and_placeholder_errors() {
    let malformed = [
        ("bad.empty", "{}"),
        ("bad.upper", "{Name}"),
        ("bad.dash", "{a-b}"),
        ("bad.open", "{a"),
        ("bad.close", "a } b"),
        ("bad.nested", "{a {b}"),
        ("bad.spaces", "{ a }"),
        ("bad.digit", "{1abc}"),
        ("bad.trail", "{"),
        ("bad.dot", "{a.b}"),
    ];
    let mut catalog = Catalog::new(locale("en"));
    let mut entries: Vec<(&str, &str)> =
        vec![("t", "{a} {b} {c}"), ("escaped", "{{b}}"), ("ok", "plain")];
    entries.extend_from_slice(&malformed);
    ok_add(&mut catalog, "en", &entries);
    let en = locale("en");
    assert_eq!(catalog.missing_arg_policy(), MissingArgPolicy::Error);

    let only_a = args(&[("a", "1")]);
    assert_eq!(
        catalog.translate(&en, "t", &only_a).unwrap_err(),
        L10nError::MissingArg {
            key: "t".into(),
            name: "b".into()
        }
    );

    catalog.set_missing_arg_policy(MissingArgPolicy::Keep);
    assert_eq!(catalog.missing_arg_policy(), MissingArgPolicy::Keep);
    assert_eq!(ok(catalog.translate(&en, "t", &only_a)).text, "1 {b} {c}");
    assert_eq!(
        ok(catalog.translate(&en, "t", &args(&[("a", "1"), ("b", "2"), ("c", "3")]))).text,
        "1 2 3"
    );
    // Missing argument inside a doubled-brace escape is not an argument.
    assert_eq!(
        ok(catalog.translate(&en, "escaped", &args(&[]))).text,
        "{b}"
    );

    catalog.set_missing_arg_policy(MissingArgPolicy::Empty);
    assert_eq!(ok(catalog.translate(&en, "t", &only_a)).text, "1  ");
    assert_eq!(ok(catalog.translate(&en, "t", &args(&[]))).text, "  ");

    // Malformed templates fail under every policy.
    for policy in [
        MissingArgPolicy::Error,
        MissingArgPolicy::Keep,
        MissingArgPolicy::Empty,
    ] {
        catalog.set_missing_arg_policy(policy);
        for (key, _) in &malformed {
            assert_eq!(
                catalog.translate(&en, key, &args(&[])).unwrap_err(),
                L10nError::BadPlaceholder {
                    key: (*key).to_string()
                },
                "{key} under {policy:?}"
            );
        }
        assert_eq!(ok(catalog.translate(&en, "ok", &args(&[]))).text, "plain");
    }
}

#[test]
fn arg_validation_rules() {
    let mut catalog = Catalog::new(locale("en"));
    ok_add(&mut catalog, "en", &[("t", "{a}"), ("plain", "plain")]);
    let en = locale("en");

    for bad in ["", "Upper", "1abc", "a-b", "a b", "a.b"] {
        assert_eq!(
            catalog
                .translate(&en, "plain", &args(&[(bad, "v")]))
                .unwrap_err(),
            L10nError::InvalidArgName {
                name: bad.to_string()
            },
            "{bad:?}"
        );
        // Even when the key is missing, argument validation runs first.
        assert_eq!(
            catalog
                .translate(&en, "missing.key", &args(&[(bad, "v")]))
                .unwrap_err(),
            L10nError::InvalidArgName {
                name: bad.to_string()
            }
        );
    }
    let too_long_name = "a".repeat(33);
    assert_eq!(
        catalog
            .translate(&en, "plain", &args(&[(too_long_name.as_str(), "v")]))
            .unwrap_err(),
        L10nError::InvalidArgName {
            name: too_long_name
        }
    );
    let max_name = "a".repeat(32);
    ok(catalog.translate(&en, "plain", &args(&[("_x1", "v"), ("a", "v")])));
    assert_eq!(
        ok(catalog.translate(&en, "t", &args(&[("a", "v"), (max_name.as_str(), "u")]))).text,
        "v"
    );

    let max_value = "v".repeat(MAX_ARG_VALUE_BYTES);
    assert_eq!(
        ok(catalog.translate(&en, "t", &args(&[("a", max_value.as_str())]))).text,
        max_value
    );
    let over = "v".repeat(MAX_ARG_VALUE_BYTES + 1);
    assert_eq!(
        catalog
            .translate(&en, "t", &args(&[("a", over.as_str())]))
            .unwrap_err(),
        L10nError::ArgTooLong {
            name: "a".into(),
            len: MAX_ARG_VALUE_BYTES + 1,
            max: MAX_ARG_VALUE_BYTES
        }
    );

    assert_eq!(
        catalog
            .translate_plural(&en, "t", 1, &args(&[("Bad", "v")]))
            .unwrap_err(),
        L10nError::InvalidArgName { name: "Bad".into() }
    );
    assert_eq!(
        catalog
            .translate_plural(&en, "plain", 1, &args(&[("a", over.as_str())]))
            .unwrap_err(),
        L10nError::ArgTooLong {
            name: "a".into(),
            len: MAX_ARG_VALUE_BYTES + 1,
            max: MAX_ARG_VALUE_BYTES
        }
    );
}

#[test]
fn translate_plural_rules_and_suffix_fallback() {
    let mut catalog = Catalog::new(locale("en"));
    ok_add(
        &mut catalog,
        "en",
        &[
            ("item.count.one", "{count} item"),
            ("item.count.other", "{count} items"),
            ("thing.other", "things"),
            ("only.one", "one only"),
            ("msg.one", "{name} has {count} apple"),
            ("msg.other", "{name} has {count} apples"),
        ],
    );
    ok_add(&mut catalog, "zh", &[("apple.other", "{count}个苹果")]);
    let en = locale("en");
    let zh = locale("zh");

    let translation = ok(catalog.translate_plural(&en, "item.count", 1, &args(&[])));
    assert_eq!(translation.text, "1 item");
    assert_eq!(translation.key, "item.count.one");
    assert_eq!(translation.locale_used, en);
    assert!(!translation.used_fallback());
    assert_eq!(translation.requested_locale, en);

    for (count, expected, key) in [
        (0, "0 items", "item.count.other"),
        (2, "2 items", "item.count.other"),
        (-1, "-1 items", "item.count.other"),
        (1_000_000, "1000000 items", "item.count.other"),
    ] {
        let translation = ok(catalog.translate_plural(&en, "item.count", count, &args(&[])));
        assert_eq!(translation.text, expected);
        assert_eq!(translation.key, key);
    }

    // Missing `.one` falls back to `.other` within the same locale.
    let translation = ok(catalog.translate_plural(&en, "thing", 1, &args(&[])));
    assert_eq!(translation.text, "things");
    assert_eq!(translation.key, "thing.other");

    // Missing `.other` is an error even if `.one` exists.
    assert_eq!(
        catalog
            .translate_plural(&en, "only", 2, &args(&[]))
            .unwrap_err(),
        L10nError::MissingKey {
            key: "only.other".into(),
            locale: "en".into()
        }
    );
    assert_eq!(
        catalog
            .translate_plural(&en, "missing", 1, &args(&[]))
            .unwrap_err(),
        L10nError::MissingKey {
            key: "missing.other".into(),
            locale: "en".into()
        }
    );
    assert_eq!(
        catalog
            .translate_plural(&en, "Bad Key", 1, &args(&[]))
            .unwrap_err(),
        L10nError::InvalidKey {
            key: "Bad Key".into()
        }
    );

    // Explicit `count` argument overrides the injected value; other args apply.
    let translation =
        ok(catalog.translate_plural(&en, "item.count", 1, &args(&[("count", "lots")])));
    assert_eq!(translation.text, "lots item");
    let translation = ok(catalog.translate_plural(&en, "msg", 1, &args(&[("name", "Bob")])));
    assert_eq!(translation.text, "Bob has 1 apple");
    let translation = ok(catalog.translate_plural(&en, "msg", 3, &args(&[("name", "Bob")])));
    assert_eq!(translation.text, "Bob has 3 apples");
    assert_eq!(
        catalog
            .translate_plural(&en, "msg", 3, &args(&[("count", "many")]))
            .unwrap_err(),
        L10nError::MissingArg {
            key: "msg.other".into(),
            name: "name".into()
        }
    );

    // `count` is only injected for plural lookups, not for translate().
    ok_add(&mut catalog, "en", &[("plain.count", "{count}")]);
    assert_eq!(
        catalog
            .translate(&en, "plain.count", &args(&[]))
            .unwrap_err(),
        L10nError::MissingArg {
            key: "plain.count".into(),
            name: "count".into()
        }
    );

    // zh uses the OtherOnly rule by default.
    assert_eq!(catalog.plural_category(&zh, 1), PluralCategory::Other);
    assert_eq!(catalog.plural_category(&en, 1), PluralCategory::One);
    assert_eq!(
        catalog.plural_category(&locale("ja"), 1),
        PluralCategory::Other
    );
    assert_eq!(
        catalog.plural_category(&locale("ko"), 0),
        PluralCategory::Other
    );
    let translation = ok(catalog.translate_plural(&zh, "apple", 1, &args(&[])));
    assert_eq!(translation.text, "1个苹果");
    assert_eq!(translation.key, "apple.other");
    assert_eq!(translation.locale_used, zh);
    let translation = ok(catalog.translate_plural(&zh, "apple", 5, &args(&[])));
    assert_eq!(translation.text, "5个苹果");
}

#[test]
fn plural_custom_rules_and_fallback_locales() {
    let mut catalog = Catalog::new(locale("en"));
    ok_add(
        &mut catalog,
        "en",
        &[
            ("z.zero", "none"),
            ("z.one", "{count} one"),
            ("z.two", "two"),
            ("z.other", "{count} many"),
            ("fruit.one", "1 fruit"),
            ("fruit.other", "{count} fruits"),
            ("item.count.one", "{count} item"),
            ("item.count.other", "{count} items"),
        ],
    );
    ok_add(&mut catalog, "fr", &[("fruit.other", "fruits (fr)")]);
    ok_add(
        &mut catalog,
        "zh",
        &[("box.one", "{count} box"), ("box.other", "{count} boxes")],
    );
    let en = locale("en");
    let fr = locale("fr");
    let zh = locale("zh");

    assert_eq!(catalog.plural_rule(&en), PluralRule::OneOther);
    catalog.set_plural_rule(en.clone(), PluralRule::ZeroOneTwoOther);
    assert_eq!(catalog.plural_rule(&en), PluralRule::ZeroOneTwoOther);
    assert_eq!(catalog.plural_rule(&locale("ru")), PluralRule::OneOther);
    assert_eq!(catalog.plural_rule(&locale("ja")), PluralRule::OtherOnly);
    assert_eq!(catalog.plural_category(&en, 0), PluralCategory::Zero);
    assert_eq!(catalog.plural_category(&en, 1), PluralCategory::One);
    assert_eq!(catalog.plural_category(&en, 2), PluralCategory::Two);
    assert_eq!(catalog.plural_category(&en, 3), PluralCategory::Other);
    assert_eq!(PluralCategory::Zero.suffix(), "zero");
    assert_eq!(PluralCategory::One.suffix(), "one");
    assert_eq!(PluralCategory::Two.suffix(), "two");
    assert_eq!(PluralCategory::Few.suffix(), "few");
    assert_eq!(PluralCategory::Many.suffix(), "many");
    assert_eq!(PluralCategory::Other.suffix(), "other");

    for (count, expected, key) in [
        (0, "none", "z.zero"),
        (1, "1 one", "z.one"),
        (2, "two", "z.two"),
        (5, "5 many", "z.other"),
        (-1, "-1 many", "z.other"),
    ] {
        let translation = ok(catalog.translate_plural(&en, "z", count, &args(&[])));
        assert_eq!(translation.text, expected, "count {count}");
        assert_eq!(translation.key, key);
    }
    // Missing `.zero` falls back to `.other`.
    let mut table_en = catalog.table(&en).unwrap().clone();
    table_en.remove("z.zero");
    catalog.add_table(en.clone(), table_en);
    let translation = ok(catalog.translate_plural(&en, "z", 0, &args(&[])));
    assert_eq!(translation.text, "0 many");
    assert_eq!(translation.key, "z.other");

    // Rule override on a normally OtherOnly language.
    catalog.set_plural_rule(zh.clone(), PluralRule::OneOther);
    let translation = ok(catalog.translate_plural(&zh, "box", 1, &args(&[])));
    assert_eq!(translation.text, "1 box");
    assert_eq!(translation.key, "box.one");
    let translation = ok(catalog.translate_plural(&zh, "box", 2, &args(&[])));
    assert_eq!(translation.text, "2 boxes");

    // Fallback locale supplies missing plural forms and records the fallback.
    let translation = ok(catalog.translate_plural(&fr, "item.count", 1, &args(&[])));
    assert_eq!(translation.text, "1 item");
    assert_eq!(translation.key, "item.count.one");
    assert_eq!(translation.locale_used, en);
    assert_eq!(translation.requested_locale, fr);
    assert!(translation.used_fallback());
    let translation = ok(catalog.translate_plural(&fr, "item.count", 4, &args(&[])));
    assert_eq!(translation.text, "4 items");
    assert_eq!(translation.locale_used, en);

    // The locale's own `.other` wins over the default locale's `.one`.
    let translation = ok(catalog.translate_plural(&fr, "fruit", 1, &args(&[])));
    assert_eq!(translation.text, "fruits (fr)");
    assert_eq!(translation.key, "fruit.other");
    assert_eq!(translation.locale_used, fr);
    assert!(!translation.used_fallback());
    let translation = ok(catalog.translate_plural(&fr, "fruit", 2, &args(&[])));
    assert_eq!(translation.text, "fruits (fr)");
}

#[test]
fn unicode_roundtrip_and_catalog_table_management() {
    let texts = [
        ("menu.file", "文件"),
        ("menu.edit", "編集 🎏"),
        ("greet", "こんにちは、{name}さん！"),
        ("accents", "Café déjà vu — «guillemets»"),
        ("rtl", "مرحبا {name}"),
    ];
    let table = table(&texts);
    let text = ok(table.try_to_text());
    assert_eq!(ok(LocalizationTable::from_text(&text)), table);

    let en = locale("en");
    let ja = locale("ja");
    let mut catalog = Catalog::new(en.clone());
    assert_eq!(catalog.add_table(en.clone(), table.clone()), None);
    let mut ja_table = LocalizationTable::new();
    ok(ja_table.insert("menu.file", "ファイル"));
    ok(ja_table.insert("greet", "{name}さん、こんにちは！"));
    assert_eq!(catalog.add_table(ja.clone(), ja_table.clone()), None);
    let old = catalog.add_table(ja.clone(), ja_table);
    assert!(old.is_some());
    assert_eq!(catalog.locales(), vec![&en, &ja]);
    assert_eq!(catalog.table(&en), Some(&table));
    assert_eq!(catalog.table(&locale("fr")), None);

    let ja_args = args(&[("name", "アダ")]);
    let translation = ok(catalog.translate(&ja, "greet", &ja_args));
    assert_eq!(translation.text, "アダさん、こんにちは！");
    assert_eq!(translation.locale_used, ja);
    // ja table lacks menu.edit, so the default en table supplies it.
    let translation = ok(catalog.translate(&ja, "menu.edit", &ja_args));
    assert_eq!(translation.text, "編集 🎏");
    assert_eq!(translation.locale_used, en);
    assert!(translation.used_fallback());
    let world_args = args(&[("name", "世界")]);
    let translation = ok(catalog.translate(&ja, "menu.edit", &world_args));
    assert_eq!(translation.text, "編集 🎏");
    assert_eq!(
        catalog.translate_or_key(&ja, "menu.file", &world_args),
        "ファイル"
    );
    assert_eq!(
        catalog.translate_or_key(&ja, "absent.key", &world_args),
        "absent.key"
    );

    let expected = catalog.table(&ja).unwrap().clone();
    assert_eq!(catalog.remove_table(&ja), Some(expected));
    assert_eq!(catalog.remove_table(&ja), None);
    assert_eq!(catalog.locales(), vec![&en]);
    let translation = ok(catalog.translate(&ja, "greet", &world_args));
    assert_eq!(translation.text, "こんにちは、世界さん！");
    assert_eq!(translation.locale_used, en);
    assert!(translation.used_fallback());
}
