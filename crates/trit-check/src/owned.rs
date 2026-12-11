//! Checking the world the loop owns (`trit-world`).
//!
//! `trit-check` grew up on a caller-built body list ([`check`]); once the loop
//! owns a [`World`](trit_world::World) that list no longer exists anywhere but
//! inside the runtime. This module is the one-way bridge: world in, the same
//! [`Report`] out, no state kept between frames.
//!
//! Two things the bridge has to be honest about:
//!
//! - **Zone ids become spaces.** A body's `space` is its zone, so two zones at the
//!   same coordinates are counted as cross-space pairs, not interpenetration.
//! - **`trit-check` is cube-only.** A world body carries three half-extents; the
//!   adapter keeps the smallest one, so a thin slab is checked as the cube that
//!   fits inside it. That under-reports an overlap rather than inventing one, and
//!   it is a real limitation, not a rounding detail.

use trit_world::World;

use crate::{check, Body, Camera, CheckConfig, Point, Report};

/// The check bodies behind a world, in zone order.
///
/// Allocates; call it once per frame at most. The opposite direction (writing the
/// checked positions back into the world) does not exist on purpose — the checker
/// observes.
pub fn bodies_of(world: &World) -> Vec<Body> {
    let mut bodies = Vec::with_capacity(world.body_count());
    for zone in world.zones() {
        for body in zone.bodies() {
            let center = Point::new(body.center_mm[0], body.center_mm[1], body.center_mm[2]);
            let mut checked = Body::new(body.id, zone.id(), center, smallest_half(body.half_mm));
            if body.prev_center_mm != body.center_mm {
                checked = checked.moved_from(Point::new(
                    body.prev_center_mm[0],
                    body.prev_center_mm[1],
                    body.prev_center_mm[2],
                ));
            }
            bodies.push(checked);
        }
    }
    bodies
}

/// Run the whole check set over an owned world.
pub fn check_world(world: &World, camera: Option<&Camera>, config: &CheckConfig) -> Report {
    check(&bodies_of(world), camera, config)
}

fn smallest_half(half_mm: [i64; 3]) -> i64 {
    half_mm[0].min(half_mm[1]).min(half_mm[2])
}
