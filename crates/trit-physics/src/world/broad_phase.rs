//! Sweep-and-prune broad phase: candidate body pairs whose AABBs overlap.

use crate::math::Vec3;

/// Whether two AABBs `(min, max)` overlap on all three axes. Touching faces
/// count as overlapping (only a strict gap rejects).
fn aabbs_overlap(a: (Vec3, Vec3), b: (Vec3, Vec3)) -> bool {
    !(a.1[0] < b.0[0]
        || b.1[0] < a.0[0]
        || a.1[1] < b.0[1]
        || b.1[1] < a.0[1]
        || a.1[2] < b.0[2]
        || b.1[2] < a.0[2])
}

/// Candidate body pairs whose AABBs overlap, sorted ascending as `(i, j)` with
/// `i < j` — exactly the pairs (and order) a brute-force double loop over
/// `(i, j)` would produce, so contact order and physics stay bit-identical.
///
/// Sweep-and-prune along X: bodies are visited in ascending `min.x` order and
/// kept in an active list while their `max.x` still reaches the sweep point;
/// each new body is tested for the full 3-axis overlap only against the active
/// list. Typical scenes cost `O(n log n + k)` instead of `O(n²)`.
pub(super) fn broad_phase_pairs(aabbs: &[(Vec3, Vec3)]) -> Vec<(usize, usize)> {
    let mut order: Vec<usize> = (0..aabbs.len()).collect();
    order.sort_by(|&left, &right| {
        aabbs[left].0[0]
            .total_cmp(&aabbs[right].0[0])
            .then(left.cmp(&right))
    });
    let mut active: Vec<usize> = Vec::new();
    let mut pairs = Vec::new();
    for &index in &order {
        let current = aabbs[index];
        active.retain(|&other| aabbs[other].1[0] >= current.0[0]);
        for &other in &active {
            if aabbs_overlap(aabbs[other], current) {
                pairs.push(if other < index {
                    (other, index)
                } else {
                    (index, other)
                });
            }
        }
        active.push(index);
    }
    pairs.sort_unstable();
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference: every pair `i < j` tested on all three axes.
    fn brute_force_pairs(aabbs: &[(Vec3, Vec3)]) -> Vec<(usize, usize)> {
        let mut pairs = Vec::new();
        for i in 0..aabbs.len() {
            for j in (i + 1)..aabbs.len() {
                if aabbs_overlap(aabbs[i], aabbs[j]) {
                    pairs.push((i, j));
                }
            }
        }
        pairs
    }

    fn aabb(min: [f64; 3], max: [f64; 3]) -> (Vec3, Vec3) {
        (min, max)
    }

    /// Deterministic pseudo-random generator for reproducible layouts.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 11) as f64) / ((1u64 << 53) as f64)
        }

        fn range(&mut self, low: f64, high: f64) -> f64 {
            low + (high - low) * self.next()
        }
    }

    fn assert_same_as_brute_force(aabbs: &[(Vec3, Vec3)]) -> Vec<(usize, usize)> {
        let fast = broad_phase_pairs(aabbs);
        let slow = brute_force_pairs(aabbs);
        assert_eq!(fast, slow, "broad phase disagrees with brute force");
        // Sorted ascending (i, j) with i < j, no duplicates.
        assert!(fast.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(fast.iter().all(|&(i, j)| i < j));
        fast
    }

    #[test]
    fn degenerate_inputs_match_brute_force() {
        assert!(broad_phase_pairs(&[]).is_empty());
        assert!(broad_phase_pairs(&[aabb([0.0; 3], [1.0; 3])]).is_empty());
        // Exactly touching faces still count as overlapping.
        let touching = [
            aabb([0.0, 0.0, 0.0], [1.0, 1.0, 1.0]),
            aabb([1.0, 0.0, 0.0], [2.0, 1.0, 1.0]),
            aabb([2.001, 0.0, 0.0], [3.0, 1.0, 1.0]),
        ];
        assert_eq!(assert_same_as_brute_force(&touching), vec![(0, 1)]);
        // A huge container overlaps everything; identical boxes all overlap.
        let mut nested = vec![aabb([-50.0; 3], [50.0; 3])];
        for i in 0..10 {
            let x = i as f64 * 0.5;
            nested.push(aabb([x, x, x], [x + 1.0, x + 1.0, x + 1.0]));
        }
        assert_same_as_brute_force(&nested);
        let twins = vec![aabb([3.0; 3], [4.0; 3]); 12];
        let twin_pairs = assert_same_as_brute_force(&twins);
        assert_eq!(twin_pairs.len(), 12 * 11 / 2);
    }

    #[test]
    fn random_layouts_match_brute_force_pair_for_pair() {
        let mut rng = Lcg(0x5eed_1234_abcd_ef01);
        for round in 0..60 {
            let count = 1 + round * 3;
            let spread = if round % 3 == 0 { 6.0 } else { 40.0 };
            let aabbs: Vec<(Vec3, Vec3)> = (0..count)
                .map(|_| {
                    let center = [
                        rng.range(-spread, spread),
                        rng.range(-spread, spread),
                        rng.range(-spread, spread),
                    ];
                    let half = [
                        rng.range(0.05, 2.0),
                        rng.range(0.05, 2.0),
                        rng.range(0.05, 2.0),
                    ];
                    aabb(
                        [
                            center[0] - half[0],
                            center[1] - half[1],
                            center[2] - half[2],
                        ],
                        [
                            center[0] + half[0],
                            center[1] + half[1],
                            center[2] + half[2],
                        ],
                    )
                })
                .collect();
            let pairs = assert_same_as_brute_force(&aabbs);
            if round % 3 == 0 && count >= 31 {
                assert!(!pairs.is_empty(), "dense layout should have overlaps");
            }
        }
    }
}
