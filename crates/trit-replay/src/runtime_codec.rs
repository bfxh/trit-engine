//! Versioned binary persistence for [`SceneRuntimeReplay`].
//!
//! # Format (version 1)
//!
//! The runtime replay format is independent from the world and generic scene
//! replay formats. All integer fields are little-endian. The file starts with
//! a 29-byte header:
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 17   | magic `TRITSCENERTREPLAY` (ASCII) |
//! | 17     | 4    | format version (`u32`, currently `1`) |
//! | 21     | 8    | checksum: FNV-1a 64 of every byte after this field |
//! | 29     | ...  | payload |
//!
//! Payload, in order:
//!
//! - `fixed_dt_ns` (`u64`, validated to be in `1..=MAX_DT_NS`);
//! - initial checkpoint text: `u32` byte length followed by UTF-8 bytes (at
//!   most [`crate::MAX_INITIAL_RUNTIME_BYTES`]);
//! - initial digest: 16 bytes ([`WorldDigest::as_bytes`]);
//! - frame count (`u32`, at most [`crate::MAX_FRAMES`]);
//! - frames, each 24 bytes: frame index (`u64`, consecutive from `0`) and
//!   16-byte digest.
//!
//! Per-step `StepReport` values are not stored; a frame consists only of its
//! index and digest.
//!
//! The checksum is a non-cryptographic change detector, not a signature.
//! Decoding is strict: an input above [`crate::MAX_RUNTIME_REPLAY_BYTES`] is
//! refused before any parse; magic, version, header completeness and checksum
//! are checked first; every declared length and count is compared with its
//! hard limit and with the remaining bytes before memory is allocated or bytes
//! are copied; truncated data, trailing bytes, invalid UTF-8, duplicate or
//! skipped frame indices, zero or too-large `fixed_dt_ns` and bad checkpoint
//! text are refused; the decoded initial checkpoint must be canonicalizable
//! and its fixed step must equal the stored `fixed_dt_ns`; and its canonical
//! digest must equal the stored initial digest.
//!
//! [`SceneRuntimeReplay::save`] writes a uniquely named sibling `create_new`
//! temporary file, fsyncs it and renames it over the destination; a failed
//! write or rename removes the temporary file and keeps the old destination
//! (for example a directory or a locked file on Windows). [`SceneRuntimeReplay::load`]
//! checks the file size against [`crate::MAX_RUNTIME_REPLAY_BYTES`] from its
//! metadata before reading it.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_scene_runtime::SceneRuntimeCheckpoint;

use crate::digest::{digest_text, fnv1a_64, WorldDigest};
use crate::runtime_replay::{
    validate_runtime_dt, RuntimeReplayError, RuntimeReplayFrame, SceneRuntimeReplay,
};
use crate::{MAX_FRAMES, MAX_INITIAL_RUNTIME_BYTES, MAX_RUNTIME_REPLAY_BYTES};

/// File magic: `TRITSCENERTREPLAY` (17 bytes).
pub(crate) const RUNTIME_REPLAY_MAGIC: &[u8; 17] = b"TRITSCENERTREPLAY";
/// The only runtime replay format version this crate writes and reads.
pub(crate) const RUNTIME_FORMAT_VERSION: u32 = 1;
/// Magic (17) + version (4) + checksum (8).
pub(crate) const RUNTIME_HEADER_LEN: usize = 17 + 4 + 8;
/// Frame index (8) + digest (16).
pub(crate) const RUNTIME_FRAME_SIZE: usize = 8 + 16;
const DIGEST_LEN: usize = 16;

/// Encoded byte length of the payload fields that precede the frames.
pub(crate) fn runtime_initial_payload_len(text_len: usize) -> usize {
    8 + 4 + text_len + DIGEST_LEN + 4
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// A bounds-checked reader over the payload; every read fails with `Truncated`
/// instead of panicking or reading past the end.
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], RuntimeReplayError> {
        if self.remaining() < len {
            return Err(RuntimeReplayError::Truncated);
        }
        let start = self.pos;
        self.pos += len;
        Ok(&self.bytes[start..self.pos])
    }

    fn u32(&mut self) -> Result<u32, RuntimeReplayError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, RuntimeReplayError> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(raw))
    }
}

fn digest_from_slice(bytes: &[u8]) -> WorldDigest {
    let mut raw = [0u8; DIGEST_LEN];
    raw.copy_from_slice(bytes);
    WorldDigest::from_bytes(raw)
}

impl SceneRuntimeReplay {
    /// Validate every format limit of this replay and return its encoded
    /// payload length (everything after the 29-byte header).
    fn validate_for_encoding(&self) -> Result<usize, RuntimeReplayError> {
        if self.initial_checkpoint_text.len() > MAX_INITIAL_RUNTIME_BYTES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "initial checkpoint bytes",
                value: self.initial_checkpoint_text.len() as u64,
                max: MAX_INITIAL_RUNTIME_BYTES as u64,
            });
        }
        if self.frames.len() > MAX_FRAMES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "frames",
                value: self.frames.len() as u64,
                max: MAX_FRAMES as u64,
            });
        }
        validate_runtime_dt(self.fixed_dt_ns)?;
        for (expected_index, frame) in self.frames.iter().enumerate() {
            let expected = expected_index as u64;
            if frame.index < expected {
                return Err(RuntimeReplayError::DuplicateFrame(frame.index));
            }
            if frame.index > expected {
                return Err(RuntimeReplayError::FrameGap {
                    expected,
                    found: frame.index,
                });
            }
        }
        let payload_len = runtime_initial_payload_len(self.initial_checkpoint_text.len())
            .saturating_add(self.frames.len().saturating_mul(RUNTIME_FRAME_SIZE));
        let total = RUNTIME_HEADER_LEN.saturating_add(payload_len);
        if total > MAX_RUNTIME_REPLAY_BYTES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "runtime replay bytes",
                value: total as u64,
                max: MAX_RUNTIME_REPLAY_BYTES as u64,
            });
        }
        Ok(payload_len)
    }

    /// Encode this replay into the version-1 binary format described in the
    /// module docs.
    ///
    /// Every limit (initial checkpoint text, frame count, fixed step and total
    /// encoded size) is checked before any output is allocated; an oversized
    /// replay is refused with [`RuntimeReplayError::LimitExceeded`]. Encoding
    /// is deterministic: the same replay always produces identical bytes.
    pub fn to_bytes(&self) -> Result<Vec<u8>, RuntimeReplayError> {
        let payload_len = self.validate_for_encoding()?;
        let total = RUNTIME_HEADER_LEN.saturating_add(payload_len);
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(RUNTIME_REPLAY_MAGIC);
        out.extend_from_slice(&RUNTIME_FORMAT_VERSION.to_le_bytes());
        let checksum_at = out.len();
        out.extend_from_slice(&[0u8; 8]);
        push_u64(&mut out, self.fixed_dt_ns);
        push_u32(&mut out, self.initial_checkpoint_text.len() as u32);
        out.extend_from_slice(self.initial_checkpoint_text.as_bytes());
        out.extend_from_slice(&self.initial_digest.as_bytes());
        push_u32(&mut out, self.frames.len() as u32);
        for frame in &self.frames {
            push_u64(&mut out, frame.index);
            out.extend_from_slice(&frame.digest.as_bytes());
        }
        let checksum = fnv1a_64(&out[RUNTIME_HEADER_LEN..]);
        out[checksum_at..checksum_at + 8].copy_from_slice(&checksum.to_le_bytes());
        Ok(out)
    }

    /// Decode a runtime replay from the version-1 binary format described in
    /// the module docs.
    ///
    /// Decoding is strict and bounded:
    ///
    /// - an input slice larger than [`MAX_RUNTIME_REPLAY_BYTES`] is refused
    ///   before any parse ([`RuntimeReplayError::LimitExceeded`]);
    /// - magic, version, header completeness and the FNV-1a 64 checksum are
    ///   checked first ([`RuntimeReplayError::BadMagic`],
    ///   [`RuntimeReplayError::UnsupportedVersion`],
    ///   [`RuntimeReplayError::Truncated`],
    ///   [`RuntimeReplayError::ChecksumMismatch`]);
    /// - every declared length and count is compared with its hard limit and
    ///   the remaining bytes **before** memory is allocated or bytes are copied
    ///   ([`RuntimeReplayError::LimitExceeded`],
    ///   [`RuntimeReplayError::Truncated`]);
    /// - truncated data, trailing bytes, invalid UTF-8, zero or too-large
    ///   `fixed_dt_ns` ([`RuntimeReplayError::ZeroDt`]) and duplicate,
    ///   out-of-order or skipped frame indices are rejected;
    /// - the initial checkpoint text is parsed with
    ///   [`SceneRuntimeCheckpoint::from_text`] and canonicalized
    ///   ([`RuntimeReplayError::InvalidInitialCheckpoint`]); its fixed step
    ///   must equal the stored `fixed_dt_ns`
    ///   ([`RuntimeReplayError::FixedStepMismatch`]); and its canonical digest
    ///   must equal the stored initial digest
    ///   ([`RuntimeReplayError::InitialDigestMismatch`]).
    pub fn from_bytes(bytes: &[u8]) -> Result<SceneRuntimeReplay, RuntimeReplayError> {
        if bytes.len() > MAX_RUNTIME_REPLAY_BYTES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "runtime replay bytes",
                value: bytes.len() as u64,
                max: MAX_RUNTIME_REPLAY_BYTES as u64,
            });
        }
        if bytes.len() < RUNTIME_REPLAY_MAGIC.len() {
            return Err(RuntimeReplayError::Truncated);
        }
        if &bytes[..RUNTIME_REPLAY_MAGIC.len()] != RUNTIME_REPLAY_MAGIC {
            return Err(RuntimeReplayError::BadMagic);
        }
        if bytes.len() < RUNTIME_HEADER_LEN {
            return Err(RuntimeReplayError::Truncated);
        }
        let version = u32::from_le_bytes([bytes[17], bytes[18], bytes[19], bytes[20]]);
        if version != RUNTIME_FORMAT_VERSION {
            return Err(RuntimeReplayError::UnsupportedVersion(version));
        }
        let mut checksum_raw = [0u8; 8];
        checksum_raw.copy_from_slice(&bytes[21..29]);
        let expected_checksum = u64::from_le_bytes(checksum_raw);
        let payload = &bytes[RUNTIME_HEADER_LEN..];
        let actual_checksum = fnv1a_64(payload);
        if actual_checksum != expected_checksum {
            return Err(RuntimeReplayError::ChecksumMismatch {
                expected: expected_checksum,
                actual: actual_checksum,
            });
        }

        let mut cursor = Cursor::new(payload);
        let fixed_dt_ns = cursor.u64()?;
        validate_runtime_dt(fixed_dt_ns)?;

        let text_len = cursor.u32()? as usize;
        if text_len > MAX_INITIAL_RUNTIME_BYTES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "initial checkpoint bytes",
                value: text_len as u64,
                max: MAX_INITIAL_RUNTIME_BYTES as u64,
            });
        }
        let text_bytes = cursor.take(text_len)?;
        let raw_text =
            std::str::from_utf8(text_bytes).map_err(|_| RuntimeReplayError::InvalidUtf8)?;
        let stored_digest = digest_from_slice(cursor.take(DIGEST_LEN)?);

        let frame_count = cursor.u32()? as usize;
        if frame_count > MAX_FRAMES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "frames",
                value: frame_count as u64,
                max: MAX_FRAMES as u64,
            });
        }
        // Every frame needs exactly its fixed header; reject an impossible
        // count before reserving a frame vector.
        if (frame_count as u64).saturating_mul(RUNTIME_FRAME_SIZE as u64)
            > cursor.remaining() as u64
        {
            return Err(RuntimeReplayError::Truncated);
        }
        let mut frames = Vec::with_capacity(frame_count);
        for expected_index in 0..frame_count {
            let frame_index = cursor.u64()?;
            let expected = expected_index as u64;
            if frame_index < expected {
                return Err(RuntimeReplayError::DuplicateFrame(frame_index));
            }
            if frame_index > expected {
                return Err(RuntimeReplayError::FrameGap {
                    expected,
                    found: frame_index,
                });
            }
            let digest = digest_from_slice(cursor.take(DIGEST_LEN)?);
            frames.push(RuntimeReplayFrame {
                index: frame_index,
                digest,
            });
        }
        if cursor.remaining() != 0 {
            return Err(RuntimeReplayError::TrailingBytes {
                extra: cursor.remaining(),
            });
        }

        let checkpoint = SceneRuntimeCheckpoint::from_text(raw_text)
            .map_err(|error| RuntimeReplayError::InvalidInitialCheckpoint(error.to_string()))?;
        let canonical = checkpoint
            .try_to_text()
            .map_err(|error| RuntimeReplayError::InvalidInitialCheckpoint(error.to_string()))?;
        if canonical.len() > MAX_INITIAL_RUNTIME_BYTES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "initial checkpoint bytes",
                value: canonical.len() as u64,
                max: MAX_INITIAL_RUNTIME_BYTES as u64,
            });
        }
        if checkpoint.fixed_dt_ns() != fixed_dt_ns {
            return Err(RuntimeReplayError::FixedStepMismatch {
                expected: fixed_dt_ns,
                found: checkpoint.fixed_dt_ns(),
            });
        }
        let actual_digest = digest_text(&canonical);
        if actual_digest != stored_digest {
            return Err(RuntimeReplayError::InitialDigestMismatch {
                expected: stored_digest,
                actual: actual_digest,
            });
        }
        Ok(SceneRuntimeReplay {
            initial_checkpoint_text: canonical,
            initial_digest: stored_digest,
            fixed_dt_ns,
            frames,
        })
    }

    /// Atomically save this runtime replay to `path` in the version-1 binary
    /// format.
    ///
    /// The encoded replay is validated and checked against every limit
    /// **before** anything is written; an oversized replay is refused with
    /// [`RuntimeReplayError::LimitExceeded`] and leaves `path` and the
    /// directory untouched.
    ///
    /// The bytes are written to a uniquely named temporary file in the
    /// destination's directory (`.` + destination name +
    /// `.runtime-replay-<pid>-<n>.tmp`), created with `create_new`, fsynced with
    /// `sync_all`, and then renamed over `path` (on Unix the parent directory
    /// is fsynced too, best effort). If writing or the rename fails the staged
    /// temporary file is removed, an existing file at `path` is left as it was
    /// and [`RuntimeReplayError::Io`] is returned.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), RuntimeReplayError> {
        let bytes = self.to_bytes()?;
        if bytes.len() > MAX_RUNTIME_REPLAY_BYTES {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "runtime replay bytes",
                value: bytes.len() as u64,
                max: MAX_RUNTIME_REPLAY_BYTES as u64,
            });
        }
        replace_file_atomically(path.as_ref(), &bytes).map_err(RuntimeReplayError::Io)
    }

    /// Load a runtime replay from `path`.
    ///
    /// The file size is checked against [`MAX_RUNTIME_REPLAY_BYTES`] with
    /// `fs::metadata` before the file is read, then
    /// [`SceneRuntimeReplay::from_bytes`] applies the full strict validation.
    /// A missing or unreadable file is [`RuntimeReplayError::Io`].
    pub fn load(path: impl AsRef<Path>) -> Result<SceneRuntimeReplay, RuntimeReplayError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(RuntimeReplayError::Io)?;
        if metadata.len() > MAX_RUNTIME_REPLAY_BYTES as u64 {
            return Err(RuntimeReplayError::LimitExceeded {
                what: "runtime replay bytes",
                value: metadata.len(),
                max: MAX_RUNTIME_REPLAY_BYTES as u64,
            });
        }
        let bytes = fs::read(path).map_err(RuntimeReplayError::Io)?;
        Self::from_bytes(&bytes)
    }
}

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// Removes a staged temp file unless the rename consumed it.
struct StageFile(Option<PathBuf>);

impl StageFile {
    fn keep(&mut self) {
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
/// Windows a destination that is a directory or a locked file fails the rename
/// while the old destination stays.
pub(crate) fn replace_file_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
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
            ".runtime-replay-{}-{}.tmp",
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
                    "write of staged runtime replay file {} failed (destination untouched): {error}",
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
fn sync_parent_dir(parent: &Path) {
    // Best effort: the file contents are already fsynced and renamed.
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) {}
