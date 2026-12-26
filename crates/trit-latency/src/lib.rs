//! **L0 · instrumentation** — markers, ring buffer, percentiles. Counts time; knows nothing that produces it.
//!
//! Latency instrumentation for the input -> camera -> photon path.
//!
//! One [`FrameTrace`] carries seven monotonic markers per presented frame and
//! turns them into six stage durations. [`TraceRing`] keeps the last N frames;
//! [`LatencyReport`] renders p50/p90/p99 per stage.
//!
//! Stage order, all measured against the same monotonic origin:
//!
//! ```text
//! Input ──> SimStart ──> SimEnd ──> SubmitStart ──> SubmitEnd ──> PresentStart ──> PresentEnd
//!    input age  │   sim    │  prepare  │   submit    │    queue      │    present
//! ```
//!
//! `queue` is the one to watch: every extra frame in flight lands there and
//! multiplies by the frame time. This crate is dependency-free, allocation-light
//! and never touches the GPU, so it can run in the frame loop, in tests, and in
//! a replay harness.
//!
//! # One clock axis
//!
//! [`FrameTrace`] stores every marker as [`Ns`], and the first one comes from
//! outside the process: `PointerSample::sample_ns`. [`TimeBase`] turns the
//! process's [`Instant`] into that same host axis, so `input age` measures the
//! sample's real staleness instead of the moment the loop noticed it.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::time::{Duration, Instant};

mod clock;
mod report;
mod trace;
mod types;

pub use self::clock::{FrameClock, TimeBase};
pub use self::report::{LatencyReport, Percentiles, PolicyError, PresentPolicy, StageRow};
pub use self::trace::{FrameTrace, TraceRing};
pub use self::types::{Marker, Ns, Stage, TraceError, MARKER_COUNT};

#[cfg(test)]
mod tests;
