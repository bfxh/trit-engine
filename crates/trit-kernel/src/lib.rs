//! **L0 · foundation** — frames, world coordinates, zones. No IO, no render, no OS.
//!
//! TRIT Engine M0 kernel.
//!
//! Scope:
//! - hierarchical frames and integer-millimetre world positions;
//! - camera-relative render conversion;
//! - nested zones with deterministic point lookup;
//! - fixed-step world time and explicit errors.
//!
//! Explicitly not in M0: renderer, physics, BVH, networking, mods, assets.

#![forbid(unsafe_code)]

pub mod error;
pub mod frame;
pub mod id;
pub mod math;
pub mod time;
pub mod world;
pub mod zone;

pub use error::KernelError;
pub use frame::{Frame, FrameGraph, FrameKind, OriginRebase};
pub use id::{AuthorityId, FrameId, ZoneId};
pub use math::{FrameTransform, Quat, Vec3Mm};
pub use time::{Tick, WorldTime};
pub use world::{ResolvedWorldPos, WorldPos};
pub use zone::{SimulationLevel, Zone, ZoneBounds, ZoneGraph, ZoneHit, ZoneTransition};

pub mod prelude {
    pub use crate::{
        AuthorityId, FrameGraph, FrameId, FrameKind, FrameTransform, KernelError, Quat,
        ResolvedWorldPos, SimulationLevel, Tick, Vec3Mm, WorldPos, WorldTime, ZoneBounds,
        ZoneGraph, ZoneHit, ZoneId, ZoneTransition,
    };
}
