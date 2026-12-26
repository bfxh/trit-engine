//! **L4 · presentation** — turns a `SceneFrame` into pixels. Knows no bodies, no ticks, no loop.
//!
//! A reference rasterizer that implements [`ViewBackend`]: submit a `SceneFrame`,
//! get real pixels back.
//!
//! Everything up to this crate submitted to `HashBackend`, which mixes the frame
//! into a `u64` — enough to prove the loop hands over the right numbers, not
//! enough to prove the numbers *mean* anything. This backend does the actual
//! work: camera basis, perspective projection, z-buffered rasterization, a
//! procedural sky and ground. The loop cannot tell the difference; the output is
//! an RGBA image instead of a hash.
//!
//! Deliberate limits, because this is a reference and not a renderer worth
//! optimizing:
//!
//! - No GPU, no swapchain: one `submit` writes one framebuffer and measures how
//!   long it took, which is exactly what the `submit` stage of the latency budget
//!   needs to know. The rasterizer itself stays single-threaded; running it off
//!   the loop thread is [`RenderThread`]'s job, not its own.
//! - Instances carry a position and, for spheres, a rotation. A box hint draws
//!   its real three-axis half extents, a capsule hint draws a tessellated
//!   capsule, and an unhinted instance falls back to the asset-sized cube. A
//!   floating-sphere marker makes a rolling sphere visibly rotate. Enough to see
//!   motion, occlusion and interpolation, not a production mesh.
//! - No clipping: a triangle with any vertex behind `near` is dropped. Cubes
//!   clipping the camera pop out instead of being cut.
//! - UI is not composed and no hit testing happens here — `FrameOutput::hits` is
//!   empty, because the backend never sees the pointer.
//!
//! The ground is anchored to *world* space, but the view contract is
//! camera-relative by design (`InstanceView::transform_m` is already relative to
//! the camera). A real renderer gets the camera's world transform from the game
//! world, not from the frame, so this backend takes it out of band through
//! [`Swrast::set_world_anchor`].

#![forbid(unsafe_code)]

mod thread;

pub use thread::{now_ns, FrameSink, Handoff, RenderThread, RenderedFrame, ThreadStats};

use std::f32::consts::PI;
use std::io::{self, Write};
use std::time::Instant;

use trit_spatial::{AabbM, Frustum};
use trit_view_adapter::{shape_hint, FrameOutput, SceneFrame, ShapeView, ViewBackend, ViewError};

mod geometry;
mod render;

use self::geometry::*;
pub use self::render::{RenderStats, Swrast, EYE_M, FAR_M, NEAR_M};

#[cfg(test)]
mod tests;
