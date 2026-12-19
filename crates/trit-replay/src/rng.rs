//! Reproducible gameplay randomness: SplitMix64.
//!
//! [`DeterministicRng`] is a small, dependency-free SplitMix64 generator. The
//! same seed (or saved state) produces the same sequence on every platform
//! because the algorithm is pure wrapping `u64` arithmetic.
//!
//! **Not cryptographic.** SplitMix64 is a statistical mixer for gameplay,
//! procedural generation and tests. Its state is a single `u64` that anyone can
//! read from the output, so it must never be used for keys, tokens, passwords,
//! nonces or anything that needs unpredictability.
//!
//! The generator is deliberately *not* wired into [`crate::Replay`]: replay frames
//! record commands and world digests, and a game that wants reproducible random
//! events derives them from a [`DeterministicRng`] seeded outside the replay (or
//! turns the drawn values into recorded commands/signals).

use crate::error::RngError;

/// SplitMix64 state increment (the fractional part of the golden ratio in 64 bits).
const GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;
/// First SplitMix64 mixing constant.
const MIX1: u64 = 0xbf58_476d_1ce4_e5b9;
/// Second SplitMix64 mixing constant.
const MIX2: u64 = 0x94d0_49bb_1331_11eb;

/// A reproducible SplitMix64 pseudo-random number generator.
///
/// **Not cryptographic**: see the module documentation. The generator is
/// deterministic and `Clone`able; cloning copies the stream position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    /// Start a stream from `seed`.
    ///
    /// Equivalent to [`DeterministicRng::from_state`] with the same value: the
    /// seed is the initial internal state, and the first [`next_u64`](Self::next_u64)
    /// adds the SplitMix64 increment before mixing.
    pub fn from_seed(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Resume a stream from a previously saved [`state`](Self::state).
    ///
    /// `DeterministicRng::from_state(rng.state())` produces the same future
    /// values as `rng`.
    pub fn from_state(state: u64) -> Self {
        Self { state }
    }

    /// The current internal state, for saving and resuming a stream.
    ///
    /// The returned value is the state *after* the last increment; the next
    /// [`next_u64`](Self::next_u64) adds the increment before mixing.
    pub fn state(&self) -> u64 {
        self.state
    }

    /// Draw the next 64-bit value.
    ///
    /// This is one SplitMix64 step: add the golden-ratio increment, then apply
    /// the two multiply/xor-shift mixes. Every 64-bit output is possible.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(GAMMA);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(MIX1);
        z = (z ^ (z >> 27)).wrapping_mul(MIX2);
        z ^ (z >> 31)
    }

    /// Draw an unbiased value in `0..upper`.
    ///
    /// Returns [`RngError::ZeroUpper`] (without touching the state) when
    /// `upper == 0`. `upper == 1` returns `Ok(0)` without consuming a draw.
    ///
    /// For `upper > 1` the draw uses rejection sampling instead of a plain
    /// modulo: values below `2^64 mod upper` are rejected, so the remaining
    /// range is an exact multiple of `upper` and every value has the same
    /// probability. The rejection probability is below one half, so the loop
    /// terminates quickly in expectation and deterministically for a given state.
    pub fn next_below(&mut self, upper: u64) -> Result<u64, RngError> {
        if upper == 0 {
            return Err(RngError::ZeroUpper);
        }
        if upper == 1 {
            return Ok(0);
        }
        // `2^64 mod upper`, computed without 128-bit arithmetic:
        // `(2^64 - upper) mod upper == 2^64 mod upper`.
        let threshold = 0u64.wrapping_sub(upper) % upper;
        loop {
            let value = self.next_u64();
            if value >= threshold {
                return Ok(value % upper);
            }
        }
    }

    /// Draw a fair coin flip: `true` or `false` with equal probability.
    ///
    /// Consumes exactly one [`next_u64`](Self::next_u64) value and uses its low bit.
    pub fn next_bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }
}
