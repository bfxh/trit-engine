//! Stable 128-bit world digests over canonical scene text.
//!
//! [`digest_world`] hashes the exact bytes of [`World::to_scene_text`] with FNV-1a
//! (128-bit). The digest is a **non-cryptographic change detector**: it is fast,
//! deterministic across platforms and good for comparing two world states or
//! spotting the frame where a replay diverged. It is **not** a cryptographic hash,
//! MAC or signature and must not be used to authenticate data or resist a
//! deliberate collision.
//!
//! The 64-bit FNV-1a variant in this module is used only as the whole-file
//! checksum of the binary replay format, with the same non-cryptographic caveat.

use std::fmt;
use std::str::FromStr;

use trit_world::World;

use crate::error::ParseDigestError;

const FNV128_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
const FNV64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a, 128-bit, over raw bytes.
pub(crate) fn fnv1a_128(bytes: &[u8]) -> u128 {
    let mut hash = FNV128_OFFSET;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(FNV128_PRIME);
    }
    hash
}

/// FNV-1a, 64-bit, over raw bytes. Used for the replay file checksum; not cryptographic.
pub(crate) fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV64_OFFSET;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV64_PRIME);
    }
    hash
}

/// 128-bit digest of a world's canonical scene text.
///
/// Printed as 32 lowercase hexadecimal digits (most significant half first). The
/// value is an FNV-1a 128 checksum over the scene text: deterministic, platform
/// independent and **not cryptographic**. Two equal scene texts always produce the
/// same digest; a different scene text produces a different digest except for the
/// usual (non-cryptographic) collision caveat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorldDigest {
    hi: u64,
    lo: u64,
}

impl WorldDigest {
    /// Build a digest from its 16 big-endian bytes.
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        let mut hi = [0u8; 8];
        hi.copy_from_slice(&bytes[..8]);
        let mut lo = [0u8; 8];
        lo.copy_from_slice(&bytes[8..]);
        Self {
            hi: u64::from_be_bytes(hi),
            lo: u64::from_be_bytes(lo),
        }
    }

    /// The digest as 16 big-endian bytes.
    pub fn as_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&self.hi.to_be_bytes());
        out[8..].copy_from_slice(&self.lo.to_be_bytes());
        out
    }

    /// The digest as 32 lowercase hexadecimal digits.
    pub fn to_hex(self) -> String {
        format!("{:016x}{:016x}", self.hi, self.lo)
    }

    /// Parse 32 hexadecimal digits (either case) into a digest.
    ///
    /// This is the same parser as `FromStr`; it accepts exactly 32 ASCII
    /// hexadecimal digits and nothing else.
    pub fn from_hex(text: &str) -> Result<Self, ParseDigestError> {
        text.parse()
    }
}

impl fmt::Display for WorldDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}{:016x}", self.hi, self.lo)
    }
}

impl FromStr for WorldDigest {
    type Err = ParseDigestError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() != 32 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ParseDigestError);
        }
        let hi = u64::from_str_radix(&text[..16], 16).map_err(|_| ParseDigestError)?;
        let lo = u64::from_str_radix(&text[16..], 16).map_err(|_| ParseDigestError)?;
        Ok(Self { hi, lo })
    }
}

/// Digest canonical scene text bytes.
pub(crate) fn digest_text(text: &str) -> WorldDigest {
    let value = fnv1a_128(text.as_bytes());
    WorldDigest {
        hi: (value >> 64) as u64,
        lo: value as u64,
    }
}

/// Digest a world's canonical scene text ([`World::to_scene_text`]).
///
/// The digest is a 128-bit FNV-1a hash (see [`WorldDigest`]): deterministic and
/// suitable for change detection and replay divergence checks, **not
/// cryptographic**.
pub fn digest_world(world: &World) -> WorldDigest {
    digest_text(&world.to_scene_text())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_128_matches_known_vectors() {
        // Standard FNV-1a 128-bit vectors, computed independently from the algorithm.
        let cases: &[(&[u8], &str)] = &[
            (b"", "6c62272e07bb014262b821756295c58d"),
            (b"a", "d228cb696f1a8caf78912b704e4a8964"),
            (b"b", "d228cb69721a8caf78912b704e4a8d15"),
            (b"abc", "a68d622cec8b5822836dbc7977af7f3b"),
            (b"foobar", "343e1662793c64bf6f0d3597ba446f18"),
            (b"hello", "e3e1efd54283d94f7081314b599d31b3"),
            (b"TRITREPLAY", "9557ee8bcded37b5eaa0e42723cddb51"),
        ];
        for (input, expected) in cases {
            assert_eq!(format!("{:032x}", fnv1a_128(input)), *expected);
        }
    }

    #[test]
    fn fnv1a_64_matches_known_vectors() {
        let cases: &[(&[u8], &str)] = &[
            (b"", "cbf29ce484222325"),
            (b"a", "af63dc4c8601ec8c"),
            (b"foobar", "85944171f73967e8"),
            (b"TRITREPLAY", "85275d4cdc67ac09"),
        ];
        for (input, expected) in cases {
            assert_eq!(format!("{:016x}", fnv1a_64(input)), *expected);
        }
    }

    #[test]
    fn digest_hex_bytes_and_parse_roundtrip() {
        let digest = WorldDigest::from_bytes([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ]);
        assert_eq!(digest.to_hex(), "0123456789abcdeffedcba9876543210");
        assert_eq!(digest.to_string(), digest.to_hex());
        assert_eq!(digest.as_bytes()[0], 0x01);
        assert_eq!(digest.as_bytes()[15], 0x10);
        assert_eq!(WorldDigest::from_bytes(digest.as_bytes()), digest);
        assert_eq!(digest.to_hex().parse::<WorldDigest>().unwrap(), digest);
        assert_eq!(
            "0123456789ABCDEFFEDCBA9876543210"
                .parse::<WorldDigest>()
                .unwrap(),
            digest
        );
        assert_eq!(
            WorldDigest::from_hex("0123456789abcdeffedcba9876543210").unwrap(),
            digest
        );
    }

    #[test]
    fn digest_parse_rejects_wrong_length_and_non_hex() {
        for bad in [
            "",
            "0123",
            "0123456789abcdeffedcba987654321",   // 31 digits
            "0123456789abcdeffedcba98765432100", // 33 digits
            "0123456789abcdeffedcba987654321g",
            " 123456789abcdeffedcba9876543210",
            "0123456789abcdeffedcba987654321+",
            "0123456789abcdeffedcba987654321é",
        ] {
            assert!(bad.parse::<WorldDigest>().is_err(), "{bad:?}");
        }
    }
}
