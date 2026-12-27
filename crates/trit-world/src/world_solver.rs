//! `tick(dt_ns)`: platform advance, contact solver, spin integration, trigger observation.

use super::*;

mod solver_obb;
mod solver_platform;
mod solver_sphere;
mod solver_spin;
mod solver_static;
mod solver_step;

pub(crate) use solver_obb::ObbWarmManifold;
