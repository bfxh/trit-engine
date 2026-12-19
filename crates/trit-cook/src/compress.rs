//! Deterministic, dependency-free LZSS compression for cook bundle text.
//!
//! # Container format (`TRITCBZ1`)
//!
//! Every integer is little-endian:
//!
//! | Offset | Size | Field |
//! | --- | --- | --- |
//! | 0 | 8 | magic `TRITCBZ1` |
//! | 8 | 4 | format version (`u32`, currently `1`) |
//! | 12 | 8 | uncompressed length in bytes (`u64`) |
//! | 20 | 8 | compressed payload length in bytes (`u64`) |
//! | 28 | `compressed_len` | LZSS payload |
//!
//! The header is exactly [`COMPRESSED_BUNDLE_HEADER_BYTES`] (28) bytes and
//! nothing may follow the payload. The decompressed bytes are expected to be
//! canonical bundle text; [`crate::CookBundle::from_compressed_bytes`] runs the
//! same strict parser as [`crate::CookBundle::from_text`] on them.
//!
//! # Payload format (LZSS)
//!
//! The payload is a sequence of tokens grouped in blocks of up to eight,
//! each block preceded by one flag byte. Flag bits are consumed least
//! significant first: bit 0 belongs to the first token of the block.
//!
//! - Clear bit: a literal token, one raw byte copied to the output.
//! - Set bit: a match token, two little-endian bytes `v` with
//!   `distance = (v & 0x0FFF) + 1` (`1..=4096`) and
//!   `length = (v >> 12) + 3` (`3..=18`). The decoder copies `length` bytes
//!   one at a time from `distance` bytes before the current end of the
//!   output; because each copied byte is immediately available, overlapping
//!   copies repeat a pattern (distance 1 repeats the previous byte).
//!
//! A payload of zero bytes decompresses to the empty byte string. Unused high
//! bits of the last flag byte are zero; a decoder rejects a set padding bit
//! or any token that would produce bytes after the declared uncompressed
//! length has been reached.
//!
//! # Compressor
//!
//! Compression is a deterministic greedy LZSS encoder: at every position it
//! searches a 3-byte hash chain of earlier positions inside a 4096-byte
//! window (chain limit 32, matches `3..=18` bytes). The longest match wins;
//! ties keep the candidate nearest to the current position. Incompressible
//! input grows by one flag byte per eight tokens at most, so
//!
//! `MAX_COMPRESSED_BUNDLE_BYTES = 28 + MAX_BUNDLE_BYTES + ceil(MAX_BUNDLE_BYTES / 8)`
//!
//! is an exact upper bound on the container size produced for any accepted
//! input.
//!
//! # Limits and safety
//!
//! - [`compress_bundle_bytes`] accepts at most [`MAX_BUNDLE_BYTES`] bytes.
//! - [`decompress_bundle_bytes`] accepts encoded containers of at most
//!   [`MAX_COMPRESSED_BUNDLE_BYTES`] bytes and declared uncompressed lengths
//!   of at most [`MAX_BUNDLE_BYTES`]. It never writes more than the declared
//!   uncompressed length, so a small malicious payload cannot expand past the
//!   bundle limit.
//! - Malformed containers (bad magic, unsupported version, truncated header
//!   or payload, trailing bytes, a back-reference before the start of the
//!   output, output shorter or longer than declared) are rejected with
//!   [`CookError::InvalidBundle`] (`line == 0`). Limit violations are reported
//!   as [`CookError::BundleTooLarge`]. No code path panics on untrusted input.

use crate::bundle::MAX_BUNDLE_BYTES;
use crate::error::CookError;

/// Magic bytes at the start of a compressed bundle container.
pub const COMPRESSED_BUNDLE_MAGIC: [u8; 8] = *b"TRITCBZ1";

/// Format version stored in bytes `8..12` of a compressed bundle container.
pub const COMPRESSED_BUNDLE_VERSION: u32 = 1;

/// Size in bytes of the fixed container header (magic, version, lengths).
pub const COMPRESSED_BUNDLE_HEADER_BYTES: usize = 28;

/// Maximum accepted size in bytes of an encoded compressed bundle container.
///
/// This is the worst-case container size for an incompressible input of
/// exactly [`MAX_BUNDLE_BYTES`]: header plus one flag byte per eight literal
/// bytes.
pub const MAX_COMPRESSED_BUNDLE_BYTES: usize =
    COMPRESSED_BUNDLE_HEADER_BYTES + MAX_BUNDLE_BYTES + MAX_BUNDLE_BYTES.div_ceil(8);

/// LZSS sliding window size in bytes.
const WINDOW_SIZE: usize = 4096;

/// Shortest match representable by a match token.
const MIN_MATCH: usize = 3;

/// Longest match representable by a match token.
const MAX_MATCH: usize = 18;

/// Number of hash buckets used by the encoder.
const HASH_SIZE: usize = 4096;

/// Maximum number of hash-chain candidates examined per position.
const MAX_CHAIN: usize = 32;

/// Sentinel for "no previous position".
const NIL: u32 = u32::MAX;

/// Compresses arbitrary bytes into a `TRITCBZ1` container.
///
/// `uncompressed` may be empty or any other byte string of at most
/// [`MAX_BUNDLE_BYTES`] bytes. The output is deterministic and accepted by
/// [`decompress_bundle_bytes`], which returns the original bytes.
///
/// # Errors
///
/// Returns [`CookError::BundleTooLarge`] when `uncompressed` is longer than
/// [`MAX_BUNDLE_BYTES`] or the encoded container would exceed
/// [`MAX_COMPRESSED_BUNDLE_BYTES`] (which cannot happen for accepted inputs
/// because the format's worst-case expansion is included in that limit).
pub fn compress_bundle_bytes(uncompressed: &[u8]) -> Result<Vec<u8>, CookError> {
    if uncompressed.len() > MAX_BUNDLE_BYTES {
        return Err(CookError::BundleTooLarge {
            limit: MAX_BUNDLE_BYTES,
        });
    }
    let payload = lzss_compress_payload(uncompressed);
    let total = COMPRESSED_BUNDLE_HEADER_BYTES
        .checked_add(payload.len())
        .filter(|&total| total <= MAX_COMPRESSED_BUNDLE_BYTES)
        .ok_or(CookError::BundleTooLarge {
            limit: MAX_COMPRESSED_BUNDLE_BYTES,
        })?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&COMPRESSED_BUNDLE_MAGIC);
    out.extend_from_slice(&COMPRESSED_BUNDLE_VERSION.to_le_bytes());
    out.extend_from_slice(&(uncompressed.len() as u64).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decompresses a `TRITCBZ1` container produced by [`compress_bundle_bytes`].
///
/// # Errors
///
/// - [`CookError::BundleTooLarge`] when the encoded container exceeds
///   [`MAX_COMPRESSED_BUNDLE_BYTES`] or declares an uncompressed length larger
///   than [`MAX_BUNDLE_BYTES`].
/// - [`CookError::InvalidBundle`] (`line == 0`) for a bad magic, unsupported
///   version, truncated header or payload, trailing bytes, an invalid
///   back-reference, a set padding flag bit, or when the payload produces
///   fewer or more bytes than the declared uncompressed length.
pub fn decompress_bundle_bytes(compressed: &[u8]) -> Result<Vec<u8>, CookError> {
    if compressed.len() > MAX_COMPRESSED_BUNDLE_BYTES {
        return Err(CookError::BundleTooLarge {
            limit: MAX_COMPRESSED_BUNDLE_BYTES,
        });
    }
    let invalid = |message: String| CookError::InvalidBundle { line: 0, message };
    if compressed.len() < COMPRESSED_BUNDLE_HEADER_BYTES {
        return Err(invalid(format!(
            "truncated compressed bundle header: expected {COMPRESSED_BUNDLE_HEADER_BYTES} bytes, found {}",
            compressed.len()
        )));
    }
    let Some(magic) = compressed.get(0..8) else {
        return Err(invalid("truncated compressed bundle header".to_string()));
    };
    if magic != COMPRESSED_BUNDLE_MAGIC.as_slice() {
        return Err(invalid(
            "bad compressed bundle magic: expected \"TRITCBZ1\"".to_string(),
        ));
    }
    let Some(version) = read_u32_le(compressed, 8) else {
        return Err(invalid("truncated compressed bundle header".to_string()));
    };
    if version != COMPRESSED_BUNDLE_VERSION {
        return Err(invalid(format!(
            "unsupported compressed bundle version {version} (expected {COMPRESSED_BUNDLE_VERSION})"
        )));
    }
    let Some(uncompressed_len) = read_u64_le(compressed, 12) else {
        return Err(invalid("truncated compressed bundle header".to_string()));
    };
    let Some(compressed_len) = read_u64_le(compressed, 20) else {
        return Err(invalid("truncated compressed bundle header".to_string()));
    };
    if uncompressed_len > MAX_BUNDLE_BYTES as u64 {
        return Err(CookError::BundleTooLarge {
            limit: MAX_BUNDLE_BYTES,
        });
    }
    let Ok(declared_payload) = usize::try_from(compressed_len) else {
        return Err(invalid(format!(
            "declared compressed payload length {compressed_len} is too large"
        )));
    };
    let Some(declared_total) = COMPRESSED_BUNDLE_HEADER_BYTES.checked_add(declared_payload) else {
        return Err(invalid(format!(
            "declared compressed payload length {compressed_len} is too large"
        )));
    };
    if declared_total > compressed.len() {
        return Err(invalid(format!(
            "truncated compressed payload: header declares {compressed_len} payload bytes, found {}",
            compressed.len() - COMPRESSED_BUNDLE_HEADER_BYTES
        )));
    }
    if declared_total < compressed.len() {
        return Err(invalid(format!(
            "trailing bytes after compressed payload: {} unexpected bytes",
            compressed.len() - declared_total
        )));
    }
    let Some(payload) = compressed.get(COMPRESSED_BUNDLE_HEADER_BYTES..) else {
        return Err(invalid("truncated compressed payload".to_string()));
    };
    let Ok(expected_len) = usize::try_from(uncompressed_len) else {
        return Err(CookError::BundleTooLarge {
            limit: MAX_BUNDLE_BYTES,
        });
    };
    lzss_decompress_payload(payload, expected_len).map_err(invalid)
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    let mut array = [0u8; 4];
    array.copy_from_slice(slice);
    Some(u32::from_le_bytes(array))
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let slice = bytes.get(offset..offset.checked_add(8)?)?;
    let mut array = [0u8; 8];
    array.copy_from_slice(slice);
    Some(u64::from_le_bytes(array))
}

fn hash_at(input: &[u8], pos: usize) -> Option<usize> {
    let b0 = usize::from(*input.get(pos)?);
    let b1 = usize::from(*input.get(pos + 1)?);
    let b2 = usize::from(*input.get(pos + 2)?);
    Some(((b0 << 8) ^ (b1 << 4) ^ b2) & (HASH_SIZE - 1))
}

fn lzss_compress_payload(input: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    if input.is_empty() {
        return out;
    }
    let mut head = vec![NIL; HASH_SIZE];
    let mut prev = vec![NIL; WINDOW_SIZE];
    let mut flag_pos = 0usize;
    let mut flag_bit: u32 = 0;
    let mut pos = 0usize;
    while pos < input.len() {
        if flag_bit == 0 {
            flag_pos = out.len();
            out.push(0);
        }
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        if pos + MIN_MATCH <= input.len() {
            if let Some(hash) = hash_at(input, pos) {
                let mut candidate = head[hash];
                let mut steps = 0usize;
                while candidate != NIL && steps < MAX_CHAIN {
                    let cand = candidate as usize;
                    if cand >= pos {
                        break;
                    }
                    let dist = pos - cand;
                    if dist > WINDOW_SIZE {
                        break;
                    }
                    let max_len = MAX_MATCH.min(input.len() - pos);
                    let mut len = 0usize;
                    while len < max_len {
                        let Some(&left) = input.get(cand + len) else {
                            break;
                        };
                        let Some(&right) = input.get(pos + len) else {
                            break;
                        };
                        if left != right {
                            break;
                        }
                        len += 1;
                    }
                    if len >= MIN_MATCH && len > best_len {
                        best_len = len;
                        best_dist = dist;
                        if len == max_len {
                            break;
                        }
                    }
                    let next = prev[cand & (WINDOW_SIZE - 1)];
                    if next >= candidate {
                        break;
                    }
                    candidate = next;
                    steps += 1;
                }
            }
        }
        if best_len >= MIN_MATCH {
            let token = (((best_len - MIN_MATCH) as u16) << 12) | ((best_dist - 1) as u16);
            out.extend_from_slice(&token.to_le_bytes());
            if let Some(flag) = out.get_mut(flag_pos) {
                *flag |= 1u8 << flag_bit;
            }
            for p in pos..pos + best_len {
                if let Some(hash) = hash_at(input, p) {
                    prev[p & (WINDOW_SIZE - 1)] = head[hash];
                    head[hash] = p as u32;
                }
            }
            pos += best_len;
        } else {
            out.push(input[pos]);
            if let Some(hash) = hash_at(input, pos) {
                prev[pos & (WINDOW_SIZE - 1)] = head[hash];
                head[hash] = pos as u32;
            }
            pos += 1;
        }
        flag_bit += 1;
        if flag_bit == 8 {
            flag_bit = 0;
        }
    }
    out
}

fn lzss_decompress_payload(payload: &[u8], expected_len: usize) -> Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::new();
    let mut index = 0usize;
    while index < payload.len() {
        if out.len() == expected_len {
            return Err(
                "compressed payload has trailing bytes after the declared uncompressed length"
                    .to_string(),
            );
        }
        let Some(&flags) = payload.get(index) else {
            return Err("truncated compressed payload".to_string());
        };
        index += 1;
        for bit in 0..8u8 {
            if out.len() == expected_len {
                if index != payload.len() || (flags >> bit) != 0 {
                    return Err(
                        "compressed payload produces more than the declared uncompressed length"
                            .to_string(),
                    );
                }
                return Ok(out);
            }
            if (flags >> bit) & 1 == 1 {
                let Some(slice) = payload.get(index..index + 2) else {
                    return Err("truncated compressed payload: incomplete match token".to_string());
                };
                index += 2;
                let value = u16::from_le_bytes([slice[0], slice[1]]);
                let length = usize::from(value >> 12) + MIN_MATCH;
                let distance = usize::from(value & 0x0FFF) + 1;
                if distance > out.len() {
                    return Err(
                        "compressed payload contains a match distance before the start of the output"
                            .to_string(),
                    );
                }
                if out.len().saturating_add(length) > expected_len {
                    return Err(
                        "compressed payload produces more than the declared uncompressed length"
                            .to_string(),
                    );
                }
                for _ in 0..length {
                    let source = out.len() - distance;
                    let Some(&byte) = out.get(source) else {
                        return Err("compressed payload match distance is out of range".to_string());
                    };
                    out.push(byte);
                }
            } else {
                let Some(&byte) = payload.get(index) else {
                    return Err("truncated compressed payload: missing literal byte".to_string());
                };
                index += 1;
                if out.len() + 1 > expected_len {
                    return Err(
                        "compressed payload produces more than the declared uncompressed length"
                            .to_string(),
                    );
                }
                out.push(byte);
            }
        }
    }
    if out.len() != expected_len {
        return Err(format!(
            "compressed payload ended after {} bytes but {expected_len} bytes were declared",
            out.len()
        ));
    }
    Ok(out)
}
