//! HMAC-SHA256 signing and verification for cooked bundle payloads.
//!
//! The signed container is a deterministic byte format: canonical ASCII
//! header lines followed immediately by the raw payload bytes.
//!
//! ```text
//! TRITCB-SIGNED 1\n
//! key_id <token>\n            (optional line; omitted when there is no key id)
//! algorithm hmac-sha256\n
//! mac <64 lowercase hex digits>\n
//! payload_len <decimal>\n
//! <payload_len raw payload bytes, then end of input>
//! ```
//!
//! - The first line is exactly [`SIGNED_BUNDLE_MAGIC`].
//! - The optional `key_id` line carries a caller-chosen key identifier: a
//!   non-empty token of 1..=[`MAX_KEY_ID_BYTES`] bytes using only
//!   `[a-z0-9_.-]`. It is metadata for key selection; the key itself is always
//!   supplied out of band.
//! - `algorithm` is always [`BUNDLE_SIGNATURE_ALGORITHM`] (`hmac-sha256`).
//! - `mac` is the lowercase hex encoding of the 32-byte HMAC-SHA256 tag.
//! - `payload_len` is a canonical unsigned decimal (ASCII digits, no leading
//!   zeros except `0` itself) and must equal the number of bytes remaining
//!   after the header. Nothing may follow the payload.
//!
//! # What the MAC covers
//!
//! The tag is
//!
//! ```text
//! HMAC-SHA256(key, "TRITCB-SIGNED 1\n"
//!                  [ "key_id <token>\n" ]
//!                  "algorithm hmac-sha256\n"
//!                  "payload_len <n>\n"
//!                  payload bytes)
//! ```
//!
//! i.e. every byte of the canonical container except the `mac` line itself.
//! Tampering with the payload, the length, the algorithm line, the key id or
//! the magic changes the authenticated message; verification recomputes the
//! tag from the parsed fields and compares it with the `hmac` crate's
//! constant-time `verify_slice`.
//!
//! # Payloads
//!
//! The payload is arbitrary bytes: typically the compressed bundle bytes from
//! [`trit_cook::CookBundle::to_compressed_bytes`] or the canonical bundle
//! text. Signing does not parse, compress or otherwise interpret the payload;
//! after [`verify_signed_bundle`] returns the payload bytes the caller decides
//! how to decode it (for example `CookBundle::from_compressed_bytes`).
//! [`sign_bundle`] is a convenience that signs
//! `bundle.to_compressed_bytes()`, and [`verify_signed_cook_bundle`] verifies
//! and parses that payload in one step.
//!
//! # Keys and limits
//!
//! - Keys must be [`MIN_SIGNING_KEY_BYTES`]..=[`MAX_SIGNING_KEY_BYTES`]
//!   bytes (16..=4096); empty, too short and overly long keys are rejected
//!   with [`SigningError::InvalidKey`]. Keys are used as raw HMAC key bytes
//!   and are never stored in the signed container.
//! - Payloads are limited to [`MAX_SIGNED_PAYLOAD_BYTES`] bytes and encoded
//!   containers to [`MAX_SIGNED_BUNDLE_BYTES`] bytes.
//! - [`SignedBundle::from_bytes`] only parses the container and does **not**
//!   authenticate it; use [`verify_signed_bundle`] or
//!   [`SignedBundle::verify_mac`] before trusting payload bytes.
//! - Key ids are not secret and are not compared in constant time; deciding
//!   which key to trust for an id is the caller's responsibility (pass
//!   `expected_key_id` to [`verify_signed_bundle`] to pin it).

use std::fmt;

use hmac::{Hmac, Mac};
use sha2::Sha256;
use trit_cook::{CookBundle, CookError};

type HmacSha256 = Hmac<Sha256>;

/// Header line of a signed bundle container, including the format version.
pub const SIGNED_BUNDLE_MAGIC: &str = "TRITCB-SIGNED 1";

/// Signature algorithm name written to and accepted from the `algorithm` line.
pub const BUNDLE_SIGNATURE_ALGORITHM: &str = "hmac-sha256";

/// Minimum accepted HMAC key length in bytes.
pub const MIN_SIGNING_KEY_BYTES: usize = 16;

/// Maximum accepted HMAC key length in bytes.
pub const MAX_SIGNING_KEY_BYTES: usize = 4096;

/// Maximum byte length of an optional key id token.
pub const MAX_KEY_ID_BYTES: usize = 64;

/// Length in bytes of an HMAC-SHA256 MAC.
pub const MAC_BYTES: usize = 32;

/// Maximum accepted payload size in bytes.
pub const MAX_SIGNED_PAYLOAD_BYTES: usize = 32 * 1024 * 1024;

/// Maximum accepted total size in bytes of an encoded signed container.
///
/// This is [`MAX_SIGNED_PAYLOAD_BYTES`] plus a fixed allowance of 256 bytes,
/// which is larger than the worst-case header (magic line, maximum-length key
/// id line, algorithm line, MAC line and a 20-digit payload length line).
pub const MAX_SIGNED_BUNDLE_BYTES: usize = MAX_SIGNED_PAYLOAD_BYTES + 256;

/// Errors produced by bundle signing and verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SigningError {
    /// The HMAC key length is outside
    /// [`MIN_SIGNING_KEY_BYTES`]..=[`MAX_SIGNING_KEY_BYTES`].
    InvalidKey {
        /// Rejected key length in bytes.
        length: usize,
        /// Minimum accepted length in bytes.
        min: usize,
        /// Maximum accepted length in bytes.
        max: usize,
    },
    /// A key id (supplied or parsed) is not `[a-z0-9_.-]{1,64}`.
    InvalidKeyId {
        /// The rejected key id.
        key_id: String,
    },
    /// The signed bundle carries a different key id than the expected one
    /// (including "no key id" when one was expected).
    KeyIdMismatch {
        /// Key id the caller required.
        expected: String,
        /// Key id recorded in the signed bundle, if any.
        actual: Option<String>,
    },
    /// The signed container is malformed: bad magic, unknown or out-of-order
    /// header line, non-canonical length, bad MAC encoding, truncated header
    /// or payload, or trailing bytes after the payload.
    InvalidFormat(String),
    /// The `algorithm` line names an algorithm other than `hmac-sha256`.
    UnsupportedAlgorithm(String),
    /// The encoded container or the declared payload exceeds its size limit.
    TooLarge {
        /// Maximum accepted size in bytes.
        limit: usize,
    },
    /// The HMAC-SHA256 tag does not match the authenticated header and
    /// payload bytes.
    MacMismatch,
    /// Compressing or decompressing a [`CookBundle`] inside a signing helper
    /// failed.
    Cook(CookError),
}

impl fmt::Display for SigningError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey { length, min, max } => write!(
                f,
                "invalid signing key length {length} bytes: expected {min}..={max} bytes"
            ),
            Self::InvalidKeyId { key_id } => write!(
                f,
                "invalid signing key id {key_id:?}: expected 1..={MAX_KEY_ID_BYTES} bytes of [a-z0-9_.-]"
            ),
            Self::KeyIdMismatch { expected, actual } => match actual {
                Some(actual) => write!(
                    f,
                    "signed bundle key id {actual:?} does not match expected key id {expected:?}"
                ),
                None => write!(
                    f,
                    "signed bundle has no key id but expected key id {expected:?}"
                ),
            },
            Self::InvalidFormat(message) => write!(f, "invalid signed bundle: {message}"),
            Self::UnsupportedAlgorithm(algorithm) => write!(
                f,
                "unsupported signed bundle algorithm {algorithm:?}: expected {BUNDLE_SIGNATURE_ALGORITHM:?}"
            ),
            Self::TooLarge { limit } => write!(f, "signed bundle exceeds {limit} bytes"),
            Self::MacMismatch => f.write_str("signed bundle MAC does not match"),
            Self::Cook(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for SigningError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Cook(error) => Some(error),
            _ => None,
        }
    }
}

impl From<CookError> for SigningError {
    fn from(error: CookError) -> Self {
        Self::Cook(error)
    }
}

/// A parsed signed bundle: optional key id, the HMAC-SHA256 tag and the
/// arbitrary payload bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedBundle {
    key_id: Option<String>,
    mac: [u8; MAC_BYTES],
    payload: Vec<u8>,
}

impl SignedBundle {
    /// The optional key id recorded in the container.
    pub fn key_id(&self) -> Option<&str> {
        self.key_id.as_deref()
    }

    /// The signature algorithm, always [`BUNDLE_SIGNATURE_ALGORITHM`].
    pub fn algorithm(&self) -> &'static str {
        BUNDLE_SIGNATURE_ALGORITHM
    }

    /// The raw 32-byte HMAC-SHA256 tag.
    pub fn mac(&self) -> &[u8; MAC_BYTES] {
        &self.mac
    }

    /// The MAC as 64 lowercase hex digits.
    pub fn mac_hex(&self) -> String {
        encode_hex(&self.mac)
    }

    /// The signed payload bytes.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// Length of the payload in bytes.
    pub fn payload_len(&self) -> usize {
        self.payload.len()
    }

    /// Whether the payload is empty.
    pub fn is_empty(&self) -> bool {
        self.payload.is_empty()
    }

    /// Consumes the signed bundle and returns the payload bytes.
    ///
    /// This does not verify the MAC; verify first when the payload is
    /// untrusted.
    pub fn into_payload(self) -> Vec<u8> {
        self.payload
    }

    /// Renders the canonical signed container bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(header_len(self.key_id.as_deref()) + self.payload.len());
        out.extend_from_slice(SIGNED_BUNDLE_MAGIC.as_bytes());
        out.push(b'\n');
        if let Some(key_id) = &self.key_id {
            out.extend_from_slice(b"key_id ");
            out.extend_from_slice(key_id.as_bytes());
            out.push(b'\n');
        }
        out.extend_from_slice(b"algorithm ");
        out.extend_from_slice(BUNDLE_SIGNATURE_ALGORITHM.as_bytes());
        out.push(b'\n');
        out.extend_from_slice(b"mac ");
        out.extend_from_slice(self.mac_hex().as_bytes());
        out.push(b'\n');
        out.extend_from_slice(format!("payload_len {}\n", self.payload.len()).as_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Parses and structurally validates a signed container.
    ///
    /// This checks the header magic, field order, key id token, algorithm
    /// name, MAC encoding, canonical payload length and exact payload framing
    /// (truncation and trailing bytes are rejected). It does **not** verify
    /// the MAC; call [`SignedBundle::verify_mac`] or use
    /// [`verify_signed_bundle`] to authenticate the parsed bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SigningError> {
        if bytes.len() > MAX_SIGNED_BUNDLE_BYTES {
            return Err(SigningError::TooLarge {
                limit: MAX_SIGNED_BUNDLE_BYTES,
            });
        }
        let mut offset = 0usize;
        let magic = next_line(bytes, &mut offset)?;
        if magic != SIGNED_BUNDLE_MAGIC {
            return Err(SigningError::InvalidFormat(format!(
                "expected header {SIGNED_BUNDLE_MAGIC:?}"
            )));
        }
        let mut line = next_line(bytes, &mut offset)?;
        let key_id = if let Some(rest) = line.strip_prefix("key_id ") {
            let parsed = parse_key_id(rest)?;
            line = next_line(bytes, &mut offset)?;
            Some(parsed)
        } else {
            None
        };
        let Some(algorithm) = line.strip_prefix("algorithm ") else {
            return Err(SigningError::InvalidFormat(format!(
                "expected algorithm line, found {line:?}"
            )));
        };
        if algorithm != BUNDLE_SIGNATURE_ALGORITHM {
            return Err(SigningError::UnsupportedAlgorithm(algorithm.to_string()));
        }
        let mac_line = next_line(bytes, &mut offset)?;
        let Some(mac_hex) = mac_line.strip_prefix("mac ") else {
            return Err(SigningError::InvalidFormat(format!(
                "expected mac line, found {mac_line:?}"
            )));
        };
        let mac = parse_mac_hex(mac_hex)?;
        let length_line = next_line(bytes, &mut offset)?;
        let Some(length_text) = length_line.strip_prefix("payload_len ") else {
            return Err(SigningError::InvalidFormat(format!(
                "expected payload_len line, found {length_line:?}"
            )));
        };
        let payload_len = parse_canonical_u64(length_text).ok_or_else(|| {
            SigningError::InvalidFormat(format!("invalid payload_len {length_text:?}"))
        })?;
        if payload_len > MAX_SIGNED_PAYLOAD_BYTES as u64 {
            return Err(SigningError::TooLarge {
                limit: MAX_SIGNED_PAYLOAD_BYTES,
            });
        }
        let Ok(payload_len) = usize::try_from(payload_len) else {
            return Err(SigningError::TooLarge {
                limit: MAX_SIGNED_PAYLOAD_BYTES,
            });
        };
        let remaining = bytes.get(offset..).unwrap_or(&[]);
        if remaining.len() < payload_len {
            return Err(SigningError::InvalidFormat(format!(
                "truncated signed bundle payload: payload_len declares {payload_len} bytes, found {}",
                remaining.len()
            )));
        }
        if remaining.len() > payload_len {
            return Err(SigningError::InvalidFormat(format!(
                "trailing bytes after signed bundle payload: {} unexpected bytes",
                remaining.len() - payload_len
            )));
        }
        Ok(Self {
            key_id,
            mac,
            payload: remaining.to_vec(),
        })
    }

    /// Recomputes the HMAC-SHA256 tag over the canonical fields and compares
    /// it with [`SignedBundle::mac`] in constant time.
    ///
    /// Returns [`SigningError::InvalidKey`] for a key outside
    /// [`MIN_SIGNING_KEY_BYTES`]..=[`MAX_SIGNING_KEY_BYTES`] and
    /// [`SigningError::MacMismatch`] when the tag differs.
    pub fn verify_mac(&self, key: &[u8]) -> Result<(), SigningError> {
        validate_signing_key(key)?;
        let mut mac = HmacSha256::new_from_slice(key).map_err(|_| invalid_key(key))?;
        mac.update(&mac_input(self.key_id.as_deref(), &self.payload));
        mac.verify_slice(&self.mac)
            .map_err(|_| SigningError::MacMismatch)
    }
}

/// Validates an HMAC key against the documented length limits.
///
/// Keys must be at least [`MIN_SIGNING_KEY_BYTES`] (16) and at most
/// [`MAX_SIGNING_KEY_BYTES`] (4096) bytes long.
pub fn validate_signing_key(key: &[u8]) -> Result<(), SigningError> {
    if key.len() < MIN_SIGNING_KEY_BYTES || key.len() > MAX_SIGNING_KEY_BYTES {
        return Err(invalid_key(key));
    }
    Ok(())
}

/// Signs arbitrary payload bytes with `key` without a key id.
///
/// Equivalent to `sign_bundle_bytes_with_key_id(key, None, payload)`.
pub fn sign_bundle_bytes(key: &[u8], payload: &[u8]) -> Result<SignedBundle, SigningError> {
    sign_bundle_bytes_with_key_id(key, None, payload)
}

/// Signs arbitrary payload bytes with `key` and an optional key id.
///
/// The key must be 16..=4096 bytes; `key_id`, when present, must be a token
/// of 1..=64 bytes using `[a-z0-9_.-]`; the payload must not exceed
/// [`MAX_SIGNED_PAYLOAD_BYTES`]. The result is deterministic: the same key,
/// key id and payload always produce the same [`SignedBundle`] and the same
/// [`SignedBundle::to_bytes`] output.
pub fn sign_bundle_bytes_with_key_id(
    key: &[u8],
    key_id: Option<&str>,
    payload: &[u8],
) -> Result<SignedBundle, SigningError> {
    validate_signing_key(key)?;
    if let Some(id) = key_id {
        if !is_valid_key_id(id) {
            return Err(SigningError::InvalidKeyId {
                key_id: id.to_string(),
            });
        }
    }
    if payload.len() > MAX_SIGNED_PAYLOAD_BYTES {
        return Err(SigningError::TooLarge {
            limit: MAX_SIGNED_PAYLOAD_BYTES,
        });
    }
    let mut mac = HmacSha256::new_from_slice(key).map_err(|_| invalid_key(key))?;
    mac.update(&mac_input(key_id, payload));
    let tag = mac.finalize().into_bytes();
    let mut mac_bytes = [0u8; MAC_BYTES];
    if tag.len() == MAC_BYTES {
        mac_bytes.copy_from_slice(&tag);
    }
    Ok(SignedBundle {
        key_id: key_id.map(str::to_string),
        mac: mac_bytes,
        payload: payload.to_vec(),
    })
}

/// Parses, authenticates and verifies a signed container in one step.
///
/// Accepts the encoded bytes produced by [`SignedBundle::to_bytes`] (the
/// header is text but the payload is raw bytes, so the input is `&[u8]`).
/// The key must be 16..=4096 bytes. When `expected_key_id` is `Some(id)` it
/// must be a valid key id token and must equal the key id recorded in the
/// container (a container without a key id never matches).
///
/// Returns the authenticated payload bytes unchanged; decoding them (for
/// example with `CookBundle::from_compressed_bytes`) is left to the caller.
///
/// # Errors
///
/// - [`SigningError::InvalidKey`] / [`SigningError::InvalidKeyId`] for
///   invalid arguments.
/// - [`SigningError::TooLarge`] / [`SigningError::InvalidFormat`] /
///   [`SigningError::UnsupportedAlgorithm`] for malformed containers (bad
///   magic, wrong algorithm, invalid key id token, non-canonical length,
///   truncation, trailing bytes).
/// - [`SigningError::MacMismatch`] when the recomputed tag differs (wrong
///   key, tampered header field or tampered payload).
/// - [`SigningError::KeyIdMismatch`] when the MAC is valid but the recorded
///   key id differs from `expected_key_id`.
pub fn verify_signed_bundle(
    signed_bytes: &[u8],
    key: &[u8],
    expected_key_id: Option<&str>,
) -> Result<Vec<u8>, SigningError> {
    validate_signing_key(key)?;
    if let Some(expected) = expected_key_id {
        if !is_valid_key_id(expected) {
            return Err(SigningError::InvalidKeyId {
                key_id: expected.to_string(),
            });
        }
    }
    let signed = SignedBundle::from_bytes(signed_bytes)?;
    signed.verify_mac(key)?;
    if let Some(expected) = expected_key_id {
        if signed.key_id() != Some(expected) {
            return Err(SigningError::KeyIdMismatch {
                expected: expected.to_string(),
                actual: signed.key_id,
            });
        }
    }
    Ok(signed.into_payload())
}

/// Convenience: compresses `bundle` with
/// [`CookBundle::to_compressed_bytes`] and signs the compressed bytes.
///
/// The optional `key_id` follows the same token rules as
/// [`sign_bundle_bytes_with_key_id`]. Verify with
/// [`verify_signed_bundle`] (payload is the compressed container) and
/// `CookBundle::from_compressed_bytes`, or use
/// [`verify_signed_cook_bundle`] which does both.
pub fn sign_bundle(
    bundle: &CookBundle,
    key: &[u8],
    key_id: Option<&str>,
) -> Result<SignedBundle, SigningError> {
    let compressed = bundle.to_compressed_bytes()?;
    sign_bundle_bytes_with_key_id(key, key_id, &compressed)
}

/// Convenience: verifies a signed compressed bundle and parses it.
///
/// Runs [`verify_signed_bundle`] (authenticating header and payload, checking
/// the optional expected key id) and then
/// `CookBundle::from_compressed_bytes` on the authenticated payload, which
/// enforces the compressed container limits and the strict canonical bundle
/// text rules. Any bundle decoding failure is reported as
/// [`SigningError::Cook`].
pub fn verify_signed_cook_bundle(
    signed_bytes: &[u8],
    key: &[u8],
    expected_key_id: Option<&str>,
) -> Result<CookBundle, SigningError> {
    let payload = verify_signed_bundle(signed_bytes, key, expected_key_id)?;
    CookBundle::from_compressed_bytes(&payload).map_err(SigningError::Cook)
}

fn invalid_key(key: &[u8]) -> SigningError {
    SigningError::InvalidKey {
        length: key.len(),
        min: MIN_SIGNING_KEY_BYTES,
        max: MAX_SIGNING_KEY_BYTES,
    }
}

fn is_valid_key_id(key_id: &str) -> bool {
    !key_id.is_empty()
        && key_id.len() <= MAX_KEY_ID_BYTES
        && key_id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        })
}

fn parse_key_id(text: &str) -> Result<String, SigningError> {
    if !is_valid_key_id(text) {
        return Err(SigningError::InvalidKeyId {
            key_id: text.to_string(),
        });
    }
    Ok(text.to_string())
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn parse_mac_hex(text: &str) -> Result<[u8; MAC_BYTES], SigningError> {
    let bytes = text.as_bytes();
    if bytes.len() != MAC_BYTES * 2 {
        return Err(SigningError::InvalidFormat(format!(
            "mac must be {} lowercase hex digits",
            MAC_BYTES * 2
        )));
    }
    let mut mac = [0u8; MAC_BYTES];
    for (index, slot) in mac.iter_mut().enumerate() {
        let hi = bytes
            .get(index * 2)
            .copied()
            .and_then(decode_hex_nibble)
            .ok_or_else(|| {
                SigningError::InvalidFormat(
                    "mac must be 64 lowercase hex digits (0-9, a-f)".to_string(),
                )
            })?;
        let lo = bytes
            .get(index * 2 + 1)
            .copied()
            .and_then(decode_hex_nibble)
            .ok_or_else(|| {
                SigningError::InvalidFormat(
                    "mac must be 64 lowercase hex digits (0-9, a-f)".to_string(),
                )
            })?;
        *slot = (hi << 4) | lo;
    }
    Ok(mac)
}

fn parse_canonical_u64(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if bytes.len() > 1 && bytes.first() == Some(&b'0') {
        return None;
    }
    text.parse::<u64>().ok()
}

fn next_line<'a>(bytes: &'a [u8], offset: &mut usize) -> Result<&'a str, SigningError> {
    let rest = bytes.get(*offset..).unwrap_or(&[]);
    let Some(end) = rest.iter().position(|&byte| byte == b'\n') else {
        return Err(SigningError::InvalidFormat(
            "truncated signed bundle header: missing newline".to_string(),
        ));
    };
    let line = rest.get(..end).unwrap_or(&[]);
    *offset += end + 1;
    let text = std::str::from_utf8(line).map_err(|_| {
        SigningError::InvalidFormat("signed bundle header is not valid UTF-8".to_string())
    })?;
    if text.contains('\r') {
        return Err(SigningError::InvalidFormat(
            "carriage return is not allowed in the signed bundle header".to_string(),
        ));
    }
    Ok(text)
}

/// Builds the authenticated message for `key_id` and `payload`.
fn mac_input(key_id: Option<&str>, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(header_len(key_id) + payload.len());
    out.extend_from_slice(SIGNED_BUNDLE_MAGIC.as_bytes());
    out.push(b'\n');
    if let Some(key_id) = key_id {
        out.extend_from_slice(b"key_id ");
        out.extend_from_slice(key_id.as_bytes());
        out.push(b'\n');
    }
    out.extend_from_slice(b"algorithm ");
    out.extend_from_slice(BUNDLE_SIGNATURE_ALGORITHM.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(format!("payload_len {}\n", payload.len()).as_bytes());
    out.extend_from_slice(payload);
    out
}

/// Upper bound on the canonical header size (including the MAC line) for a
/// key id of at most [`MAX_KEY_ID_BYTES`] bytes, excluding the payload.
fn header_len(key_id: Option<&str>) -> usize {
    let key_id_line = match key_id {
        Some(id) => 7 + id.len() + 1,
        None => 0,
    };
    // magic line + key id line + algorithm line + mac line + payload_len line.
    (SIGNED_BUNDLE_MAGIC.len() + 1) + key_id_line + 23 + 69 + 33
}
