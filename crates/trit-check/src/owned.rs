//! Checking the world the loop owns (`trit-world`).
//!
//! `trit-check` grew up on a caller-built body list ([`check`]); once the loop
//! owns a [`World`](trit_world::World) that list no longer exists anywhere but
//! inside the runtime. This module is the one-way bridge: world in, the same
//! [`Report`] out.
//!
//! Two ways to call it:
//!
//! - [`check_world`] / [`bodies_of`] — stateless, one report, allocates a body
//!   list per call. Fine for tests and one-off audits.
//! - [`Checker`] — keeps the body list, the last report and the health history;
//!   can check the whole world ([`Checker::observe`]) or **one zone per frame**
//!   ([`Checker::observe_next`]), so the steady-state cost is one zone and the
//!   coverage is complete after one cycle. This is the "watchdog" shape: every
//!   frame pays a slice, no frame pays the audit.
//!
//! The third mode is a **gate** on one tick: [`Gate::observe`] reads the solver's
//! own counters ([`trit_world::ZoneSolve`]) next to the geometry the tick left
//! behind. That is the difference between "clean because nothing happened" and
//! "clean because the solver quietly fixed it" — the checker alone cannot tell
//! those apart.
//!
//! Two things the bridge has to be honest about:
//!
//! - **Zone ids become spaces.** A body's `space` is its zone, so two zones at the
//!   same coordinates are counted as cross-space pairs, not interpenetration.
//! - **Boxes are folded, capsules are not.** A world box carries three half-extents;
//!   the adapter keeps the smallest one, so a thin slab is checked as the cube that
//!   fits inside it. That under-reports a box overlap rather than inventing one.
//!   A capsule keeps its `Shape::Capsule`, and the narrow phase uses the rounded
//!   segment instead of the envelope. Level geometry does **not** go through the
//!   box folding (M1.76): a static keeps its own three-axis box.

use trit_world::{World, WorldSet, Zone, ZoneSolve};

use crate::{
    check_bounded, Body, Bounds, Camera, CheckConfig, Health, Kind, Point, Report, StaticBody,
};

mod gate;
mod gate_api;
mod gate_query;
mod scene_source;
mod world_check;

use self::gate::*;
pub use self::gate::{Gate, GateVerdict, SceneGate, ZoneGate};
pub use self::scene_source::SceneSource;
use self::world_check::*;
pub use self::world_check::{bodies_of, bounds_of, check_world, statics_of, Checker};

#[cfg(test)]
mod tests;
