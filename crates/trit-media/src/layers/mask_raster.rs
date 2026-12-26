//! Point/polyline/brush/lasso coverage helpers.
//!
//! Split out of `layers.rs` in round 107; same code, own module.

use super::*;

pub(super) fn clamp_points(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    if points.is_empty() {
        return Vec::new();
    }
    let stride = points.len().div_ceil(MAX_MASK_POINTS).max(1);
    points
        .iter()
        .step_by(stride)
        .take(MAX_MASK_POINTS)
        .map(|point| {
            [
                clamp_or(point[0], 0.0, 1.0, 0.0),
                clamp_or(point[1], 0.0, 1.0, 0.0),
            ]
        })
        .collect()
}

pub(super) fn point_segment_distance(px: f32, py: f32, a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length_sq = dx * dx + dy * dy;
    if length_sq <= 1.0e-8 {
        return ((px - a[0]).powi(2) + (py - a[1]).powi(2)).sqrt();
    }
    let t = (((px - a[0]) * dx + (py - a[1]) * dy) / length_sq).clamp(0.0, 1.0);
    let cx = a[0] + dx * t;
    let cy = a[1] + dy * t;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

pub(super) fn brush_coverage(distance: f32, radius: f32, softness: f32) -> f32 {
    let softness = softness.clamp(0.0, 1.0);
    if softness <= 0.0001 {
        return 1.0 - smoothstep((radius - 0.5).max(0.0), radius + 0.5, distance);
    }
    let inner = radius * (1.0 - softness);
    let outer = radius.max(inner + 0.001);
    1.0 - smoothstep(inner, outer, distance)
}

pub(super) fn polyline_coverage(
    nx: f32,
    ny: f32,
    points: &[[f32; 2]],
    radius: f32,
    softness: f32,
) -> f32 {
    if points.is_empty() {
        return 0.0;
    }
    let radius = radius.clamp(0.001, 1.0);
    let mut best = f32::INFINITY;
    if points.len() == 1 {
        best = point_segment_distance(nx, ny, points[0], points[0]);
    } else {
        for pair in points.windows(2) {
            best = best.min(point_segment_distance(nx, ny, pair[0], pair[1]));
        }
    }
    brush_coverage(best, radius, softness)
}

pub(super) fn point_in_polygon(px: f32, py: f32, points: &[[f32; 2]]) -> bool {
    let mut inside = false;
    let len = points.len();
    if len < 3 {
        return false;
    }
    let mut j = len - 1;
    for i in 0..len {
        let (xi, yi) = (points[i][0], points[i][1]);
        let (xj, yj) = (points[j][0], points[j][1]);
        let intersects = ((yi > py) != (yj > py))
            && (px < (xj - xi) * (py - yi) / (yj - yi + f32::EPSILON) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

pub(super) fn polygon_distance(px: f32, py: f32, points: &[[f32; 2]]) -> f32 {
    let mut best = f32::INFINITY;
    let len = points.len();
    for i in 0..len {
        let a = points[i];
        let b = points[(i + 1) % len];
        best = best.min(point_segment_distance(px, py, a, b));
    }
    best
}

pub(super) fn lasso_coverage(nx: f32, ny: f32, points: &[[f32; 2]], feather: f32) -> f32 {
    if points.len() < 3 {
        return 0.0;
    }
    let inside = point_in_polygon(nx, ny, points);
    let feather = feather.clamp(0.0, 1.0);
    if feather <= 0.0001 {
        return if inside { 1.0 } else { 0.0 };
    }
    let distance = polygon_distance(nx, ny, points);
    let t = (0.5 + 0.5 * distance / feather).clamp(0.0, 1.0);
    if inside {
        t
    } else {
        1.0 - t
    }
}
