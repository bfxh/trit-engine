//! Small filesystem helpers: size-limited reads and atomic temp+rename writes.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::CookError;

/// Outcome of a size-limited read.
pub(crate) enum LimitedRead {
    /// File content within the limit.
    Found(Vec<u8>),
    /// File does not exist.
    Missing,
    /// File exists but is larger than the limit.
    TooLarge,
}

/// Reads a regular file up to `limit` bytes without trusting metadata alone.
///
/// A missing file is reported as [`LimitedRead::Missing`]; directories and
/// other non-regular files are I/O errors. At most `limit + 1` bytes are read
/// so an oversized file is detected even if its metadata is stale.
pub(crate) fn read_limited(
    path: &Path,
    limit: usize,
    action: &'static str,
) -> Result<LimitedRead, CookError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(LimitedRead::Missing),
        Err(error) => return Err(CookError::io(action, path, &error)),
    };
    let metadata = file
        .metadata()
        .map_err(|error| CookError::io(action, path, &error))?;
    if !metadata.is_file() {
        return Err(CookError::Io {
            action,
            path: path.to_path_buf(),
            message: "not a regular file".to_string(),
        });
    }
    if metadata.len() > limit as u64 {
        return Ok(LimitedRead::TooLarge);
    }
    let cap = limit.saturating_add(1);
    let mut bytes = Vec::new();
    file.take(cap as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| CookError::io(action, path, &error))?;
    if bytes.len() > limit {
        return Ok(LimitedRead::TooLarge);
    }
    Ok(LimitedRead::Found(bytes))
}

/// Writes `bytes` to `path` atomically.
///
/// The destination's parent directory is created if needed. A uniquely named
/// sibling temporary file is opened with `create_new`, fully written, synced
/// with `sync_all`, closed, and then renamed over the destination. On any
/// failure before the rename, the temporary file is removed and an existing
/// destination is left untouched. If the rename itself fails, the old
/// destination also remains in place.
///
/// The file is synced before the rename; the parent directory is not fsynced,
/// so this is atomic with respect to concurrent readers and crashes of the
/// process, not a guarantee against every possible power-loss ordering.
pub(crate) fn atomic_write(
    path: &Path,
    bytes: &[u8],
    action: &'static str,
) -> Result<(), CookError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        fs::create_dir_all(parent).map_err(|error| CookError::io(action, parent, &error))?;
    }
    if path.file_name().is_none() {
        return Err(CookError::Io {
            action,
            path: path.to_path_buf(),
            message: "destination path has no file name".to_string(),
        });
    }
    let directory = parent.unwrap_or_else(|| Path::new("."));
    let (mut file, temp_path) = create_temp_file(directory, path, action)?;

    let write_result = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| CookError::io(action, &temp_path, &error));
    // Close the handle before renaming, which matters on Windows.
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }

    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(CookError::io(action, path, &error));
    }
    Ok(())
}

fn create_temp_file(
    directory: &Path,
    destination: &Path,
    action: &'static str,
) -> Result<(File, PathBuf), CookError> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    const ATTEMPTS: usize = 1024;
    for _ in 0..ATTEMPTS {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let name = format!(".trit-tmp-{}-{sequence}", std::process::id());
        let temp_path = directory.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => return Ok((file, temp_path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(CookError::io(action, &temp_path, &error)),
        }
    }
    Err(CookError::Io {
        action,
        path: destination.to_path_buf(),
        message: "could not create a unique temporary file".to_string(),
    })
}

// Keep the `io` import used on all platforms for callers that pattern-match
// error kinds via this module's helpers.
#[allow(dead_code)]
fn _error_kind_is_used(kind: ErrorKind) -> bool {
    kind == ErrorKind::NotFound
}
