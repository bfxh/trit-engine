//! Content-addressed artifact hashes.

use std::fmt;
use std::str::FromStr;

use crate::error::CookError;
use crate::guid::hex_nibble;

const FNV1A_128_OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV1A_128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

/// A 128-bit FNV-1a content hash.
///
/// This hash is used for content addressing, cache keys and change detection.
/// It is **not cryptographic**: it detects accidental corruption and
/// unintended changes only and does not resist deliberate collisions or
/// tampering. The 128-bit value is stored and displayed in big-endian byte
/// order (the conventional hex representation of the FNV-1a 128-bit state).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentHash([u8; 16]);

impl ContentHash {
    /// Computes the 128-bit FNV-1a hash of `bytes`.
    pub fn of(bytes: &[u8]) -> Self {
        let mut state = FNV1A_128_OFFSET_BASIS;
        for &byte in bytes {
            state ^= u128::from(byte);
            state = state.wrapping_mul(FNV1A_128_PRIME);
        }
        Self(state.to_be_bytes())
    }

    /// Creates a hash from raw big-endian hash bytes.
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Returns the raw big-endian hash bytes.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Formats the hash as 32 lowercase hex digits.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(32);
        for byte in self.0 {
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 0x0f)] as char);
        }
        out
    }

    /// Parses exactly 32 ASCII hex digits (upper or lower case).
    pub fn from_hex(hex: &str) -> Result<Self, CookError> {
        let invalid = || CookError::InvalidHash {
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

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for byte in self.0 {
            let hi = HEX[usize::from(byte >> 4)] as char;
            let lo = HEX[usize::from(byte & 0x0f)] as char;
            f.write_str(&[hi, lo].iter().collect::<String>())?;
        }
        Ok(())
    }
}

impl FromStr for ContentHash {
    type Err = CookError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::from_hex(input)
    }
}

impl TryFrom<&str> for ContentHash {
    type Error = CookError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::from_hex(value)
    }
}
