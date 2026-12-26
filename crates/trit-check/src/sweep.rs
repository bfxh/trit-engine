//! Swept pair enumeration: distance TOI, swept pairs and candidate pair filtering.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// First time the gap crosses zero along a linear path.
///
/// The gap is a distance to a convex shape minus a constant, hence convex in
/// the travel parameter. Ternary search finds its minimum, and a bisection on
/// the monotone half finds the first crossing. This is a diagnostic sweep, not
/// the solver's TOI: 80 + 60 steps of `f64` on the handful of pairs that
/// survive the broad phase is cheaper than a wrong verdict at a rounded corner.
pub(super) fn swept_distance_toi<F>(prev: Point, delta: [i64; 3], mut gap: F) -> Option<f32>
where
    F: FnMut([f64; 3]) -> f64,
{
    if delta == [0, 0, 0] {
        return None;
    }
    let at = |t: f64| {
        [
            prev.x as f64 + delta[0] as f64 * t,
            prev.y as f64 + delta[1] as f64 * t,
            prev.z as f64 + delta[2] as f64 * t,
        ]
    };
    if gap(at(0.0)) <= 0.0 || gap(at(1.0)) <= 0.0 {
        return Some(0.0);
    }

    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..80 {
        let third = (high - low) / 3.0;
        let left = low + third;
        let right = high - third;
        if gap(at(left)) < gap(at(right)) {
            high = right;
        } else {
            low = left;
        }
    }
    let closest = (low + high) * 0.5;
    if gap(at(closest)) >= 0.0 {
        return None;
    }

    let (mut low, mut high) = (0.0, closest);
    for _ in 0..60 {
        let middle = (low + high) * 0.5;
        if gap(at(middle)) <= 0.0 {
            high = middle;
        } else {
            low = middle;
        }
    }
    Some(high as f32)
}

/// Pairs whose swept volumes share a cell. Same grid as the static phase, but
/// built on the union of each body's previous and current box.
pub(super) fn swept_pairs(bodies: &[Body], config: &CheckConfig) -> Vec<(usize, usize)> {
    let swept = |body: &Body| -> Aabb {
        let now = body.aabb();
        match body.prev_center_mm {
            Some(prev) => now.union(&body.aabb_at(prev)),
            None => now,
        }
    };
    let boxes: Vec<Aabb> = bodies.iter().map(swept).collect();

    if bodies.len() < config.grid_min_bodies {
        let mut pairs = Vec::new();
        for (index, a) in boxes.iter().enumerate() {
            for (offset, b) in boxes[index + 1..].iter().enumerate() {
                if a.overlaps(b) {
                    pairs.push((index, index + 1 + offset));
                }
            }
        }
        return pairs;
    }

    let widest = boxes
        .iter()
        .map(|b| b.half(0).max(b.half(1)).max(b.half(2)))
        .max()
        .unwrap_or(1)
        .max(1);
    let mut grid = Grid::new(widest * 2);
    for &b in &boxes {
        grid.insert(b);
    }
    grid.pairs()
        .into_iter()
        .map(|(a, b)| (a as usize, b as usize))
        .collect()
}

/// Pairs the narrow phase has to look at.
///
/// Below `grid_min_bodies` this is every pair: fewer moving parts than a grid,
/// and small scenes finish in microseconds anyway. Above it a uniform grid
/// buckets bodies by their AABB and only neighbours in a cell become candidates,
/// which turns the O(n²) pair list into something that tracks the number of
/// bodies that actually touch. Candidate ≠ overlapping: the narrow phase still
/// decides.
pub(super) fn candidate_pairs(
    bodies: &[Body],
    config: &CheckConfig,
    report: &mut Report,
) -> Vec<(usize, usize)> {
    if bodies.len() < config.grid_min_bodies {
        let mut pairs = Vec::with_capacity(bodies.len() * bodies.len() / 2);
        for (index, a) in bodies.iter().enumerate() {
            for (offset, b) in bodies[index + 1..].iter().enumerate() {
                if a.space != b.space {
                    report.cross_space_pairs += 1;
                    continue;
                }
                pairs.push((index, index + 1 + offset));
            }
        }
        return pairs;
    }

    let widest = bodies
        .iter()
        .map(Body::widest_half_mm)
        .max()
        .unwrap_or(1)
        .max(1);
    let mut grid = Grid::new(widest * 2);
    for body in bodies {
        grid.insert(body.aabb());
    }
    // Cross-space pairs never reach the grid: count them arithmetically so the
    // number means the same thing whichever broad phase ran.
    let mut per_space: std::collections::BTreeMap<u64, u64> = std::collections::BTreeMap::new();
    for body in bodies {
        *per_space.entry(body.space).or_default() += 1;
    }
    let same_space: u64 = per_space
        .values()
        .map(|n| n * n.saturating_sub(1) / 2)
        .sum();
    report.cross_space_pairs = report.possible_pairs - same_space;

    let mut pairs: Vec<(usize, usize)> = grid
        .pairs()
        .into_iter()
        .map(|(a, b)| (a as usize, b as usize))
        .filter(|&(a, b)| bodies[a].space == bodies[b].space)
        .collect();
    pairs.sort_unstable();
    pairs
}
