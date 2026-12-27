//! **L2 · world** — the thing the loop owns: zones, bodies, statics and grids.
//!
//! Until now the *caller* owned the world: a demo kept its body list, rebuilt its
//! grid, called the solver, and only then handed the frame loop a list of
//! instances. That works for one demo and fails for an engine, because "which
//! scene is the camera in", "who rebuilds the broad phase" and "what does the
//! renderer get" end up spread across the caller.
//!
//! [`World`] is that ownership moved down one layer:
//!
//! - **Zones are scenes.** Each zone has its own statics, bodies and grid; zones
//!   never see each other. Zone ids are the caller's, created on first use.
//! - **The grid is rebuilt, not patched.** Bodies move every tick, and a stale
//!   broad phase is a wrong answer that looks like a physics bug; rebuilding is
//!   the same trade the view adapter already made for its frame snapshot (§5.29 measured the
//!   cost).
//! - **The world does not know what a frame is.** No frame snapshot, no draw
//!   instance, no clock: `tick(dt_ns)` in, [`Body`]s out, and the loop above
//!   decides what to draw.
//!
//! What it does *not* own: rendering, input, the frame clock, or persistence.
//! Those are the layers above and below.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::HashMap;

mod angular;
mod body_math;
mod events;
mod fields;
mod joints;
mod level_pack;
mod obb;
mod obb_queries;
mod platform;
mod rotating_cast;
mod scene_file;
mod set;
mod sleep;
mod sweep;
mod sweep_math;
mod types;
mod world_bodies;
mod world_casts;
mod world_platforms;
mod world_queries;
mod world_solver;
mod world_statics;

pub use level_pack::{Asset, LevelPack, PackError, PackMeta};
pub use obb::{box_box_obb_contact, box_box_obb_manifold, ObbContact, ObbManifold};
pub use scene_file::{SceneError, SCENE_VERSION};

pub use trit_sim::{interacts, Contact, ContactOther, StaticBody, StaticBox, LAYER_DEFAULT};
use trit_sim::{Sim, SpaceStats, StepStats};
use trit_spatial::{sweep_toi, Grid};
pub use trit_spatial::{Aabb, Capsule, Ray, Shape};

use self::angular::*;
pub use self::body_math::ZoneSolve;
use self::body_math::*;
use self::events::*;
pub use self::events::{
    ContactEvent, ContactPhase, StaticSweep, Trigger, TriggerEvent, TriggerPhase, WorldStats,
};
pub use self::fields::{FieldKind, FieldSpec, WindField, WorldField};
pub use self::joints::{
    JointKind, WorldJoint, WorldJointMotor, WorldJointSettings, MAX_AXIS_MICRO,
    MAX_SPRING_DAMPING_NS_M, MAX_SPRING_STIFFNESS_N_M,
};
use self::platform::*;
pub use self::platform::{Platform, StuckBody, RIDE_SKIN_MM};
pub use self::set::{SetStats, WorldSet};
pub use self::sleep::{SLEEP_ANGULAR_SPEED_MRAD_S, SLEEP_LINEAR_SPEED_MM_S, SLEEP_TICKS};
use self::sweep::*;
pub use self::types::{
    combine_friction_permille, Body, HitTarget, RayHit, World, Zone, ZoneOverlap,
    DEFAULT_BODY_FRICTION_PERMILLE, DEFAULT_STATIC_FRICTION_PERMILLE,
    DEFAULT_STATIC_ROLLING_GRIP_PERMILLE, IDENTITY_ORIENTATION_Q30, MAX_BODY_FRICTION_PERMILLE,
    MAX_BODY_SPIN_MRAD_S, QUAT_ONE,
};

#[cfg(test)]
mod tests;
