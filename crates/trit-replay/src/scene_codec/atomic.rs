//! Atomic file replacement and staging file guard.
//!
//! Split out of `scene_codec.rs` in round 107; same code, own module.

use super::*;

pub(super) static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// Removes a staged temp file unless the rename consumed it.
pub(super) struct StageFile(Option<PathBuf>);

impl StageFile {
    pub(super) fn keep(&mut self) {
        self.0 = None;
    }
}

impl Drop for StageFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Stage in the destination's directory, fsync, then rename over `path`.
///
/// A failed write or rename removes the stage and never truncates `path`; on
/// Windows a destination that is locked fails the rename while the old file
/// stays.
pub(super) fn replace_file_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let Some(name) = path.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "save destination needs a file name",
        ));
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for _ in 0..64 {
        let mut stage_name = OsString::from(".");
        stage_name.push(name);
        stage_name.push(format!(
            ".scene-replay-{}-{}.tmp",
            std::process::id(),
            NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
        ));
        let stage_path = parent.join(stage_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let mut stage = StageFile(Some(stage_path.clone()));
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        written.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "write of staged scene replay file {} failed (destination untouched): {error}",
                    stage_path.display()
                ),
            )
        })?;
        if let Err(error) = fs::rename(&stage_path, path) {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "atomic replace of {} failed (old destination kept): {error}",
                    path.display()
                ),
            ));
        }
        stage.keep();
        sync_parent_dir(parent);
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "temporary save names are exhausted",
    ))
}

#[cfg(unix)]
pub(super) fn sync_parent_dir(parent: &Path) {
    // Best effort: the file contents are already fsynced and renamed.
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
pub(super) fn sync_parent_dir(_parent: &Path) {}
