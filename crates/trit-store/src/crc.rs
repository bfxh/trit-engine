//! CRC32 (IEEE), used by the segmented journal.
//!
//! Slicing-by-8: the byte-at-a-time table used to cost one dependent load per
//! byte, and on the Linux box that was ~435 ns of the ~925 ns/record spent in
//! `replay_from_disk` (see `docs/MULTI-ZONE-BENCH.md` §4.2). Eight tables break
//! the chain once per 8 bytes instead of once per byte, and §4.3 has the numbers:
//! 925 → ~460 ns/record, after which CRC is no longer what costs.
//!
//! The polynomial, reflection, init and final xor are unchanged, so every CRC
//! written by the old code stays valid and every CRC written by this code is
//! bit-identical. `update_bytewise` keeps the old loop around as the oracle for
//! the equivalence test.

/// Eight tables for slicing-by-8, table 0 being the classic 256-entry one.
const fn make_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0_u32; 256]; 8];
    let mut index = 0_usize;
    while index < 256 {
        let mut crc = index as u32;
        let mut bit = 0_u8;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        tables[0][index] = crc;
        index += 1;
    }
    let mut level = 1_usize;
    while level < 8 {
        let mut index = 0_usize;
        while index < 256 {
            let previous = tables[level - 1][index];
            tables[level][index] = (previous >> 8) ^ tables[0][(previous & 0xFF) as usize];
            index += 1;
        }
        level += 1;
    }
    tables
}

static TABLES: [[u32; 256]; 8] = make_tables();

fn update(mut crc: u32, bytes: &[u8]) -> u32 {
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let low = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ crc;
        let high = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        crc = TABLES[7][(low & 0xFF) as usize]
            ^ TABLES[6][((low >> 8) & 0xFF) as usize]
            ^ TABLES[5][((low >> 16) & 0xFF) as usize]
            ^ TABLES[4][((low >> 24) & 0xFF) as usize]
            ^ TABLES[3][(high & 0xFF) as usize]
            ^ TABLES[2][((high >> 8) & 0xFF) as usize]
            ^ TABLES[1][((high >> 16) & 0xFF) as usize]
            ^ TABLES[0][((high >> 24) & 0xFF) as usize];
    }
    for &byte in remainder {
        let index = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ TABLES[0][index];
    }
    crc
}

/// The pre-M1.24 byte-at-a-time loop. Kept as the oracle: if this and [`update`]
/// ever disagree, the slicing-by-8 tables are wrong, not the data.
#[cfg(test)]
fn update_bytewise(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        let index = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ TABLES[0][index];
    }
    crc
}

pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    crc32_parts(&[bytes])
}

/// With `crc-hw` (default) this is the pclmulqdq implementation; with `crc-soft`
/// or without the feature it is slicing-by-8.
/// Both are CRC32/IEEE with the same init and final xor, so the value is
/// identical either way and nothing on disk changes when the feature flips.
#[cfg(any(not(feature = "crc-hw"), feature = "crc-soft"))]
pub(crate) fn crc32_parts(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFF;
    for part in parts {
        crc = update(crc, part);
    }
    crc ^ 0xFFFF_FFFF
}

#[cfg(all(feature = "crc-hw", not(feature = "crc-soft")))]
pub(crate) fn crc32_parts(parts: &[&[u8]]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize()
}

pub(crate) fn record_crc(lsn: u64, len: u32, payload: &[u8]) -> u32 {
    let mut crc = update(0xFFFF_FFFF, &lsn.to_le_bytes());
    crc = update(crc, &len.to_le_bytes());
    crc = update(crc, payload);
    crc ^ 0xFFFF_FFFF
}

/// Incremental CRC32 for one-pass readers: feed bytes as they are read, close
/// once with [`Crc32::finish`]. Same polynomial/init/final-xor as [`crc32_parts`],
/// so a hasher fed the whole file in chunks equals a CRC of the file prefix.
#[cfg(any(not(feature = "crc-hw"), feature = "crc-soft"))]
#[derive(Clone, Copy)]
pub(crate) struct Crc32(u32);

#[cfg(any(not(feature = "crc-hw"), feature = "crc-soft"))]
impl Crc32 {
    pub(crate) fn new() -> Self {
        Self(0xFFFF_FFFF)
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        self.0 = update(self.0, bytes);
    }

    pub(crate) fn finish(self) -> u32 {
        self.0 ^ 0xFFFF_FFFF
    }
}

#[cfg(all(feature = "crc-hw", not(feature = "crc-soft")))]
pub(crate) struct Crc32(crc32fast::Hasher);

#[cfg(all(feature = "crc-hw", not(feature = "crc-soft")))]
impl Crc32 {
    pub(crate) fn new() -> Self {
        Self(crc32fast::Hasher::new())
    }

    pub(crate) fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    pub(crate) fn finish(self) -> u32 {
        self.0.finalize()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_crc32_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"a"), 0xE8B7_BE43);
    }

    /// Slicing-by-8 must be bit-identical to the byte-at-a-time loop for every
    /// length, including the 0..7 remainder and unaligned starts.
    #[test]
    fn matches_the_bytewise_oracle_for_every_length() {
        let mut state = 0x1234_5678_u64;
        let data: Vec<u8> = (0..300)
            .map(|_| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                (state >> 33) as u8
            })
            .collect();
        for len in 0..=data.len() {
            for start in [0_usize, 1, 3, 7] {
                if start + len > data.len() {
                    continue;
                }
                let slice = &data[start..start + len];
                let mut fast = 0xFFFF_FFFF;
                fast = update(fast, slice);
                let mut slow = 0xFFFF_FFFF;
                slow = update_bytewise(slow, slice);
                assert_eq!(fast, slow, "len {len}, start {start}");
                assert_eq!(crc32(slice), fast ^ 0xFFFF_FFFF);
            }
        }
    }

    #[test]
    fn parts_equal_the_joined_buffer() {
        let joined = b"the quick brown fox jumps over the lazy dog";
        let split = crc32_parts(&[&joined[..5], &[], &joined[5..30], &joined[30..]]);
        assert_eq!(split, crc32(joined));
        assert_eq!(split, update_bytewise(0xFFFF_FFFF, joined) ^ 0xFFFF_FFFF);
    }

    #[test]
    fn record_crc_covers_header_and_payload() {
        let payload = [7_u8; 128];
        let a = record_crc(42, 128, &payload);
        assert_eq!(a, record_crc(42, 128, &payload));

        let mut joined = Vec::new();
        joined.extend_from_slice(&42_u64.to_le_bytes());
        joined.extend_from_slice(&128_u32.to_le_bytes());
        joined.extend_from_slice(&payload);
        assert_eq!(
            a,
            update_bytewise(0xFFFF_FFFF, &joined) ^ 0xFFFF_FFFF,
            "record crc must be the plain lsn|len|payload concatenation"
        );

        assert_ne!(a, record_crc(43, 128, &payload), "lsn must be covered");
        assert_ne!(a, record_crc(42, 127, &payload), "len must be covered");
        let mut other = payload;
        other[127] = 8;
        assert_ne!(a, record_crc(42, 128, &other), "payload must be covered");
    }

    /// MiB-scale buffers are what snapshots hash; pclmulqdq folds 16-byte blocks
    /// and only a long buffer exercises the tail handling past the first block.
    #[test]
    fn matches_the_bytewise_oracle_on_a_megabyte() {
        let mut state = 0x0BAD_F00D_u64;
        let data: Vec<u8> = (0..1024 * 1024)
            .map(|_| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                (state >> 33) as u8
            })
            .collect();
        let parts: [&[u8]; 3] = [&data[..4096], &data[4096..700_000], &data[700_000..]];
        let chunked = crc32_parts(&parts);
        let mut oracle = 0xFFFF_FFFF;
        for part in parts {
            oracle = update_bytewise(oracle, part);
        }
        assert_eq!(chunked, oracle ^ 0xFFFF_FFFF);
    }
}
