//! Layer L2 — simulation: bodies, contacts, and the response to them.
//!
//! This crate answers "where is everything after one tick, and what did the
//! contact cost". It owns the body table ([`Sim`]), the swept response
//! ([`move_and_slide`], [`Slider`]) and the inelastic momentum exchange on
//! contact. It knows nothing about pixels, frames, cameras or the frame loop:
//! everything here is integer millimetres, and the only thing it reads from the
//! layer below is geometry ([`trit_spatial`]).
//!
//! ```text
//! let mut sim = Sim::new(2_000);
//! sim.space_mut(7).add_static(Aabb::cube([3_000, 250, 0], 250));
//! sim.space_mut(7).add_body(1, Aabb::cube([0, 75, 0], 75), [216_000, 0, 0]);
//! sim.step(8_333_333);                 // one 120 Hz tick
//! assert_eq!(sim.space(7).unwrap().mover(1).unwrap().body().max[0], 2_999);
//! ```
//!
//! Where the boundary is, and why it is a crate and not a module: a renderer
//! must be able to draw a scene without linking the collision solver, and a
//! server must be able to run the solver without linking a renderer. Level
//! tables and layer ownership are in `docs/LAYERS.md`; the tests in
//! `crates/trit-runtime/tests/layers.rs` fail the build if this crate ever
//! grows a dependency upward.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod sim;
mod slide;

pub use sim::{
    interacts, Contact, ContactOther, Mover, Sim, SpaceSim, SpaceStats, StaticBody, StaticBox,
    StepStats, LAYER_DEFAULT,
};
pub use slide::{move_and_slide, LayerFilter, MoveResult, Slider, SKIN_MM};
