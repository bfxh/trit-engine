//! On-disk container for generic scene saves (`TRITSCENESAVE 1`).
//!
//! One `.scene.sav` file is a byte-exact container; every line ending is a
//! single `\n` and nothing follows the payload:
//!
//! ```text
//! TRITSCENESAVE 1\n
//! <16 lowercase hex digits: FNV-1a 64 of the body>\n
//! slot <slot>\n
//! generation <decimal generation>\n
//! label_len <byte length of the label>\n
//! label <label bytes>\n
//! entities <number of live entities>\n
//! roots <number of root entities>\n
//! components <total number of stored components>\n
//! payload_len <byte length of the payload>\n
//! payload_digest <32 lowercase hex digits: FNV-1a 128 of the payload>\n
//! payload\n
//! <payload_len bytes of canonical Scene text>
//! ```
//!
//! The digest on line 2 covers the body, meaning everything after the digest
//! line, including the payload. It is FNV-1a 64 rendered as 16 lowercase hex
//! digits: a plain checksum that catches torn writes, truncation and bit rot.
//! The `payload_digest` covers the payload bytes alone as 32 lowercase hex
//! digits of FNV-1a 128. Neither is a signature or a MAC; anyone who can write
//! the file can recompute them.
//!
//! [`decode`] is strict on purpose. It validates the magic line, the body
//! digest format and value, every length against both a hard limit and the
//! bytes that actually remain, the field grammar, the label rules, UTF-8,
//! slot/generation agreement with the file's location, the payload digest and
//! finally re-parses the payload with [`Scene::from_text`] and cross-checks the
//! stored `entities`, `roots` and `components` metadata against the parsed
//! scene. Every failure is a `String` reason; nothing here panics, allocates
//! from a declared length, or indexes without a bounds check.

use std::io::Write as _;

use trit_scene::{Scene, MAX_TEXT_BYTES};

use crate::format::{
    body_digest, field, fnv1a64, parse_decimal, parse_digest, parse_length, Parser,
};
use crate::scene_library::{SceneSaveError, SceneSaveMeta};
use crate::slot::{label_rule, preview, validate_slot_reason};
use crate::{
    MAX_GENERATION, MAX_LABEL_BYTES, MAX_SAVE_BYTES, SCENE_DIGEST_HEX_LEN, SCENE_MAGIC,
    SCENE_PAYLOAD_DIGEST_HEX_LEN,
};

/// Everything that goes into one scene container except its size.
pub(crate) struct Entry<'a> {
    pub(crate) slot: &'a str,
    pub(crate) generation: u64,
    pub(crate) label: &'a str,
    pub(crate) entities: usize,
    pub(crate) roots: usize,
    pub(crate) components: usize,
    pub(crate) payload: &'a str,
    pub(crate) payload_digest: &'a str,
}

/// A parsed, fully validated scene container.
pub(crate) struct DecodedSceneSave {
    pub(crate) scene: Scene,
    pub(crate) meta: SceneSaveMeta,
}

/// 128-bit FNV-1a over `bytes`.
fn fnv1a128(bytes: &[u8]) -> u128 {
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    hash
}

/// Checksum of a canonical scene payload as 32 lowercase hex digits (FNV-1a 128).
///
/// This is a corruption check, not a cryptographic authentication code: it
/// detects accidental damage and can be recomputed by anyone.
#[must_use]
pub fn scene_payload_digest(payload: &[u8]) -> String {
    format!("{:032x}", fnv1a128(payload))
}

/// Encode one scene save file, or refuse it with [`SceneSaveError::TooLarge`].
///
/// The payload-size and total-size checks happen before the container is
/// assembled; the payload alone must fit [`MAX_TEXT_BYTES`] and the encoded
/// file must fit [`MAX_SAVE_BYTES`].
pub(crate) fn encode(entry: &Entry<'_>) -> Result<Vec<u8>, SceneSaveError> {
    let limit = MAX_SAVE_BYTES as u64;
    if entry.payload.len() > MAX_TEXT_BYTES {
        return Err(SceneSaveError::TooLarge {
            bytes: entry.payload.len() as u64,
            limit: MAX_TEXT_BYTES as u64,
        });
    }
    let body = encode_body(entry);
    let overhead = SCENE_MAGIC.len() + 1 + SCENE_DIGEST_HEX_LEN + 1;
    let total = body.len().saturating_add(overhead);
    if total > MAX_SAVE_BYTES {
        return Err(SceneSaveError::TooLarge {
            bytes: total as u64,
            limit,
        });
    }
    let digest = body_digest(&body);
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(SCENE_MAGIC.as_bytes());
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
    let _ = writeln!(body, "entities {}", entry.entities);
    let _ = writeln!(body, "roots {}", entry.roots);
    let _ = writeln!(body, "components {}", entry.components);
    let _ = writeln!(body, "payload_len {}", payload.len());
    let _ = writeln!(body, "payload_digest {}", entry.payload_digest);
    body.extend_from_slice(b"payload\n");
    body.extend_from_slice(payload);
    body
}

/// Parse and validate one container that is supposed to live at
/// `<slot>/<16-digit generation>.scene.sav`.
///
/// `expected_slot` and `expected_generation` come from the file's location and
/// must match the `slot` and `generation` fields inside the file. On failure the
/// returned string says what was wrong; it is bounded and safe to log.
pub(crate) fn decode(
    bytes: &[u8],
    expected_slot: &str,
    expected_generation: u64,
) -> Result<DecodedSceneSave, String> {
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
    if validate_slot_reason(expected_slot).is_err() {
        return Err("expected slot is not a valid slot name".to_owned());
    }

    let mut outer = Parser::new(bytes);
    let magic = outer.read_line("magic")?;
    if magic != SCENE_MAGIC {
        return Err(format!(
            "unsupported magic \"{}\", expected \"{SCENE_MAGIC}\"",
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
    if validate_slot_reason(slot).is_err() {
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

    let line = body.read_line("entities")?;
    let entities = parse_length(field(line, "entities")?, "entities")?;
    let line = body.read_line("roots")?;
    let roots = parse_length(field(line, "roots")?, "roots")?;
    let line = body.read_line("components")?;
    let components = parse_length(field(line, "components")?, "components")?;

    let line = body.read_line("payload_len")?;
    let payload_len = parse_length(field(line, "payload_len")?, "payload_len")?;
    if payload_len > MAX_TEXT_BYTES {
        return Err(format!(
            "payload_len {payload_len} exceeds the {MAX_TEXT_BYTES}-byte limit"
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

    let scene = Scene::from_text(payload).map_err(|error| {
        format!(
            "scene payload rejected: {}",
            bounded_reason(&error.to_string())
        )
    })?;

    let actual_entities = scene.len();
    if entities != actual_entities {
        return Err(format!(
            "entities metadata {entities} does not match scene len {actual_entities}"
        ));
    }
    let actual_roots = scene.roots().len();
    if roots != actual_roots {
        return Err(format!(
            "roots metadata {roots} does not match scene roots {actual_roots}"
        ));
    }
    let actual_components: usize = scene
        .iter_entities()
        .map(|entity| entity.components().len())
        .sum();
    if components != actual_components {
        return Err(format!(
            "components metadata {components} does not match scene components {actual_components}"
        ));
    }

    Ok(DecodedSceneSave {
        scene,
        meta: SceneSaveMeta {
            label: label.to_owned(),
            generation,
            bytes: bytes.len() as u64,
            entities,
            roots,
            components,
            payload_digest: format!("{computed_payload_digest:032x}"),
        },
    })
}

/// Parse exactly 32 lowercase hex digits into the stored payload checksum.
fn parse_payload_digest(text: &str) -> Result<u128, String> {
    if text.len() != SCENE_PAYLOAD_DIGEST_HEX_LEN {
        return Err(format!(
            "payload_digest must be {SCENE_PAYLOAD_DIGEST_HEX_LEN} lowercase hex digits, found {} bytes",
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

    #[test]
    fn fnv1a128_matches_published_vectors() {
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
            SCENE_PAYLOAD_DIGEST_HEX_LEN
        );
    }

    #[test]
    fn decimal_and_payload_digest_parsers_are_strict() {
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
        assert_eq!(parse_decimal("0", "x").unwrap(), 0);
        assert!(parse_decimal("01", "x").is_err());
    }
}
