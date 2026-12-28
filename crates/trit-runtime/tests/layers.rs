//! The layer contract, as a test.
//!
//! `docs/LAYERS.md` says which crate may depend on which. This test parses every
//! `Cargo.toml` in the workspace and fails the build when that stops being true,
//! and it scans the sources for the handful of names that must never cross a
//! boundary (a renderer that mentions `Sim`, a solver that mentions `SceneFrame`).
//!
//! Why in `trit-runtime`: it is the only crate that already sits above both
//! branches (logic and presentation), so its tests are the natural place to hold
//! the whole picture, and `cargo test` — which CI already runs on both platforms —
//! enforces the architecture without a second tool.

use std::fs;
use std::path::{Path, PathBuf};

/// Normal dependencies each crate is allowed to have.
///
/// Read this table as the architecture:
///
/// - L0 nothing: `kernel` (data model), `latency` (metrics), `sched` (the OS).
/// - L1 geometry and the engine→view contract: `spatial`, `view-adapter`.
/// - L2 dynamics: `sim` (geometry only).
/// - L3 orchestration, inspection, persistence: `runtime`, `check`, `store`.
/// - L4 presentation: `swrast` (contract + geometry, never dynamics).
///
/// Dev-dependencies are deliberately not checked: an integration test is allowed
/// to wire two branches together (that is what `collision_in_tick` does). What is
/// checked is what ships.
const ALLOWED: &[(&str, &[&str])] = &[
    ("trit-kernel", &[]),
    ("trit-latency", &[]),
    ("trit-sched", &[]),
    ("trit-spatial", &[]),
    ("trit-sim", &["trit-spatial"]),
    ("trit-view-adapter", &["trit-kernel"]),
    ("trit-input", &[]),
    ("trit-world", &["trit-sim", "trit-spatial"]),
    ("trit-store", &["trit-kernel"]),
    ("trit-headless", &["trit-kernel"]),
    ("trit-check", &["trit-spatial", "trit-world"]),
    ("trit-game", &["trit-spatial", "trit-world"]),
    (
        "trit-runtime",
        &[
            "trit-kernel",
            "trit-latency",
            "trit-view-adapter",
            "trit-input",
            "trit-world",
            "trit-sim",
            "trit-scene",
            "trit-cloth",
        ],
    ),
    ("trit-swrast", &["trit-view-adapter", "trit-spatial"]),
    ("trit-audio", &[]),
    ("trit-audio-device", &[]),
    ("trit-media", &[]),
    ("trit-physics", &[]),
    ("trit-bridge", &["trit-physics", "trit-world"]),
    ("trit-video", &[]),
    ("trit-mod", &["trit-kernel", "trit-scene"]),
    ("trit-link", &["trit-kernel", "trit-world"]),
    (
        "trit-stream",
        &[
            "trit-jobs",
            "trit-kernel",
            "trit-runtime",
            "trit-scene",
            "trit-world",
        ],
    ),
    ("trit-editor", &["trit-assets", "trit-scene", "trit-world"]),
    ("trit-jobs", &[]),
    (
        "trit-replay",
        &[
            "trit-kernel",
            "trit-mod",
            "trit-scene",
            "trit-scene-runtime",
            "trit-world",
        ],
    ),
    (
        "trit-save",
        &["trit-runtime", "trit-scene", "trit-scene-runtime"],
    ),
    ("trit-wasm", &["trit-mod", "trit-scene"]),
    ("trit-secure", &["trit-link"]),
    ("trit-nat", &[]),
    ("trit-predict", &["trit-link"]),
    ("trit-scene", &[]),
    ("trit-cook", &[]),
    ("trit-anim", &["trit-scene"]),
    ("trit-scene-runtime", &["trit-scene"]),
    (
        "trit-assets",
        &["trit-anim", "trit-cook", "trit-scene", "trit-world"],
    ),
    ("trit-netcode", &["trit-scene"]),
    (
        "trit-netsvc",
        &[
            "trit-kernel",
            "trit-link",
            "trit-nat",
            "trit-netcode",
            "trit-predict",
            "trit-replay",
            "trit-scene",
            "trit-scene-runtime",
            "trit-secure",
            "trit-world",
        ],
    ),
    (
        "trit-qa",
        &[
            "trit-anim",
            "trit-assets",
            "trit-cook",
            "trit-editor",
            "trit-netcode",
            "trit-replay",
            "trit-save",
            "trit-scene",
            "trit-scene-runtime",
        ],
    ),
    ("trit-config", &[]),
    ("trit-l10n", &[]),
    ("trit-rig", &[]),
    ("nedo-trit", &["trit-rig"]),
    (
        "trit-cloth",
        &[
            "trit-scene",
            "trit-scene-runtime",
            "trit-replay",
            "nedo-trit",
        ],
    ),
];

/// Names that must not appear in a crate's sources, with the reason.
///
/// Concrete type and crate names only: prose is free to *talk* about the layer
/// above ("this knows nothing about pixels"), but the code may not touch it.
const FORBIDDEN: &[(&str, &[(&str, &str)])] = &[
    (
        "trit-spatial",
        &[
            ("trit_sim", "geometry must not know the dynamics layer"),
            ("SceneFrame", "geometry must not know the frame contract"),
            (
                "ViewBackend",
                "geometry must not know the presentation contract",
            ),
        ],
    ),
    (
        "trit-sim",
        &[
            ("trit_runtime", "the solver must not know the frame loop"),
            ("trit_swrast", "the solver must not know a renderer"),
            ("trit_check", "the solver must not know the inspector"),
            ("SceneFrame", "the solver must not know the frame contract"),
            (
                "ViewBackend",
                "the solver must not know the presentation contract",
            ),
        ],
    ),
    (
        "trit-check",
        &[
            ("trit_runtime", "the inspector must not drive the loop"),
            ("trit_swrast", "the inspector must not know a renderer"),
            ("SceneFrame", "the inspector looks at positions, not frames"),
        ],
    ),
    (
        "trit-game",
        &[
            ("trit_runtime", "gameplay must not know the frame loop"),
            ("trit_swrast", "gameplay must not know a renderer"),
            ("trit_check", "gameplay must not run the inspector"),
            ("SceneFrame", "gameplay writes velocity, not frames"),
            (
                "ViewBackend",
                "gameplay must not know the presentation contract",
            ),
        ],
    ),
    (
        "trit-swrast",
        &[
            ("trit_runtime", "the renderer must not know the loop"),
            ("trit_sim", "the renderer must not link the solver"),
            ("trit_check", "the renderer must not run the inspector"),
            ("Sim", "the renderer must not own bodies"),
            ("Mover", "the renderer must not own bodies"),
            ("SpaceSim", "the renderer must not own bodies"),
            ("move_and_slide", "the renderer must not resolve collisions"),
        ],
    ),
    (
        "trit-view-adapter",
        &[
            ("trit_sim", "the contract must not know the solver"),
            ("trit_runtime", "the contract must not know the loop"),
            ("trit_swrast", "the contract must not know a backend"),
        ],
    ),
    (
        "trit-latency",
        &[("trit_runtime", "metrics must not know the loop")],
    ),
    (
        "trit-input",
        &[
            ("trit_runtime", "the device layer must not know the loop"),
            ("trit_swrast", "the device layer must not know a renderer"),
            ("SceneFrame", "input never sees a frame"),
            ("ViewBackend", "input must not be a renderer method"),
        ],
    ),
    (
        "trit-world",
        &[
            ("trit_runtime", "the world must not know the loop"),
            ("trit_swrast", "the world must not know a renderer"),
            ("SceneFrame", "the world never sees a frame"),
            (
                "InstanceSpec",
                "the world is not drawable; the loop maps it",
            ),
        ],
    ),
    (
        "trit-audio",
        &[
            ("trit_runtime", "mixing must not know the loop"),
            ("trit_world", "mixing must not know world state"),
            ("SceneFrame", "mixing must not know a frame contract"),
            ("ViewBackend", "mixing must not know a backend"),
        ],
    ),
    (
        "trit-mod",
        &[
            ("trit_runtime", "mods must not drive the loop"),
            (
                "trit_world",
                "mods emit commands instead of mutating the world",
            ),
            ("trit_swrast", "mods must not know a renderer"),
            ("SceneFrame", "mods must not know a frame contract"),
            ("ViewBackend", "mods must not know a backend"),
        ],
    ),
    (
        "trit-link",
        &[
            ("trit_runtime", "the link ships snapshots, not frame loops"),
            ("trit_sim", "the link must not solve bodies"),
            ("trit_swrast", "the link must not know a renderer"),
            ("SceneFrame", "the link has its own snapshot contract"),
            ("ViewBackend", "the link must not know a backend"),
        ],
    ),
    (
        "trit-stream",
        &[
            ("trit_sim", "scene scheduling must not solve bodies"),
            ("trit_swrast", "scene scheduling must not render"),
            ("trit_check", "scene scheduling must not inspect bodies"),
            ("SceneFrame", "scene scheduling must not build frames"),
            ("ViewBackend", "scene scheduling must not know a backend"),
        ],
    ),
    (
        "trit-editor",
        &[
            ("trit_runtime", "editing must not drive the frame loop"),
            ("trit_sim", "editing must not solve bodies"),
            ("trit_swrast", "editing must not know a renderer"),
            ("trit_check", "editing must not run the inspector"),
            ("SceneFrame", "editing must not know a frame contract"),
            ("ViewBackend", "editing must not know a backend"),
        ],
    ),
    (
        "trit-jobs",
        &[
            ("trit_runtime", "workers must not know the loop"),
            ("trit_world", "workers must not know world state"),
            ("trit_sim", "workers must not solve bodies"),
            ("SceneFrame", "workers must not know a frame contract"),
            ("ViewBackend", "workers must not know a backend"),
        ],
    ),
    (
        "trit-replay",
        &[
            (
                "trit_runtime",
                "replay drives world ticks directly, not frame loops",
            ),
            ("trit_sim", "replay applies commands through the world API"),
            ("trit_swrast", "replay must not know a renderer"),
            ("SceneFrame", "replay must not know a frame contract"),
            ("ViewBackend", "replay must not know a backend"),
        ],
    ),
    (
        "trit-save",
        &[
            ("trit_sim", "save slots must not solve bodies"),
            ("trit_swrast", "save slots must not know a renderer"),
            ("SceneFrame", "save slots store checkpoints, not frames"),
            ("ViewBackend", "save slots must not know a backend"),
        ],
    ),
    (
        "trit-wasm",
        &[
            ("trit_runtime", "wasm sandbox must not drive the loop"),
            (
                "trit_world",
                "wasm sandbox emits commands, not world writes",
            ),
            ("trit_sim", "wasm sandbox must not solve bodies"),
            ("trit_swrast", "wasm sandbox must not know a renderer"),
            ("SceneFrame", "wasm sandbox must not know a frame contract"),
            ("ViewBackend", "wasm sandbox must not know a backend"),
        ],
    ),
    (
        "trit-secure",
        &[
            ("trit_runtime", "secure transport must not know the loop"),
            (
                "trit_world",
                "secure transport carries messages, not world state",
            ),
            ("trit_sim", "secure transport must not solve bodies"),
            ("trit_swrast", "secure transport must not know a renderer"),
            (
                "SceneFrame",
                "secure transport must not know a frame contract",
            ),
            ("ViewBackend", "secure transport must not know a backend"),
        ],
    ),
    (
        "trit-nat",
        &[
            ("trit_runtime", "nat traversal must not know the loop"),
            ("trit_world", "nat traversal must not know world state"),
            (
                "trit_link",
                "nat traversal is an independent transport helper",
            ),
            ("trit_sim", "nat traversal must not solve bodies"),
            ("SceneFrame", "nat traversal must not know a frame contract"),
            ("ViewBackend", "nat traversal must not know a backend"),
        ],
    ),
    (
        "trit-predict",
        &[
            ("trit_runtime", "client prediction must not drive the loop"),
            (
                "trit_world",
                "prediction consumes snapshots, not authoritative worlds",
            ),
            (
                "trit_sim",
                "prediction must not link the authoritative solver",
            ),
            ("trit_swrast", "prediction must not know a renderer"),
            ("SceneFrame", "prediction must not know a frame contract"),
            ("ViewBackend", "prediction must not know a backend"),
        ],
    ),
    (
        "trit-scene",
        &[
            (
                "trit_world",
                "generic scenes are independent of body physics data",
            ),
            ("trit_sim", "generic scenes must not depend on the solver"),
            ("trit_runtime", "generic scenes must not own the frame loop"),
            ("trit_swrast", "generic scenes must not know a renderer"),
            ("SceneFrame", "generic scenes define their own scene data"),
            ("ViewBackend", "generic scenes must not know a backend"),
        ],
    ),
    (
        "trit-cook",
        &[
            (
                "trit_world",
                "asset cooking is independent of body physics data",
            ),
            ("trit_sim", "asset cooking must not depend on the solver"),
            ("trit_runtime", "asset cooking must not own the frame loop"),
            ("trit_swrast", "asset cooking must not know a renderer"),
            ("SceneFrame", "asset cooking must not know a frame contract"),
            ("ViewBackend", "asset cooking must not know a backend"),
        ],
    ),
    (
        "trit-anim",
        &[
            (
                "trit_world",
                "generic animation is independent of body physics data",
            ),
            (
                "trit_sim",
                "generic animation must not depend on the solver",
            ),
            (
                "trit_runtime",
                "generic animation must not own the frame loop",
            ),
            ("trit_swrast", "generic animation must not know a renderer"),
            (
                "SceneFrame",
                "generic animation must not know a frame contract",
            ),
            ("ViewBackend", "generic animation must not know a backend"),
        ],
    ),
    (
        "trit-scene-runtime",
        &[
            (
                "trit_world",
                "generic scene runtime is independent of body physics data",
            ),
            (
                "trit_sim",
                "generic scene systems must not depend on the solver",
            ),
            (
                "trit_runtime",
                "generic scene runtime must not own the World frame loop",
            ),
            (
                "trit_swrast",
                "generic scene systems must not know a renderer",
            ),
            (
                "SceneFrame",
                "generic scene systems must not know a frame contract",
            ),
            (
                "ViewBackend",
                "generic scene systems must not know a backend",
            ),
        ],
    ),
    (
        "trit-assets",
        &[
            ("trit_sim", "asset tooling must not depend on the solver"),
            (
                "trit_runtime",
                "asset tooling must not own the World frame loop",
            ),
            (
                "trit_scene_runtime",
                "runtime asset loading is independent of the scene schedule",
            ),
            ("trit_swrast", "asset tooling must not know a renderer"),
            ("SceneFrame", "asset tooling must not know a frame contract"),
            ("ViewBackend", "asset tooling must not know a backend"),
        ],
    ),
    (
        "trit-netcode",
        &[
            (
                "trit_world",
                "netcode primitives are independent of body physics data",
            ),
            ("trit_sim", "netcode must not depend on the solver"),
            ("trit_runtime", "netcode must not own the World frame loop"),
            (
                "trit_scene_runtime",
                "netcode must not drive the scene schedule",
            ),
            ("trit_swrast", "netcode must not know a renderer"),
            ("SceneFrame", "netcode must not know a frame contract"),
            ("ViewBackend", "netcode must not know a backend"),
        ],
    ),
    (
        "trit-netsvc",
        &[
            (
                "trit_sim",
                "network services must not depend on the solver directly",
            ),
            (
                "trit_runtime",
                "network services must not own the World frame loop",
            ),
            ("trit_swrast", "network services must not know a renderer"),
            (
                "SceneFrame",
                "network services must not know a frame contract",
            ),
            ("ViewBackend", "network services must not know a backend"),
        ],
    ),
    (
        "trit-qa",
        &[
            (
                "trit_world",
                "quality harness core stays independent of body physics data",
            ),
            (
                "trit_sim",
                "quality harness core must not depend on the solver",
            ),
            (
                "trit_runtime",
                "quality harness core must not own the frame loop",
            ),
            (
                "trit_swrast",
                "quality harness core must not know a renderer",
            ),
            (
                "SceneFrame",
                "quality harness core must not know a frame contract",
            ),
            (
                "ViewBackend",
                "quality harness core must not know a backend",
            ),
        ],
    ),
    (
        "trit-config",
        &[
            (
                "trit_world",
                "config must stay independent of body physics data",
            ),
            ("trit_sim", "config must not depend on the solver"),
            ("trit_runtime", "config must not own the frame loop"),
            ("trit_swrast", "config must not know a renderer"),
            ("SceneFrame", "config must not know a frame contract"),
            ("ViewBackend", "config must not know a backend"),
        ],
    ),
    (
        "trit-l10n",
        &[
            (
                "trit_world",
                "localization must stay independent of body physics data",
            ),
            ("trit_sim", "localization must not depend on the solver"),
            ("trit_runtime", "localization must not own the frame loop"),
            ("trit_swrast", "localization must not know a renderer"),
            ("SceneFrame", "localization must not know a frame contract"),
            ("ViewBackend", "localization must not know a backend"),
        ],
    ),
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate lives at <root>/crates/<name>")
        .to_path_buf()
}

/// Crate name -> normal dependencies, from `<root>/crates/*/Cargo.toml`.
fn normal_dependencies(root: &Path) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(root.join("crates"))
        .expect("crates dir")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.join("Cargo.toml").is_file())
        .collect();
    entries.sort();

    for dir in entries {
        let name = dir
            .file_name()
            .expect("name")
            .to_string_lossy()
            .into_owned();
        let text = fs::read_to_string(dir.join("Cargo.toml")).expect("manifest");
        let mut section = String::new();
        let mut deps = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                section = line.trim_matches(&['[', ']'][..]).to_string();
                continue;
            }
            if section != "dependencies" && section != "build-dependencies" {
                continue;
            }
            let Some((key, _)) = line.split_once('=') else {
                continue;
            };
            // `trit-kernel = {...}` and `trit-kernel.workspace = true` are both
            // declarations of the same dependency.
            let key = key.trim();
            let key = key.split('.').next().unwrap_or(key).trim();
            if key.starts_with("trit-") || key.starts_with("trit_") {
                deps.push(key.replace('_', "-"));
            }
        }
        deps.sort();
        out.push((name.replace('_', "-"), deps));
    }
    out
}

fn sources(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = fs::read_to_string(&path).unwrap_or_default();
                files.push((path, text));
            }
        }
    }
    files
}

/// Whole-identifier match, so `Sim` does not fire on `Simple` and `trit_sim` does
/// not fire on `trit_simple`.
fn contains_word(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(offset) = haystack[start..].find(needle) {
        let at = start + offset;
        let before = haystack[..at].chars().next_back();
        let after = haystack[at + needle.len()..].chars().next();
        let ident = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        if !ident(before) && !ident(after) {
            return true;
        }
        start = at + needle.len();
    }
    false
}

#[test]
fn crates_only_depend_downward() {
    let root = workspace_root();
    let graph = normal_dependencies(&root);

    let mut problems = Vec::new();
    for (name, deps) in &graph {
        let Some((_, allowed)) = ALLOWED.iter().find(|(n, _)| n == name) else {
            problems.push(format!(
                "{name}: not in the layer table — add it to ALLOWED in this test and to docs/LAYERS.md"
            ));
            continue;
        };
        for dep in deps {
            if !allowed.contains(&dep.as_str()) {
                problems.push(format!(
                    "{name} -> {dep}: not allowed (allowed: {:?})",
                    allowed
                ));
            }
        }
    }
    for (name, _) in ALLOWED {
        if !graph.iter().any(|(n, _)| n == name) {
            problems.push(format!(
                "{name}: listed in the table but not in the workspace"
            ));
        }
    }

    eprintln!("layer graph:");
    for (name, deps) in &graph {
        eprintln!("  {name} -> {deps:?}");
    }
    assert!(
        problems.is_empty(),
        "layer violations:\n  {}\n\nSee docs/LAYERS.md.",
        problems.join("\n  ")
    );
}

#[test]
fn no_crate_names_the_layer_above_it() {
    let root = workspace_root();
    let mut problems = Vec::new();

    for (crate_name, rules) in FORBIDDEN {
        let dir = root.join("crates").join(crate_name).join("src");
        for (path, text) in sources(&dir) {
            for (needle, why) in *rules {
                if contains_word(&text, needle) {
                    let rel = path.strip_prefix(&root).unwrap_or(&path);
                    problems.push(format!("{}: mentions `{needle}` ({why})", rel.display()));
                }
            }
        }
    }

    assert!(
        problems.is_empty(),
        "cross-layer names in sources:\n  {}\n\nSee docs/LAYERS.md.",
        problems.join("\n  ")
    );
}
