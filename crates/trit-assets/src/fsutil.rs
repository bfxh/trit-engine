//! Internal filesystem helpers: bounded reads and atomic temp+sync+rename writes.
//!
//! Both helpers are crate-private; public modules translate [`FsError`] into
//! their own error types.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// An I/O failure from one of the filesystem helpers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FsError {
    /// An operating-system operation failed.
    Io {
        /// Short description of what was being attempted.
        action: &'static str,
        /// Path involved in the operation.
        path: PathBuf,
        /// Operating-system error text.
        message: String,
    },
}

impl FsError {
    fn io(action: &'static str, path: &Path, error: &std::io::Error) -> Self {
        Self::Io {
            action,
            path: path.to_path_buf(),
            message: error.to_string(),
        }
    }
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                action,
                path,
                message,
            } => write!(
                f,
                "I/O error while trying to {action} at {}: {message}",
                path.display()
            ),
        }
    }
}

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
/// A missing file yields [`LimitedRead::Missing`]; non-regular files are I/O
/// errors. At most `limit + 1` bytes are read so stale metadata cannot hide an
/// oversized file.
pub(crate) fn read_limited(
    path: &Path,
    limit: usize,
    action: &'static str,
) -> Result<LimitedRead, FsError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(LimitedRead::Missing),
        Err(error) => return Err(FsError::io(action, path, &error)),
    };
    let metadata = file
        .metadata()
        .map_err(|error| FsError::io(action, path, &error))?;
    if !metadata.is_file() {
        return Err(FsError::Io {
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
        .map_err(|error| FsError::io(action, path, &error))?;
    if bytes.len() > limit {
        return Ok(LimitedRead::TooLarge);
    }
    Ok(LimitedRead::Found(bytes))
}

/// Writes `bytes` to `path` atomically.
///
/// The destination's parent directory is created when needed. A uniquely named
/// sibling temporary file is opened with `create_new`, fully written, synced
/// with `sync_all`, closed and renamed over the destination. On any failure the
/// temporary file is removed and an existing destination is left untouched.
pub(crate) fn atomic_write(path: &Path, bytes: &[u8], action: &'static str) -> Result<(), FsError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = parent {
        fs::create_dir_all(parent).map_err(|error| FsError::io(action, parent, &error))?;
    }
    if path.file_name().is_none() {
        return Err(FsError::Io {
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
        .map_err(|error| FsError::io(action, &temp_path, &error));
    // Close the handle before renaming, which matters on Windows.
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(FsError::io(action, path, &error));
    }
    Ok(())
}

fn create_temp_file(
    directory: &Path,
    destination: &Path,
    action: &'static str,
) -> Result<(File, PathBuf), FsError> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    const ATTEMPTS: usize = 1024;
    for _ in 0..ATTEMPTS {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let name = format!(".trit-assets-tmp-{}-{sequence}", std::process::id());
        let temp_path = directory.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => return Ok((file, temp_path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(FsError::io(action, &temp_path, &error)),
        }
    }
    Err(FsError::Io {
        action,
        path: destination.to_path_buf(),
        message: "could not create a unique temporary file".to_string(),
    })
}
