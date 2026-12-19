#![allow(dead_code)]

//! Shared test helpers: a process-unique, self-cleaning temporary directory and
//! mod-package writers for the mod-host integration test.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory unique per process and per creation.
///
/// The path combines the process id with an atomic serial, so parallel test
/// binaries and repeated creations never share a directory. `Drop` removes only
/// this directory.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        loop {
            let serial = NEXT_ID.fetch_add(1, Ordering::SeqCst);
            let path = base.join(format!("trit-replay-{tag}-{pid}-{serial}"));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create temp dir {}: {error}", path.display()),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// Directory entry names, sorted, to check staging cleanup.
    pub fn entry_names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.path)
            .expect("read temp dir")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// Create `dir` under the temp root and write each `(relative path, contents)` file.
    pub fn write_package(&self, dir: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = self.path.join(dir);
        fs::create_dir_all(&root).expect("create package dir");
        for (rel, contents) in files {
            let full = root.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent dir");
            }
            fs::write(&full, contents).expect("write file");
        }
        root
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Manifest for a `script` mod with the standard required fields.
pub fn script_manifest(id: &str, version: &str, phase: &str, sections: &str) -> String {
    format!(
        "id = \"{id}\"\nversion = \"{version}\"\nkind = \"script\"\napi = \"trit-1.0\"\nside = \"both\"\nauthority = \"server\"\ndeterminism = \"D1\"\nload_phase = \"{phase}\"\nentry = {{ script = \"scripts/main.trit\" }}\n{sections}"
    )
}

/// Write a script mod package `dir` with the given manifest and `scripts/main.trit`.
pub fn write_mod(temp: &TempDir, dir: &str, manifest: &str, script: &str) -> PathBuf {
    temp.write_package(
        dir,
        &[("mod.toml", manifest), ("scripts/main.trit", script)],
    )
}
