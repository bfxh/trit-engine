//! Versioned binary persistence for [`Replay`].
//!
//! # Format (version 1)
//!
//! All integer fields are little-endian. The file starts with a 22-byte header:
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 10   | magic `TRITREPLAY` (ASCII) |
//! | 10     | 4    | format version (`u32`, currently `1`) |
//! | 14     | 8    | checksum: FNV-1a 64 of every byte after this field |
//! | 22     | ...  | payload |
//!
//! Payload, in order:
//!
//! - `dt_ns` (`u64`);
//! - initial world text: `u32` byte length followed by UTF-8 bytes;
//! - initial digest: 16 bytes ([`WorldDigest::as_bytes`]);
//! - frame count (`u32`);
//! - frames, each: frame index (`u64`, consecutive from `0`), 16-byte digest,
//!   command count (`u32`), then commands tagged as:
//!   - `1` `SpawnBox`: `zone u64`, `center [i64; 3]`, `half [i64; 3]`,
//!     `velocity [i64; 3]`, `mass u32`, `asset u64`;
//!   - `2` `Despawn`: `zone u64`, `body u64`;
//!   - `3` `Teleport`: `zone u64`, `body u64`, `center [i64; 3]`;
//!   - `4` `SetVelocity`: `zone u64`, `body u64`, `velocity [i64; 3]`;
//!   - `5` `SetBodyAsset`: `zone u64`, `body u64`, `asset u64`;
//!   - `6` `AddStatic`: `zone u64`, `min [i64; 3]`, `max [i64; 3]`, `asset u64`;
//!   - `7` `RemoveStatic`: `zone u64`, `id u64`;
//!   - `8` `Signal`: `u32` byte length followed by UTF-8 bytes (empty allowed).
//!
//! The checksum is a non-cryptographic change detector, not a signature. Decoding
//! is strict: every length and count is checked against its limit before memory is
//! allocated or bytes are copied, truncated or trailing data is rejected, unknown
//! tags, invalid UTF-8, non-consecutive (duplicate or skipped) frame indices and a
//! zero or too-large `dt_ns` are refused, and the decoded initial world text must
//! parse and digest to the stored initial digest.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_world::World;

use crate::command::ReplayCommand;
use crate::digest::{digest_text, fnv1a_64, WorldDigest};
use crate::error::ReplayError;
use crate::replay::{validate_dt, Replay, ReplayFrame};
use crate::{
    MAX_COMMANDS_PER_FRAME, MAX_FRAMES, MAX_FRAME_COMMAND_BYTES, MAX_INITIAL_WORLD_BYTES,
    MAX_REPLAY_BYTES, MAX_SIGNAL_BYTES,
};

/// File magic: `TRITREPLAY`.
pub(crate) const MAGIC: &[u8; 10] = b"TRITREPLAY";
/// The only format version this crate writes and reads.
pub(crate) const FORMAT_VERSION: u32 = 1;
/// Magic (10) + version (4) + checksum (8).
pub(crate) const HEADER_LEN: usize = 10 + 4 + 8;
/// Frame index (8) + digest (16) + command count (4).
pub(crate) const FRAME_OVERHEAD: usize = 8 + 16 + 4;
const DIGEST_LEN: usize = 16;

const TAG_SPAWN_BOX: u8 = 1;
const TAG_DESPAWN: u8 = 2;
const TAG_TELEPORT: u8 = 3;
const TAG_SET_VELOCITY: u8 = 4;
const TAG_SET_BODY_ASSET: u8 = 5;
const TAG_ADD_STATIC: u8 = 6;
const TAG_REMOVE_STATIC: u8 = 7;
const TAG_SIGNAL: u8 = 8;

/// Encoded byte length of the payload fields that precede the frames.
pub(crate) fn initial_payload_len(text_len: usize) -> usize {
    8 + 4 + text_len + DIGEST_LEN + 4
}

/// Exact encoded byte length of one command (tag included).
pub(crate) fn command_encoded_len(command: &ReplayCommand) -> usize {
    match command {
        ReplayCommand::SpawnBox { .. } => 1 + 8 + 24 + 24 + 24 + 4 + 8,
        ReplayCommand::Despawn { .. } => 1 + 8 + 8,
        ReplayCommand::Teleport { .. } => 1 + 8 + 8 + 24,
        ReplayCommand::SetVelocity { .. } => 1 + 8 + 8 + 24,
        ReplayCommand::SetBodyAsset { .. } => 1 + 8 + 8 + 8,
        ReplayCommand::AddStatic { .. } => 1 + 8 + 24 + 24 + 8,
        ReplayCommand::RemoveStatic { .. } => 1 + 8 + 8,
        ReplayCommand::Signal(text) => 1 + 4 + text.len(),
    }
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_point(out: &mut Vec<u8>, point: [i64; 3]) {
    for value in point {
        push_i64(out, value);
    }
}

fn encode_command(out: &mut Vec<u8>, command: &ReplayCommand) {
    match command {
        ReplayCommand::SpawnBox {
            zone,
            center_mm,
            half_mm,
            velocity_mm_s,
            mass,
            asset,
        } => {
            out.push(TAG_SPAWN_BOX);
            push_u64(out, *zone);
            push_point(out, *center_mm);
            push_point(out, *half_mm);
            push_point(out, *velocity_mm_s);
            push_u32(out, *mass);
            push_u64(out, *asset);
        }
        ReplayCommand::Despawn { zone, body } => {
            out.push(TAG_DESPAWN);
            push_u64(out, *zone);
            push_u64(out, *body);
        }
        ReplayCommand::Teleport {
            zone,
            body,
            center_mm,
        } => {
            out.push(TAG_TELEPORT);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_point(out, *center_mm);
        }
        ReplayCommand::SetVelocity {
            zone,
            body,
            velocity_mm_s,
        } => {
            out.push(TAG_SET_VELOCITY);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_point(out, *velocity_mm_s);
        }
        ReplayCommand::SetBodyAsset { zone, body, asset } => {
            out.push(TAG_SET_BODY_ASSET);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_u64(out, *asset);
        }
        ReplayCommand::AddStatic {
            zone,
            min_mm,
            max_mm,
            asset,
        } => {
            out.push(TAG_ADD_STATIC);
            push_u64(out, *zone);
            push_point(out, *min_mm);
            push_point(out, *max_mm);
            push_u64(out, *asset);
        }
        ReplayCommand::RemoveStatic { zone, id } => {
            out.push(TAG_REMOVE_STATIC);
            push_u64(out, *zone);
            push_u64(out, *id);
        }
        ReplayCommand::Signal(text) => {
            out.push(TAG_SIGNAL);
            push_u32(out, text.len() as u32);
            out.extend_from_slice(text.as_bytes());
        }
    }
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

    fn take(&mut self, len: usize) -> Result<&'a [u8], ReplayError> {
        if self.remaining() < len {
            return Err(ReplayError::Truncated);
        }
        let start = self.pos;
        self.pos += len;
        Ok(&self.bytes[start..self.pos])
    }

    fn u8(&mut self) -> Result<u8, ReplayError> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, ReplayError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, ReplayError> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(raw))
    }

    fn i64(&mut self) -> Result<i64, ReplayError> {
        Ok(self.u64()? as i64)
    }

    fn point(&mut self) -> Result<[i64; 3], ReplayError> {
        Ok([self.i64()?, self.i64()?, self.i64()?])
    }
}

fn digest_from_slice(bytes: &[u8]) -> WorldDigest {
    let mut raw = [0u8; DIGEST_LEN];
    raw.copy_from_slice(bytes);
    WorldDigest::from_bytes(raw)
}

fn decode_command(cursor: &mut Cursor<'_>) -> Result<ReplayCommand, ReplayError> {
    let tag = cursor.u8()?;
    match tag {
        TAG_SPAWN_BOX => Ok(ReplayCommand::SpawnBox {
            zone: cursor.u64()?,
            center_mm: cursor.point()?,
            half_mm: cursor.point()?,
            velocity_mm_s: cursor.point()?,
            mass: cursor.u32()?,
            asset: cursor.u64()?,
        }),
        TAG_DESPAWN => Ok(ReplayCommand::Despawn {
            zone: cursor.u64()?,
            body: cursor.u64()?,
        }),
        TAG_TELEPORT => Ok(ReplayCommand::Teleport {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            center_mm: cursor.point()?,
        }),
        TAG_SET_VELOCITY => Ok(ReplayCommand::SetVelocity {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            velocity_mm_s: cursor.point()?,
        }),
        TAG_SET_BODY_ASSET => Ok(ReplayCommand::SetBodyAsset {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            asset: cursor.u64()?,
        }),
        TAG_ADD_STATIC => Ok(ReplayCommand::AddStatic {
            zone: cursor.u64()?,
            min_mm: cursor.point()?,
            max_mm: cursor.point()?,
            asset: cursor.u64()?,
        }),
        TAG_REMOVE_STATIC => Ok(ReplayCommand::RemoveStatic {
            zone: cursor.u64()?,
            id: cursor.u64()?,
        }),
        TAG_SIGNAL => {
            let len = cursor.u32()? as usize;
            if len > MAX_SIGNAL_BYTES {
                return Err(ReplayError::LimitExceeded {
                    what: "signal bytes",
                    value: len as u64,
                    max: MAX_SIGNAL_BYTES as u64,
                });
            }
            let bytes = cursor.take(len)?;
            let text = std::str::from_utf8(bytes)
                .map_err(|_| ReplayError::InvalidUtf8)?
                .to_owned();
            Ok(ReplayCommand::Signal(text))
        }
        other => Err(ReplayError::UnknownCommandTag(other)),
    }
}

impl Replay {
    /// Exact encoded payload length of this replay (everything after the 22-byte header).
    pub(crate) fn encoded_payload_len(&self) -> usize {
        let mut len = initial_payload_len(self.initial_text.len());
        for frame in &self.frames {
            len = len.saturating_add(FRAME_OVERHEAD);
            for command in &frame.commands {
                len = len.saturating_add(command_encoded_len(command));
            }
        }
        len
    }

    /// Encode this replay into the version-1 binary format described in the module docs.
    ///
    /// Encoding cannot fail: every replay produced by [`crate::ReplayRecorder`] or
    /// decoded by [`Replay::from_bytes`] already satisfies the format limits
    /// (initial text, frame count, per-frame command count/bytes and total size).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN.saturating_add(self.encoded_payload_len()));
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        let checksum_at = out.len();
        out.extend_from_slice(&[0u8; 8]);
        push_u64(&mut out, self.dt_ns);
        push_u32(&mut out, self.initial_text.len() as u32);
        out.extend_from_slice(self.initial_text.as_bytes());
        out.extend_from_slice(&self.initial_digest.as_bytes());
        push_u32(&mut out, self.frames.len() as u32);
        for frame in &self.frames {
            push_u64(&mut out, frame.index);
            out.extend_from_slice(&frame.digest.as_bytes());
            push_u32(&mut out, frame.commands.len() as u32);
            for command in &frame.commands {
                encode_command(&mut out, command);
            }
        }
        let checksum = fnv1a_64(&out[HEADER_LEN..]);
        out[checksum_at..checksum_at + 8].copy_from_slice(&checksum.to_le_bytes());
        out
    }

    /// Decode a replay from the version-1 binary format described in the module docs.
    ///
    /// Decoding is strict and bounded:
    ///
    /// - the input slice larger than [`MAX_REPLAY_BYTES`] is refused before any parse;
    /// - magic, version, header completeness and the whole-file FNV-1a 64 checksum are
    ///   checked first ([`ReplayError::BadMagic`], [`ReplayError::UnsupportedVersion`],
    ///   [`ReplayError::Truncated`], [`ReplayError::ChecksumMismatch`]);
    /// - every declared length and count is compared with its limit **before** memory
    ///   is allocated or bytes are copied ([`ReplayError::LimitExceeded`]);
    /// - truncated data, trailing bytes, unknown command tags, invalid UTF-8, zero or
    ///   too-large `dt_ns`, and duplicate, out-of-order or skipped frame indices are
    ///   rejected;
    /// - the initial world text is parsed with [`World::from_scene_text`]
    ///   ([`ReplayError::Scene`]) and its canonical digest must equal the stored
    ///   initial digest ([`ReplayError::InitialDigestMismatch`]).
    pub fn from_bytes(bytes: &[u8]) -> Result<Replay, ReplayError> {
        if bytes.len() > MAX_REPLAY_BYTES {
            return Err(ReplayError::LimitExceeded {
                what: "replay bytes",
                value: bytes.len() as u64,
                max: MAX_REPLAY_BYTES as u64,
            });
        }
        if bytes.len() < MAGIC.len() {
            return Err(ReplayError::Truncated);
        }
        if &bytes[..MAGIC.len()] != MAGIC {
            return Err(ReplayError::BadMagic);
        }
        if bytes.len() < HEADER_LEN {
            return Err(ReplayError::Truncated);
        }
        let version = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);
        if version != FORMAT_VERSION {
            return Err(ReplayError::UnsupportedVersion(version));
        }
        let mut checksum_raw = [0u8; 8];
        checksum_raw.copy_from_slice(&bytes[14..22]);
        let expected_checksum = u64::from_le_bytes(checksum_raw);
        let payload = &bytes[HEADER_LEN..];
        let actual_checksum = fnv1a_64(payload);
        if actual_checksum != expected_checksum {
            return Err(ReplayError::ChecksumMismatch {
                expected: expected_checksum,
                actual: actual_checksum,
            });
        }

        let mut cursor = Cursor::new(payload);
        let dt_ns = cursor.u64()?;
        validate_dt(dt_ns)?;

        let text_len = cursor.u32()? as usize;
        if text_len > MAX_INITIAL_WORLD_BYTES {
            return Err(ReplayError::LimitExceeded {
                what: "initial world text bytes",
                value: text_len as u64,
                max: MAX_INITIAL_WORLD_BYTES as u64,
            });
        }
        let text_bytes = cursor.take(text_len)?;
        let raw_text = std::str::from_utf8(text_bytes).map_err(|_| ReplayError::InvalidUtf8)?;
        let stored_digest = digest_from_slice(cursor.take(DIGEST_LEN)?);

        let frame_count = cursor.u32()? as usize;
        if frame_count > MAX_FRAMES {
            return Err(ReplayError::LimitExceeded {
                what: "frames",
                value: frame_count as u64,
                max: MAX_FRAMES as u64,
            });
        }
        // Every frame needs at least its fixed header; reject an impossible count
        // before reserving a frame vector.
        if (frame_count as u64).saturating_mul(FRAME_OVERHEAD as u64) > cursor.remaining() as u64 {
            return Err(ReplayError::Truncated);
        }
        let mut frames = Vec::with_capacity(frame_count);
        for expected_index in 0..frame_count {
            let frame_index = cursor.u64()?;
            let expected = expected_index as u64;
            if frame_index < expected {
                return Err(ReplayError::DuplicateFrame(frame_index));
            }
            if frame_index > expected {
                return Err(ReplayError::FrameGap {
                    expected,
                    found: frame_index,
                });
            }
            let digest = digest_from_slice(cursor.take(DIGEST_LEN)?);
            let command_count = cursor.u32()? as usize;
            if command_count > MAX_COMMANDS_PER_FRAME {
                return Err(ReplayError::LimitExceeded {
                    what: "commands per frame",
                    value: command_count as u64,
                    max: MAX_COMMANDS_PER_FRAME as u64,
                });
            }
            // Each command is at least one tag byte; check against remaining bytes
            // before reserving the command vector.
            if command_count > cursor.remaining() {
                return Err(ReplayError::Truncated);
            }
            let mut commands = Vec::with_capacity(command_count);
            let mut command_bytes = 0usize;
            for _ in 0..command_count {
                let before = cursor.remaining();
                let command = decode_command(&mut cursor)?;
                let consumed = before - cursor.remaining();
                command_bytes = command_bytes.saturating_add(consumed);
                if command_bytes > MAX_FRAME_COMMAND_BYTES {
                    return Err(ReplayError::LimitExceeded {
                        what: "frame bytes",
                        value: command_bytes as u64,
                        max: MAX_FRAME_COMMAND_BYTES as u64,
                    });
                }
                commands.push(command);
            }
            frames.push(ReplayFrame {
                index: frame_index,
                commands,
                digest,
            });
        }
        if cursor.remaining() != 0 {
            return Err(ReplayError::TrailingBytes {
                extra: cursor.remaining(),
            });
        }

        let world = World::from_scene_text(raw_text)?;
        let canonical = world.to_scene_text();
        if canonical.len() > MAX_INITIAL_WORLD_BYTES {
            return Err(ReplayError::LimitExceeded {
                what: "initial world text bytes",
                value: canonical.len() as u64,
                max: MAX_INITIAL_WORLD_BYTES as u64,
            });
        }
        let actual_digest = digest_text(&canonical);
        if actual_digest != stored_digest {
            return Err(ReplayError::InitialDigestMismatch {
                expected: stored_digest,
                actual: actual_digest,
            });
        }
        Ok(Replay {
            initial_text: canonical,
            initial_digest: stored_digest,
            dt_ns,
            frames,
        })
    }

    /// Atomically save this replay to `path` in the version-1 binary format.
    ///
    /// The bytes are written to a uniquely named temporary file in the destination's
    /// directory (`.` + destination name + `.replay-<pid>-<n>.tmp`), created with
    /// `create_new`, fsynced with `sync_all`, and then renamed over `path` (on Unix
    /// the parent directory is fsynced too, best effort).
    ///
    /// If writing or the rename fails — for example on Windows when the destination
    /// is open without sharing, or when `path` is a directory or its parent does
    /// not exist — the staged temporary file is removed, an existing file at `path`
    /// is left as it was (the old replay survives) and [`ReplayError::Io`] is
    /// returned. Only after the rename succeeds does `path` refer to the new bytes.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), ReplayError> {
        let bytes = self.to_bytes();
        replace_file_atomically(path.as_ref(), &bytes).map_err(ReplayError::Io)
    }

    /// Load a replay from `path`.
    ///
    /// The file size is checked against [`MAX_REPLAY_BYTES`] with `fs::metadata`
    /// before the file is read, then [`Replay::from_bytes`] applies the full strict
    /// validation. A missing or unreadable file is [`ReplayError::Io`].
    pub fn load(path: impl AsRef<Path>) -> Result<Replay, ReplayError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(ReplayError::Io)?;
        if metadata.len() > MAX_REPLAY_BYTES as u64 {
            return Err(ReplayError::LimitExceeded {
                what: "replay bytes",
                value: metadata.len(),
                max: MAX_REPLAY_BYTES as u64,
            });
        }
        let bytes = fs::read(path).map_err(ReplayError::Io)?;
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
/// Windows a destination that is locked fails the rename while the old file stays.
fn replace_file_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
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
            ".replay-{}-{}.tmp",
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
                    "write of staged file {} failed (destination untouched): {error}",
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::digest_world;

    fn initial_world() -> (String, WorldDigest) {
        let mut world = World::new(2_000);
        world.zone_mut(1);
        (world.to_scene_text(), digest_world(&world))
    }

    #[test]
    fn extreme_integer_and_string_values_roundtrip() {
        let (text, digest) = initial_world();
        let replay = Replay {
            initial_text: text,
            initial_digest: digest,
            dt_ns: crate::MAX_DT_NS,
            frames: vec![
                ReplayFrame {
                    index: 0,
                    commands: vec![
                        ReplayCommand::SpawnBox {
                            zone: u64::MAX,
                            center_mm: [i64::MIN, i64::MAX, 0],
                            half_mm: [i64::MAX, i64::MIN, 1],
                            velocity_mm_s: [i64::MIN, i64::MAX, -1],
                            mass: u32::MAX,
                            asset: u64::MAX,
                        },
                        ReplayCommand::Despawn {
                            zone: u64::MAX,
                            body: u64::MAX,
                        },
                        ReplayCommand::Teleport {
                            zone: 0,
                            body: u64::MAX,
                            center_mm: [i64::MAX, i64::MIN, i64::MIN + 1],
                        },
                        ReplayCommand::SetVelocity {
                            zone: u64::MAX,
                            body: 0,
                            velocity_mm_s: [i64::MIN, 0, i64::MAX],
                        },
                        ReplayCommand::SetBodyAsset {
                            zone: 1,
                            body: 2,
                            asset: u64::MAX,
                        },
                        ReplayCommand::AddStatic {
                            zone: u64::MAX,
                            min_mm: [i64::MIN; 3],
                            max_mm: [i64::MAX; 3],
                            asset: u64::MAX,
                        },
                        ReplayCommand::RemoveStatic {
                            zone: u64::MAX,
                            id: u64::MAX,
                        },
                        ReplayCommand::Signal(String::new()),
                        ReplayCommand::Signal("信号\n\t\r\"\\✓🎉".to_owned()),
                        ReplayCommand::Signal("x".repeat(MAX_SIGNAL_BYTES)),
                    ],
                    digest: WorldDigest::from_bytes([0xab; 16]),
                },
                ReplayFrame {
                    index: 1,
                    commands: Vec::new(),
                    digest: WorldDigest::from_bytes([0xcd; 16]),
                },
            ],
        };
        let bytes = replay.to_bytes();
        assert_eq!(&bytes[..10], MAGIC);
        assert_eq!(&bytes[10..14], &FORMAT_VERSION.to_le_bytes());
        assert_eq!(bytes.len(), HEADER_LEN + replay.encoded_payload_len());
        let decoded = Replay::from_bytes(&bytes).expect("roundtrip");
        assert_eq!(decoded, replay);
        assert_eq!(decoded.to_bytes(), bytes, "encoding is byte-stable");
    }

    #[test]
    fn empty_replay_roundtrips() {
        let (text, digest) = initial_world();
        let replay = Replay {
            initial_text: text,
            initial_digest: digest,
            dt_ns: 1,
            frames: Vec::new(),
        };
        let bytes = replay.to_bytes();
        let decoded = Replay::from_bytes(&bytes).expect("roundtrip");
        assert_eq!(decoded, replay);
        assert!(decoded.is_empty());
    }

    #[test]
    fn signal_over_limit_is_rejected_on_decode() {
        let (text, digest) = initial_world();
        let replay = Replay {
            initial_text: text,
            initial_digest: digest,
            dt_ns: 1,
            frames: vec![ReplayFrame {
                index: 0,
                commands: vec![ReplayCommand::Signal("x".repeat(MAX_SIGNAL_BYTES + 1))],
                digest: WorldDigest::from_bytes([0; 16]),
            }],
        };
        let bytes = replay.to_bytes();
        match Replay::from_bytes(&bytes) {
            Err(ReplayError::LimitExceeded {
                what: "signal bytes",
                value,
                max,
            }) => {
                assert_eq!(value, (MAX_SIGNAL_BYTES + 1) as u64);
                assert_eq!(max, MAX_SIGNAL_BYTES as u64);
            }
            other => panic!("expected signal limit, got {other:?}"),
        }
    }
}
