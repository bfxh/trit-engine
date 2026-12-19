#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory unique per process and per creation.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        loop {
            let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
            let path = base.join(format!("trit-mod-{tag}-{pid}-{id}"));
            match fs::create_dir(&path) {
                Ok(()) => return Self { path },
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("cannot create temp dir {}: {err}", path.display()),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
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

    /// Create an empty directory relative to the temp root.
    pub fn mkdir(&self, rel: &str) -> PathBuf {
        let full = self.path.join(rel);
        fs::create_dir_all(&full).expect("create dir");
        full
    }

    /// Write a single file relative to the temp root.
    pub fn write_file(&self, rel: &str, contents: &str) -> PathBuf {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&full, contents).expect("write file");
        full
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

/// Write a script mod with an empty manifest body for `id` in `phase` (no dependencies).
pub fn write_simple_mod(
    temp: &TempDir,
    dir: &str,
    id: &str,
    version: &str,
    phase: &str,
    script: &str,
) {
    write_mod(temp, dir, &script_manifest(id, version, phase, ""), script);
}
