//! SplitMix64 gameplay RNG: known vectors, bounds, reproducibility and state resume.

use trit_replay::{DeterministicRng, RngError};

const GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;

#[test]
fn known_vectors_for_fixed_seeds() {
    let cases: &[(u64, [u64; 6])] = &[
        (
            0,
            [
                0xE220_A839_7B1D_CDAF,
                0x6E78_9E6A_A1B9_65F4,
                0x06C4_5D18_8009_454F,
                0xF88B_B8A8_724C_81EC,
                0x1B39_896A_51A8_749B,
                0x53CB_9F0C_747E_A2EA,
            ],
        ),
        (
            1,
            [
                0x910A_2DEC_8902_5CC1,
                0xBEEB_8DA1_658E_EC67,
                0xF893_A2EE_FB32_555E,
                0x71C1_8690_EE42_C90B,
                0x71BB_54D8_D101_B5B9,
                0xC34D_0BFF_9015_0280,
            ],
        ),
        (
            42,
            [
                0xBDD7_3226_2FEB_6E95,
                0x28EF_E333_B266_F103,
                0x4752_6757_130F_9F52,
                0x581C_E1FF_0E4A_E394,
                0x09BC_585A_2448_23F2,
                0xDE44_31FA_3C80_DB06,
            ],
        ),
        (
            u64::MAX,
            [
                0xE4D9_7177_1B65_2C20,
                0xE99F_F867_DBF6_82C9,
                0x382F_F84C_B272_81E9,
                0x6D1D_B36C_CBA9_82D2,
                0xB4A0_472E_5780_69AE,
                0xD31D_ADBD_A438_BB33,
            ],
        ),
    ];
    for (seed, expected) in cases {
        let mut rng = DeterministicRng::from_seed(*seed);
        for (index, want) in expected.iter().enumerate() {
            assert_eq!(rng.next_u64(), *want, "seed {seed} draw {index}");
        }
    }
}

#[test]
fn state_advances_by_gamma_and_resumes_the_same_stream() {
    let mut rng = DeterministicRng::from_seed(0);
    assert_eq!(rng.state(), 0);
    let first = rng.next_u64();
    assert_eq!(first, 0xE220_A839_7B1D_CDAF);
    assert_eq!(rng.state(), 0u64.wrapping_add(GAMMA));

    for _ in 0..5 {
        rng.next_u64();
    }
    let saved = rng.state();
    let expected_next: Vec<u64> = (0..4).map(|_| rng.next_u64()).collect();

    let mut resumed = DeterministicRng::from_state(saved);
    assert_eq!(resumed.state(), saved);
    let replayed: Vec<u64> = (0..4).map(|_| resumed.next_u64()).collect();
    assert_eq!(replayed, expected_next);
    assert_eq!(resumed.state(), rng.state());

    // from_seed and from_state start from the same initial state.
    let from_seed = DeterministicRng::from_seed(12345);
    let from_state = DeterministicRng::from_state(12345);
    assert_eq!(from_seed, from_state);
    assert_eq!(from_seed.clone().next_u64(), from_state.clone().next_u64());

    // Cloning copies the stream position independently.
    let mut original = DeterministicRng::from_seed(9);
    let mut copy = original.clone();
    assert_eq!(original.next_u64(), copy.next_u64());
    original.next_u64();
    assert_ne!(original.state(), copy.state());
}

#[test]
fn same_seed_is_reproducible_and_different_seeds_diverge() {
    let draw = |seed: u64| -> Vec<u64> {
        let mut rng = DeterministicRng::from_seed(seed);
        (0..16).map(|_| rng.next_u64()).collect()
    };
    assert_eq!(draw(777), draw(777));
    assert_ne!(draw(777), draw(778));
    assert_ne!(draw(0), draw(1));
    assert_ne!(draw(u64::MAX), draw(0));

    // Consecutive seeds each produce distinct first values (no obvious clustering).
    let firsts: Vec<u64> = (0..64).map(|seed| draw(seed)[0]).collect();
    for (i, a) in firsts.iter().enumerate() {
        for b in &firsts[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

#[test]
fn next_below_rejects_zero_without_consuming_state() {
    let mut rng = DeterministicRng::from_seed(5);
    let before = rng.state();
    assert_eq!(rng.next_below(0), Err(RngError::ZeroUpper));
    assert_eq!(
        rng.state(),
        before,
        "a rejected draw must not consume randomness"
    );
    assert_eq!(
        RngError::ZeroUpper.to_string(),
        "upper bound must be greater than zero"
    );
    fn assert_error<E: std::error::Error>(_: &E) {}
    assert_error(&RngError::ZeroUpper);

    // upper = 1 always yields 0 and consumes nothing.
    for _ in 0..8 {
        assert_eq!(rng.next_below(1), Ok(0));
        assert_eq!(rng.state(), before);
    }
    // The next real draw continues the seed-5 stream.
    let mut reference = DeterministicRng::from_seed(5);
    assert_eq!(rng.next_u64(), reference.next_u64());
}

#[test]
fn next_below_stays_in_range_for_boundaries() {
    let count = 2_000;
    for upper in [
        2u64,
        3,
        7,
        10,
        1_000,
        65_536,
        1 << 32,
        1 << 63,
        (1 << 63) + 1,
        u64::MAX - 1,
        u64::MAX,
    ] {
        let mut rng = DeterministicRng::from_seed(upper);
        let quarter = (upper / 4).max(1);
        let mut saw_small = false;
        let mut saw_large = false;
        for _ in 0..count {
            let value = rng.next_below(upper).unwrap();
            assert!(value < upper, "value {value} must be < {upper}");
            saw_small |= value < quarter;
            saw_large |= value >= upper - quarter;
        }
        assert!(saw_small, "upper {upper} never produced a small value");
        assert!(saw_large, "upper {upper} never produced a large value");
    }

    // upper = u64::MAX never returns u64::MAX (it maps to 0..u64::MAX).
    let mut rng = DeterministicRng::from_seed(99);
    for _ in 0..10_000 {
        assert!(rng.next_below(u64::MAX).unwrap() < u64::MAX);
    }

    // Small upper bounds hit every value.
    for upper in [2u64, 3, 4, 5, 7, 16] {
        let mut rng = DeterministicRng::from_seed(1234 + upper);
        let mut seen = vec![false; upper as usize];
        for _ in 0..1_000 {
            let value = rng.next_below(upper).unwrap() as usize;
            seen[value] = true;
        }
        assert!(
            seen.into_iter().all(|hit| hit),
            "upper {upper} missed a value"
        );
    }
}

#[test]
fn next_below_is_unbiased_for_non_power_of_two_upper() {
    // Plain `next_u64() % 3` would over-represent low values on a 2^64 range;
    // rejection sampling must keep all three buckets close to equal.
    let mut rng = DeterministicRng::from_seed(2024);
    let mut counts = [0u64; 3];
    let draws = 30_000;
    for _ in 0..draws {
        let value = rng.next_below(3).unwrap() as usize;
        assert!(value < 3);
        counts[value] += 1;
    }
    let expected = draws / 3;
    for (value, count) in counts.iter().enumerate() {
        let diff = count.abs_diff(expected);
        assert!(
            diff < 1_000,
            "bucket {value} count {count} is too far from {expected} (counts {counts:?})"
        );
    }
    assert_eq!(counts.iter().sum::<u64>(), draws);
}

#[test]
fn next_bool_uses_the_low_bit_and_is_fair() {
    let mut rng = DeterministicRng::from_seed(0);
    let flips: Vec<bool> = (0..6).map(|_| rng.next_bool()).collect();
    assert_eq!(flips, vec![true, false, true, false, true, false]);

    // Each call consumes exactly one 64-bit draw.
    let mut a = DeterministicRng::from_seed(321);
    let mut b = DeterministicRng::from_seed(321);
    let expected = a.next_u64() & 1 == 1;
    assert_eq!(b.next_bool(), expected);
    assert_eq!(a.state(), b.state());

    let mut rng = DeterministicRng::from_seed(555);
    let mut trues = 0u32;
    let draws = 4_000;
    for _ in 0..draws {
        if rng.next_bool() {
            trues += 1;
        }
    }
    assert!(trues > 1_800 && trues < 2_200, "trues {trues} of {draws}");
    assert!(trues > 0 && trues < draws, "both outcomes must occur");
}
