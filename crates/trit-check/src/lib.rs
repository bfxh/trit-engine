//! **L3 · inspection** — looks at positions after the fact and reports what is wrong. Reads the world; never moves it.
//!
//! Scene health checks: what a game must notice before the player does.
//!
//! A frame that renders is not the same as a frame that is correct. Cubes sink a
//! few centimetres into the ground after a bad spawn, two props end up in the same
//! place after a merge, a fast mover skips through a wall because nothing swept it,
//! the camera drops under its near plane and the world turns inside out. None of
//! that shows up in a hash, a frame time, or a pixel diff — they are all *valid*
//! frames of an *invalid* scene.
//!
//! So this crate looks at positions, not pixels. It answers questions with
//! millimetre integers, takes no dependencies, and is meant to be called in debug
//! builds on the instance list the frame was built from:
//!
//! ```text
//! let report = trit_check::check(&bodies, Some(&camera), &CheckConfig::default());
//! debug_assert!(report.is_clean(), "{}", report.summary());
//! ```
//!
//! Checks, and why each one exists:
//!
//! - **interpenetration** — two bodies share volume. Boxes use the cube overlap;
//!   capsules use the distance from the vertical segment, so an envelope overlap
//!   at a rounded corner is not a finding. Visually the worst of the set:
//!   z-fighting where they meet, and one of them is inside geometry the player
//!   cannot see, which usually means the spawn or the merge is wrong.
//! - **static-overlap** — a body shares volume with level geometry instead of
//!   another body. Separate kind because the answer is different: the wall will
//!   not move, so a body found inside it is either a spawn point nobody checked or
//!   a level that loaded around a player. This is the "穿模" a checker that only
//!   knows bodies cannot see at all — the scene looks empty next to the wall.
//! - **static-pass-through** — the body ended the tick on the far side of a wall
//!   with no overlap at either end. Same idea as `pass-through`, against geometry.
//! - **sunk** — the box bottom is under the ground plane. Cheapest possible
//!   regression: it survives every replay and every hash, and it is invisible until
//!   someone walks to that corner.
//! - **floating** — bottom well above the ground with no support concept here, so
//!   it is `Info`, not `Error`: plenty of legitimate things float, and the engine
//!   has no idea which.
//! - **tunneling** — one tick moved the body further than its own width, so an
//!   unswept move can pass through a wall between two samples. Nothing in this
//!   engine sweeps yet, which is exactly why the check reports it.
//! - **teleport** — a bigger jump than any gameplay should produce (bad frame id
//!   arithmetic, a reset that did not reset, a lerp fed a stale position).
//! - **camera clearance** — the eye is closer to the ground than the near plane
//!   allows. The rasterizer will happily draw a world that looks like it flipped.
//!
//! What is deliberately *not* here: NaN checks. Positions are integer millimetres
//! (`i64`), so a non-finite value cannot be represented in this engine — that class
//! of bug is ruled out by the type, not by a check. Rotation is also out of scope:
//! boxes are treated as axis-aligned and symmetric (`half_mm` on all three axes),
//! matching what the reference rasterizer draws. Capsules are vertical only, the
//! same contract as the solver. A rotated mesh needs OBB/SAT and belongs with the
//! asset that knows its orientation.
//!
//! Cost is O(n²) over bodies inside one reference space, with an early out on the
//! x axis. At the scene sizes this engine builds (tens of instances) it is a few
//! microseconds per frame; a real engine with thousands of props needs a broad
//! phase (grid, BVH) before this becomes usable, and §5.28 records the measured
//! numbers so that claim is not just a guess.

use std::fmt;

use trit_spatial::{sweep_toi, Aabb, Capsule, Grid, Shape};
use trit_world::interacts;

mod inspector;
mod owned;
mod scene;
pub use inspector::{FrameInspection, InspectionMode, Inspector};
pub use owned::{
    bodies_of, bounds_of, check_world, statics_of, Checker, Gate, GateVerdict, SceneGate,
    SceneSource, ZoneGate,
};
pub use scene::{Scene, World, WorldFinding, WorldKind, WorldReport};
/// Several worlds ticked as one game tick.
pub use trit_world::WorldSet;
/// The solver counters a zone's verdict was judged against.
pub use trit_world::ZoneSolve;

mod check;
mod depth;
mod report;
mod sweep;
mod types;

pub use self::check::{check, check_bounded, check_with};
use self::depth::*;
pub use self::report::{CheckConfig, Finding, Health, Report, Severity};
use self::sweep::*;
pub use self::types::{Body, Bounds, Camera, Kind, Point, StaticBody};

#[cfg(test)]
mod tests;
