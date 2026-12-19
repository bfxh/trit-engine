#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use trit_cook::{
    Artifact, AssetGuid, CookError, ImportInput, ImportOutput, Importer, ImporterId, SourceRecord,
};

/// A uniquely named temporary directory under `D:/tmp` when available,
/// otherwise under the system temporary directory. Removed on drop.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "trit-cook-test-{}-{}-{}",
            std::process::id(),
            label,
            sequence
        );
        let path = temp_base().join(name);
        fs::create_dir_all(&path).expect("create test temp directory");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, relative: &str) -> PathBuf {
        self.path.join(relative)
    }

    /// Writes a file below the temporary directory, creating parent folders.
    pub fn write(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent directory");
        }
        fs::write(&path, bytes).expect("write test file");
        path
    }

    pub fn read(&self, relative: &str) -> Vec<u8> {
        fs::read(self.path.join(relative)).expect("read test file")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn temp_base() -> PathBuf {
    let preferred = PathBuf::from("D:/tmp");
    if preferred.is_dir() {
        return preferred;
    }
    if fs::create_dir_all(&preferred).is_ok() && preferred.is_dir() {
        return preferred;
    }
    std::env::temp_dir()
}

/// Builds a deterministic GUID from one repeated byte.
pub fn guid(byte: u8) -> AssetGuid {
    AssetGuid::from_bytes([byte; 16])
}

pub fn importer_id(name: &str) -> ImporterId {
    ImporterId::new(name).expect("valid importer id")
}

pub fn record(guid: AssetGuid, path: &str, importer: &str) -> SourceRecord {
    SourceRecord::new(guid, path, importer_id(importer))
}

pub fn counter() -> Arc<AtomicUsize> {
    Arc::new(AtomicUsize::new(0))
}

pub fn call_count(counter: &Arc<AtomicUsize>) -> usize {
    counter.load(Ordering::SeqCst)
}

type Behavior = Box<dyn Fn(&ImportInput<'_>) -> Result<ImportOutput, CookError>>;

/// A configurable importer that counts its invocations.
pub struct TestImporter {
    name: String,
    version: u32,
    calls: Arc<AtomicUsize>,
    behavior: Behavior,
}

impl TestImporter {
    pub fn new(
        name: &str,
        version: u32,
        calls: &Arc<AtomicUsize>,
        behavior: impl Fn(&ImportInput<'_>) -> Result<ImportOutput, CookError> + 'static,
    ) -> Self {
        Self {
            name: name.to_string(),
            version,
            calls: Arc::clone(calls),
            behavior: Box::new(behavior),
        }
    }

    /// Produces `main` (the source bytes) and `meta` (GUID, path, settings).
    pub fn echo(name: &str, version: u32, calls: &Arc<AtomicUsize>) -> Self {
        Self::new(name, version, calls, |input| {
            let mut meta = format!("{}|{}|", input.guid, input.path).into_bytes();
            for (key, value) in input.settings {
                meta.extend_from_slice(key.as_bytes());
                meta.push(b'=');
                meta.extend_from_slice(value.as_bytes());
                meta.push(b';');
            }
            Ok(ImportOutput {
                artifacts: vec![
                    Artifact {
                        label: "main".to_string(),
                        bytes: input.source.to_vec(),
                    },
                    Artifact {
                        label: "meta".to_string(),
                        bytes: meta,
                    },
                ],
            })
        })
    }

    /// Produces a single `out` artifact from a transform of the input.
    pub fn single(
        name: &str,
        version: u32,
        calls: &Arc<AtomicUsize>,
        transform: impl Fn(&ImportInput<'_>) -> Vec<u8> + 'static,
    ) -> Self {
        Self::new(name, version, calls, move |input| {
            Ok(ImportOutput {
                artifacts: vec![Artifact {
                    label: "out".to_string(),
                    bytes: transform(input),
                }],
            })
        })
    }
}

impl Importer for TestImporter {
    fn name(&self) -> &str {
        &self.name
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn import(&self, input: &ImportInput<'_>) -> Result<ImportOutput, CookError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.behavior)(input)
    }
}
