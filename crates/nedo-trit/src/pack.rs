//! Minimal in-crate 5-trits-per-byte wire codec.
//!
//! Replaces the old external `trit-core` dependency for NTP v1 payloads with the
//! same wire contract: `False = 0`, `Unknown = 1`, `True = 2`, low trit first,
//! each byte is `Σ trit[i] · 3^i` and must be in `0..=242`; canonical payloads
//! have zero padding in the final byte.

/// A single balanced-ternary digit: `False = -1`, `Unknown = 0`, `True = +1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ternary {
    False,
    Unknown,
    True,
}

/// 5 trits per byte (`3^5 = 243`).
pub(crate) const TRITS_PER_BYTE: usize = 5;

const POW3: [u16; TRITS_PER_BYTE] = [1, 3, 9, 27, 81];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PackError {
    InvalidByte(u8),
    NonCanonicalPadding(u8),
    WrongByteCount { expected: usize, actual: usize },
}

fn digit(value: Ternary) -> u8 {
    match value {
        Ternary::False => 0,
        Ternary::Unknown => 1,
        Ternary::True => 2,
    }
}

/// Packs trits into bytes, zero-padding the final partial byte.
pub(crate) fn pack(values: &[Ternary]) -> Vec<u8> {
    values
        .chunks(TRITS_PER_BYTE)
        .map(|chunk| {
            let mut byte = 0u8;
            for (index, value) in chunk.iter().enumerate() {
                byte += digit(*value) * POW3[index] as u8;
            }
            byte
        })
        .collect()
}

/// Decodes exactly `len` trits from a canonical payload.
pub(crate) fn unpack_canonical(bytes: &[u8], len: usize) -> Result<Vec<Ternary>, PackError> {
    let expected = len.div_ceil(TRITS_PER_BYTE);
    if bytes.len() != expected {
        return Err(PackError::WrongByteCount {
            expected,
            actual: bytes.len(),
        });
    }
    let mut out = Vec::with_capacity(len);
    for &byte in bytes {
        if byte >= 243 {
            return Err(PackError::InvalidByte(byte));
        }
        let take = TRITS_PER_BYTE.min(len - out.len());
        let mut rest = u16::from(byte);
        let mut digits = [Ternary::False; TRITS_PER_BYTE];
        for slot in &mut digits {
            *slot = match rest % 3 {
                0 => Ternary::False,
                1 => Ternary::Unknown,
                _ => Ternary::True,
            };
            rest /= 3;
        }
        for (index, value) in digits.iter().enumerate() {
            if index < take {
                out.push(*value);
            } else if *value != Ternary::False {
                return Err(PackError::NonCanonicalPadding(byte));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_roundtrip_and_rejects_bad_input() {
        let values = [
            Ternary::True,
            Ternary::False,
            Ternary::Unknown,
            Ternary::True,
            Ternary::True,
            Ternary::Unknown,
            Ternary::False,
        ];
        let bytes = pack(&values);
        assert_eq!(bytes.len(), 2);
        assert_eq!(
            unpack_canonical(&bytes, values.len()).unwrap(),
            values.to_vec()
        );
        // 243 is not a legal 5-trit combination.
        assert_eq!(
            unpack_canonical(&[243], 1),
            Err(PackError::InvalidByte(243))
        );
        // Padding trit in the high slot must be False.
        assert_eq!(
            unpack_canonical(&[16], 1),
            Err(PackError::NonCanonicalPadding(16))
        );
    }
}
