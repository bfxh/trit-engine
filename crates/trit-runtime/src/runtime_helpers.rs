//! Free helpers: pointer coalescing, world-position interpolation, pose paste, camera follow.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Folds a fresh device report into the pending sample a frame will consume.
///
/// Deltas add up, the timestamp is the later one: the summed motion is only
/// complete at the newest report.
pub fn coalesce_pointer(pending: Option<PointerSample>, report: PointerSample) -> PointerSample {
    match pending {
        None => report,
        Some(pending) => PointerSample::new(
            pending.sample_ns.max(report.sample_ns),
            pending.dx_px + report.dx_px,
            pending.dy_px + report.dy_px,
        ),
    }
}

/// Moves `prev` toward `now` by `alpha`, in millimetre steps.
///
/// Same arithmetic the instances get from `lssmj_view::interpolate`, so camera
/// and world land on one timeline instead of the camera stepping under a
/// smoothly interpolated world. Frames that differ (an origin rebase between the
/// two steps) cannot be mixed, so the newer position wins.
pub(super) fn lerp_world_pos(prev: WorldPos, now: WorldPos, alpha: f32) -> WorldPos {
    if prev.frame != now.frame || !alpha.is_finite() || alpha >= 1.0 {
        return now;
    }
    if alpha <= 0.0 {
        return prev;
    }
    let mix = |a: i64, b: i64| -> i64 {
        let delta = b as i128 - a as i128;
        let moved = (delta as f64 * alpha as f64).round() as i128;
        (a as i128 + moved).clamp(i64::MIN as i128, i64::MAX as i128) as i64
    };
    WorldPos::new(
        now.frame,
        Vec3Mm::new(
            mix(prev.local_mm.x, now.local_mm.x),
            mix(prev.local_mm.y, now.local_mm.y),
            mix(prev.local_mm.z, now.local_mm.z),
        ),
    )
}

/// Moves `now` on by `alpha` of the last step's displacement.
///
/// The mirror image of [`lerp_world_pos`]: same guards, same integer arithmetic,
/// but the delta is added instead of retraced. Exact for constant velocity, and
/// early by up to one step when the velocity changes direction — which is the
/// whole trade.
pub(super) fn extrapolate_world_pos(prev: WorldPos, now: WorldPos, alpha: f32) -> WorldPos {
    if prev.frame != now.frame || !alpha.is_finite() || alpha <= 0.0 || alpha >= 1.0 {
        return now;
    }
    let mix = |a: i64, b: i64| -> i64 {
        let delta = b as i128 - a as i128;
        let ahead = (delta as f64 * alpha as f64).round() as i128;
        (b as i128 + ahead).clamp(i64::MIN as i128, i64::MAX as i128) as i64
    };
    WorldPos::new(
        now.frame,
        Vec3Mm::new(
            mix(prev.local_mm.x, now.local_mm.x),
            mix(prev.local_mm.y, now.local_mm.y),
            mix(prev.local_mm.z, now.local_mm.z),
        ),
    )
}

pub(super) fn paste_pose(frame: &mut SceneFrame, pose: CameraPose) -> Result<(), RuntimeError> {
    ViewAdapter::latch_camera_rotation(frame, pose)?;
    Ok(())
}

/// Apply an already-resolved camera follow to the frame camera.
pub(super) fn apply_camera_follow(
    camera: &mut WorldPos,
    scenes: &WorldSet,
    follow: Option<(usize, CameraFollow)>,
) {
    let Some((index, follow)) = follow else {
        return;
    };
    let Some(body) = scenes
        .get(index)
        .and_then(|world| world.zone(follow.zone))
        .and_then(|zone| zone.body(follow.body))
    else {
        return;
    };
    *camera = WorldPos::new(
        camera.frame,
        Vec3Mm::new(
            body.center_mm[0],
            body.center_mm[1] + (follow.eye_mm - body.half_mm[1]),
            body.center_mm[2],
        ),
    );
}
