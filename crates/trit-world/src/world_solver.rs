//! `tick(dt_ns)`: platform advance, contact solver, spin integration, trigger observation.
//!
//! Split out of `lib.rs` in round 106; `impl World` blocks merge, callers are unchanged.

use super::*;

mod solver_platform;
mod solver_sphere;
mod solver_spin;
mod solver_static;
mod solver_step;
