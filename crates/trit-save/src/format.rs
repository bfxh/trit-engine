//! On-disk container: magic, digest, metadata and the checkpoint payload.
//!
//! One `.sav` file is a byte-exact container; every line ending is a single
//! `\n` and nothing follows the payload:
//!
//! ```text
//! TRITSAVE 1\n
//! <16 lowercase hex digits: FNV-1a 64 of the body>\n
//! slot <slot>\n
//! generation <decimal generation>\n
//! label_len <byte length of label>\n
//! label <label bytes>\n
//! tick <checkpoint.next_tick()>\n
//! next_frame <checkpoint.next_frame()>\n
//! scenes <checkpoint.scene_count()>\n
//! state <boot|running|paused|headless|shutdown>\n
//! payload_len <byte length of payload>\n
//! payload\n
//! <payload_len bytes of RuntimeCheckpoint::to_text()>
//! ```
//!
//! The digest covers the body, meaning everything after the digest line. It is
//! FNV-1a 64 rendered as 16 lowercase hex digits: a plain checksum that catches
//! torn writes, truncation and bit rot. It is **not** a signature or a MAC;
//! anyone who can write the file can recompute it.
//!
//! [`decode`] is strict on purpose. It validates the magic line, the digest
//! format and value, every length against both a hard limit and the bytes that
//! actually remain, the field grammar, the label rules, UTF-8, slot/generation
//! agreement with the file's location, and finally re-parses the payload with
//! [`RuntimeCheckpoint::from_text`] and cross-checks the stored metadata against
//! the parsed checkpoint. Every failure is a `String` reason; nothing here
//! panics, allocates from a declared length, or indexes without a bounds check.

use std::io::Write as _;

use trit_runtime::{GameState, RuntimeCheckpoint};

use crate::error::SaveError;
use crate::library::SaveMeta;
use crate::slot::{label_rule, preview, validate_slot};
use crate::{DIGEST_HEX_LEN, MAGIC, MAX_GENERATION, MAX_LABEL_BYTES, MAX_SAVE_BYTES};

/// Everything that goes into one container except the generation number.
pub(crate) struct Entry<'a> {
    pub(crate) slot: &'a str,
    pub(crate) generation: u64,
    pub(crate) label: &'a str,
    pub(crate) checkpoint: &'a RuntimeCheckpoint,
    pub(crate) payload: &'a str,
}

/// A parsed, fully validated container.
pub(crate) struct DecodedSave {
    pub(crate) checkpoint: RuntimeCheckpoint,
    pub(crate) meta: SaveMeta,
}

/// 64-bit FNV-1a over `bytes`.
pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Checksum of a save body as 16 lowercase hex digits (FNV-1a 64).
///
/// This is a corruption check, not a cryptographic authentication code: it
/// detects accidental damage and can be recomputed by anyone.
#[must_use]
pub fn body_digest(body: &[u8]) -> String {
    format!("{:016x}", fnv1a64(body))
}

/// Encode one save file, or refuse it with [`SaveError::TooLarge`].
///
/// The size check happens before the container is assembled, and a payload that
/// alone is above [`MAX_SAVE_BYTES`] is rejected without touching the body at
/// all.
pub(crate) fn encode(entry: &Entry<'_>) -> Result<Vec<u8>, SaveError> {
    let limit = MAX_SAVE_BYTES as u64;
    if entry.payload.len() > MAX_SAVE_BYTES {
        return Err(SaveError::TooLarge {
            bytes: entry.payload.len() as u64,
            limit,
        });
    }
    let body = encode_body(entry);
    let overhead = MAGIC.len() + 1 + DIGEST_HEX_LEN + 1;
    let total = body.len().saturating_add(overhead);
    if total > MAX_SAVE_BYTES {
        return Err(SaveError::TooLarge {
            bytes: total as u64,
            limit,
        });
    }
    let digest = body_digest(&body);
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(MAGIC.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(digest.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(&body);
    Ok(out)
}

fn encode_body(entry: &Entry<'_>) -> Vec<u8> {
    let checkpoint = entry.checkpoint;
    let label = entry.label.as_bytes();
    let payload = entry.payload.as_bytes();
    let mut body = Vec::with_capacity(payload.len() + label.len() + entry.slot.len() + 160);
    // Writing to a `Vec<u8>` cannot fail; every field is a plain number or a
    // validated ASCII word.
    let _ = writeln!(body, "slot {}", entry.slot);
    let _ = writeln!(body, "generation {}", entry.generation);
    let _ = writeln!(body, "label_len {}", label.len());
    body.extend_from_slice(b"label ");
    body.extend_from_slice(label);
    body.push(b'\n');
    let _ = writeln!(body, "tick {}", checkpoint.next_tick());
    let _ = writeln!(body, "next_frame {}", checkpoint.next_frame());
    let _ = writeln!(body, "scenes {}", checkpoint.scene_count());
    let _ = writeln!(body, "state {}", checkpoint.state().name());
    let _ = writeln!(body, "payload_len {}", payload.len());
    body.extend_from_slice(b"payload\n");
    body.extend_from_slice(payload);
    body
}

/// Parse and validate one container that is supposed to live at
/// `<slot>/<16-digit generation>.sav`.
///
/// `expected_slot` and `expected_generation` come from the file's location and
/// must match the `slot` and `generation` fields inside the file. On failure the
/// returned string says what was wrong; it is bounded and safe to log.
pub(crate) fn decode(
    bytes: &[u8],
    expected_slot: &str,
    expected_generation: u64,
) -> Result<DecodedSave, String> {
    if bytes.len() > MAX_SAVE_BYTES {
        return Err(format!(
            "file is {} bytes, above the {MAX_SAVE_BYTES}-byte limit",
            bytes.len()
        ));
    }
    if expected_generation == 0 || expected_generation > MAX_GENERATION {
        return Err(format!(
            "generation {expected_generation} is outside 1..={MAX_GENERATION}"
        ));
    }
    if validate_slot(expected_slot).is_err() {
        return Err("expected slot is not a valid slot name".to_owned());
    }

    let mut outer = Parser::new(bytes);
    let magic = outer.read_line("magic")?;
    if magic != MAGIC {
        return Err(format!(
            "unsupported magic \"{}\", expected \"{MAGIC}\"",
            preview(magic)
        ));
    }
    let digest_line = outer.read_line("digest")?;
    let declared_digest = parse_digest(digest_line)?;
    let body_bytes = outer.remaining();
    let computed_digest = fnv1a64(body_bytes);
    if computed_digest != declared_digest {
        return Err(format!(
            "body digest mismatch: stored {declared_digest:016x}, computed {computed_digest:016x}"
        ));
    }

    let mut body = Parser::new(body_bytes);

    let line = body.read_line("slot")?;
    let slot = field(line, "slot")?;
    if validate_slot(slot).is_err() {
        return Err(format!(
            "slot metadata \"{}\" is not a valid slot name",
            preview(slot)
        ));
    }
    if slot != expected_slot {
        return Err(format!(
            "slot metadata \"{slot}\" does not match slot directory \"{expected_slot}\""
        ));
    }

    let line = body.read_line("generation")?;
    let generation = parse_decimal(field(line, "generation")?, "generation")?;
    if generation != expected_generation {
        return Err(format!(
            "generation metadata {generation} does not match file name generation {expected_generation}"
        ));
    }

    let line = body.read_line("label_len")?;
    let label_len = parse_length(field(line, "label_len")?, "label_len")?;
    if label_len > MAX_LABEL_BYTES {
        return Err(format!(
            "label_len {label_len} exceeds the {MAX_LABEL_BYTES}-byte limit"
        ));
    }
    body.expect_literal(b"label ", "label prefix")?;
    let label_bytes = body.read_exact(label_len, "label")?;
    body.expect_literal(b"\n", "label terminator")?;
    let label = std::str::from_utf8(label_bytes).map_err(|_| "label is not valid UTF-8")?;
    if label.trim() != label {
        return Err("label is not trimmed".to_owned());
    }
    label_rule(label).map_err(|reason| format!("label: {reason}"))?;

    let line = body.read_line("tick")?;
    let tick = parse_decimal(field(line, "tick")?, "tick")?;
    let line = body.read_line("next_frame")?;
    let next_frame = parse_decimal(field(line, "next_frame")?, "next_frame")?;
    let line = body.read_line("scenes")?;
    let scenes = parse_length(field(line, "scenes")?, "scenes")?;
    let line = body.read_line("state")?;
    let state = parse_state(field(line, "state")?)?;

    let line = body.read_line("payload_len")?;
    let payload_len = parse_length(field(line, "payload_len")?, "payload_len")?;
    if payload_len > MAX_SAVE_BYTES {
        return Err(format!(
            "payload_len {payload_len} exceeds the {MAX_SAVE_BYTES}-byte limit"
        ));
    }
    let line = body.read_line("payload marker")?;
    if line != "payload" {
        return Err(format!(
            "expected `payload` marker, found \"{}\"",
            preview(line)
        ));
    }
    let remaining = body.remaining().len();
    if remaining < payload_len {
        return Err(format!(
            "truncated: payload_len is {payload_len} but only {remaining} bytes remain"
        ));
    }
    if remaining > payload_len {
        return Err(format!(
            "trailing data: {remaining} bytes present after the declared {payload_len}-byte payload"
        ));
    }
    let payload_bytes = body.read_exact(payload_len, "payload")?;
    if !body.is_empty() {
        return Err("trailing data after payload".to_owned());
    }
    let payload = std::str::from_utf8(payload_bytes).map_err(|_| "payload is not valid UTF-8")?;
    let checkpoint = RuntimeCheckpoint::from_text(payload)
        .map_err(|error| format!("checkpoint payload rejected: {error}"))?;

    if checkpoint.next_tick() != tick {
        return Err(format!(
            "tick metadata {tick} does not match checkpoint next_tick {}",
            checkpoint.next_tick()
        ));
    }
    if checkpoint.next_frame() != next_frame {
        return Err(format!(
            "next_frame metadata {next_frame} does not match checkpoint next_frame {}",
            checkpoint.next_frame()
        ));
    }
    if checkpoint.scene_count() != scenes {
        return Err(format!(
            "scenes metadata {scenes} does not match checkpoint scene_count {}",
            checkpoint.scene_count()
        ));
    }
    if checkpoint.state() != state {
        return Err(format!(
            "state metadata {} does not match checkpoint state {}",
            state.name(),
            checkpoint.state().name()
        ));
    }

    Ok(DecodedSave {
        checkpoint,
        meta: SaveMeta {
            label: label.to_owned(),
            tick,
            next_frame,
            state,
            scenes,
            generation,
            bytes: bytes.len() as u64,
        },
    })
}

/// Byte cursor over the container. Every advance is bounds-checked; nothing
/// here can panic on malformed input.
pub(crate) struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub(crate) fn remaining(&self) -> &'a [u8] {
        self.bytes.get(self.pos..).unwrap_or(&[])
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.remaining().is_empty()
    }

    pub(crate) fn read_line(&mut self, what: &str) -> Result<&'a str, String> {
        let rest = self.remaining();
        let Some(end) = rest.iter().position(|&byte| byte == b'\n') else {
            return Err(format!("truncated: missing {what} line"));
        };
        let line = rest.get(..end).unwrap_or(&[]);
        let line =
            std::str::from_utf8(line).map_err(|_| format!("{what} line is not valid UTF-8"))?;
        self.pos += end + 1;
        Ok(line)
    }

    pub(crate) fn read_exact(&mut self, len: usize, what: &str) -> Result<&'a [u8], String> {
        let rest = self.remaining();
        if rest.len() < len {
            return Err(format!(
                "truncated: {what} needs {len} bytes, only {} remain",
                rest.len()
            ));
        }
        let (head, _) = rest.split_at(len);
        self.pos += len;
        Ok(head)
    }

    pub(crate) fn expect_literal(&mut self, literal: &[u8], what: &str) -> Result<(), String> {
        if self.read_exact(literal.len(), what)? != literal {
            return Err(format!("expected {what}"));
        }
        Ok(())
    }
}

/// Read the value of a `name value` metadata line.
pub(crate) fn field<'a>(line: &'a str, name: &str) -> Result<&'a str, String> {
    line.strip_prefix(name)
        .and_then(|rest| rest.strip_prefix(' '))
        .ok_or_else(|| format!("expected `{name}` field, found \"{}\"", preview(line)))
}

/// Parse a canonical decimal `u64`: ASCII digits only, no sign, no leading zeros.
pub(crate) fn parse_decimal(text: &str, what: &str) -> Result<u64, String> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!(
            "{what} is not a decimal integer: \"{}\"",
            preview(text)
        ));
    }
    if text.len() > 1 && text.starts_with('0') {
        return Err(format!("{what} has leading zeros"));
    }
    text.parse::<u64>()
        .map_err(|_| format!("{what} is out of range"))
}

/// Parse a canonical decimal that must fit in `usize`.
pub(crate) fn parse_length(text: &str, what: &str) -> Result<usize, String> {
    let value = parse_decimal(text, what)?;
    usize::try_from(value).map_err(|_| format!("{what} is out of range"))
}

/// Parse exactly 16 lowercase hex digits into the stored checksum.
pub(crate) fn parse_digest(text: &str) -> Result<u64, String> {
    if text.len() != DIGEST_HEX_LEN {
        return Err(format!(
            "digest must be {DIGEST_HEX_LEN} lowercase hex digits, found {} bytes",
            text.len()
        ));
    }
    let mut value = 0u64;
    for byte in text.bytes() {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => return Err("digest must be 16 lowercase hex digits".to_owned()),
        };
        value = (value << 4) | u64::from(digit);
    }
    Ok(value)
}

fn parse_state(text: &str) -> Result<GameState, String> {
    match text {
        "boot" => Ok(GameState::Boot),
        "running" => Ok(GameState::Running),
        "paused" => Ok(GameState::Paused),
        "headless" => Ok(GameState::Headless),
        "shutdown" => Ok(GameState::Shutdown),
        _ => Err(format!("unknown state \"{}\"", preview(text))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_kernel::prelude::*;
    use trit_runtime::Runtime;

    fn empty_checkpoint() -> RuntimeCheckpoint {
        let mut graph = FrameGraph::new();
        let root = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let runtime = Runtime::new(graph, WorldPos::new(root, Vec3Mm::ZERO), 0.2, 89.0);
        runtime.checkpoint()
    }

    #[test]
    fn fnv1a64_matches_published_vectors() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
        assert_eq!(body_digest(b"a"), "af63dc4c8601ec8c");
        assert_eq!(body_digest(b""), "cbf29ce484222325");
        assert_eq!(body_digest(b"a").len(), DIGEST_HEX_LEN);
    }

    #[test]
    fn encoded_container_decodes_to_the_same_metadata() {
        let checkpoint = empty_checkpoint();
        let payload = checkpoint.to_text();
        let entry = Entry {
            slot: "slot_1",
            generation: 42,
            label: "存档 ✨",
            checkpoint: &checkpoint,
            payload: &payload,
        };
        let bytes = encode(&entry).unwrap();
        assert!(bytes.starts_with(b"TRITSAVE 1\n"));
        let decoded = decode(&bytes, "slot_1", 42).unwrap();
        assert_eq!(decoded.checkpoint.to_text(), payload);
        assert_eq!(
            decoded.meta,
            SaveMeta {
                label: "存档 ✨".to_owned(),
                tick: checkpoint.next_tick(),
                next_frame: checkpoint.next_frame(),
                state: checkpoint.state(),
                scenes: checkpoint.scene_count(),
                generation: 42,
                bytes: bytes.len() as u64,
            }
        );
    }

    #[test]
    fn oversize_payload_is_rejected_before_any_container_is_built() {
        let checkpoint = empty_checkpoint();
        let payload = "x".repeat(MAX_SAVE_BYTES);
        let entry = Entry {
            slot: "slot",
            generation: 1,
            label: "big",
            checkpoint: &checkpoint,
            payload: &payload,
        };
        match encode(&entry) {
            Err(SaveError::TooLarge { bytes, limit }) => {
                assert_eq!(limit, MAX_SAVE_BYTES as u64);
                assert!(bytes > limit);
            }
            Ok(bytes) => panic!("expected TooLarge, got {} bytes", bytes.len()),
            Err(other) => panic!("expected TooLarge, got {other}"),
        }
        let slightly_too_big = "x".repeat(MAX_SAVE_BYTES - 8);
        let entry = Entry {
            payload: &slightly_too_big,
            ..entry
        };
        assert!(matches!(encode(&entry), Err(SaveError::TooLarge { .. })));
    }

    #[test]
    fn decimal_and_digest_parsers_are_strict() {
        assert_eq!(parse_decimal("0", "x").unwrap(), 0);
        assert_eq!(parse_decimal("42", "x").unwrap(), 42);
        for bad in [
            "",
            "+1",
            "-1",
            "01",
            " 1",
            "1 ",
            "1a",
            "18446744073709551616",
        ] {
            assert!(parse_decimal(bad, "x").is_err(), "{bad:?}");
        }
        assert_eq!(
            parse_digest("0123456789abcdef").unwrap(),
            0x0123_4567_89ab_cdef
        );
        for bad in [
            "",
            "0123456789abcde",
            "0123456789abcdef0",
            "0123456789ABCDEF",
            "0123456789abcdeg",
            " 123456789abcdef",
        ] {
            assert!(parse_digest(bad).is_err(), "{bad:?}");
        }
        assert_eq!(parse_state("running").unwrap(), GameState::Running);
        assert!(parse_state("Running").is_err());
    }
}
