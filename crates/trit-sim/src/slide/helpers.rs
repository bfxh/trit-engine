//! Small math helpers shared by the slide solver.
//!
//! Split out of `slide.rs` in round 107; same code, own module.

use super::*;

/// `delta * t`, rounded to whole millimetres.
pub(super) fn scale(delta: [i64; 3], t: f32) -> [i64; 3] {
    let t = t as f64;
    [
        (delta[0] as f64 * t).round() as i64,
        (delta[1] as f64 * t).round() as i64,
        (delta[2] as f64 * t).round() as i64,
    ]
}

pub(super) fn axis_offset(axis: usize, amount: i64) -> [i64; 3] {
    let mut offset = [0; 3];
    offset[axis] = amount;
    offset
}

/// Push `pos` out of anything it overlaps, cheapest axis first.
pub(super) fn depenetrate(
    ids: &mut Vec<u32>,
    grid: &Grid,
    pos: &mut Aabb,
    filter: Option<&LayerFilter>,
) -> i64 {
    let mut pushed = 0i64;
    for _ in 0..DEPENETRATE_PASSES {
        let mut moved = false;
        grid.query_into(*pos, ids);
        for &id in ids.iter() {
            if filter.is_some_and(|filter| !filter.allows(id)) {
                continue;
            }
            let Some(obstacle) = grid.get(id) else {
                continue;
            };
            if let Some((depth, axis, sign)) = (*pos).separation(&obstacle) {
                *pos = (*pos).translated(axis_offset(axis, sign * depth));
                pushed += depth;
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    pushed
}
