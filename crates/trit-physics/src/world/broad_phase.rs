//! Sweep-and-prune broad phase: candidate body pairs whose AABBs overlap.
//!
//! Bodies are swept along the axis with the widest spread of AABB centres
//! (adaptive axis), so a vertical stack or a wall whose bodies all share one
//! x slab sweeps along y or z instead of keeping the whole scene in the active
//! list of a fixed-X sweep. The output is pairs sorted ascending as `(i, j)`
//! with `i < j` — exactly the pairs (and order) a brute-force double loop over
//! `(i, j)` would produce, so contact order and physics stay bit-identical.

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

fn ordered_pair(a: usize, b: usize) -> (usize, usize) {
    if a < b {
        (a, b)
    } else {
        (b, a)
    }
}

/// Axis with the widest spread of AABB centres. A stack or wall whose bodies
/// all share one x slab has zero x spread, so it sweeps along y or z. Ties
/// keep the lower axis, so the choice is deterministic.
fn sweep_axis(aabbs: &[(Vec3, Vec3)]) -> usize {
    let mut min_center = [f64::INFINITY; 3];
    let mut max_center = [f64::NEG_INFINITY; 3];
    for &(min, max) in aabbs {
        for axis in 0..3 {
            let center = (min[axis] + max[axis]) * 0.5;
            if center < min_center[axis] {
                min_center[axis] = center;
            }
            if center > max_center[axis] {
                max_center[axis] = center;
            }
        }
    }
    let mut axis = 0;
    let mut best = max_center[0] - min_center[0];
    for candidate in 1..3 {
        let spread = max_center[candidate] - min_center[candidate];
        if spread > best {
            best = spread;
            axis = candidate;
        }
    }
    axis
}

/// Candidate body pairs whose AABBs overlap, sorted ascending as `(i, j)` with
/// `i < j` — exactly the pairs (and order) a brute-force double loop over
/// `(i, j)` would produce, so contact order and physics stay bit-identical.
///
/// Sweep-and-prune along the adaptive [`sweep_axis`]: bodies are visited in
/// ascending `min[axis]` order and kept in an active list while their
/// `max[axis]` still reaches the sweep point; each new body is tested for the
/// full 3-axis overlap only against the active list. Typical scenes cost
/// `O(n log n + k)` instead of `O(n²)`.
pub(super) fn broad_phase_pairs(aabbs: &[(Vec3, Vec3)]) -> Vec<(usize, usize)> {
    let axis = sweep_axis(aabbs);
    let mut order: Vec<usize> = (0..aabbs.len()).collect();
    order.sort_by(|&left, &right| {
        aabbs[left].0[axis]
            .total_cmp(&aabbs[right].0[axis])
            .then(left.cmp(&right))
    });
    let mut active: Vec<usize> = Vec::new();
    let mut pairs = Vec::new();
    for &index in &order {
        let current = aabbs[index];
        active.retain(|&other| aabbs[other].1[axis] >= current.0[axis]);
        for &other in &active {
            if aabbs_overlap(aabbs[other], current) {
                pairs.push(ordered_pair(other, index));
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

    /// Axis-aligned box from centre and half extents.
    fn at(center: [f64; 3], half: [f64; 3]) -> (Vec3, Vec3) {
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
                    at(center, half)
                })
                .collect();
            let pairs = assert_same_as_brute_force(&aabbs);
            if round % 3 == 0 && count >= 31 {
                assert!(!pairs.is_empty(), "dense layout should have overlaps");
            }
        }
    }

    /// The adaptive axis picks the widest spread: a column or wall sharing one
    /// x slab sweeps along y or z, and the pair list is still identical to
    /// brute force.
    #[test]
    fn same_x_slab_layouts_choose_another_axis_and_match_brute_force() {
        // Vertical column: zero x and z spread; the sweep must pick y.
        let column: Vec<(Vec3, Vec3)> = (0..160)
            .map(|i| at([0.0, i as f64 * 0.9, 0.0], [0.5, 0.5, 0.5]))
            .collect();
        assert_eq!(sweep_axis(&column), 1, "column sweeps along y");
        let pairs = assert_same_as_brute_force(&column);
        assert!(!pairs.is_empty(), "neighbours at 0.9 m overlap by design");

        // Wall in the y-z plane at constant x: all bodies overlap in x, so the
        // sweep must pick y or z, never x.
        let mut rng = Lcg(0x51ab_5eed_0000_0001);
        let mut wall: Vec<(Vec3, Vec3)> = Vec::new();
        for y in 0..44 {
            for z in 0..11 {
                wall.push(at(
                    [0.0, y as f64 * 1.1 + rng.range(-0.03, 0.03), z as f64 * 1.1],
                    [0.4, 0.5, 0.5],
                ));
            }
        }
        assert_ne!(sweep_axis(&wall), 0, "wall does not sweep along x");
        assert_same_as_brute_force(&wall);

        // Same-x slab mixed with a huge ground container and tiny bodies: the
        // sweep still agrees with brute force pair for pair.
        let mut mixed = vec![
            aabb([-500.0, -0.5, -500.0], [500.0, 0.0, 500.0]),
            aabb([0.0, -500.0, 0.0], [1.0, 500.0, 1.0]),
        ];
        for i in 0..120 {
            let y = (i % 12) as f64 * 1.05;
            let z = (i / 12) as f64 * 1.05;
            mixed.push(at([0.5, y, z], [0.5, 0.5, 0.5]));
        }
        assert_same_as_brute_force(&mixed);
    }

    /// Dense identical boxes and degenerate zero-size point AABBs are valid
    /// inputs too.
    #[test]
    fn dense_identical_and_zero_size_boxes_match_brute_force() {
        let boxes = vec![at([2.0, 2.0, 2.0], [1.0, 1.0, 1.0]); 64];
        let pairs = assert_same_as_brute_force(&boxes);
        assert_eq!(pairs.len(), 64 * 63 / 2);
        let points: Vec<(Vec3, Vec3)> = (0..80)
            .map(|i| {
                let p = [(i % 5) as f64 * 0.5, (i % 7) as f64 * 0.5, 0.0];
                aabb(p, p)
            })
            .collect();
        assert_same_as_brute_force(&points);
    }
}
