//! `World`: integer OBB contact resolution after the swept axis-aligned step.
//!
//! `trit-sim` resolves motion on axis-aligned envelopes. A rotated box whose
//! oriented corner actually clears an obstacle is stopped early by that
//! envelope, and a rotated box overlapping another box or a static wall after
//! the sweep needs the real separating axis. This pass visits rotated boxes
//! (always paired with static boxes, and with other dynamic boxes when either
//! is rotated), takes the integer SAT contact from [`crate::obb`], corrects
//! the overlap along the normal by inverse-mass weights, and applies one
//! inelastic normal impulse with the matching angular impulse at the contact
//! point. Upright box pairs are untouched: the AABB solver already solved them.

use super::*;
use crate::obb::{
    axes_millionths, body_body_contact, body_static_contact, is_rotated, rotated_extents_mm,
    ObbContact,
};

const MILLION: i128 = 1_000_000;

fn dot3(a: [i128; 3], b: [i128; 3]) -> i128 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [i128; 3], b: [i128; 3]) -> [i128; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Move `mm` millimetres along a unit vector in millionths, component-wise
/// rounded towards zero; a positive move never collapses to zero on a unit
/// axis (the dominant component gets at least one millimetre).
fn shift_along(normal_millionths: [i128; 3], mm: i128) -> [i64; 3] {
    if mm == 0 {
        return [0; 3];
    }
    let mut shift = [
        (normal_millionths[0] * mm / MILLION) as i64,
        (normal_millionths[1] * mm / MILLION) as i64,
        (normal_millionths[2] * mm / MILLION) as i64,
    ];
    if shift == [0; 3] {
        let mut dominant = 0usize;
        for axis in 1..3 {
            if normal_millionths[axis].abs() > normal_millionths[dominant].abs() {
                dominant = axis;
            }
        }
        shift[dominant] = (if normal_millionths[dominant] < 0 {
            -mm
        } else {
            mm
        }) as i64;
    }
    shift
}

fn add_shift(center: [i64; 3], shift: [i64; 3]) -> [i64; 3] {
    [
        center[0].saturating_add(shift[0]),
        center[1].saturating_add(shift[1]),
        center[2].saturating_add(shift[2]),
    ]
}

fn sub_shift(center: [i64; 3], shift: [i64; 3]) -> [i64; 3] {
    [
        center[0].saturating_sub(shift[0]),
        center[1].saturating_sub(shift[1]),
        center[2].saturating_sub(shift[2]),
    ]
}

fn contact_velocity(body: &Body, radius_mm: [i128; 3]) -> [i128; 3] {
    let omega = body.angular_velocity_mrad_s.map(i128::from);
    // omega (mrad/s) x r (mm) / 1000 = mm/s.
    [
        body.velocity_mm_s[0] as i128 + (omega[1] * radius_mm[2] - omega[2] * radius_mm[1]) / 1_000,
        body.velocity_mm_s[1] as i128 + (omega[2] * radius_mm[0] - omega[0] * radius_mm[2]) / 1_000,
        body.velocity_mm_s[2] as i128 + (omega[0] * radius_mm[1] - omega[1] * radius_mm[0]) / 1_000,
    ]
}

fn overlaps_aabb(center_a: [i64; 3], ext_a: [i64; 3], center_b: [i64; 3], ext_b: [i64; 3]) -> bool {
    (0..3).all(|axis| {
        let reach = ext_a[axis] as i128 + ext_b[axis] as i128;
        (center_b[axis] as i128 - center_a[axis] as i128).abs() <= reach
    })
}

fn overlaps_static(center: [i64; 3], ext: [i64; 3], wall: &StaticBox) -> bool {
    let aabb = wall.aabb();
    (0..3).all(|axis| {
        center[axis] as i128 + ext[axis] as i128 >= aabb.min[axis] as i128
            && center[axis] as i128 - ext[axis] as i128 <= aabb.max[axis] as i128
    })
}

fn apply_angular(body: &mut Body, torque: [i128; 3]) {
    if torque == [0; 3] {
        return;
    }
    let delta = angular_delta_mrad(body, torque);
    let omega = [
        body.angular_velocity_mrad_s[0] as i128 + delta[0],
        body.angular_velocity_mrad_s[1] as i128 + delta[1],
        body.angular_velocity_mrad_s[2] as i128 + delta[2],
    ];
    body.angular_velocity_mrad_s = clamp_spin(omega);
}

fn resolve_static(body: &mut Body, contact: ObbContact, dirty: &mut bool, changed: &mut bool) {
    let normal = contact.normal_millionths.map(i128::from);
    if contact.depth_mm > 0 {
        let shift = shift_along(normal, contact.depth_mm as i128);
        body.center_mm = add_shift(body.center_mm, shift);
        *dirty = true;
    }
    let radius = [
        contact.point_mm[0] as i128 - body.center_mm[0] as i128,
        contact.point_mm[1] as i128 - body.center_mm[1] as i128,
        contact.point_mm[2] as i128 - body.center_mm[2] as i128,
    ];
    let velocity = contact_velocity(body, radius);
    let vn = dot3(velocity, normal) / MILLION;
    if vn >= 0 {
        return;
    }
    let mass = body.mass as i128;
    // The wall is immovable: J = -vn * m brings the normal velocity to zero.
    let impulse_magnitude = -vn * mass;
    let impulse = [
        normal[0] * impulse_magnitude / MILLION,
        normal[1] * impulse_magnitude / MILLION,
        normal[2] * impulse_magnitude / MILLION,
    ];
    for axis in 0..3 {
        body.velocity_mm_s[axis] = (body.velocity_mm_s[axis] as i128 + impulse[axis] / mass) as i64;
    }
    apply_angular(body, cross3(radius, impulse));
    *changed = true;
}

fn resolve_pair(
    a: &mut Body,
    b: &mut Body,
    contact: ObbContact,
    dirty_a: &mut bool,
    dirty_b: &mut bool,
    changed_a: &mut bool,
    changed_b: &mut bool,
) {
    let normal = contact.normal_millionths.map(i128::from);
    let mass_a = a.mass as i128;
    let mass_b = b.mass as i128;
    if contact.depth_mm > 0 && mass_a > 0 && mass_b > 0 {
        let inv_a = MILLION / mass_a;
        let inv_b = MILLION / mass_b;
        let some = inv_a + inv_b;
        if some > 0 {
            let depth = contact.depth_mm as i128;
            let shift_a = depth * inv_a / some;
            let shift_b = depth - shift_a;
            a.center_mm = sub_shift(a.center_mm, shift_along(normal, shift_a));
            b.center_mm = add_shift(b.center_mm, shift_along(normal, shift_b));
            *dirty_a = true;
            *dirty_b = true;
        }
    }
    let radius_a = [
        contact.point_mm[0] as i128 - a.center_mm[0] as i128,
        contact.point_mm[1] as i128 - a.center_mm[1] as i128,
        contact.point_mm[2] as i128 - a.center_mm[2] as i128,
    ];
    let radius_b = [
        contact.point_mm[0] as i128 - b.center_mm[0] as i128,
        contact.point_mm[1] as i128 - b.center_mm[1] as i128,
        contact.point_mm[2] as i128 - b.center_mm[2] as i128,
    ];
    let va = contact_velocity(a, radius_a);
    let vb = contact_velocity(b, radius_b);
    let relative = [vb[0] - va[0], vb[1] - va[1], vb[2] - va[2]];
    let vn = dot3(relative, normal) / MILLION;
    if vn >= 0 {
        return;
    }
    let effective_mass = if mass_a > 0 && mass_b > 0 {
        mass_a * mass_b / (mass_a + mass_b)
    } else if mass_a > 0 {
        mass_a
    } else if mass_b > 0 {
        mass_b
    } else {
        return;
    };
    let impulse_magnitude = -vn * effective_mass;
    let impulse = [
        normal[0] * impulse_magnitude / MILLION,
        normal[1] * impulse_magnitude / MILLION,
        normal[2] * impulse_magnitude / MILLION,
    ];
    if mass_a > 0 {
        for axis in 0..3 {
            a.velocity_mm_s[axis] = (a.velocity_mm_s[axis] as i128 - impulse[axis] / mass_a) as i64;
        }
        apply_angular(a, cross3(radius_a, [-impulse[0], -impulse[1], -impulse[2]]));
        *changed_a = true;
    }
    if mass_b > 0 {
        for axis in 0..3 {
            b.velocity_mm_s[axis] = (b.velocity_mm_s[axis] as i128 + impulse[axis] / mass_b) as i64;
        }
        apply_angular(b, cross3(radius_b, impulse));
        *changed_b = true;
    }
}

impl World {
    /// Resolve oriented-box overlaps left after the swept step.
    ///
    /// Runs after the AABB step and joint projection; each zone is visited in
    /// body-table order and contacts are resolved sequentially against the
    /// local copy, so the outcome is deterministic. Only rotated boxes take
    /// part in body/body pairs; rotated boxes always test statics.
    pub(super) fn resolve_obb_contacts(&mut self) {
        struct Update {
            zone: u64,
            id: u64,
            moved: bool,
            center: [i64; 3],
            velocity: [i64; 3],
            omega: [i64; 3],
        }
        let mut updates: Vec<Update> = Vec::new();
        for zone in &self.zones {
            let mut local = zone.bodies.clone();
            let mut dirty = vec![false; local.len()];
            let mut changed = vec![false; local.len()];
            // Rotated dynamic boxes against static boxes.
            for index in 0..local.len() {
                let body = local[index];
                if body.mass == 0
                    || !matches!(body.shape, Shape::Box)
                    || !is_rotated(body.orientation_q30)
                {
                    continue;
                }
                let axes = axes_millionths(body.orientation_q30);
                let extents = rotated_extents_mm(body.half_mm, &axes);
                for wall in &zone.statics {
                    if !matches!(wall.shape(), Shape::Box)
                        || !interacts(body.layer, body.mask, wall.layer(), wall.mask())
                        || !overlaps_static(body.center_mm, extents, wall)
                    {
                        continue;
                    }
                    if let Some(contact) = body_static_contact(&body, wall) {
                        resolve_static(
                            &mut local[index],
                            contact,
                            &mut dirty[index],
                            &mut changed[index],
                        );
                    }
                }
            }
            // Rotated dynamic boxes against other dynamic boxes (either side
            // rotated); iterate in ascending index order so it is deterministic.
            for i in 0..local.len() {
                if local[i].mass == 0 || !matches!(local[i].shape, Shape::Box) {
                    continue;
                }
                for j in (i + 1)..local.len() {
                    if local[j].mass == 0 || !matches!(local[j].shape, Shape::Box) {
                        continue;
                    }
                    if !is_rotated(local[i].orientation_q30)
                        && !is_rotated(local[j].orientation_q30)
                    {
                        continue;
                    }
                    if !interacts(local[i].layer, local[i].mask, local[j].layer, local[j].mask) {
                        continue;
                    }
                    if self.joint_blocks_pair(zone.id, local[i].id, local[j].id) {
                        continue;
                    }
                    let axes_a = axes_millionths(local[i].orientation_q30);
                    let ext_a = rotated_extents_mm(local[i].half_mm, &axes_a);
                    let axes_b = axes_millionths(local[j].orientation_q30);
                    let ext_b = rotated_extents_mm(local[j].half_mm, &axes_b);
                    if !overlaps_aabb(local[i].center_mm, ext_a, local[j].center_mm, ext_b) {
                        continue;
                    }
                    if let Some(contact) = body_body_contact(&local[i], &local[j]) {
                        let (left, right) = local.split_at_mut(j);
                        let (dirty_left, dirty_right) = dirty.split_at_mut(j);
                        let (changed_left, changed_right) = changed.split_at_mut(j);
                        resolve_pair(
                            &mut left[i],
                            &mut right[0],
                            contact,
                            &mut dirty_left[i],
                            &mut dirty_right[0],
                            &mut changed_left[i],
                            &mut changed_right[0],
                        );
                    }
                }
            }
            for (index, body) in local.iter().enumerate() {
                if dirty[index] || changed[index] {
                    updates.push(Update {
                        zone: zone.id,
                        id: body.id,
                        moved: dirty[index],
                        center: body.center_mm,
                        velocity: body.velocity_mm_s,
                        omega: body.angular_velocity_mrad_s,
                    });
                }
            }
        }
        for update in updates {
            if update.moved {
                self.teleport_body(update.zone, update.id, update.center);
            }
            if let Some(zone) = self.zones.iter_mut().find(|zone| zone.id == update.zone) {
                if let Some(body) = zone.bodies.iter_mut().find(|body| body.id == update.id) {
                    body.velocity_mm_s = update.velocity;
                    body.angular_velocity_mrad_s = update.omega;
                }
            }
            self.sim
                .space_mut(update.zone)
                .set_velocity(update.id, update.velocity);
        }
    }
}
