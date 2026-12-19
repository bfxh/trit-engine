//! ModHost integration tests: scanning, ordering, governance, budgets, determinism and
//! compatibility manifests, all through real temp mod packages and real scripts.

mod common;

use std::fs;
use std::path::Path;

use common::{script_manifest, write_mod, write_simple_mod, TempDir};
use trit_kernel::Tick;
use trit_mod::{
    ApiVersion, Budgets, Command, CommandOrigin, Compatibility, DiagCode, Fingerprint, Hook,
    HostConfig, LoadError, Mismatch, ModHost, ModId, QueuedCommand, Value,
};

fn id(text: &str) -> ModId {
    ModId::parse(text).unwrap()
}

fn cfg() -> HostConfig {
    HostConfig::new(ApiVersion::new(1, 0, 0))
}

fn codes(err: &LoadError) -> Vec<DiagCode> {
    err.diagnostics.iter().map(|d| d.code).collect()
}

fn order(host: &ModHost) -> Vec<String> {
    host.mods().iter().map(|info| info.id.to_string()).collect()
}

fn signals(commands: &[QueuedCommand]) -> Vec<&str> {
    commands
        .iter()
        .filter_map(|queued| match &queued.command {
            Command::EmitSignal(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn loads_in_stable_order_runs_on_load_once_and_ticks_runtime_mods_only() {
    let temp = TempDir::new("order");
    // An unrelated directory without mod.toml is ignored.
    temp.mkdir("not-a-mod");
    write_mod(
        &temp,
        "boot",
        &script_manifest("zz:boot", "1.0.0", "world", ""),
        r#"
        fn on_load {
            runs = 1
            emit signal(text = "boot")
        }
        fn on_tick {
            emit signal(text = "world-phase-must-not-tick")
        }
        "#,
    );
    write_mod(
        &temp,
        "rt",
        &script_manifest("aa:rt", "1.0.0", "runtime", ""),
        r#"
        fn on_load { n = 1 seen = 0 }
        fn on_tick {
            n = n + 1
            seen = tick
        }
        "#,
    );
    write_mod(
        &temp,
        "late",
        &script_manifest("yy:late", "1.0.0", "runtime", ""),
        "fn on_load { a = 1 }",
    );
    write_mod(
        &temp,
        "dependent",
        &script_manifest(
            "mm:rt",
            "1.0.0",
            "runtime",
            "[dependencies]\n\"yy:late\" = \"*\"\n",
        ),
        r#"
        fn on_load { a = 1 }
        fn on_tick { emit signal(text = "mm") }
        "#,
    );

    let mut host = ModHost::load(temp.path(), &cfg()).expect("load");
    // Phase first (world beats runtime even with a later id), then id among ready mods;
    // yy:late precedes its dependent mm:rt.
    assert_eq!(order(&host), vec!["zz:boot", "aa:rt", "yy:late", "mm:rt"]);
    assert!(host.mods().iter().all(|info| info.active));
    assert!(host.diagnostics().is_empty());
    assert_eq!(host.api(), ApiVersion::new(1, 0, 0));
    assert_eq!(host.budgets(), &Budgets::default());
    assert_eq!(
        host.get(&id("zz:boot")).unwrap().optional_enabled,
        Vec::<ModId>::new()
    );
    assert!(host.get(&id("nope:none")).is_none());

    // on_load ran once per mod; commands carry Tick(0) and Hook::Load.
    let loaded = host.drain_commands();
    assert_eq!(signals(&loaded), vec!["boot"]);
    assert_eq!(
        loaded[0].origin,
        CommandOrigin {
            tick: Tick(0),
            hook: Hook::Load,
            mod_id: id("zz:boot"),
            sequence: 0,
        }
    );
    assert_eq!(host.variable(&id("zz:boot"), "runs"), Some(&Value::Int(1)));

    host.tick(Tick(1));
    host.tick(Tick(2));
    let ticked = host.drain_commands();
    // Only runtime-phase mods run on_tick; the world-phase mod's on_tick never fires.
    assert_eq!(signals(&ticked), vec!["mm", "mm"]);
    assert_eq!(ticked[0].origin.tick, Tick(1));
    assert_eq!(ticked[0].origin.hook, Hook::Tick);
    assert_eq!(ticked[0].origin.mod_id, id("mm:rt"));
    assert_eq!(ticked[1].origin.tick, Tick(2));
    assert_eq!(ticked[1].origin.sequence, 0);

    // Persistent variables: on_load ran only once (1 + two ticks = 3, not 4).
    assert_eq!(host.variable(&id("aa:rt"), "n"), Some(&Value::Int(3)));
    assert_eq!(host.variable(&id("aa:rt"), "seen"), Some(&Value::Int(2)));
    assert_eq!(host.variable(&id("zz:boot"), "runs"), Some(&Value::Int(1)));
    assert_eq!(host.variable(&id("aa:rt"), "missing"), None);
    assert_eq!(host.variable(&id("no:such"), "n"), None);
    assert!(host.diagnostics().is_empty());
    assert!(host.drain_commands().is_empty());
}

#[test]
fn on_load_commands_and_variables_survive_ticks() {
    let temp = TempDir::new("load-once");
    write_simple_mod(
        &temp,
        "counter",
        "demo:counter",
        "1.0.0",
        "runtime",
        r#"
        fn on_load {
            count = 10
            emit signal(text = "started")
        }
        fn on_tick {
            count = count + 1
            if tick == 3 {
                emit signal(text = "three")
            }
        }
        "#,
    );
    let mut host = ModHost::load(temp.path(), &cfg()).unwrap();
    assert_eq!(signals(host.queued_commands()), vec!["started"]);
    host.tick(Tick(1));
    host.tick(Tick(2));
    assert!(host.queued_commands().len() == 1, "no tick commands yet");
    host.tick(Tick(3));
    assert_eq!(signals(host.queued_commands()), vec!["started", "three"]);
    assert_eq!(
        host.variable(&id("demo:counter"), "count"),
        Some(&Value::Int(13))
    );
    let drained = host.drain_commands();
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[1].origin.tick, Tick(3));
    assert_eq!(drained[1].command, Command::EmitSignal("three".to_owned()));
}

#[test]
fn optional_dependency_enables_only_when_present_and_compatible() {
    let user_manifest = script_manifest(
        "aa:user",
        "1.0.0",
        "runtime",
        "[optional]\n\"zz:lib\" = \"^1.0\"\n",
    );
    let user_script = "fn on_load { emit signal(text = \"user\") }";

    // Absent: loads, optional inactive, no edge.
    let alone = TempDir::new("opt-absent");
    write_mod(&alone, "user", &user_manifest, user_script);
    let host = ModHost::load(alone.path(), &cfg()).unwrap();
    assert_eq!(order(&host), vec!["aa:user"]);
    assert!(host
        .get(&id("aa:user"))
        .unwrap()
        .optional_enabled
        .is_empty());

    // Present and compatible: enabled, adds a load-order edge (zz:lib before aa:user).
    let compat = TempDir::new("opt-compat");
    write_mod(&compat, "user", &user_manifest, user_script);
    write_simple_mod(
        &compat,
        "lib",
        "zz:lib",
        "1.4.2",
        "runtime",
        "fn on_load { }",
    );
    let host = ModHost::load(compat.path(), &cfg()).unwrap();
    assert_eq!(order(&host), vec!["zz:lib", "aa:user"]);
    assert_eq!(
        host.get(&id("aa:user")).unwrap().optional_enabled,
        vec![id("zz:lib")]
    );
    assert!(host.get(&id("zz:lib")).unwrap().optional_enabled.is_empty());

    // Present but incompatible: optional inactive (not an error), no edge.
    let incompatible = TempDir::new("opt-incompat");
    write_mod(&incompatible, "user", &user_manifest, user_script);
    write_simple_mod(
        &incompatible,
        "lib",
        "zz:lib",
        "2.0.0",
        "runtime",
        "fn on_load { }",
    );
    let host = ModHost::load(incompatible.path(), &cfg()).unwrap();
    assert_eq!(order(&host), vec!["aa:user", "zz:lib"]);
    assert!(host
        .get(&id("aa:user"))
        .unwrap()
        .optional_enabled
        .is_empty());
    assert!(host.mods().iter().all(|info| info.active));
}

#[test]
fn rejects_missing_dependencies_and_version_mismatches() {
    let temp = TempDir::new("deps");
    write_mod(
        &temp,
        "needy",
        &script_manifest(
            "a:needy",
            "1.0.0",
            "runtime",
            "[dependencies]\n\"absent:lib\" = \"*\"\n\"b:lib\" = \">=2.0,<3.0\"\n",
        ),
        "fn on_load { }",
    );
    write_simple_mod(&temp, "lib", "b:lib", "1.2.0", "runtime", "fn on_load { }");
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    let found: Vec<DiagCode> = codes(&err);
    assert!(found.contains(&DiagCode::MissingDependency), "{err}");
    assert!(found.contains(&DiagCode::VersionMismatch), "{err}");
    let missing = err
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::MissingDependency)
        .unwrap();
    assert_eq!(missing.mod_id, Some(id("a:needy")));
    assert!(missing.message.contains("absent:lib"), "{missing}");
    let mismatch = err
        .diagnostics
        .iter()
        .find(|d| d.code == DiagCode::VersionMismatch)
        .unwrap();
    assert_eq!(mismatch.mod_id, Some(id("a:needy")));
    assert!(
        mismatch.message.contains("b:lib") && mismatch.message.contains("1.2.0"),
        "{mismatch}"
    );
    let text = err.to_string();
    assert!(
        text.contains("missing_dependency") && text.contains("version_mismatch"),
        "{text}"
    );

    // Satisfied version loads in dependency-first order.
    let ok = TempDir::new("deps-ok");
    write_mod(
        &ok,
        "needy",
        &script_manifest(
            "a:needy",
            "1.0.0",
            "runtime",
            "[dependencies]\n\"b:lib\" = \">=2.0,<3.0\"\n",
        ),
        "fn on_load { }",
    );
    write_simple_mod(&ok, "lib", "b:lib", "2.5.0", "runtime", "fn on_load { }");
    let host = ModHost::load(ok.path(), &cfg()).unwrap();
    assert_eq!(order(&host), vec!["b:lib", "a:needy"]);
}

#[test]
fn rejects_conflicts_cycles_duplicates_and_unhostable_kinds() {
    // Conflict
    let temp = TempDir::new("conflict");
    write_mod(
        &temp,
        "a",
        &script_manifest(
            "a:mod",
            "1.0.0",
            "runtime",
            "[conflicts]\n\"b:old\" = \"^1.0\"\n",
        ),
        "fn on_load { }",
    );
    write_simple_mod(&temp, "b", "b:old", "1.5.0", "runtime", "fn on_load { }");
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::Conflict]);
    assert_eq!(err.diagnostics[0].mod_id, Some(id("a:mod")));
    assert!(err.diagnostics[0].message.contains("b:old"), "{err}");

    let ok = TempDir::new("conflict-ok");
    write_mod(
        &ok,
        "a",
        &script_manifest(
            "a:mod",
            "1.0.0",
            "runtime",
            "[conflicts]\n\"b:old\" = \"^1.0\"\n",
        ),
        "fn on_load { }",
    );
    write_simple_mod(&ok, "b", "b:old", "2.0.0", "runtime", "fn on_load { }");
    assert_eq!(
        order(&ModHost::load(ok.path(), &cfg()).unwrap()),
        vec!["a:mod", "b:old"]
    );

    // Cycle
    let temp = TempDir::new("cycle");
    write_mod(
        &temp,
        "a",
        &script_manifest(
            "a:one",
            "1.0.0",
            "runtime",
            "[dependencies]\n\"b:two\" = \"*\"\n",
        ),
        "fn on_load { }",
    );
    write_mod(
        &temp,
        "b",
        &script_manifest(
            "b:two",
            "1.0.0",
            "runtime",
            "[dependencies]\n\"a:one\" = \"*\"\n",
        ),
        "fn on_load { }",
    );
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::Cycle]);
    assert!(
        err.diagnostics[0]
            .message
            .contains("a:one -> b:two -> a:one"),
        "{err}"
    );

    // Duplicate id across two directories
    let temp = TempDir::new("duplicate");
    write_simple_mod(&temp, "one", "a:dup", "1.0.0", "runtime", "fn on_load { }");
    write_simple_mod(&temp, "two", "a:dup", "1.1.0", "runtime", "fn on_load { }");
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(
        codes(&err),
        vec![DiagCode::DuplicateId, DiagCode::DuplicateId]
    );
    assert!(err
        .diagnostics
        .iter()
        .all(|d| d.mod_id == Some(id("a:dup"))));

    // Unhostable kinds (data / native) parse but are rejected with a clear diagnostic.
    let temp = TempDir::new("kind");
    temp.write_package(
        "data_mod",
        &[
            (
                "mod.toml",
                "id = \"example:data\"\nversion = \"1.0.0\"\nkind = \"data\"\napi = \"trit-1.0\"\nside = \"server\"\nauthority = \"server\"\ndeterminism = \"D1\"\nload_phase = \"data\"\nentry = { data = \"data/\" }\n",
            ),
            ("data/info.toml", "x = 1\n"),
        ],
    );
    temp.write_package(
        "native_mod",
        &[(
            "mod.toml",
            "id = \"example:native\"\nversion = \"1.0.0\"\nkind = \"native\"\napi = \"trit-1.0\"\nside = \"server\"\nauthority = \"server\"\ndeterminism = \"D1\"\nload_phase = \"runtime\"\nentry = \"lib/thing.so\"\n",
        )],
    );
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(
        codes(&err),
        vec![DiagCode::UnsupportedKind, DiagCode::UnsupportedKind]
    );
    assert!(
        err.diagnostics
            .iter()
            .all(|d| d.message.contains("not hostable")),
        "{err}"
    );
    assert!(err
        .diagnostics
        .iter()
        .any(|d| d.mod_id == Some(id("example:data"))));
    assert!(err
        .diagnostics
        .iter()
        .any(|d| d.mod_id == Some(id("example:native"))));
}

#[test]
fn rejects_incompatible_api_and_denied_capabilities() {
    // API mismatch
    let temp = TempDir::new("api");
    let api2_manifest = "id = \"example:future\"\nversion = \"1.0.0\"\nkind = \"script\"\napi = \"trit-2.0\"\nside = \"both\"\nauthority = \"server\"\ndeterminism = \"D1\"\nload_phase = \"runtime\"\nentry = { script = \"scripts/main.trit\" }\n";
    write_mod(&temp, "future", api2_manifest, "fn on_load { }");
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::ApiIncompatible]);
    assert!(
        err.diagnostics[0].message.contains("trit-2.0")
            && err.diagnostics[0].message.contains("trit-1.0.0"),
        "{err}"
    );
    // Host 2.x accepts a trit-2.0 mod (trit-2.0 means same major, minor >= 0).
    let host2 = HostConfig::new(ApiVersion::new(2, 3, 0));
    assert_eq!(
        order(&ModHost::load(temp.path(), &host2).unwrap()),
        vec!["example:future"]
    );

    // Capability allowlist
    let temp = TempDir::new("caps");
    write_mod(
        &temp,
        "mod",
        &script_manifest(
            "example:caps",
            "1.0.0",
            "runtime",
            "[capabilities]\nread = [\"world.zone\", \"world.entity\"]\nwrite = [\"world.entity.command\"]\n",
        ),
        "fn on_load { }",
    );
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::CapabilityDenied; 3], "{err}");
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.message.contains("world.entity.command")),
        "{err}"
    );

    let partial = cfg().allow("world.zone").allow("world.entity");
    let err = ModHost::load(temp.path(), &partial).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::CapabilityDenied]);
    assert!(
        err.diagnostics[0].message.contains("world.entity.command"),
        "{err}"
    );

    let full = cfg()
        .allow("world.zone")
        .allow("world.entity")
        .allow("world.entity.command");
    let host = ModHost::load(temp.path(), &full).unwrap();
    let info = host.get(&id("example:caps")).unwrap();
    assert!(info.capabilities.read.contains("world.zone"));
    assert!(info.capabilities.write.contains("world.entity.command"));
    assert_eq!(info.capabilities.read.len(), 2);
}

#[test]
fn rejects_entry_escapes_missing_files_and_non_regular_entries() {
    // Lexical escape is already rejected by the manifest parser and surfaces as ManifestInvalid.
    for entry in [
        "\"../outside.trit\"",
        "\"/etc/passwd\"",
        "{ script = \"scripts/../../x.trit\" }",
    ] {
        let temp = TempDir::new("escape-lexical");
        let manifest = script_manifest("a:mod", "1.0.0", "runtime", "").replace(
            "entry = { script = \"scripts/main.trit\" }",
            &format!("entry = {entry}"),
        );
        temp.write_package(
            "mod",
            &[
                ("mod.toml", &manifest),
                ("scripts/main.trit", "fn on_load { }"),
            ],
        );
        let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
        assert_eq!(
            codes(&err),
            vec![DiagCode::ManifestInvalid],
            "{entry}: {err}"
        );
        assert!(
            err.diagnostics[0].message.contains("invalid_path"),
            "{entry}: {err}"
        );
    }

    // Missing script file.
    let temp = TempDir::new("missing-script");
    let manifest = script_manifest("a:mod", "1.0.0", "runtime", "")
        .replace("scripts/main.trit", "scripts/missing.trit");
    temp.write_package(
        "mod",
        &[
            ("mod.toml", &manifest),
            ("scripts/main.trit", "fn on_load { }"),
        ],
    );
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::EntryPath]);
    assert_eq!(err.diagnostics[0].mod_id, Some(id("a:mod")));
    assert!(
        err.diagnostics[0].message.contains("scripts/missing.trit"),
        "{err}"
    );

    // Script entry that is a directory, not a regular file.
    let temp = TempDir::new("dir-script");
    temp.write_package(
        "mod",
        &[
            (
                "mod.toml",
                &script_manifest("a:mod", "1.0.0", "runtime", ""),
            ),
            ("scripts/main.trit/inside.txt", "not a script"),
        ],
    );
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::EntryPath]);
    assert!(err.diagnostics[0].message.contains("directory"), "{err}");

    // Missing data entry and lexical data escape.
    let temp = TempDir::new("missing-data");
    let manifest = script_manifest("a:mod", "1.0.0", "runtime", "").replace(
        "entry = { script = \"scripts/main.trit\" }",
        "entry = { script = \"scripts/main.trit\", data = \"data/\" }",
    );
    temp.write_package(
        "mod",
        &[
            ("mod.toml", &manifest),
            ("scripts/main.trit", "fn on_load { }"),
        ],
    );
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::EntryPath]);
    assert!(err.diagnostics[0].message.contains("entry.data"), "{err}");

    let manifest_escape = manifest.replace("data/", "data/../secrets");
    let temp = TempDir::new("escape-data");
    temp.write_package(
        "mod",
        &[
            ("mod.toml", &manifest_escape),
            ("scripts/main.trit", "fn on_load { }"),
        ],
    );
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::ManifestInvalid]);
    assert!(err.diagnostics[0].message.contains("invalid_path"), "{err}");

    // Valid script + data directory loads.
    let temp = TempDir::new("good-data");
    temp.write_package(
        "mod",
        &[
            ("mod.toml", &manifest),
            (
                "scripts/main.trit",
                "fn on_load { emit signal(text = \"ok\") }",
            ),
            ("data/info.txt", "payload"),
        ],
    );
    let host = ModHost::load(temp.path(), &cfg()).unwrap();
    assert_eq!(signals(host.queued_commands()), vec!["ok"]);

    // Symlink escape (skipped when the OS refuses to create symlinks, e.g. unprivileged Windows).
    let temp = TempDir::new("escape-symlink");
    let outside = temp.write_file(
        "outside.trit",
        "fn on_load { emit signal(text = \"escaped\") }",
    );
    temp.write_package(
        "mod",
        &[(
            "mod.toml",
            &script_manifest("a:mod", "1.0.0", "runtime", ""),
        )],
    );
    fs::create_dir_all(temp.path().join("mod/scripts")).unwrap();
    let link = temp.path().join("mod/scripts/main.trit");
    if try_symlink_file(&outside, &link) {
        // Scanning `temp.path()` sees the `mod` package; its entry resolves outside the package.
        let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
        assert_eq!(codes(&err), vec![DiagCode::EntryPath], "{err}");
        assert!(
            err.diagnostics[0]
                .message
                .contains("escapes the mod directory"),
            "{err}"
        );
    }
}

fn try_symlink_file(original: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(original, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(original, link).is_ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (original, link);
        false
    }
}

#[test]
fn bad_scripts_disable_only_that_mod_while_good_mods_continue() {
    let good_script =
        "fn on_load { emit signal(text = \"ok\") }\nfn on_tick { emit signal(text = \"ok\") }";

    // Syntax error: the bad mod is disabled with a diagnostic; the good mod loads and runs.
    let temp = TempDir::new("bad-script");
    write_simple_mod(
        &temp,
        "bad",
        "a:bad",
        "1.0.0",
        "runtime",
        "fn on_load {\n  x = \n}",
    );
    write_simple_mod(&temp, "good", "z:good", "1.0.0", "runtime", good_script);
    let mut host = ModHost::load(temp.path(), &cfg()).unwrap();
    assert_eq!(order(&host), vec!["a:bad", "z:good"]);
    assert!(!host.get(&id("a:bad")).unwrap().active);
    assert!(host.get(&id("z:good")).unwrap().active);
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].mod_id, Some(id("a:bad")));
    assert_eq!(host.diagnostics()[0].code, DiagCode::ScriptCompile);
    assert!(
        host.diagnostics()[0].message.contains("line 3"),
        "{}",
        host.diagnostics()[0]
    );
    assert_eq!(signals(host.queued_commands()), vec!["ok"]);
    host.drain_commands();
    host.tick(Tick(1));
    assert_eq!(signals(host.queued_commands()), vec!["ok"]);
    assert_eq!(host.diagnostics().len(), 1);
    // Disabled mods still show up in the compatibility manifest.
    assert!(host
        .compatibility()
        .mods
        .iter()
        .any(|m| m.id == id("a:bad")));

    // Semantically bad script (reads a variable nobody assigns): compile-disabled too.
    let temp = TempDir::new("bad-var");
    write_simple_mod(
        &temp,
        "bad",
        "a:bad",
        "1.0.0",
        "runtime",
        "fn on_load { x = missing + 1 }",
    );
    write_simple_mod(&temp, "good", "z:good", "1.0.0", "runtime", good_script);
    let host = ModHost::load(temp.path(), &cfg()).unwrap();
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].code, DiagCode::ScriptCompile);
    assert!(
        host.diagnostics()[0].message.contains("never assigned"),
        "{}",
        host.diagnostics()[0]
    );
    assert!(!host.get(&id("a:bad")).unwrap().active);
    assert_eq!(signals(host.queued_commands()), vec!["ok"]);

    // Non-UTF-8 script: compile-disabled, the good mod still runs.
    let temp = TempDir::new("non-utf8-script");
    temp.write_package(
        "bad",
        &[
            (
                "mod.toml",
                &script_manifest("a:bad", "1.0.0", "runtime", ""),
            ),
            ("scripts/main.trit", ""),
        ],
    );
    fs::write(
        temp.path().join("bad/scripts/main.trit"),
        [0xff, 0xfe, 0x00],
    )
    .unwrap();
    write_simple_mod(&temp, "good", "z:good", "1.0.0", "runtime", good_script);
    let host = ModHost::load(temp.path(), &cfg()).unwrap();
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].code, DiagCode::ScriptCompile);
    assert!(
        host.diagnostics()[0].message.contains("UTF-8"),
        "{}",
        host.diagnostics()[0]
    );
    assert!(!host.get(&id("a:bad")).unwrap().active);
    assert_eq!(signals(host.queued_commands()), vec!["ok"]);

    // Manifest syntax error and governance problems still reject the whole load.
    let temp = TempDir::new("bad-manifest");
    temp.write_package("mod", &[("mod.toml", "id = \"a:bad\"\nversion = \n")]);
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::ManifestInvalid], "{err}");

    // Missing required field in manifest.
    let temp = TempDir::new("incomplete-manifest");
    temp.write_package(
        "mod",
        &[("mod.toml", "id = \"a:bad\"\nversion = \"1.0.0\"\n")],
    );
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::ManifestInvalid]);
    assert!(
        err.diagnostics[0]
            .message
            .contains("missing required field"),
        "{err}"
    );

    // Non-UTF-8 manifest.
    let temp = TempDir::new("non-utf8-manifest");
    temp.mkdir("mod");
    fs::write(temp.path().join("mod/mod.toml"), [0xff, 0xfe]).unwrap();
    let err = ModHost::load(temp.path(), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::ManifestRead], "{err}");

    // Non-existent root.
    let temp = TempDir::new("no-root");
    let err = ModHost::load(&temp.path().join("does-not-exist"), &cfg()).unwrap_err();
    assert_eq!(codes(&err), vec![DiagCode::ScanFailed], "{err}");

    // Empty directory is a valid empty host.
    let empty = TempDir::new("empty-root");
    let host = ModHost::load(empty.path(), &cfg()).unwrap();
    assert!(host.mods().is_empty());
    assert!(host.compatibility().mods.is_empty());
}

#[test]
fn compile_budget_overruns_disable_only_the_offending_mod() {
    // String literal length limit.
    let temp = TempDir::new("budget-string");
    let budgets = Budgets {
        max_value_len: 5,
        ..Budgets::default()
    };
    write_simple_mod(
        &temp,
        "bad",
        "a:long",
        "1.0.0",
        "runtime",
        "fn on_load { emit signal(text = \"123456\") }",
    );
    write_simple_mod(
        &temp,
        "good",
        "z:good",
        "1.0.0",
        "runtime",
        "fn on_load { emit signal(text = \"ok\") }",
    );
    let host = ModHost::load(temp.path(), &cfg().with_budgets(budgets)).unwrap();
    assert!(!host.get(&id("a:long")).unwrap().active);
    assert!(host.get(&id("z:good")).unwrap().active);
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].code, DiagCode::ScriptCompile);
    assert!(
        host.diagnostics()[0].message.contains("string literal"),
        "{}",
        host.diagnostics()[0]
    );
    assert_eq!(signals(host.queued_commands()), vec!["ok"]);

    // Variable count, variable name length and source size limits.
    let cases = [
        (
            Budgets {
                max_variables: 1,
                ..Budgets::default()
            },
            "fn on_load { a = 1 b = 2 }",
            "too many variables",
        ),
        (
            Budgets {
                max_variable_name_len: 3,
                ..Budgets::default()
            },
            "fn on_load { long = 1 }",
            "variable name",
        ),
        (
            Budgets {
                max_source_bytes: 19,
                ..Budgets::default()
            },
            "fn on_load { a = 1 }",
            "source is",
        ),
    ];
    for (index, (budgets, bad_script, needle)) in cases.into_iter().enumerate() {
        let temp = TempDir::new(&format!("budget-case-{index}"));
        // The good mod stays within every one of these limits.
        write_simple_mod(&temp, "bad", "a:bad", "1.0.0", "runtime", bad_script);
        write_simple_mod(
            &temp,
            "good",
            "z:good",
            "1.0.0",
            "runtime",
            "fn on_load { }",
        );
        let host = ModHost::load(temp.path(), &cfg().with_budgets(budgets)).unwrap();
        assert!(!host.get(&id("a:bad")).unwrap().active, "{needle}");
        assert!(host.get(&id("z:good")).unwrap().active, "{needle}");
        assert_eq!(host.diagnostics().len(), 1, "{needle}");
        assert_eq!(host.diagnostics()[0].code, DiagCode::ScriptCompile);
        assert!(
            host.diagnostics()[0].message.contains(needle),
            "{}",
            host.diagnostics()[0]
        );
    }
}

#[test]
fn div_zero_disables_only_the_bad_mod_and_drops_its_staged_commands() {
    let temp = TempDir::new("div-zero");
    write_mod(
        &temp,
        "bad",
        &script_manifest("aa:bad", "1.0.0", "runtime", ""),
        r#"
        fn on_load { z = 0 }
        fn on_tick {
            emit signal(text = "dropped")
            x = 10 / z
        }
        "#,
    );
    write_simple_mod(
        &temp,
        "good",
        "zz:good",
        "1.0.0",
        "runtime",
        r#"
        fn on_load { count = 0 }
        fn on_tick {
            count = count + 1
            emit signal(text = "good")
        }
        "#,
    );
    let mut host = ModHost::load(temp.path(), &cfg()).unwrap();
    assert!(host.mods().iter().all(|info| info.active));
    host.tick(Tick(1));
    assert_eq!(signals(host.queued_commands()), vec!["good"]);
    assert!(!host.get(&id("aa:bad")).unwrap().active);
    assert!(host.get(&id("zz:good")).unwrap().active);
    assert_eq!(host.diagnostics().len(), 1);
    let diagnostic = &host.diagnostics()[0];
    assert_eq!(diagnostic.mod_id, Some(id("aa:bad")));
    assert_eq!(diagnostic.code, DiagCode::DivisionByZero);
    assert!(
        diagnostic.message.contains("on_tick at tick 1"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.message.contains("division by zero"),
        "{diagnostic}"
    );

    // The disabled mod never runs again (no second diagnostic), the good mod keeps running.
    host.tick(Tick(2));
    assert_eq!(signals(host.queued_commands()), vec!["good", "good"]);
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.variable(&id("zz:good"), "count"), Some(&Value::Int(2)));

    // It is still listed in the compatibility manifest.
    let compat = host.compatibility();
    assert_eq!(
        compat
            .mods
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["aa:bad", "zz:good"]
    );
}

#[test]
fn instruction_and_stack_budget_traps_disable_the_mod_and_others_continue() {
    // Instruction budget: an endless loop is cut off; the good mod still emits.
    let temp = TempDir::new("steps");
    let budgets = Budgets {
        max_instructions_per_hook: 40,
        ..Budgets::default()
    };
    write_simple_mod(
        &temp,
        "bad",
        "aa:spin",
        "1.0.0",
        "runtime",
        "fn on_tick { while true { x = 1 } }",
    );
    write_simple_mod(
        &temp,
        "good",
        "zz:good",
        "1.0.0",
        "runtime",
        "fn on_tick { emit signal(text = \"still here\") }",
    );
    let mut host = ModHost::load(temp.path(), &cfg().with_budgets(budgets.clone())).unwrap();
    host.tick(Tick(1));
    assert_eq!(signals(host.queued_commands()), vec!["still here"]);
    assert!(!host.get(&id("aa:spin")).unwrap().active);
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].code, DiagCode::InstructionBudget);
    assert!(
        host.diagnostics()[0].message.contains("limit 40"),
        "{}",
        host.diagnostics()[0]
    );
    host.drain_commands();
    host.tick(Tick(2));
    assert_eq!(signals(host.queued_commands()), vec!["still here"]);
    assert_eq!(host.diagnostics().len(), 1);

    // Stack budget: a deep expression traps during on_load; the good mod's on_load survives.
    let temp = TempDir::new("stack");
    let budgets = Budgets {
        max_stack_depth: 4,
        ..Budgets::default()
    };
    write_simple_mod(
        &temp,
        "bad",
        "aa:deep",
        "1.0.0",
        "runtime",
        "fn on_load { x = 1 + (1 + (1 + (1 + (1 + 1)))) }",
    );
    write_simple_mod(
        &temp,
        "good",
        "zz:good",
        "1.0.0",
        "runtime",
        "fn on_load { emit signal(text = \"ok\") }",
    );
    let host = ModHost::load(temp.path(), &cfg().with_budgets(budgets)).unwrap();
    assert_eq!(signals(host.queued_commands()), vec!["ok"]);
    assert!(!host.get(&id("aa:deep")).unwrap().active);
    assert_eq!(host.diagnostics()[0].code, DiagCode::StackBudget);
    assert!(
        host.diagnostics()[0].message.contains("on_load at tick 0"),
        "{}",
        host.diagnostics()[0]
    );
}

#[test]
fn command_budget_and_pending_queue_budget_disable_the_offending_mod() {
    // Per-hook command budget: the third emit traps and all staged commands are dropped.
    let temp = TempDir::new("cmd-budget");
    let budgets = Budgets {
        max_commands_per_hook: 2,
        ..Budgets::default()
    };
    write_simple_mod(
        &temp,
        "bad",
        "aa:flood",
        "1.0.0",
        "runtime",
        "fn on_load { i = 0 while i < 3 { emit signal(text = \"x\") i = i + 1 } }",
    );
    write_simple_mod(
        &temp,
        "good",
        "zz:good",
        "1.0.0",
        "runtime",
        "fn on_load { emit signal(text = \"ok\") }",
    );
    let mut host = ModHost::load(temp.path(), &cfg().with_budgets(budgets)).unwrap();
    assert_eq!(signals(host.queued_commands()), vec!["ok"]);
    assert!(!host.get(&id("aa:flood")).unwrap().active);
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].code, DiagCode::CommandBudget);
    assert_eq!(host.diagnostics()[0].mod_id, Some(id("aa:flood")));
    assert!(host.get(&id("zz:good")).unwrap().active);
    host.tick(Tick(1));
    assert!(host.diagnostics().len() == 1);

    // Pending queue budget: load queues 2 of 3 allowed; the next tick would make 4 -> trap.
    let temp = TempDir::new("queue-budget");
    let budgets = Budgets {
        max_commands_per_hook: 10,
        max_pending_commands: 3,
        ..Budgets::default()
    };
    write_simple_mod(
        &temp,
        "flood",
        "aa:flood",
        "1.0.0",
        "runtime",
        r#"
        fn on_load {
            emit signal(text = "l0")
            emit signal(text = "l1")
        }
        fn on_tick {
            emit signal(text = "t0")
            emit signal(text = "t1")
        }
        "#,
    );
    write_simple_mod(
        &temp,
        "quiet",
        "zz:quiet",
        "1.0.0",
        "runtime",
        "fn on_load { x = 1 }\nfn on_tick { x = x + 1 }",
    );
    let mut host = ModHost::load(temp.path(), &cfg().with_budgets(budgets)).unwrap();
    assert_eq!(signals(host.queued_commands()), vec!["l0", "l1"]);
    host.tick(Tick(1));
    // The flood mod's tick output was dropped, the queue still holds the load commands.
    assert_eq!(signals(host.queued_commands()), vec!["l0", "l1"]);
    assert!(!host.get(&id("aa:flood")).unwrap().active);
    assert!(host.get(&id("zz:quiet")).unwrap().active);
    assert_eq!(host.diagnostics().len(), 1);
    assert_eq!(host.diagnostics()[0].code, DiagCode::QueueBudget);
    assert!(
        host.diagnostics()[0].message.contains("pending limit 3"),
        "{}",
        host.diagnostics()[0]
    );

    host.tick(Tick(2));
    assert_eq!(host.variable(&id("zz:quiet"), "x"), Some(&Value::Int(3)));
    assert!(!host.get(&id("aa:flood")).unwrap().active);
    let drained = host.drain_commands();
    assert_eq!(signals(&drained), vec!["l0", "l1"]);
    assert_eq!(drained[0].origin.sequence, 0);
    assert_eq!(drained[1].origin.sequence, 1);
}

#[test]
fn runtime_overflow_invalid_commands_uninitialized_and_type_errors_are_diagnosed() {
    let temp = TempDir::new("runtime-diags");
    write_simple_mod(
        &temp,
        "a",
        "a:overflow",
        "1.0.0",
        "runtime",
        "fn on_load { x = 9223372036854775807 + 1 }",
    );
    write_simple_mod(
        &temp,
        "b",
        "b:invalid",
        "1.0.0",
        "runtime",
        "fn on_load { emit spawn_box(zone = 1, center = [0, 0, 0], half = [1, 1, 1], velocity = [0, 0, 0], mass = -1) }",
    );
    write_simple_mod(
        &temp,
        "c",
        "c:uninit",
        "1.0.0",
        "runtime",
        "fn on_load { if false { v = 1 } y = v + 1 }",
    );
    write_simple_mod(
        &temp,
        "d",
        "d:type",
        "1.0.0",
        "runtime",
        "fn on_load { x = true + 1 }",
    );
    write_simple_mod(
        &temp,
        "e",
        "e:fine",
        "1.0.0",
        "runtime",
        "fn on_tick { emit signal(text = \"fine\") }",
    );
    let mut host = ModHost::load(temp.path(), &cfg()).unwrap();
    let found: Vec<(String, DiagCode)> = host
        .diagnostics()
        .iter()
        .map(|d| (d.mod_id.as_ref().unwrap().to_string(), d.code))
        .collect();
    assert_eq!(
        found,
        vec![
            ("a:overflow".to_owned(), DiagCode::Overflow),
            ("b:invalid".to_owned(), DiagCode::InvalidCommand),
            ("c:uninit".to_owned(), DiagCode::UninitializedVariable),
            ("d:type".to_owned(), DiagCode::TypeError),
        ]
    );
    assert!(!host.get(&id("a:overflow")).unwrap().active);
    assert!(host.get(&id("e:fine")).unwrap().active);
    assert!(host.queued_commands().is_empty());
    host.tick(Tick(1));
    assert_eq!(signals(host.queued_commands()), vec!["fine"]);
}

#[test]
fn queue_is_sorted_by_tick_hook_mod_id_then_sequence() {
    let temp = TempDir::new("sort");
    let script = r#"
        fn on_load {
            emit signal(text = "load-0")
            emit signal(text = "load-1")
        }
        fn on_tick {
            emit signal(text = "tick-0")
            emit signal(text = "tick-1")
        }
    "#;
    // aa:first depends on zz:second, so zz:second runs first at load and on every tick.
    write_mod(
        &temp,
        "first",
        &script_manifest(
            "aa:first",
            "1.0.0",
            "runtime",
            "[dependencies]\n\"zz:second\" = \"*\"\n",
        ),
        script,
    );
    write_simple_mod(&temp, "second", "zz:second", "1.0.0", "runtime", script);
    let mut host = ModHost::load(temp.path(), &cfg()).unwrap();
    assert_eq!(order(&host), vec!["zz:second", "aa:first"]);

    let expected_load = vec![
        (Tick(0), Hook::Load, "aa:first", 0, "load-0"),
        (Tick(0), Hook::Load, "aa:first", 1, "load-1"),
        (Tick(0), Hook::Load, "zz:second", 0, "load-0"),
        (Tick(0), Hook::Load, "zz:second", 1, "load-1"),
    ];
    let check = |commands: &[QueuedCommand], expected: &[(Tick, Hook, &str, u32, &str)]| {
        let actual: Vec<(Tick, Hook, String, u32, String)> = commands
            .iter()
            .map(|queued| match &queued.command {
                Command::EmitSignal(text) => (
                    queued.origin.tick,
                    queued.origin.hook,
                    queued.origin.mod_id.to_string(),
                    queued.origin.sequence,
                    text.clone(),
                ),
                other => panic!("unexpected command {other:?}"),
            })
            .collect();
        let expected: Vec<(Tick, Hook, String, u32, String)> = expected
            .iter()
            .map(|(tick, hook, mod_id, sequence, text)| {
                (
                    *tick,
                    *hook,
                    (*mod_id).to_owned(),
                    *sequence,
                    (*text).to_owned(),
                )
            })
            .collect();
        assert_eq!(actual, expected);
    };
    check(host.drain_commands().as_slice(), &expected_load);

    host.tick(Tick(5));
    let expected_tick = vec![
        (Tick(5), Hook::Tick, "aa:first", 0, "tick-0"),
        (Tick(5), Hook::Tick, "aa:first", 1, "tick-1"),
        (Tick(5), Hook::Tick, "zz:second", 0, "tick-0"),
        (Tick(5), Hook::Tick, "zz:second", 1, "tick-1"),
    ];
    check(host.drain_commands().as_slice(), &expected_tick);
}

fn run_session(
    root: &Path,
    config: &HostConfig,
) -> (
    Compatibility,
    Vec<QueuedCommand>,
    Vec<(String, String, Value)>,
) {
    let mut host = ModHost::load(root, config).expect("load");
    let compatibility = host.compatibility();
    let mut commands = host.drain_commands();
    for tick in [0u64, 1, 2, 3, 4] {
        host.tick(Tick(tick));
        commands.extend(host.drain_commands());
    }
    let mut variables = Vec::new();
    for info in host.mods() {
        for name in ["n", "count", "runs"] {
            if let Some(value) = host.variable(&info.id, name) {
                variables.push((info.id.to_string(), name.to_owned(), value.clone()));
            }
        }
    }
    (compatibility, commands, variables)
}

#[test]
fn repeated_runs_are_deterministic_and_compatibility_compare_reports_differences() {
    // ---- determinism: same packages + same config -> identical results across runs ----
    let server_root = TempDir::new("det-server");
    let alpha_manifest = script_manifest("core:alpha", "1.0.0", "runtime", "");
    let beta_manifest = script_manifest(
        "core:beta",
        "1.0.0",
        "runtime",
        "[dependencies]\n\"core:alpha\" = \"^1.0\"\n\n[capabilities]\nread = [\"world.zone\"]\n",
    );
    let alpha_script = r#"
        fn on_load { n = 0 runs = 1 emit signal(text = "alpha-load") }
        fn on_tick {
            n = n + 1
            if tick % 2 == 0 {
                emit spawn_box(zone = 1, center = [n * 10, 500, 0], half = [10, 10, 10], velocity = [1, 0, 0], mass = 2)
            } else {
                emit set_velocity(zone = 1, body = n, velocity = [n, 0, 0])
            }
            emit signal(text = "alpha-tick")
        }
    "#;
    let beta_script = r#"
        fn on_load { count = 0 }
        fn on_tick {
            count = count + 1
            if count > 2 {
                emit teleport(zone = 1, body = 1, center = [count, 0, 0])
            }
            emit signal(text = "beta-tick")
        }
    "#;
    write_mod(&server_root, "alpha", &alpha_manifest, alpha_script);
    write_mod(&server_root, "beta", &beta_manifest, beta_script);
    write_simple_mod(
        &server_root,
        "srvonly",
        "core:srvonly",
        "1.0.0",
        "runtime",
        "fn on_load { runs = 1 }",
    );
    let server_cfg = cfg().allow("world.zone");
    let first = run_session(server_root.path(), &server_cfg);
    let second = run_session(server_root.path(), &server_cfg);
    let third = run_session(server_root.path(), &server_cfg);
    assert_eq!(first.0, second.0);
    assert_eq!(first.1, second.1);
    assert_eq!(first.2, second.2);
    assert_eq!(first.1, third.1);
    assert!(first.0.compare(&second.0).is_empty());
    assert!(!first.1.is_empty(), "session must produce commands");
    assert!(first
        .1
        .iter()
        .any(|q| matches!(q.command, Command::SpawnBox { .. })));
    assert!(first
        .1
        .iter()
        .any(|q| matches!(q.command, Command::Teleport { .. })));
    // on_load ran once: n = 5 ticks, and the load signal appears exactly once.
    assert!(first
        .2
        .contains(&("core:alpha".to_owned(), "n".to_owned(), Value::Int(5))));
    assert_eq!(
        first
            .1
            .iter()
            .filter(|q| q.command == Command::EmitSignal("alpha-load".to_owned()))
            .count(),
        1
    );
    assert_eq!(first.1[0].origin.tick, Tick(0));
    assert_eq!(first.1[0].origin.hook, Hook::Load);

    // ---- client package set with real differences ----
    let client_root = TempDir::new("det-client");
    let alpha_script_changed = format!("{alpha_script}\n# client copy\n");
    let beta_manifest_client = script_manifest(
        "core:beta",
        "1.1.0",
        "runtime",
        "[dependencies]\n\"core:alpha\" = \"^1.0\"\n\n[capabilities]\nread = [\"world.zone\", \"world.entity\"]\n",
    );
    write_mod(
        &client_root,
        "alpha",
        &alpha_manifest,
        &alpha_script_changed,
    );
    write_mod(&client_root, "beta", &beta_manifest_client, beta_script);
    write_simple_mod(
        &client_root,
        "clionly",
        "core:clionly",
        "1.0.0",
        "runtime",
        "fn on_load { runs = 1 }",
    );
    let client_cfg = cfg().allow("world.zone").allow("world.entity");
    let client = run_session(client_root.path(), &client_cfg);
    assert_eq!(client.0, run_session(client_root.path(), &client_cfg).0);

    let server = &first.0;
    let client_compat = &client.0;
    let server_mods: std::collections::BTreeMap<&str, &trit_mod::ModEntry> =
        server.mods.iter().map(|m| (m.id.as_str(), m)).collect();
    let client_mods: std::collections::BTreeMap<&str, &trit_mod::ModEntry> = client_compat
        .mods
        .iter()
        .map(|m| (m.id.as_str(), m))
        .collect();

    let mismatches = server.compare(client_compat);
    assert_eq!(
        mismatches,
        vec![
            Mismatch::Fingerprint {
                id: id("core:alpha"),
                server: server_mods["core:alpha"].fingerprint,
                client: client_mods["core:alpha"].fingerprint,
            },
            Mismatch::Version {
                id: id("core:beta"),
                server: server_mods["core:beta"].version,
                client: client_mods["core:beta"].version,
            },
            Mismatch::Capabilities {
                id: id("core:beta"),
                server: server_mods["core:beta"].capabilities.clone(),
                client: client_mods["core:beta"].capabilities.clone(),
            },
            Mismatch::Fingerprint {
                id: id("core:beta"),
                server: server_mods["core:beta"].fingerprint,
                client: client_mods["core:beta"].fingerprint,
            },
            Mismatch::MissingOnServer(id("core:clionly")),
            Mismatch::MissingOnClient(id("core:srvonly")),
        ]
    );
    assert!(mismatches
        .iter()
        .all(|m| !matches!(m, Mismatch::Api { .. })));
    // Fingerprint differences are visible as text too (non-cryptographic hex digest).
    let alpha_server_fp: Fingerprint = server_mods["core:alpha"].fingerprint;
    let alpha_client_fp = client_mods["core:alpha"].fingerprint;
    assert_ne!(alpha_server_fp.to_hex(), alpha_client_fp.to_hex());
    assert_eq!(alpha_server_fp.to_hex().len(), 32);
    assert_eq!(format!("{alpha_server_fp}"), alpha_server_fp.to_hex());
    // Version and capabilities differences are distinct from the fingerprint.
    assert_ne!(
        server_mods["core:beta"].version,
        client_mods["core:beta"].version
    );
    assert_ne!(
        server_mods["core:beta"].capabilities,
        client_mods["core:beta"].capabilities
    );

    // API difference: a 1.2.0 host accepts the same trit-1.0 packages, but compare flags the API.
    let api_client_cfg = HostConfig::new(ApiVersion::new(1, 2, 0))
        .allow("world.zone")
        .allow("world.entity");
    let api_client = run_session(client_root.path(), &api_client_cfg);
    let api_mismatches = server.compare(&api_client.0);
    assert_eq!(
        api_mismatches[0],
        Mismatch::Api {
            server: ApiVersion::new(1, 0, 0),
            client: ApiVersion::new(1, 2, 0),
        }
    );
    assert_eq!(api_mismatches.len(), mismatches.len() + 1);

    // Changing only the script content changes the fingerprint but not version/capabilities.
    let other = TempDir::new("fp-script");
    write_simple_mod(
        &other,
        "v1",
        "same:mod",
        "1.0.0",
        "runtime",
        "fn on_load { }",
    );
    let other2 = TempDir::new("fp-script-2");
    write_simple_mod(
        &other2,
        "v1",
        "same:mod",
        "1.0.0",
        "runtime",
        "fn on_load { x = 1 }",
    );
    let host_a = ModHost::load(other.path(), &cfg()).unwrap();
    let host_b = ModHost::load(other2.path(), &cfg()).unwrap();
    let m = host_a.compatibility().compare(&host_b.compatibility());
    assert_eq!(m.len(), 1);
    assert!(matches!(m[0], Mismatch::Fingerprint { .. }), "{m:?}");
}
