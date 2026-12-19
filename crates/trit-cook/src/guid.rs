//! Stable asset identifiers and importer identifiers.

use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;

use crate::error::CookError;

/// Maximum byte length of an importer identifier.
pub const MAX_IMPORTER_ID_BYTES: usize = 64;

/// Largest label accepted anywhere in the crate (artifact or source label).
pub(crate) const MAX_TOKEN_BYTES: usize = 64;

/// Decodes one ASCII hex digit.
pub(crate) fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Returns whether `value` is a valid token: 1..=64 bytes using only
/// `[a-z0-9_.-]`.
pub(crate) fn is_valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_TOKEN_BYTES
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

/// A stable 128-bit asset identifier.
///
/// The textual form is the standard lowercase hyphenated UUID layout
/// (`8-4-4-4-12`). Parsing accepts either that layout or 32 hex digits without
/// hyphens, in upper or lower case. Braces, whitespace, misplaced hyphens and
/// any other form are rejected.
///
/// Every 16-byte value is a legal identifier, including the all-zero "nil"
/// GUID. The database does not reserve or reject nil; callers that want to
/// treat it as "unassigned" must do so themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetGuid([u8; 16]);

impl AssetGuid {
    /// Creates a GUID from raw bytes.
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Returns the raw bytes.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Returns the all-zero GUID.
    ///
    /// This is a normal value as far as every API in this crate is concerned;
    /// it is provided as a convenience, not as a sentinel.
    pub const fn nil() -> Self {
        Self([0; 16])
    }

    /// Returns whether all bytes are zero.
    pub fn is_nil(&self) -> bool {
        self.0 == [0; 16]
    }

    /// Formats the GUID as 32 lowercase hex digits without hyphens.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(32);
        for byte in self.0 {
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 0x0f)] as char);
        }
        out
    }

    /// Parses 32 hex digits without hyphens (upper or lower case).
    pub fn from_hex(hex: &str) -> Result<Self, CookError> {
        let invalid = || CookError::InvalidGuid {
            input: hex.to_string(),
        };
        let bytes = hex.as_bytes();
        if bytes.len() != 32 {
            return Err(invalid());
        }
        let mut out = [0u8; 16];
        for (index, slot) in out.iter_mut().enumerate() {
            let hi = bytes
                .get(index * 2)
                .copied()
                .and_then(hex_nibble)
                .ok_or_else(invalid)?;
            let lo = bytes
                .get(index * 2 + 1)
                .copied()
                .and_then(hex_nibble)
                .ok_or_else(invalid)?;
            *slot = (hi << 4) | lo;
        }
        Ok(Self(out))
    }
}

impl fmt::Display for AssetGuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if matches!(index, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl FromStr for AssetGuid {
    type Err = CookError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let bytes = input.as_bytes();
        let invalid = || CookError::InvalidGuid {
            input: input.to_string(),
        };
        let mut digits = [0u8; 32];
        match bytes.len() {
            32 => {
                digits.copy_from_slice(bytes);
            }
            36 => {
                const HYPHENS: [usize; 4] = [8, 13, 18, 23];
                const GROUPS: [(usize, usize); 5] = [(0, 8), (9, 4), (14, 4), (19, 4), (24, 12)];
                for &pos in &HYPHENS {
                    if bytes.get(pos) != Some(&b'-') {
                        return Err(invalid());
                    }
                }
                let mut offset = 0;
                for &(start, len) in &GROUPS {
                    let group = bytes.get(start..start + len).ok_or_else(invalid)?;
                    let dst = digits.get_mut(offset..offset + len).ok_or_else(invalid)?;
                    dst.copy_from_slice(group);
                    offset += len;
                }
            }
            _ => return Err(invalid()),
        }
        let mut out = [0u8; 16];
        for (index, slot) in out.iter_mut().enumerate() {
            let hi = digits
                .get(index * 2)
                .copied()
                .and_then(hex_nibble)
                .ok_or_else(invalid)?;
            let lo = digits
                .get(index * 2 + 1)
                .copied()
                .and_then(hex_nibble)
                .ok_or_else(invalid)?;
            *slot = (hi << 4) | lo;
        }
        Ok(Self(out))
    }
}

impl TryFrom<&str> for AssetGuid {
    type Error = CookError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

/// A validated importer identifier.
///
/// Identifiers are 1..=64 bytes of `[a-z0-9_.-]`. They are case-sensitive and
/// used as the registry key and as part of cache keys.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ImporterId(String);

impl ImporterId {
    /// Validates and creates an importer identifier.
    pub fn new(id: &str) -> Result<Self, CookError> {
        if !is_valid_token(id) {
            return Err(CookError::InvalidImporterId { id: id.to_string() });
        }
        Ok(Self(id.to_string()))
    }

    /// Returns the identifier as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ImporterId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ImporterId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for ImporterId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl FromStr for ImporterId {
    type Err = CookError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::new(input)
    }
}

impl TryFrom<&str> for ImporterId {
    type Error = CookError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}
