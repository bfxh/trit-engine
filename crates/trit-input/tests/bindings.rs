use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use trit_input::{
    ActionMap, ActionState, BindingsError, BindingsIoError, InputFrame, InputState, KeyConflict,
    BINDINGS_HEADER, MAX_ACTIONS, MAX_AXES, MAX_BINDINGS_BYTES, MAX_BINDING_NAME_LEN,
    MAX_KEYS_PER_BINDING,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "trit-input-test-{}-{}-{}",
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

fn update(input: &mut InputState, map: &mut ActionMap, keys: &[u32]) {
    input.update(&InputFrame::held(keys.iter().copied()));
    map.update(input);
}

fn sample_map() -> ActionMap {
    let mut map = ActionMap::new();
    map.bind_action("forward", [87, 38, 87]);
    map.bind_action("idle", []);
    map.bind_action("Left", [65]);
    map.bind_axis("movement", [87, 38], [65]);
    map.bind_axis("empty", [], []);
    map.bind_axis("shared", [87], [87]);
    map
}

#[test]
fn roundtrip_is_canonical_and_preserves_behavior() {
    let map = sample_map();
    let expected = "trit-input-bindings 1\n\
                    action Left 65\n\
                    action forward 38,87\n\
                    action idle -\n\
                    axis empty - -\n\
                    axis movement 38,87 65\n\
                    axis shared 87 87\n";
    assert_eq!(map.to_text(), expected);
    assert_eq!(ok(map.try_to_text()), expected);

    assert_eq!(map.action_names(), vec!["Left", "forward", "idle"]);
    assert_eq!(map.action_keys("forward"), Some([38, 87].as_slice()));
    assert_eq!(map.action_keys("idle"), Some([].as_slice()));
    assert_eq!(map.action_keys("Left"), Some([65].as_slice()));
    assert_eq!(map.action_keys("missing"), None);
    assert_eq!(map.axis_names(), vec!["empty", "movement", "shared"]);
    assert_eq!(
        map.axis_keys("movement"),
        Some(([38, 87].as_slice(), [65].as_slice()))
    );
    assert_eq!(map.axis_keys("empty"), Some(([].as_slice(), [].as_slice())));
    assert_eq!(map.axis_keys("missing"), None);

    let restored = ok(ActionMap::from_text(&map.to_text()));
    assert_eq!(restored.to_text(), map.to_text());
    assert_eq!(restored.action_names(), map.action_names());
    assert_eq!(restored.axis_names(), map.axis_names());
    for name in map.action_names() {
        assert_eq!(restored.action_keys(name), map.action_keys(name), "{name}");
    }
    for name in map.axis_names() {
        assert_eq!(restored.axis_keys(name), map.axis_keys(name), "{name}");
    }

    // Runtime behaviour matches after a roundtrip.
    let mut original = map;
    let mut copy = restored;
    let mut original_input = InputState::new();
    let mut copy_input = InputState::new();
    let steps: [&[u32]; 7] = [&[], &[87], &[87, 65], &[38], &[38, 87, 65], &[65], &[]];
    for keys in steps {
        update(&mut original_input, &mut original, keys);
        update(&mut copy_input, &mut copy, keys);
        for action in ["forward", "idle", "Left", "missing"] {
            assert_eq!(
                copy.action(action),
                original.action(action),
                "action {action} with keys {keys:?}"
            );
        }
        for axis in ["movement", "empty", "shared", "missing"] {
            assert_eq!(
                copy.axis(axis),
                original.axis(axis),
                "axis {axis} with {keys:?}"
            );
        }
        assert_eq!(copy_input.held_keys(), original_input.held_keys());
    }
    // Sanity: the scenario actually exercises edges and axes.
    let mut input = InputState::new();
    let mut fresh = ActionMap::from_text(&sample_map().to_text()).unwrap();
    update(&mut input, &mut fresh, &[87]);
    assert!(fresh.pressed("forward"));
    assert_eq!(fresh.action("forward"), ActionState::between(false, true));
    assert_eq!(fresh.axis("movement"), 1);
    update(&mut input, &mut fresh, &[]);
    assert!(fresh.released("forward"));
    assert_eq!(fresh.axis("movement"), 0);
}

#[test]
fn rebind_remove_and_clear_persist_correctly() {
    let mut map = ActionMap::new();
    map.bind_action("move", [87]);
    map.bind_axis("look", [1], [2]);

    let mut input = InputState::new();
    update(&mut input, &mut map, &[87]);
    assert!(map.held("move"));

    // Rebinding replaces the stored keys; the persisted text only has the new key.
    map.bind_action("move", [38]);
    map.bind_axis("look", [3, 4], [5]);
    let text = map.to_text();
    assert_eq!(
        text,
        "trit-input-bindings 1\naction move 38\naxis look 3,4 5\n"
    );

    let mut restored = ok(ActionMap::from_text(&text));
    let mut restored_input = InputState::new();
    // The old key no longer drives the action after restore.
    update(&mut restored_input, &mut restored, &[87]);
    assert!(!restored.held("move"));
    assert!(!restored.pressed("move"));
    assert_eq!(restored.axis("look"), 0);
    // The new key does.
    update(&mut restored_input, &mut restored, &[38, 3]);
    assert!(restored.pressed("move"));
    assert_eq!(restored.axis("look"), 1);
    update(&mut restored_input, &mut restored, &[5, 4]);
    assert!(restored.released("move"));
    assert_eq!(restored.axis("look"), 0, "both directions held cancel");
    update(&mut restored_input, &mut restored, &[4]);
    assert_eq!(restored.axis("look"), 1);
    update(&mut restored_input, &mut restored, &[5]);
    assert_eq!(restored.axis("look"), -1);

    // Removal and rebinding to empty.
    assert!(map.remove_action("move"));
    assert!(map.remove_axis("look"));
    assert_eq!(map.to_text(), format!("{BINDINGS_HEADER}\n"));
    let empty = ok(ActionMap::from_text(&map.to_text()));
    assert!(empty.action_names().is_empty());
    assert!(empty.axis_names().is_empty());

    let mut disabled = ActionMap::new();
    disabled.bind_action("idle", []);
    let restored = ok(ActionMap::from_text(&disabled.to_text()));
    assert_eq!(restored.action_keys("idle"), Some([].as_slice()));

    // clear() removes every binding and persists as an empty map.
    let mut full = sample_map();
    full.clear();
    assert_eq!(full.to_text(), format!("{BINDINGS_HEADER}\n"));
    assert!(ok(ActionMap::from_text(&full.to_text()))
        .action_names()
        .is_empty());
}

#[test]
fn names_are_validated_when_serializing_and_parsing() {
    let mut map = ActionMap::new();
    let longest = "A".repeat(MAX_BINDING_NAME_LEN);
    map.bind_action(longest.as_str(), [1]);
    map.bind_action("a.b-c_9Z", [2]);
    map.bind_axis("Axis-1", [3], [4]);
    let text = ok(map.try_to_text());
    assert_eq!(ok(ActionMap::from_text(&text)).to_text(), text);

    for bad in ["", "has space", "türkçe", "a/b", "a\tb"] {
        let mut invalid = ActionMap::new();
        invalid.bind_action(bad, [1]);
        assert_eq!(
            invalid.try_to_text().unwrap_err(),
            BindingsError::InvalidName {
                line: 0,
                name: bad.to_string()
            },
            "{bad:?}"
        );
        let mut invalid = ActionMap::new();
        invalid.bind_axis(bad, [1], []);
        assert_eq!(
            invalid.try_to_text().unwrap_err(),
            BindingsError::InvalidName {
                line: 0,
                name: bad.to_string()
            }
        );
    }
    let too_long = "A".repeat(MAX_BINDING_NAME_LEN + 1);
    let mut invalid = ActionMap::new();
    invalid.bind_action(too_long.as_str(), [1]);
    assert_eq!(
        invalid.try_to_text().unwrap_err(),
        BindingsError::InvalidName {
            line: 0,
            name: too_long.clone()
        }
    );

    // Parsing rejects the same names, with a line number.
    assert_eq!(
        ActionMap::from_text(&format!("{BINDINGS_HEADER}\naction bad/name 1\n")).unwrap_err(),
        BindingsError::InvalidName {
            line: 2,
            name: "bad/name".into()
        }
    );
    assert_eq!(
        ActionMap::from_text(&format!("{BINDINGS_HEADER}\naxis bad name 1 -\n")).unwrap_err(),
        BindingsError::Syntax {
            line: 2,
            what: "expected `axis <name> <positive|-> <negative|->`"
        }
    );
    assert_eq!(
        ActionMap::from_text(&format!("{BINDINGS_HEADER}\naction {too_long} 1\n")).unwrap_err(),
        BindingsError::InvalidName {
            line: 2,
            name: too_long
        }
    );

    // Actions and axes remain separate namespaces with the same name.
    let mut shared = ActionMap::new();
    shared.bind_action("x", [1]);
    shared.bind_axis("x", [2], [3]);
    let text = shared.to_text();
    assert_eq!(text, format!("{BINDINGS_HEADER}\naction x 1\naxis x 2 3\n"));
    let restored = ok(ActionMap::from_text(&text));
    assert_eq!(restored.action_keys("x"), Some([1].as_slice()));
    assert_eq!(
        restored.axis_keys("x"),
        Some(([2].as_slice(), [3].as_slice()))
    );
}

#[test]
fn from_text_rejects_malformed_documents() {
    let cases: Vec<(String, BindingsError)> = vec![
        (
            String::new(),
            BindingsError::Syntax {
                line: 1,
                what: "missing header",
            },
        ),
        (
            "trit-input-bindings 2\n".to_string(),
            BindingsError::Syntax {
                line: 1,
                what: "expected header `trit-input-bindings 1`",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\n\n"),
            BindingsError::Syntax {
                line: 2,
                what: "empty line",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\nhello\n"),
            BindingsError::Syntax {
                line: 2,
                what: "unknown record",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\nevent key 1\n"),
            BindingsError::Syntax {
                line: 2,
                what: "unknown record",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction\tforward\t1\n"),
            BindingsError::Syntax {
                line: 2,
                what: "unknown record",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward\n"),
            BindingsError::Syntax {
                line: 2,
                what: "expected `action <name> <keys|->`",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward 1 extra\n"),
            BindingsError::Syntax {
                line: 2,
                what: "expected `action <name> <keys|->`",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward 38,\n"),
            BindingsError::Syntax {
                line: 2,
                what: "malformed key list",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward ,38\n"),
            BindingsError::Syntax {
                line: 2,
                what: "malformed key list",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward 1,,2\n"),
            BindingsError::Syntax {
                line: 2,
                what: "malformed key list",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward 87,38\n"),
            BindingsError::Syntax {
                line: 2,
                what: "keys must be strictly ascending",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward 38,38\n"),
            BindingsError::Syntax {
                line: 2,
                what: "keys must be strictly ascending",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward 4294967296\n"),
            BindingsError::Syntax {
                line: 2,
                what: "key code out of range",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward -1\n"),
            BindingsError::Syntax {
                line: 2,
                what: "malformed key list",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward 007\n"),
            BindingsError::Syntax {
                line: 2,
                what: "malformed key list",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward  1\n"),
            BindingsError::Syntax {
                line: 2,
                what: "malformed spacing",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\n action forward 1\n"),
            BindingsError::Syntax {
                line: 2,
                what: "malformed spacing",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward 1 \n"),
            BindingsError::Syntax {
                line: 2,
                what: "malformed spacing",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naxis movement 1\n"),
            BindingsError::Syntax {
                line: 2,
                what: "expected `axis <name> <positive|-> <negative|->`",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naxis movement 1 2 3\n"),
            BindingsError::Syntax {
                line: 2,
                what: "expected `axis <name> <positive|-> <negative|->`",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naxis movement 1,1 -\n"),
            BindingsError::Syntax {
                line: 2,
                what: "keys must be strictly ascending",
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naction forward 1\naction forward 2\n"),
            BindingsError::Duplicate {
                line: 3,
                kind: "action",
                name: "forward".into(),
            },
        ),
        (
            format!("{BINDINGS_HEADER}\naxis look 1 -\naxis look - 1\n"),
            BindingsError::Duplicate {
                line: 3,
                kind: "axis",
                name: "look".into(),
            },
        ),
    ];
    for (text, expected) in &cases {
        assert_eq!(
            ActionMap::from_text(text).unwrap_err(),
            *expected,
            "input: {text:?}"
        );
    }

    // Header-only document is valid and empty.
    assert!(ActionMap::from_text(BINDINGS_HEADER)
        .unwrap()
        .action_names()
        .is_empty());
    assert_eq!(
        ActionMap::from_text(&format!("{BINDINGS_HEADER}\n"))
            .unwrap()
            .to_text(),
        format!("{BINDINGS_HEADER}\n")
    );
}

#[test]
fn limits_and_document_size_are_enforced() {
    // 64 keys in one action is fine; 65 is not.
    let keys64: Vec<u32> = (0..MAX_KEYS_PER_BINDING as u32).collect();
    let list64: String = keys64
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut ok_map = ActionMap::new();
    ok_map.bind_action("edge", keys64.iter().copied());
    ok_map.bind_axis("axis", keys64.iter().copied(), [1000]);
    let text = ok_map.to_text();
    assert_eq!(ok(ActionMap::from_text(&text)), ok_map);
    assert_eq!(ok(ActionMap::from_text(&text)).to_text(), text);

    let keys65: Vec<u32> = (0..=MAX_KEYS_PER_BINDING as u32).collect();
    let list65 = format!("{list64},{}", MAX_KEYS_PER_BINDING);
    assert_eq!(
        ActionMap::from_text(&format!("{BINDINGS_HEADER}\naction edge {list65}\n")).unwrap_err(),
        BindingsError::TooMany {
            line: 2,
            what: "keys per binding"
        }
    );
    assert_eq!(
        ActionMap::from_text(&format!("{BINDINGS_HEADER}\naxis a {list65} -\n")).unwrap_err(),
        BindingsError::TooMany {
            line: 2,
            what: "keys per binding"
        }
    );
    assert_eq!(
        ActionMap::from_text(&format!("{BINDINGS_HEADER}\naxis a - {list65}\n")).unwrap_err(),
        BindingsError::TooMany {
            line: 2,
            what: "keys per binding"
        }
    );
    let mut over = ActionMap::new();
    over.bind_action("edge", keys65.iter().copied());
    assert_eq!(
        over.try_to_text().unwrap_err(),
        BindingsError::TooMany {
            line: 0,
            what: "keys per binding"
        }
    );
    let mut over_axis = ActionMap::new();
    over_axis.bind_axis("axis", [], keys65.iter().copied());
    assert_eq!(
        over_axis.try_to_text().unwrap_err(),
        BindingsError::TooMany {
            line: 0,
            what: "keys per binding"
        }
    );

    // Action count limit on parse and serialize.
    let mut many_actions = String::from(BINDINGS_HEADER);
    many_actions.push('\n');
    for index in 0..MAX_ACTIONS {
        many_actions.push_str(&format!("action a{index} {index}\n"));
    }
    let parsed = ok(ActionMap::from_text(&many_actions));
    assert_eq!(parsed.action_names().len(), MAX_ACTIONS);
    let mut too_many_actions = many_actions.clone();
    too_many_actions.push_str(&format!("action overflow {MAX_ACTIONS}\n"));
    assert_eq!(
        ActionMap::from_text(&too_many_actions).unwrap_err(),
        BindingsError::TooMany {
            line: MAX_ACTIONS + 2,
            what: "actions"
        }
    );
    let mut action_map = ActionMap::new();
    for index in 0..=MAX_ACTIONS {
        action_map.bind_action(format!("a{index}"), [index as u32]);
    }
    assert_eq!(
        action_map.try_to_text().unwrap_err(),
        BindingsError::TooMany {
            line: 0,
            what: "actions"
        }
    );

    // Axis count limit on parse and serialize.
    let mut many_axes = String::from(BINDINGS_HEADER);
    many_axes.push('\n');
    for index in 0..MAX_AXES {
        many_axes.push_str(&format!("axis x{index} {index} -\n"));
    }
    assert_eq!(
        ok(ActionMap::from_text(&many_axes)).axis_names().len(),
        MAX_AXES
    );
    let mut too_many_axes = many_axes.clone();
    too_many_axes.push_str("axis overflow 1 -\n");
    assert_eq!(
        ActionMap::from_text(&too_many_axes).unwrap_err(),
        BindingsError::TooMany {
            line: MAX_AXES + 2,
            what: "axes"
        }
    );
    let mut axis_map = ActionMap::new();
    for index in 0..=MAX_AXES {
        axis_map.bind_axis(format!("x{index}"), [index as u32], []);
    }
    assert_eq!(
        axis_map.try_to_text().unwrap_err(),
        BindingsError::TooMany {
            line: 0,
            what: "axes"
        }
    );

    // Document byte limit: oversized text is rejected before parsing.
    let mut oversized = String::from(BINDINGS_HEADER);
    oversized.push('\n');
    while oversized.len() <= MAX_BINDINGS_BYTES {
        oversized.push_str("# padding comment line to grow the document\n");
    }
    assert_eq!(
        ActionMap::from_text(&oversized).unwrap_err(),
        BindingsError::TooMany {
            line: 0,
            what: "bindings bytes"
        }
    );
    // Serialization rejects output over the byte limit even within entry limits.
    let mut wide = ActionMap::new();
    let big_keys: Vec<u32> = (0..MAX_KEYS_PER_BINDING as u32)
        .map(|k| 4_000_000_000 + k)
        .collect();
    for index in 0..MAX_ACTIONS {
        wide.bind_action(format!("a{index:03}"), big_keys.iter().copied());
    }
    assert_eq!(
        wide.try_to_text().unwrap_err(),
        BindingsError::TooMany {
            line: 0,
            what: "bindings bytes"
        }
    );
}

#[test]
fn conflicts_reports_overlaps_deterministically() {
    let mut map = ActionMap::new();
    map.bind_action("jump", [32, 87]);
    map.bind_action("forward", [87, 38]);
    map.bind_action("alt", [32]);
    map.bind_axis("move", [87, 65], [65, 40]);
    map.bind_axis("other", [90], []);

    let conflicts = map.conflicts();
    assert_eq!(
        conflicts,
        vec![
            KeyConflict {
                key: 32,
                actions: vec!["alt".into(), "jump".into()],
                axes_positive: vec![],
                axes_negative: vec![],
            },
            KeyConflict {
                key: 65,
                actions: vec![],
                axes_positive: vec!["move".into()],
                axes_negative: vec!["move".into()],
            },
            KeyConflict {
                key: 87,
                actions: vec!["forward".into(), "jump".into()],
                axes_positive: vec!["move".into()],
                axes_negative: vec![],
            },
        ]
    );

    // One key may legitimately drive several actions and axes.
    let restored = ok(ActionMap::from_text(&map.to_text()));
    assert_eq!(restored.conflicts(), conflicts);
    let mut input = InputState::new();
    let mut restored = restored;
    update(&mut input, &mut restored, &[87]);
    assert!(restored.held("jump"));
    assert!(restored.held("forward"));
    assert_eq!(restored.axis("move"), 1);
    assert_eq!(restored.axis("other"), 0);

    // A clean map reports no conflicts.
    let mut clean = ActionMap::new();
    clean.bind_action("a", [1, 2]);
    clean.bind_action("b", [3]);
    clean.bind_axis("x", [4], [5]);
    assert!(clean.conflicts().is_empty());
    assert!(ActionMap::new().conflicts().is_empty());
}

#[test]
fn save_and_load_are_atomic() {
    let dir = TempDir::new("bindings");
    let path = dir.path.join("input.bindings");

    let mut map = sample_map();
    ok(map.save(&path));
    assert_eq!(fs::read_to_string(&path).unwrap(), map.to_text());
    let leftovers: Vec<_> = fs::read_dir(&dir.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "no temp files remain: {leftovers:?}");
    let loaded = ok(ActionMap::load(&path));
    assert_eq!(loaded.to_text(), map.to_text());

    // Overwriting works.
    map.bind_action("forward", [38]);
    map.remove_axis("shared");
    ok(map.save(&path));
    assert_eq!(fs::read_to_string(&path).unwrap(), map.to_text());
    assert_eq!(ok(ActionMap::load(&path)).to_text(), map.to_text());

    // load_into replaces bindings and resets runtime state on success.
    let mut target = ActionMap::new();
    target.bind_action("old", [1]);
    let mut input = InputState::new();
    update(&mut input, &mut target, &[1]);
    assert!(target.held("old"));
    ok(target.load_into(&path));
    assert_eq!(target.action_keys("old"), None);
    assert_eq!(target.action_keys("forward"), Some([38].as_slice()));
    assert!(!target.held("old"));
    assert_eq!(target.axis("movement"), 0);

    // Corrupt file: load_into leaves bindings and state untouched.
    let bad_path = dir.path.join("bad.bindings");
    fs::write(&bad_path, format!("{BINDINGS_HEADER}\naction broken\n")).unwrap();
    let err = target.load_into(&bad_path).unwrap_err();
    assert!(matches!(
        err,
        BindingsIoError::Bindings(BindingsError::Syntax { line: 2, .. })
    ));
    assert_eq!(target.action_keys("forward"), Some([38].as_slice()));
    assert!(matches!(
        ActionMap::load(&bad_path),
        Err(BindingsIoError::Bindings(_))
    ));

    // Oversized file is rejected before reading.
    let huge_path = dir.path.join("huge.bindings");
    fs::write(&huge_path, vec![b'x'; MAX_BINDINGS_BYTES + 1]).unwrap();
    let err = ActionMap::load(&huge_path).unwrap_err();
    assert!(matches!(
        err,
        BindingsIoError::Bindings(BindingsError::TooMany {
            line: 0,
            what: "bindings bytes"
        })
    ));

    // Missing file and missing parent directory are I/O errors.
    assert!(matches!(
        ActionMap::load(dir.path.join("missing.bindings")),
        Err(BindingsIoError::Io(_))
    ));
    let missing_parent = dir.path.join("no-such-dir").join("out.bindings");
    assert!(matches!(
        map.save(&missing_parent),
        Err(BindingsIoError::Io(_))
    ));
    assert!(!dir.path.join("no-such-dir").exists());

    // Unserializable maps are reported before any file is created.
    let mut invalid = ActionMap::new();
    invalid.bind_action("bad name", [1]);
    let invalid_path = dir.path.join("invalid.bindings");
    let err = invalid.save(&invalid_path).unwrap_err();
    assert!(matches!(
        err,
        BindingsIoError::Bindings(BindingsError::InvalidName { line: 0, .. })
    ));
    assert!(!invalid_path.exists());

    let leftovers: Vec<_> = fs::read_dir(&dir.path)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temp cleanup: {leftovers:?}");
}

#[test]
#[should_panic(expected = "use try_to_text")]
fn to_text_panics_on_invalid_map() {
    let mut map = ActionMap::new();
    map.bind_action("invalid name", [1]);
    let _ = map.to_text();
}

#[test]
fn crlf_and_record_order_are_accepted_canonically() {
    let text = format!(
        "{BINDINGS_HEADER}\r\n\
         axis movement 38,87 65\r\n\
         action forward 38,87\r\n\
         axis empty - -\r\n\
         action idle -\r\n"
    );
    let parsed = ok(ActionMap::from_text(&text));
    assert_eq!(
        parsed.to_text(),
        "trit-input-bindings 1\n\
         action forward 38,87\n\
         action idle -\n\
         axis empty - -\n\
         axis movement 38,87 65\n"
    );
    // CRLF without a final newline.
    let parsed = ok(ActionMap::from_text(&format!(
        "{BINDINGS_HEADER}\r\naction a 1\r\n"
    )));
    assert_eq!(parsed.action_keys("a"), Some([1].as_slice()));
}

#[test]
fn extreme_key_codes_roundtrip() {
    let mut map = ActionMap::new();
    map.bind_action("edge", [0, u32::MAX]);
    map.bind_axis("full", [0, 1, u32::MAX], [u32::MAX - 1]);
    let text = map.to_text();
    assert_eq!(
        text,
        format!(
            "{BINDINGS_HEADER}\naction edge 0,4294967295\naxis full 0,1,4294967295 4294967294\n"
        )
    );
    let restored = ok(ActionMap::from_text(&text));
    assert_eq!(restored.action_keys("edge"), Some([0, u32::MAX].as_slice()));
    assert_eq!(
        restored.axis_keys("full"),
        Some(([0, 1, u32::MAX].as_slice(), [u32::MAX - 1].as_slice()))
    );
    assert_eq!(restored.to_text(), text);
    let mut input = InputState::new();
    let mut restored = restored;
    update(&mut input, &mut restored, &[u32::MAX]);
    assert!(restored.pressed("edge"));
    assert_eq!(restored.axis("full"), 1);
    update(&mut input, &mut restored, &[u32::MAX - 1]);
    assert_eq!(restored.axis("full"), -1);
}
