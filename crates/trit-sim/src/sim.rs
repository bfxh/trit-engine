//! A world that owns its bodies, so the tick does not have to.
//!
//! [`move_and_slide`](crate::move_and_slide) answers "where does this one box
//! end up". A frame loop needs one more layer: the body table, the static
//! geometry it may hit, and the fact that two scenes are two coordinate spaces
//! and must never collide with each other. That is this module.
//!
//! ```text
//! let mut sim = Sim::new(2_000);
//! sim.space_mut(7).add_static(Aabb::cube([3_000, 250, 0], 250));
//! sim.space_mut(7).add_body(1, Aabb::cube([0, 75, 0], 75), [216_000, 0, 0]);
//! sim.step(8_333_333);            // one 120 Hz tick
//! assert_eq!(sim.space(7).unwrap().mover(1).unwrap().body().max[0], 2_999);
//! ```
//!
//! What it deliberately is not: no broad phase across spaces, no rotation, no
//! moving obstacles, and no momentum transfer between bodies. Bodies do stop each
//! other: the step is swept, so two boxes closing faster than their gap end the
//! step touching instead of passing through (see [`SpaceSim::swept_pass`]).

use trit_spatial::{sweep_toi_axis, Aabb, Capsule, Grid, Shape};

use crate::slide::{capsule_box, capsule_toi};
use crate::{LayerFilter, MoveResult, Slider, SKIN_MM};

mod geometry;
mod space_api;
mod space_edit;
mod space_impulse;
mod space_step;
mod stats;
mod types;

use self::geometry::*;
pub(crate) use self::geometry::{capsule_capsule_distance, capsule_capsule_toi};
pub use self::stats::{Sim, SpaceStats, StepStats};
use self::types::*;
pub use self::types::{
    interacts, Contact, ContactOther, Mover, SpaceSim, StaticBody, StaticBox, LAYER_DEFAULT,
};

#[cfg(test)]
mod layers;

#[cfg(test)]
mod tests;
