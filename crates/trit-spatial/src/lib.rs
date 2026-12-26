//! **L1 · geometry and space** — boxes, grid, frustum, rays, sweep. Shared by both branches: the solver and the renderer may both use it, and it uses neither.
//!
//! Space, cheaply: axis-aligned boxes, a uniform grid that turns "every pair" into
//! "pairs that share a cell", and a conservative frustum test.
//!
//! The engine had none of this. `trit-check` compared every body with every other
//! body (O(n²), fine for eleven cubes, hopeless for a thousand props) and the
//! rasterizer projected every instance whether or not it could appear on screen.
//! Both are the same missing piece: a way to ask "which things are near this one"
//! without walking the whole list.
//!
//! Three answers live here, and they are deliberately different in strength:
//!
//! - [`Grid`] gives **candidates**: boxes that share at least one cell. Cheap, no
//!   false negatives, and plenty of false positives — the caller still runs an
//!   exact overlap test. One uniform cell size for everything is the price; a big
//!   box spanning many cells bloats every list it touches, which is why the cell
//!   size is a constructor argument rather than a constant.
//! - [`Frustum`] gives **a conservative yes/no** on visibility: it says "no" only
//!   when all eight corners are outside the *same* plane. A box that misses the
//!   frustum by straddling two planes can slip through as "visible" — that costs a
//!   draw call, never a hole in the picture. When the two goals conflict, this one
//!   errs toward drawing.
//! - `Aabb` operations are integer millimetres, matching the rest of the engine, so
//!   "did these two overlap" has one answer on every platform. The frustum test is
//!   `f32` because it starts from the same yaw/pitch/fov floats the renderer uses.
//!
//! Nothing here allocates per query except the returned vectors; the grid owns its
//! cells and is meant to be rebuilt when the set of bodies changes, not mutated per
//! frame. §5.29 has the measured numbers for both claims.

#![deny(missing_docs)]

use std::collections::{HashMap, HashSet};

mod aabb;
mod capsule;
mod frustum;
mod grid;
mod ray;

pub use self::aabb::{Aabb, AabbM};
pub use self::capsule::{Capsule, Shape};
pub use self::frustum::Frustum;
pub use self::grid::Grid;
pub use self::ray::{sweep_toi, sweep_toi_axis, Ray};

#[cfg(test)]
mod tests;
