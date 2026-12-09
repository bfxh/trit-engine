use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use trit_kernel::ZoneId;

use crate::{zone_directory, StoreError};

/// Advisory, OS-level lock for one Zone directory.
///
/// Writers take an exclusive lock; read-only replay takes a shared lock. The
/// lock is held by the open file handle, not by a PID file. If the process
/// exits or crashes, the OS releases the lock; a leftover `writer.lock` file is
/// harmless metadata. Both paths are non-blocking: a conflicting lock gets
/// `StoreError::ZoneLocked` instead of waiting.
#[derive(Debug)]
pub struct ZoneLock {
    file: File,
    path: PathBuf,
}

impl ZoneLock {
    /// Exclusive writer lock. A reader or a second writer cannot enter.
    pub fn acquire(root: impl AsRef<Path>, zone: ZoneId) -> Result<Self, StoreError> {
        Self::acquire_mode(root, zone, true)
    }

    /// Shared read-only lock. Multiple readers may enter; a writer cannot.
    pub fn acquire_shared(root: impl AsRef<Path>, zone: ZoneId) -> Result<Self, StoreError> {
        Self::acquire_mode(root, zone, false)
    }

    fn acquire_mode(
        root: impl AsRef<Path>,
        zone: ZoneId,
        exclusive: bool,
    ) -> Result<Self, StoreError> {
        let zone_root = zone_directory(root, zone);
        fs::create_dir_all(&zone_root).map_err(|source| StoreError::Io {
            path: zone_root.clone(),
            source,
        })?;
        let path = zone_root.join("writer.lock");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|source| StoreError::Io {
                path: path.clone(),
                source,
            })?;

        let lock_result = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match lock_result {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(StoreError::ZoneLocked { path });
            }
            Err(TryLockError::Error(source)) => {
                return Err(StoreError::Io {
                    path: path.clone(),
                    source,
                });
            }
        }

        if exclusive {
            // Metadata is diagnostic only; it is written after the lock is held.
            file.set_len(0)
                .and_then(|()| file.write_all(owner_metadata().as_bytes()))
                .map_err(|source| StoreError::Io {
                    path: path.clone(),
                    source,
                })?;
        }
        Ok(Self { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ZoneLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn owner_metadata() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    format!("pid={} acquired_unix_ms={now}\n", std::process::id())
}
