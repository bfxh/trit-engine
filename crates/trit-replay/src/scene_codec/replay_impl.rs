//! `SceneReplay` impl (recording, persistence, playback).
//!
//! Split out of `scene_codec.rs` in round 107; same code, own module.

use super::atomic::replace_file_atomically;
use super::*;

impl SceneReplay {
    /// Exact encoded payload length of this replay (everything after the 27-byte
    /// header).
    pub(super) fn encoded_payload_len(&self) -> usize {
        let mut len = scene_initial_payload_len(self.initial_text.len());
        for frame in &self.frames {
            len = len.saturating_add(SCENE_FRAME_OVERHEAD);
            for command in &frame.commands {
                len = len.saturating_add(scene_command_encoded_len(command));
            }
        }
        len
    }

    /// Encode this replay into the version-1 binary format described in the
    /// module docs.
    ///
    /// Encoding cannot fail and is deterministic: every replay produced by
    /// [`crate::SceneReplayRecorder`] or decoded by [`SceneReplay::from_bytes`]
    /// already satisfies the format limits (initial text, frame count, per-frame
    /// command count/bytes and total size).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out =
            Vec::with_capacity(SCENE_HEADER_LEN.saturating_add(self.encoded_payload_len()));
        out.extend_from_slice(SCENE_MAGIC);
        out.extend_from_slice(&SCENE_FORMAT_VERSION.to_le_bytes());
        let checksum_at = out.len();
        out.extend_from_slice(&[0u8; 8]);
        push_u64(&mut out, self.dt_ns);
        push_str(&mut out, &self.initial_text);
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
        let checksum = fnv1a_64(&out[SCENE_HEADER_LEN..]);
        out[checksum_at..checksum_at + 8].copy_from_slice(&checksum.to_le_bytes());
        out
    }

    /// Decode a scene replay from the version-1 binary format described in the
    /// module docs.
    ///
    /// Decoding is strict and bounded:
    ///
    /// - an input slice larger than [`MAX_SCENE_REPLAY_BYTES`] is refused before
    ///   any parse;
    /// - magic, version, header completeness and the FNV-1a 64 checksum are
    ///   checked first ([`SceneReplayError::BadMagic`],
    ///   [`SceneReplayError::UnsupportedVersion`], [`SceneReplayError::Truncated`],
    ///   [`SceneReplayError::ChecksumMismatch`]);
    /// - every declared length and count is compared with its hard limit and the
    ///   remaining bytes **before** memory is allocated or bytes are copied
    ///   ([`SceneReplayError::LimitExceeded`], [`SceneReplayError::Truncated`]);
    /// - truncated data, trailing bytes, unknown command/value tags, invalid
    ///   UTF-8, non-finite floats, zero or too-large `dt_ns`, and duplicate,
    ///   out-of-order or skipped frame indices are rejected;
    /// - prefab text is parsed and validated with [`Prefab::from_text`], and the
    ///   initial scene text is parsed with [`Scene::from_text`]; its canonical
    ///   digest must equal the stored initial digest
    ///   ([`SceneReplayError::InitialDigestMismatch`]).
    pub fn from_bytes(bytes: &[u8]) -> Result<SceneReplay, SceneReplayError> {
        if bytes.len() > MAX_SCENE_REPLAY_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "scene replay bytes",
                value: bytes.len() as u64,
                max: MAX_SCENE_REPLAY_BYTES as u64,
            });
        }
        if bytes.len() < SCENE_MAGIC.len() {
            return Err(SceneReplayError::Truncated);
        }
        if &bytes[..SCENE_MAGIC.len()] != SCENE_MAGIC {
            return Err(SceneReplayError::BadMagic);
        }
        if bytes.len() < SCENE_HEADER_LEN {
            return Err(SceneReplayError::Truncated);
        }
        let version = u32::from_le_bytes([bytes[15], bytes[16], bytes[17], bytes[18]]);
        if version != SCENE_FORMAT_VERSION {
            return Err(SceneReplayError::UnsupportedVersion(version));
        }
        let mut checksum_raw = [0u8; 8];
        checksum_raw.copy_from_slice(&bytes[19..27]);
        let expected_checksum = u64::from_le_bytes(checksum_raw);
        let payload = &bytes[SCENE_HEADER_LEN..];
        let actual_checksum = fnv1a_64(payload);
        if actual_checksum != expected_checksum {
            return Err(SceneReplayError::ChecksumMismatch {
                expected: expected_checksum,
                actual: actual_checksum,
            });
        }

        let mut cursor = Cursor::new(payload);
        let dt_ns = cursor.u64()?;
        validate_scene_dt(dt_ns)?;

        let text_len = cursor.u32()? as usize;
        if text_len > MAX_INITIAL_WORLD_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "initial scene text bytes",
                value: text_len as u64,
                max: MAX_INITIAL_WORLD_BYTES as u64,
            });
        }
        let text_bytes = cursor.take(text_len)?;
        let raw_text =
            std::str::from_utf8(text_bytes).map_err(|_| SceneReplayError::InvalidUtf8)?;
        let stored_digest = digest_from_slice(cursor.take(DIGEST_LEN)?);

        let frame_count = cursor.u32()? as usize;
        if frame_count > MAX_FRAMES {
            return Err(SceneReplayError::LimitExceeded {
                what: "frames",
                value: frame_count as u64,
                max: MAX_FRAMES as u64,
            });
        }
        // Every frame needs at least its fixed header; reject an impossible count
        // before reserving a frame vector.
        if (frame_count as u64).saturating_mul(SCENE_FRAME_OVERHEAD as u64)
            > cursor.remaining() as u64
        {
            return Err(SceneReplayError::Truncated);
        }
        let mut frames = Vec::with_capacity(frame_count);
        for expected_index in 0..frame_count {
            let frame_index = cursor.u64()?;
            let expected = expected_index as u64;
            if frame_index < expected {
                return Err(SceneReplayError::DuplicateFrame(frame_index));
            }
            if frame_index > expected {
                return Err(SceneReplayError::FrameGap {
                    expected,
                    found: frame_index,
                });
            }
            let digest = digest_from_slice(cursor.take(DIGEST_LEN)?);
            let command_count = cursor.u32()? as usize;
            if command_count > MAX_COMMANDS_PER_FRAME {
                return Err(SceneReplayError::LimitExceeded {
                    what: "commands per frame",
                    value: command_count as u64,
                    max: MAX_COMMANDS_PER_FRAME as u64,
                });
            }
            // Each command is at least one tag byte; check against remaining bytes
            // before reserving the command vector.
            if command_count > cursor.remaining() {
                return Err(SceneReplayError::Truncated);
            }
            let mut commands = Vec::with_capacity(command_count);
            let mut command_bytes = 0usize;
            for _ in 0..command_count {
                let before = cursor.remaining();
                let command = decode_command(&mut cursor)?;
                let consumed = before - cursor.remaining();
                command_bytes = command_bytes.saturating_add(consumed);
                if command_bytes > MAX_FRAME_COMMAND_BYTES {
                    return Err(SceneReplayError::LimitExceeded {
                        what: "frame bytes",
                        value: command_bytes as u64,
                        max: MAX_FRAME_COMMAND_BYTES as u64,
                    });
                }
                commands.push(command);
            }
            frames.push(SceneReplayFrame {
                index: frame_index,
                commands,
                digest,
            });
        }
        if cursor.remaining() != 0 {
            return Err(SceneReplayError::TrailingBytes {
                extra: cursor.remaining(),
            });
        }

        let scene = Scene::from_text(raw_text)?;
        let canonical = scene.try_to_text()?;
        if canonical.len() > MAX_INITIAL_WORLD_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "initial scene text bytes",
                value: canonical.len() as u64,
                max: MAX_INITIAL_WORLD_BYTES as u64,
            });
        }
        let actual_digest = digest_text(&canonical);
        if actual_digest != stored_digest {
            return Err(SceneReplayError::InitialDigestMismatch {
                expected: stored_digest,
                actual: actual_digest,
            });
        }
        Ok(SceneReplay {
            initial_text: canonical,
            initial_digest: stored_digest,
            dt_ns,
            frames,
        })
    }

    /// Atomically save this scene replay to `path` in the version-1 binary format.
    ///
    /// The encoded replay is checked against [`MAX_SCENE_REPLAY_BYTES`] **before**
    /// anything is written; an oversized replay is refused with
    /// [`SceneReplayError::LimitExceeded`] and leaves `path` and the directory
    /// untouched.
    ///
    /// The bytes are written to a uniquely named temporary file in the
    /// destination's directory (`.` + destination name +
    /// `.scene-replay-<pid>-<n>.tmp`), created with `create_new`, fsynced with
    /// `sync_all`, and then renamed over `path` (on Unix the parent directory is
    /// fsynced too, best effort). If writing or the rename fails the staged
    /// temporary file is removed, an existing file at `path` is left as it was
    /// and [`SceneReplayError::Io`] is returned.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), SceneReplayError> {
        let bytes = self.to_bytes();
        if bytes.len() > MAX_SCENE_REPLAY_BYTES {
            return Err(SceneReplayError::LimitExceeded {
                what: "scene replay bytes",
                value: bytes.len() as u64,
                max: MAX_SCENE_REPLAY_BYTES as u64,
            });
        }
        replace_file_atomically(path.as_ref(), &bytes).map_err(SceneReplayError::Io)
    }

    /// Load a scene replay from `path`.
    ///
    /// The file size is checked against [`MAX_SCENE_REPLAY_BYTES`] with
    /// `fs::metadata` before the file is read, then [`SceneReplay::from_bytes`]
    /// applies the full strict validation. A missing or unreadable file is
    /// [`SceneReplayError::Io`].
    pub fn load(path: impl AsRef<Path>) -> Result<SceneReplay, SceneReplayError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(SceneReplayError::Io)?;
        if metadata.len() > MAX_SCENE_REPLAY_BYTES as u64 {
            return Err(SceneReplayError::LimitExceeded {
                what: "scene replay bytes",
                value: metadata.len(),
                max: MAX_SCENE_REPLAY_BYTES as u64,
            });
        }
        let bytes = fs::read(path).map_err(SceneReplayError::Io)?;
        Self::from_bytes(&bytes)
    }
}
