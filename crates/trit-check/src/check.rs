//! Top-level `check` / `check_with` / `check_bounded` entry points.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Run every check over one frame, without level geometry.
///
/// Kept as the body-only entry so the dozens of callers that never had geometry
/// keep compiling and keep meaning the same thing. A scene that owns level
/// geometry should call [`check_with`] instead — otherwise a prop inside a wall
/// is simply not looked at.
pub fn check(bodies: &[Body], camera: Option<&Camera>, config: &CheckConfig) -> Report {
    check_with(bodies, &[], camera, config)
}

/// Run every check over one frame, bodies and level geometry.
///
/// Geometry gets its own two kinds ([`Kind::StaticOverlap`],
/// [`Kind::StaticPassThrough`]) rather than being mixed into the body pair checks:
/// the narrow phase is different (a static keeps its three half extents, a body
/// is a three-axis box or a vertical capsule), the failure means something
/// different, and a caller reading `interpenetration x0` should not have to
/// wonder whether walls were included.
pub fn check_with(
    bodies: &[Body],
    statics: &[StaticBody],
    camera: Option<&Camera>,
    config: &CheckConfig,
) -> Report {
    check_bounded(bodies, statics, &[], camera, config)
}

/// [`check_with`] plus the volume each body has to stay inside.
///
/// Bounds are separate from `statics` because they answer a different question:
/// geometry can be walked around, bounds cannot be walked out of without a bug.
pub fn check_bounded(
    bodies: &[Body],
    statics: &[StaticBody],
    bounds: &[Bounds],
    camera: Option<&Camera>,
    config: &CheckConfig,
) -> Report {
    let mut report = Report {
        bodies: bodies.len() as u64,
        statics: statics.len() as u64,
        possible_pairs: (bodies.len() as u64) * (bodies.len() as u64).saturating_sub(1) / 2,
        ..Report::default()
    };
    let push = |report: &mut Report, finding: Finding| {
        if report.findings.len() < config.max_findings {
            report.findings.push(finding);
        } else {
            report.suppressed += 1;
        }
    };

    for body in bodies {
        let bottom = body.bottom_mm();
        let ground = config.ground_mm;
        if bottom < ground - config.sunk_eps_mm {
            push(
                &mut report,
                Finding {
                    kind: Kind::Sunk,
                    severity: Kind::Sunk.severity(),
                    id: body.id,
                    other: None,
                    amount_mm: ground - bottom,
                },
            );
        } else if bottom > ground + config.float_mm {
            push(
                &mut report,
                Finding {
                    kind: Kind::Floating,
                    severity: Kind::Floating.severity(),
                    id: body.id,
                    other: None,
                    amount_mm: bottom - ground,
                },
            );
        }

        if let Some(prev) = body.prev_center_mm {
            let delta = Point::new(
                body.center_mm.x - prev.x,
                body.center_mm.y - prev.y,
                body.center_mm.z - prev.z,
            );
            let moved = delta.max_abs();
            let tunnel_limit = config.tunnel_widths.max(1) * body.tunneling_half_mm().max(1) * 2;
            if moved > tunnel_limit {
                push(
                    &mut report,
                    Finding {
                        kind: Kind::Tunneling,
                        severity: Kind::Tunneling.severity(),
                        id: body.id,
                        other: None,
                        amount_mm: moved,
                    },
                );
            }
            if moved > config.teleport_mm {
                push(
                    &mut report,
                    Finding {
                        kind: Kind::Teleport,
                        severity: Kind::Teleport.severity(),
                        id: body.id,
                        other: None,
                        amount_mm: moved,
                    },
                );
            }
        }
    }

    if let Some(camera) = camera {
        let clearance = camera.eye_mm.y - config.ground_mm;
        if clearance < config.min_eye_mm {
            push(
                &mut report,
                Finding {
                    kind: Kind::CameraLow,
                    severity: Kind::CameraLow.severity(),
                    id: 0,
                    other: None,
                    amount_mm: config.min_eye_mm - clearance,
                },
            );
        }
        // The eye is a point, not a box: being inside a wall is a different bug
        // from a body overlapping one, and the depth that matters is "how far
        // would the camera have to move to get out", i.e. the nearest face.
        let eye = [camera.eye_mm.x, camera.eye_mm.y, camera.eye_mm.z];
        for geometry in statics {
            if geometry.space != camera.space {
                continue;
            }
            let box_now = &geometry.aabb;
            let inside = match geometry.shape {
                Shape::Box => (0..3)
                    .all(|axis| eye[axis] > box_now.min[axis] && eye[axis] < box_now.max[axis]),
                // A capsule's envelope corner is not the shape: an eye there is
                // outside the rounded surface and must not report camera-inside.
                Shape::Capsule(capsule) => capsule.contains_point(box_now.center(), eye),
            };
            if !inside {
                continue;
            }
            let mut depth = i64::MAX;
            for axis in 0..3 {
                depth = depth.min(eye[axis] - box_now.min[axis]);
                depth = depth.min(box_now.max[axis] - eye[axis]);
            }
            push(
                &mut report,
                Finding {
                    kind: Kind::CameraInside,
                    severity: Kind::CameraInside.severity(),
                    id: 0,
                    other: Some(geometry.id),
                    amount_mm: depth.max(0),
                },
            );
        }
    }

    let pairs = candidate_pairs(bodies, config, &mut report);
    for (ia, ib) in pairs {
        let (a, b) = (&bodies[ia], &bodies[ib]);
        {
            if a.space != b.space || !interacts(a.layer, a.mask, b.layer, b.mask) {
                continue;
            }
            report.tested_pairs += 1;
            let (a_box, b_box) = (a.aabb(), b.aabb());
            if a_box.contact(&b_box, config.overlap_eps_mm).is_none() {
                continue;
            }
            let depth = pair_depth(a, b, &a_box, &b_box);
            if depth > config.overlap_eps_mm {
                push(
                    &mut report,
                    Finding {
                        kind: Kind::Interpenetration,
                        severity: Kind::Interpenetration.severity(),
                        id: a.id,
                        other: Some(b.id),
                        amount_mm: depth,
                    },
                );
            }
        }
    }

    // Swept pass: an overlap test at the two ends of a tick cannot see a body
    // that passed through a thin wall and came out the other side. The swept
    // broad phase is built on each body's whole path, so a crossing becomes a
    // pair even when neither end overlaps.
    for (ia, ib) in swept_pairs(bodies, config) {
        let (a, b) = (&bodies[ia], &bodies[ib]);
        if a.space != b.space || !interacts(a.layer, a.mask, b.layer, b.mask) {
            continue;
        }
        let a_prev = a.prev_center_mm.unwrap_or(a.center_mm);
        let b_prev = b.prev_center_mm.unwrap_or(b.center_mm);
        let a_delta = center_delta(a_prev, a.center_mm);
        let b_delta = center_delta(b_prev, b.center_mm);
        if a_delta == [0, 0, 0] && b_delta == [0, 0, 0] {
            continue;
        }
        // Both bodies can move. Sweeping only one of them against where the
        // other ended would miss two bodies closing on each other: each one's
        // own sweep can stop short of the other's *new* position. Work in the
        // relative frame instead — the faster body moves by `a - b`, the other
        // stays where it started this tick.
        let (mover, mover_prev, mover_delta, other, other_prev, other_delta) =
            if length_sq(a_delta) >= length_sq(b_delta) {
                (a, a_prev, a_delta, b, b_prev, b_delta)
            } else {
                (b, b_prev, b_delta, a, a_prev, a_delta)
            };
        // Both ends overlapping is the interpenetration case, already reported;
        // starting inside the other body is not a crossing either. The test is
        // shape-aware: a capsule whose *envelope* clips a box corner is not
        // inside it, and skipping the sweep there would hide a real crossing.
        if pair_depth_at(mover, mover_prev, other, other_prev) > config.overlap_eps_mm
            || pair_depth_at(mover, mover.center_mm, other, other.center_mm) > config.overlap_eps_mm
        {
            continue;
        }
        let delta = [
            mover_delta[0] - other_delta[0],
            mover_delta[1] - other_delta[1],
            mover_delta[2] - other_delta[2],
        ];
        if delta == [0, 0, 0] {
            continue;
        }
        if let Some(toi) = pair_sweep_toi(mover, mover_prev, delta, other, other_prev) {
            if toi > 0.0 {
                let travelled = ((delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2])
                    as f64)
                    .sqrt()
                    * toi as f64;
                push(
                    &mut report,
                    Finding {
                        kind: Kind::PassThrough,
                        severity: Kind::PassThrough.severity(),
                        id: mover.id,
                        other: Some(other.id),
                        amount_mm: travelled as i64,
                    },
                );
            }
        }
    }

    // Level geometry, last: it needs no broad phase. A zone holds tens of boxes,
    // and the per-space filter has already thrown away every other zone — a grid
    // here would cost more than the loop it replaces (the crossover measured for
    // bodies was ~700, §5.43, and geometry is an order of magnitude smaller).
    for body in bodies {
        for geometry in statics {
            if geometry.space != body.space
                || !interacts(body.layer, body.mask, geometry.layer, geometry.mask)
            {
                continue;
            }
            report.static_pairs += 1;
            let depth = body_static_depth(body, body.center_mm, geometry);
            if depth > config.overlap_eps_mm {
                push(
                    &mut report,
                    Finding {
                        kind: Kind::StaticOverlap,
                        severity: Kind::StaticOverlap.severity(),
                        id: body.id,
                        other: Some(geometry.id),
                        amount_mm: depth,
                    },
                );
                // Inside a wall is not also a crossing; one defect, one finding.
                continue;
            }
            let Some(prev_center) = body.prev_center_mm else {
                continue;
            };
            let Some(prev_box) = body.prev_aabb() else {
                continue;
            };
            // Starting inside the geometry is the overlap case, not a crossing —
            // and if it was reported last tick, this tick would only repeat it.
            // Shape-aware, so a capsule grazing a rounded corner still sweeps.
            if body_static_depth(body, prev_center, geometry) > config.overlap_eps_mm {
                continue;
            }
            let delta = [
                body.center_mm.x - prev_center.x,
                body.center_mm.y - prev_center.y,
                body.center_mm.z - prev_center.z,
            ];
            if delta == [0, 0, 0] {
                continue;
            }
            let toi = match (body.shape, geometry.shape) {
                (Shape::Box, Shape::Box) => sweep_toi(&prev_box, delta, &geometry.aabb),
                (Shape::Capsule(capsule), Shape::Box) => {
                    swept_capsule_box_toi(prev_center, delta, capsule, &geometry.aabb)
                }
                (Shape::Box, Shape::Capsule(capsule)) => {
                    let center = geometry.aabb.center();
                    swept_box_capsule_toi(
                        prev_center,
                        delta,
                        body.half_mm,
                        [center[0] as f64, center[1] as f64, center[2] as f64],
                        capsule,
                    )
                }
                (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => {
                    let center = geometry.aabb.center();
                    swept_capsule_capsule_toi(
                        prev_center,
                        delta,
                        a_capsule,
                        [center[0] as f64, center[1] as f64, center[2] as f64],
                        b_capsule,
                    )
                }
            };
            if let Some(toi) = toi {
                if toi > 0.0 {
                    let travelled =
                        ((delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]) as f64)
                            .sqrt()
                            * toi as f64;
                    push(
                        &mut report,
                        Finding {
                            kind: Kind::StaticPassThrough,
                            severity: Kind::StaticPassThrough.severity(),
                            id: body.id,
                            other: Some(geometry.id),
                            amount_mm: travelled as i64,
                        },
                    );
                }
            }
        }
    }

    // Bounds last: they are not geometry, so nothing in the solver ever pushed a
    // body back inside them; the only place that can see the violation is here.
    for bounds in bounds {
        for body in bodies {
            if body.space != bounds.space {
                continue;
            }
            let box_now = body.aabb();
            let mut overshoot = 0;
            for axis in 0..3 {
                overshoot = overshoot
                    .max((bounds.aabb.min[axis] - box_now.min[axis]).max(0))
                    .max((box_now.max[axis] - bounds.aabb.max[axis]).max(0));
            }
            if overshoot > 0 {
                push(
                    &mut report,
                    Finding {
                        kind: Kind::OutOfBounds,
                        severity: Kind::OutOfBounds.severity(),
                        id: body.id,
                        other: None,
                        amount_mm: overshoot,
                    },
                );
            }
        }
    }

    report
}
