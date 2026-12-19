//! On-disk container for runtime checkpoint saves (`TRITRUNTIMESAVE 1` and
//! `TRITRUNTIMESAVE 2`).
//!
//! One `.runtime.sav` file is a byte-exact container; every line ending is a
//! single `\n` and nothing follows the payload.
//!
//! New saves are always written as version 2 containers:
//!
//! ```text
//! TRITRUNTIMESAVE 2\n
//! <16 lowercase hex digits: FNV-1a 64 of the body>\n
//! slot <slot>\n
//! generation <decimal generation>\n
//! label_len <byte length of the label>\n
//! label <label bytes>\n
//! tick <checkpoint.time().tick>\n
//! elapsed_ns <checkpoint.time().elapsed_ns>\n
//! entities <number of live entities in the checkpoint scene>\n
//! resources <number of named resources>\n
//! events <number of queued runtime events>\n
//! timers <number of named timers>\n
//! checkpoint_version <1|2: version of the payload checkpoint text>\n
//! payload_len <byte length of the payload>\n
//! payload_digest <32 lowercase hex digits: FNV-1a 128 of the payload>\n
//! payload\n
//! <payload_len bytes of canonical SceneRuntimeCheckpoint text>
//! ```
//!
//! `checkpoint_version` is `2` when the payload is version 2 checkpoint text
//! (the runtime had system state, or the checkpoint was produced from version
//! 2 text) and `1` when a stateless runtime's payload is the byte-identical
//! version 1 checkpoint text. The declared version must match the payload's
//! own header version exactly.
//!
//! Version 1 containers (`TRITRUNTIMESAVE 1`, the historical baseline) have
//! the same body without the `checkpoint_version` line and their payload is
//! always version 1 checkpoint text (no system states). [`decode`] accepts
//! both container versions transparently. Any other magic version (for example
//! `TRITRUNTIMESAVE 0` or `TRITRUNTIMESAVE 3`) is rejected as corrupt.
//!
//! The digest on line 2 covers the body, meaning everything after the digest
//! line, including the payload. It is FNV-1a 64 rendered as 16 lowercase hex
//! digits: a plain checksum that catches torn writes, truncation and bit rot.
//! The `payload_digest` covers the payload bytes alone as 32 lowercase hex
//! digits of FNV-1a 128 ([`crate::scene_payload_digest`]). Neither is a
//! signature or a MAC; anyone who can write the file can recompute them.
//!
//! [`decode`] is strict on purpose. It validates the magic line and version,
//! the body digest format and value, every length against both a hard limit
//! and the bytes that actually remain, the field grammar (including the
//! required and optional `checkpoint_version` line), the label rules, UTF-8,
//! slot/generation agreement with the file's location, the payload digest and
//! finally re-parses the payload with
//! [`SceneRuntimeCheckpoint::from_text`](trit_scene_runtime::SceneRuntimeCheckpoint::from_text)
//! and cross-checks the stored `tick`, `elapsed_ns`, `entities`, `resources`,
//! `events` and `timers` metadata and the payload checkpoint version against
//! the parsed checkpoint. Every failure is a `String` reason; nothing here
//! panics, allocates from a declared length, or indexes without a bounds check.

use std::io::Write as _;

use trit_scene::Scene;
use trit_scene_runtime::{SceneRuntimeCheckpoint, SceneRuntimeError, MAX_CHECKPOINT_BYTES};

use crate::format::{
    body_digest, field, fnv1a64, parse_decimal, parse_digest, parse_length, Parser,
};
use crate::scene_runtime_library::{SceneRuntimeSaveError, SceneRuntimeSaveMeta};
use crate::slot::{label_rule, preview, validate_slot_reason};
use crate::{
    MAX_GENERATION, MAX_LABEL_BYTES, MAX_SAVE_BYTES, SCENE_RUNTIME_DIGEST_HEX_LEN,
    SCENE_RUNTIME_MAGIC, SCENE_RUNTIME_MAGIC_V2, SCENE_RUNTIME_PAYLOAD_DIGEST_HEX_LEN,
};

/// Everything that goes into one runtime save container except its size.
pub(crate) struct Entry<'a> {
    pub(crate) slot: &'a str,
    pub(crate) generation: u64,
    pub(crate) label: &'a str,
    pub(crate) tick: u64,
    pub(crate) elapsed_ns: u64,
    pub(crate) entities: usize,
    pub(crate) resources: usize,
    pub(crate) events: usize,
    pub(crate) timers: usize,
    /// Payload checkpoint text version: `1` (version 1 text) or `2` (version 2
    /// text). New containers are always written with the version 2 container
    /// magic; this field records the payload's own version.
    pub(crate) checkpoint_version: u8,
    pub(crate) payload: &'a str,
    pub(crate) payload_digest: &'a str,
}

/// A parsed, fully validated runtime save container.
pub(crate) struct DecodedRuntimeSave {
    pub(crate) slot: String,
    /// Container format version (`1` for `TRITRUNTIMESAVE 1`, `2` for
    /// `TRITRUNTIMESAVE 2`).
    pub(crate) container_version: u8,
    pub(crate) checkpoint: SceneRuntimeCheckpoint,
    pub(crate) meta: SceneRuntimeSaveMeta,
}

/// Metadata values derived from a validated checkpoint and cross-checked
/// against the container header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CheckpointMeta {
    pub(crate) tick: u64,
    pub(crate) elapsed_ns: u64,
    pub(crate) entities: usize,
    pub(crate) resources: usize,
    pub(crate) events: usize,
    pub(crate) timers: usize,
}

/// Derive the header metadata of `checkpoint`.
///
/// The entity count comes from re-parsing the checkpoint's canonical scene
/// text with [`Scene::from_text`]; a checkpoint whose scene text does not parse
/// is reported as [`SceneRuntimeError::InvalidCheckpoint`].
pub(crate) fn checkpoint_meta(
    checkpoint: &SceneRuntimeCheckpoint,
) -> Result<CheckpointMeta, SceneRuntimeError> {
    let scene = Scene::from_text(checkpoint.scene_text())
        .map_err(|error| SceneRuntimeError::InvalidCheckpoint(format!("scene text: {error}")))?;
    let time = checkpoint.time();
    Ok(CheckpointMeta {
        tick: time.tick,
        elapsed_ns: time.elapsed_ns,
        entities: scene.len(),
        resources: checkpoint.resources().len(),
        events: checkpoint.events().len(),
        timers: checkpoint.timers().len(),
    })
}

/// 128-bit FNV-1a over `bytes` (same algorithm as the scene save payload
/// digest and the replay digests).
fn fnv1a128(bytes: &[u8]) -> u128 {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    hash
}

/// Encode one version 2 runtime save file, or refuse it with
/// [`SceneRuntimeSaveError::TooLarge`].
///
/// The payload-size and total-size checks happen before the container is
/// assembled; the payload alone must fit
/// [`MAX_CHECKPOINT_BYTES`](trit_scene_runtime::MAX_CHECKPOINT_BYTES) and the
/// encoded file must fit [`crate::MAX_SAVE_BYTES`]. `checkpoint_version` must
/// be `1` or `2`.
pub(crate) fn encode(entry: &Entry<'_>) -> Result<Vec<u8>, SceneRuntimeSaveError> {
    if entry.checkpoint_version != 1 && entry.checkpoint_version != 2 {
        return Err(SceneRuntimeSaveError::Runtime(
            SceneRuntimeError::InvalidCheckpoint(format!(
                "checkpoint_version must be 1 or 2, got {}",
                entry.checkpoint_version
            )),
        ));
    }
    let limit = MAX_SAVE_BYTES as u64;
    if entry.payload.len() > MAX_CHECKPOINT_BYTES {
        return Err(SceneRuntimeSaveError::TooLarge {
            bytes: entry.payload.len() as u64,
            limit: MAX_CHECKPOINT_BYTES as u64,
        });
    }
    let body = encode_body(entry);
    let overhead = SCENE_RUNTIME_MAGIC_V2.len() + 1 + SCENE_RUNTIME_DIGEST_HEX_LEN + 1;
    let total = body.len().saturating_add(overhead);
    if total > MAX_SAVE_BYTES {
        return Err(SceneRuntimeSaveError::TooLarge {
            bytes: total as u64,
            limit,
        });
    }
    let digest = body_digest(&body);
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(SCENE_RUNTIME_MAGIC_V2.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(digest.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(&body);
    Ok(out)
}

fn encode_body(entry: &Entry<'_>) -> Vec<u8> {
    let label = entry.label.as_bytes();
    let payload = entry.payload.as_bytes();
    let mut body = Vec::with_capacity(payload.len() + label.len() + entry.slot.len() + 256);
    // Writing to a `Vec<u8>` cannot fail; every field is a plain number or a
    // validated ASCII word.
    let _ = writeln!(body, "slot {}", entry.slot);
    let _ = writeln!(body, "generation {}", entry.generation);
    let _ = writeln!(body, "label_len {}", label.len());
    body.extend_from_slice(b"label ");
    body.extend_from_slice(label);
    body.push(b'\n');
    let _ = writeln!(body, "tick {}", entry.tick);
    let _ = writeln!(body, "elapsed_ns {}", entry.elapsed_ns);
    let _ = writeln!(body, "entities {}", entry.entities);
    let _ = writeln!(body, "resources {}", entry.resources);
    let _ = writeln!(body, "events {}", entry.events);
    let _ = writeln!(body, "timers {}", entry.timers);
    let _ = writeln!(body, "checkpoint_version {}", entry.checkpoint_version);
    let _ = writeln!(body, "payload_len {}", payload.len());
    let _ = writeln!(body, "payload_digest {}", entry.payload_digest);
    body.extend_from_slice(b"payload\n");
    body.extend_from_slice(payload);
    body
}

/// Parse and validate one container that is supposed to live at
/// `<slot>/<16-digit generation>.runtime.sav`.
///
/// Accepts both `TRITRUNTIMESAVE 1` and `TRITRUNTIMESAVE 2` containers.
/// `expected_slot` and `expected_generation` come from the file's location and
/// must match the `slot` and `generation` fields inside the file. On failure
/// the returned string says what was wrong; it is bounded and safe to log.
pub(crate) fn decode(
    bytes: &[u8],
    expected_slot: &str,
    expected_generation: u64,
) -> Result<DecodedRuntimeSave, String> {
    decode_with_location(bytes, Some((expected_slot, expected_generation)))
}

/// Parse and validate one container without checking it against a slot
/// directory layout.
///
/// The embedded `slot` and `generation` fields are still validated for their
/// grammar and range (`slot` is `[a-z0-9_-]{1,48}`, `generation` is
/// `1..=MAX_GENERATION`), and every other check of [`decode`] applies.
pub(crate) fn decode_standalone(bytes: &[u8]) -> Result<DecodedRuntimeSave, String> {
    decode_with_location(bytes, None)
}

fn decode_with_location(
    bytes: &[u8],
    expected: Option<(&str, u64)>,
) -> Result<DecodedRuntimeSave, String> {
    if bytes.len() > MAX_SAVE_BYTES {
        return Err(format!(
            "file is {} bytes, above the {MAX_SAVE_BYTES}-byte limit",
            bytes.len()
        ));
    }
    if let Some((expected_slot, expected_generation)) = expected {
        if expected_generation == 0 || expected_generation > MAX_GENERATION {
            return Err(format!(
                "generation {expected_generation} is outside 1..={MAX_GENERATION}"
            ));
        }
        if validate_slot_reason(expected_slot).is_err() {
            return Err("expected slot is not a valid slot name".to_owned());
        }
    }

    let mut outer = Parser::new(bytes);
    let magic = outer.read_line("magic")?;
    let container_version = if magic == SCENE_RUNTIME_MAGIC {
        1u8
    } else if magic == SCENE_RUNTIME_MAGIC_V2 {
        2u8
    } else {
        return Err(format!(
            "unsupported magic \"{}\", expected \"{SCENE_RUNTIME_MAGIC}\" or \"{SCENE_RUNTIME_MAGIC_V2}\"",
            preview(magic)
        ));
    };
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
    if validate_slot_reason(slot).is_err() {
        return Err(format!(
            "slot metadata \"{}\" is not a valid slot name",
            preview(slot)
        ));
    }
    if let Some((expected_slot, _)) = expected {
        if slot != expected_slot {
            return Err(format!(
                "slot metadata \"{slot}\" does not match slot directory \"{expected_slot}\""
            ));
        }
    }

    let line = body.read_line("generation")?;
    let generation = parse_decimal(field(line, "generation")?, "generation")?;
    if let Some((_, expected_generation)) = expected {
        if generation != expected_generation {
            return Err(format!(
                "generation metadata {generation} does not match file name generation {expected_generation}"
            ));
        }
    } else if generation == 0 || generation > MAX_GENERATION {
        return Err(format!(
            "generation metadata {generation} is outside 1..={MAX_GENERATION}"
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
    let line = body.read_line("elapsed_ns")?;
    let elapsed_ns = parse_decimal(field(line, "elapsed_ns")?, "elapsed_ns")?;
    let line = body.read_line("entities")?;
    let entities = parse_length(field(line, "entities")?, "entities")?;
    let line = body.read_line("resources")?;
    let resources = parse_length(field(line, "resources")?, "resources")?;
    let line = body.read_line("events")?;
    let events = parse_length(field(line, "events")?, "events")?;
    let line = body.read_line("timers")?;
    let timers = parse_length(field(line, "timers")?, "timers")?;

    let declared_checkpoint_version: Option<u8> = if container_version == 2 {
        let line = body.read_line("checkpoint_version")?;
        let value = parse_decimal(field(line, "checkpoint_version")?, "checkpoint_version")?;
        if value != 1 && value != 2 {
            return Err(format!("checkpoint_version {value} must be 1 or 2"));
        }
        Some(value as u8)
    } else {
        None
    };

    let line = body.read_line("payload_len")?;
    let payload_len = parse_length(field(line, "payload_len")?, "payload_len")?;
    if payload_len > MAX_CHECKPOINT_BYTES {
        return Err(format!(
            "payload_len {payload_len} exceeds the {MAX_CHECKPOINT_BYTES}-byte limit"
        ));
    }

    let line = body.read_line("payload_digest")?;
    let declared_payload_digest = parse_payload_digest(field(line, "payload_digest")?)?;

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

    let computed_payload_digest = fnv1a128(payload_bytes);
    if computed_payload_digest != declared_payload_digest {
        return Err(format!(
            "payload_digest mismatch: stored {declared_payload_digest:032x}, computed {computed_payload_digest:032x}"
        ));
    }

    let checkpoint = SceneRuntimeCheckpoint::from_text(payload).map_err(|error| {
        format!(
            "checkpoint payload rejected: {}",
            bounded_reason(&error.to_string())
        )
    })?;
    let actual_checkpoint_version = checkpoint.format_version();
    match declared_checkpoint_version {
        Some(declared) => {
            if u32::from(declared) != actual_checkpoint_version {
                return Err(format!(
                    "checkpoint_version metadata {declared} does not match payload checkpoint version {actual_checkpoint_version}"
                ));
            }
        }
        None => {
            if actual_checkpoint_version != 1 {
                return Err(format!(
                    "v1 container cannot carry a version {actual_checkpoint_version} checkpoint payload"
                ));
            }
        }
    }
    let actual = checkpoint_meta(&checkpoint).map_err(|error| {
        format!(
            "checkpoint payload rejected: {}",
            bounded_reason(&error.to_string())
        )
    })?;
    if actual.tick != tick {
        return Err(format!(
            "tick metadata {tick} does not match checkpoint tick {}",
            actual.tick
        ));
    }
    if actual.elapsed_ns != elapsed_ns {
        return Err(format!(
            "elapsed_ns metadata {elapsed_ns} does not match checkpoint elapsed_ns {}",
            actual.elapsed_ns
        ));
    }
    if actual.entities != entities {
        return Err(format!(
            "entities metadata {entities} does not match checkpoint scene entity count {}",
            actual.entities
        ));
    }
    if actual.resources != resources {
        return Err(format!(
            "resources metadata {resources} does not match checkpoint resource count {}",
            actual.resources
        ));
    }
    if actual.events != events {
        return Err(format!(
            "events metadata {events} does not match checkpoint queued event count {}",
            actual.events
        ));
    }
    if actual.timers != timers {
        return Err(format!(
            "timers metadata {timers} does not match checkpoint timer count {}",
            actual.timers
        ));
    }

    Ok(DecodedRuntimeSave {
        slot: slot.to_owned(),
        container_version,
        checkpoint,
        meta: SceneRuntimeSaveMeta {
            label: label.to_owned(),
            generation,
            bytes: bytes.len() as u64,
            tick,
            elapsed_ns,
            entities,
            resources,
            events,
            timers,
            payload_digest: format!("{computed_payload_digest:032x}"),
        },
    })
}

/// Parse exactly 32 lowercase hex digits into the stored payload checksum.
fn parse_payload_digest(text: &str) -> Result<u128, String> {
    if text.len() != SCENE_RUNTIME_PAYLOAD_DIGEST_HEX_LEN {
        return Err(format!(
            "payload_digest must be {SCENE_RUNTIME_PAYLOAD_DIGEST_HEX_LEN} lowercase hex digits, found {} bytes",
            text.len()
        ));
    }
    let mut value = 0u128;
    for byte in text.bytes() {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => return Err("payload_digest must be 32 lowercase hex digits".to_owned()),
        };
        value = (value << 4) | u128::from(digit);
    }
    Ok(value)
}

/// Keep a parser reason from untrusted input short enough to log safely.
fn bounded_reason(text: &str) -> String {
    const LIMIT: usize = 512;
    if text.len() <= LIMIT {
        return text.to_owned();
    }
    let cut = text
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|&index| index <= LIMIT)
        .last()
        .unwrap_or(0);
    format!("{}...", &text[..cut])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene_payload_digest;
    use trit_scene_runtime::SceneRuntime;

    #[test]
    fn runtime_payload_digest_matches_fnv1a128_vectors() {
        assert_eq!(fnv1a128(b""), 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d);
        assert_eq!(
            scene_payload_digest(b""),
            "6c62272e07bb014262b821756295c58d"
        );
        assert_eq!(
            scene_payload_digest(b"a"),
            "d228cb696f1a8caf78912b704e4a8964"
        );
        assert_eq!(
            scene_payload_digest(b"foobar"),
            "343e1662793c64bf6f0d3597ba446f18"
        );
        assert_eq!(
            scene_payload_digest(b"a").len(),
            SCENE_RUNTIME_PAYLOAD_DIGEST_HEX_LEN
        );
    }

    #[test]
    fn encoded_runtime_container_starts_with_magic_and_roundtrips() {
        let runtime = SceneRuntime::new(Scene::new(), 100).unwrap();
        let checkpoint = runtime.checkpoint().unwrap();
        let payload = checkpoint.to_text();
        let meta = checkpoint_meta(&checkpoint).unwrap();
        let entry = Entry {
            slot: "slot_1",
            generation: 7,
            label: "存档 ✨",
            tick: meta.tick,
            elapsed_ns: meta.elapsed_ns,
            entities: meta.entities,
            resources: meta.resources,
            events: meta.events,
            timers: meta.timers,
            checkpoint_version: u8::try_from(checkpoint.format_version()).unwrap(),
            payload: &payload,
            payload_digest: &scene_payload_digest(payload.as_bytes()),
        };
        let bytes = encode(&entry).unwrap();
        assert!(bytes.starts_with(b"TRITRUNTIMESAVE 2\n"));
        assert!(bytes
            .windows(b"\ncheckpoint_version 1\n".len())
            .any(|window| window == b"\ncheckpoint_version 1\n"));
        let decoded = decode(&bytes, "slot_1", 7).unwrap();
        assert_eq!(decoded.checkpoint.to_text(), payload);
        assert_eq!(decoded.meta.generation, 7);
        assert_eq!(decoded.meta.label, "存档 ✨");
        assert_eq!(decoded.meta.bytes, bytes.len() as u64);
        assert_eq!(decoded.meta.tick, 0);
        assert_eq!(decoded.meta.elapsed_ns, 0);
        assert_eq!(decoded.meta.entities, 0);
        assert_eq!(decoded.meta.resources, 0);
        assert_eq!(decoded.meta.events, 0);
        assert_eq!(decoded.meta.timers, 0);
    }

    #[test]
    fn oversize_payload_is_rejected_before_any_container_is_built() {
        let payload = "x".repeat(MAX_CHECKPOINT_BYTES + 1);
        let entry = Entry {
            slot: "slot",
            generation: 1,
            label: "big",
            tick: 0,
            elapsed_ns: 0,
            entities: 0,
            resources: 0,
            events: 0,
            timers: 0,
            checkpoint_version: 1,
            payload: &payload,
            payload_digest: &scene_payload_digest(payload.as_bytes()),
        };
        match encode(&entry) {
            Err(SceneRuntimeSaveError::TooLarge { bytes, limit }) => {
                assert_eq!(limit, MAX_CHECKPOINT_BYTES as u64);
                assert!(bytes > limit);
            }
            other => panic!("expected TooLarge, got {other:?}"),
        }
    }

    #[test]
    fn payload_digest_parser_is_strict() {
        assert_eq!(
            parse_payload_digest("d228cb696f1a8caf78912b704e4a8964").unwrap(),
            0xd228_cb69_6f1a_8caf_7891_2b70_4e4a_8964
        );
        for bad in [
            "",
            "d228cb696f1a8caf78912b704e4a896",
            "d228cb696f1a8caf78912b704e4a8964a",
            "D228CB696F1A8CAF78912B704E4A8964",
            "d228cb696f1a8caf78912b704e4a896g",
        ] {
            assert!(parse_payload_digest(bad).is_err(), "{bad:?}");
        }
        assert_eq!(SCENE_RUNTIME_DIGEST_HEX_LEN, 16);
    }
}
