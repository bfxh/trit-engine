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
        ],
    ),
    ("trit-swrast", &["trit-view-adapter", "trit-spatial"]),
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
