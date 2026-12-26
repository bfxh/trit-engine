//! **L1 · contract** — engine → view: the snapshot the renderer is allowed to see, and the backend it talks to.
//!
//! D-03 adapter: engine -> LSSMJ view contract.
//!
//! Canonical view types live in `lssmj-view` (LSSMJ). This crate only maps
//! kernel `WorldPos` to camera-relative `InstanceView` and builds
//! `SceneFrame`; it must not define a second view contract. Since `view-api/1`
//! the exact box / capsule is carried in [`InstanceView::shape`]. The legacy
//! [`shape_hint`] bits in `flags` are still populated for backends that have not
//! moved to the shape slot, but the shape slot wins when both are present.
//!
//! Boundary:
//! - engine owns `WorldSnapshot`, tick, physics, replay hash;
//! - LSSMJ owns `ViewSnapshot` / `SceneFrame` / `FrameOutput` / input;
//! - this adapter is the only engine-side bridge.

#![forbid(unsafe_code)]

mod camera_feel;
mod predict;
mod predict_eval;
pub mod shape_hint;
mod warp;
mod warp_cpu;

use std::error::Error;
use std::fmt;

use trit_kernel::prelude::*;

pub use camera_feel::{
    evaluate as evaluate_feel, input_age_ms, tracking_lag_continuous_ms, tracking_lag_ms,
    FeelReport, Filter, InputAge, Trace, DEFAULT_SENSITIVITY_DEG_PER_PX,
};
pub use lssmj_view::{
    interpolate, interpolate_rotation, AssetId, CameraState, EntityId, FrameOutput, HitEntry,
    InputEvent, InputKind, InstanceView, PointerSample, SceneFrame, ShapeView, UiItem, ViewBackend,
    ViewError, ViewSnapshot, VIEW_API_VERSION,
};
pub use predict::{PosePredictor, PoseSample, PredictionPolicy};
pub use predict_eval::{
    default_motions, degrees_to_px, evaluate, EvalConfig, Motion, MotionReport, Residual,
};
pub use warp::{DepthWarp, WarpPlan, WarpSource};
pub use warp_cpu::{
    fill_holes, warp_frame, DepthFrame, FillStats, FrameError, Hole, HoleFill, WarpedFrame,
};

mod adapter;
mod camera;
mod hash_backend;
mod types;

pub use self::adapter::{CameraPoll, ViewAdapter};
use self::camera::*;
pub use self::camera::{CameraDrive, CameraDriveState, CameraPose, SMOOTHING_REFERENCE_HZ};
pub use self::hash_backend::HashBackend;
use self::types::*;
pub use self::types::{AdapterError, InstanceSpec, ShapeSpec};

#[cfg(test)]
mod tests;
