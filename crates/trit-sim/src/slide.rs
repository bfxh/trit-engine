//! Moving a box through a static world without going through it.
//!
//! `sweep_toi` answers "when would this step first touch something". This module
//! is what a game does with that answer: stop at the contact, throw away the part
//! of the motion the surface ate, and spend the rest sliding along it. A step that
//! is several times the body's width is fine — the box is never advanced past the
//! first thing in its way.
//!
//! ```text
//! let mut grid = Grid::new(2_000);
//! grid.insert(Aabb::cube([2_000, 500, 0], 500));   // a wall
//! let moved = move_and_slide(&grid, Aabb::cube([0, 500, 0], 300), [1_800, 0, 900], 4);
//! // x is blocked by the wall, z still travels
//! ```
//!
//! Only axis-aligned boxes, only translation, no rotation, no moving obstacles, no
//! restitution or friction: this is the smallest thing that makes a character stop
//! at a wall instead of ending up behind it.

use trit_spatial::{sweep_toi, Aabb, Capsule, Grid, Ray, Shape};

use crate::sim::{capsule_capsule_distance, capsule_capsule_toi, StaticBody};

mod box_shape;
mod capsule;
mod helpers;
mod types;

use self::box_shape::*;
use self::capsule::*;
pub(crate) use self::capsule::{capsule_box, capsule_toi, static_gap};
use self::helpers::*;
use self::types::*;
pub use self::types::{move_and_slide, LayerFilter, MoveResult, Slider, SKIN_MM};

#[cfg(test)]
mod tests;
