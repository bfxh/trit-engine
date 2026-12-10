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

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::error::Error;
use std::fmt;
use std::time::{Duration, Instant};

/// Nanoseconds against an arbitrary monotonic origin.
pub type Ns = u64;

/// Marker points of one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(usize)]
pub enum Marker {
    /// Timestamp of the freshest input sample used to build this frame.
    Input = 0,
    /// World tick starts.
    SimStart = 1,
    /// World tick ends; camera late-latch may still change.
    SimEnd = 2,
    /// Camera matrices finalized and command recording starts.
    SubmitStart = 3,
    /// Command buffers handed to the queue.
    SubmitEnd = 4,
    /// Queue accepted the frame; GPU work may start.
    PresentStart = 5,
    /// Frame flipped to the display (end of scanout for that frame).
    PresentEnd = 6,
}

/// Number of markers in a [`FrameTrace`].
pub const MARKER_COUNT: usize = 7;

impl Marker {
    /// All markers in pipeline order.
    pub const ALL: [Marker; MARKER_COUNT] = [
        Marker::Input,
        Marker::SimStart,
        Marker::SimEnd,
        Marker::SubmitStart,
        Marker::SubmitEnd,
        Marker::PresentStart,
        Marker::PresentEnd,
    ];

    /// Stable short name used in reports.
    pub fn label(self) -> &'static str {
        match self {
            Marker::Input => "input",
            Marker::SimStart => "sim start",
            Marker::SimEnd => "sim end",
            Marker::SubmitStart => "submit start",
            Marker::SubmitEnd => "submit end",
            Marker::PresentStart => "present start",
            Marker::PresentEnd => "present end",
        }
    }

    /// Index into the marker array.
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// One stage between two markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// How stale the input sample already was when the tick started.
    InputAge,
    /// World simulation.
    Sim,
    /// Camera update and frame preparation after the tick.
    Prepare,
    /// Late-latch, command recording, hand-off to the queue.
    Submit,
    /// Everything between hand-off and the GPU actually starting.
    Queue,
    /// Flip and scanout.
    Present,
}

impl Stage {
    /// All stages in pipeline order.
    pub const ALL: [Stage; 6] = [
        Stage::InputAge,
        Stage::Sim,
        Stage::Prepare,
        Stage::Submit,
        Stage::Queue,
        Stage::Present,
    ];

    /// The markers bounding this stage.
    pub fn bounds(self) -> (Marker, Marker) {
        match self {
            Stage::InputAge => (Marker::Input, Marker::SimStart),
            Stage::Sim => (Marker::SimStart, Marker::SimEnd),
            Stage::Prepare => (Marker::SimEnd, Marker::SubmitStart),
            Stage::Submit => (Marker::SubmitStart, Marker::SubmitEnd),
            Stage::Queue => (Marker::SubmitEnd, Marker::PresentStart),
            Stage::Present => (Marker::PresentStart, Marker::PresentEnd),
        }
    }

    /// Stable short name used in reports.
    pub fn label(self) -> &'static str {
        match self {
            Stage::InputAge => "input age",
            Stage::Sim => "sim",
            Stage::Prepare => "prepare",
            Stage::Submit => "submit",
            Stage::Queue => "queue",
            Stage::Present => "present",
        }
    }
}

/// Why a trace was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceError {
    /// A marker is earlier than its predecessor.
    OutOfOrder {
        /// The marker that went backwards.
        later: Marker,
        /// The marker it went behind.
        earlier: Marker,
    },
    /// A marker was never recorded.
    Missing(Marker),
}

impl fmt::Display for TraceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TraceError::OutOfOrder { later, earlier } => {
                write!(
                    f,
                    "marker '{}' is earlier than '{}'",
                    later.label(),
                    earlier.label()
                )
            }
            TraceError::Missing(marker) => {
                write!(f, "marker '{}' was never recorded", marker.label())
            }
        }
    }
}

impl Error for TraceError {}

/// One frame, seven monotonic markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameTrace {
    frame_id: u64,
    t: [Ns; MARKER_COUNT],
}

impl FrameTrace {
    /// Builds a trace after checking that markers are non-decreasing.
    pub fn new(frame_id: u64, t: [Ns; MARKER_COUNT]) -> Result<Self, TraceError> {
        let trace = Self { frame_id, t };
        trace.validate()?;
        Ok(trace)
    }

    /// Monotonic origin this frame should be compared against.
    pub fn frame_id(&self) -> u64 {
        self.frame_id
    }

    /// Timestamp of one marker.
    pub fn at(&self, marker: Marker) -> Ns {
        self.t[marker.index()]
    }

    /// Duration of one stage.
    pub fn stage(&self, stage: Stage) -> Ns {
        let (from, to) = stage.bounds();
        self.at(to).saturating_sub(self.at(from))
    }

    /// Input sample to photon, i.e. the number that matters.
    pub fn end_to_end(&self) -> Ns {
        self.at(Marker::PresentEnd)
            .saturating_sub(self.at(Marker::Input))
    }

    /// Checks that every marker is at least as late as its predecessor.
    pub fn validate(&self) -> Result<(), TraceError> {
        for pair in Marker::ALL.windows(2) {
            let (earlier, later) = (pair[0], pair[1]);
            if self.at(later) < self.at(earlier) {
                return Err(TraceError::OutOfOrder { later, earlier });
            }
        }
        Ok(())
    }
}

/// Presentation settings that decide how many frames may be in flight.
///
/// This is the engine-side half of queue control: whoever owns the swapchain
/// must apply the same numbers (queue depth 1, no vsync queue, late latch on),
/// otherwise the `queue` stage in the report is where it will show up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentPolicy {
    /// Frames the swapchain may queue. Low latency requires exactly 1.
    pub queue_depth: u8,
    /// Vertical sync. Each sync adds at least one frame of wait.
    pub vsync: bool,
    /// Whether the backend picks up camera rotation after command recording.
    pub late_latch: bool,
}

impl PresentPolicy {
    /// The preset this project targets: one frame in flight, no vsync queue.
    pub const LOW_LATENCY: Self = Self {
        queue_depth: 1,
        vsync: false,
        late_latch: true,
    };

    /// Rejects configurations a swapchain cannot honour.
    pub fn validate(self) -> Result<(), PolicyError> {
        if self.queue_depth == 0 {
            return Err(PolicyError::ZeroQueueDepth);
        }
        Ok(())
    }

    /// Whether every low-latency condition holds.
    pub fn is_low_latency(self) -> bool {
        self.queue_depth == 1 && !self.vsync && self.late_latch
    }

    /// Frames of latency this policy can add on top of the frame time.
    pub fn added_frames(self) -> u32 {
        u32::from(self.queue_depth.saturating_sub(1)) + u32::from(self.vsync)
    }
}

impl Default for PresentPolicy {
    fn default() -> Self {
        Self::LOW_LATENCY
    }
}

/// Why a [`PresentPolicy`] was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyError {
    /// A swapchain cannot queue zero frames.
    ZeroQueueDepth,
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PolicyError::ZeroQueueDepth => f.write_str("queue depth must be at least 1"),
        }
    }
}

impl Error for PolicyError {}

/// Nearest-rank percentiles of a sample set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Percentiles {
    /// Number of samples.
    pub count: usize,
    /// Smallest sample.
    pub min: Ns,
    /// Median.
    pub p50: Ns,
    /// 90th percentile.
    pub p90: Ns,
    /// 99th percentile.
    pub p99: Ns,
    /// Largest sample.
    pub max: Ns,
}

impl Percentiles {
    /// Computes percentiles from unsorted samples; `None` when empty.
    pub fn from_samples(samples: &[Ns]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let count = sorted.len();
        Some(Self {
            count,
            min: sorted[0],
            p50: nearest_rank(&sorted, 50),
            p90: nearest_rank(&sorted, 90),
            p99: nearest_rank(&sorted, 99),
            max: sorted[count - 1],
        })
    }
}

fn nearest_rank(sorted: &[Ns], pct: usize) -> Ns {
    let n = sorted.len();
    // ceil(pct/100 * n), clamped to [1, n]
    let rank = (pct * n).div_ceil(100).clamp(1, n);
    sorted[rank - 1]
}

/// One row of a [`LatencyReport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StageRow {
    /// Which stage.
    pub stage: Stage,
    /// Its distribution.
    pub stats: Percentiles,
}

/// Per-stage distribution over a window of frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatencyReport {
    /// Frames included.
    pub frames: usize,
    /// One row per stage, in pipeline order.
    pub rows: Vec<StageRow>,
    /// Input-to-photon distribution.
    pub end_to_end: Percentiles,
}

impl LatencyReport {
    /// Human-readable table. Milliseconds with two decimals.
    pub fn render_text(&self) -> String {
        self.render_text_with_policy(None)
    }

    /// Table plus the presentation policy that produced it.
    ///
    /// Pass the policy the backend actually used: without it a deep queue is
    /// invisible in the table until you compare `queue` against the frame time.
    pub fn render_text_with_policy(&self, policy: Option<PresentPolicy>) -> String {
        let mut out = String::new();
        out.push_str(&format!("latency report — {} frames\n", self.frames));
        if let Some(policy) = policy {
            out.push_str(&format!(
                "policy: queue depth {}, vsync {}, late latch {} — up to {} extra frame(s)\n",
                policy.queue_depth,
                if policy.vsync { "on" } else { "off" },
                if policy.late_latch { "on" } else { "off" },
                policy.added_frames()
            ));
            if !policy.is_low_latency() {
                out.push_str(
                    "warning: not a low-latency policy; the queue stage will carry the difference\n",
                );
            }
        }
        out.push('\n');
        out.push_str(&format!(
            "{:<11}{:>10}{:>10}{:>10}{:>10}{:>11}\n",
            "stage", "p50", "p90", "p99", "max", "p50 share"
        ));
        let total = self.end_to_end.p50.max(1) as f64;
        for row in &self.rows {
            out.push_str(&format!(
                "{:<11}{:>10.2}{:>10.2}{:>10.2}{:>10.2}{:>10.1}%\n",
                row.stage.label(),
                ms(row.stats.p50),
                ms(row.stats.p90),
                ms(row.stats.p99),
                ms(row.stats.max),
                row.stats.p50 as f64 * 100.0 / total
            ));
        }
        out.push_str(&format!(
            "{:<11}{:>10.2}{:>10.2}{:>10.2}{:>10.2}{:>11}\n",
            "end to end",
            ms(self.end_to_end.p50),
            ms(self.end_to_end.p90),
            ms(self.end_to_end.p99),
            ms(self.end_to_end.max),
            "100.0%"
        ));
        out
    }

    /// Machine-readable CSV, milliseconds.
    pub fn render_csv(&self) -> String {
        let mut out = String::from("stage,frames,p50_ms,p90_ms,p99_ms,max_ms\n");
        for row in &self.rows {
            out.push_str(&csv_row(row.stage.label(), self.frames, &row.stats));
        }
        out.push_str(&csv_row("end_to_end", self.frames, &self.end_to_end));
        out
    }
}

fn csv_row(name: &str, frames: usize, stats: &Percentiles) -> String {
    format!(
        "{},{},{:.2},{:.2},{:.2},{:.2}\n",
        name,
        frames,
        ms(stats.p50),
        ms(stats.p90),
        ms(stats.p99),
        ms(stats.max)
    )
}

fn ms(ns: Ns) -> f64 {
    ns as f64 / 1_000_000.0
}

/// Fixed-capacity ring of the most recent traces.
#[derive(Clone, Debug)]
pub struct TraceRing {
    capacity: usize,
    frames: VecDeque<FrameTrace>,
}

impl TraceRing {
    /// Ring holding at most `capacity` frames; zero is treated as one.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            frames: VecDeque::new(),
        }
    }

    /// Pushes a frame, evicting the oldest when full.
    pub fn push(&mut self, trace: FrameTrace) {
        if self.frames.len() == self.capacity {
            self.frames.pop_front();
        }
        self.frames.push_back(trace);
    }

    /// Frames currently retained.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether the ring is empty.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Iterates oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = &FrameTrace> {
        self.frames.iter()
    }

    /// Drops every retained frame.
    pub fn clear(&mut self) {
        self.frames.clear();
    }

    /// Aggregates the retained frames into a report.
    pub fn report(&self) -> LatencyReport {
        let mut per_stage: [Vec<Ns>; 6] = std::array::from_fn(|_| Vec::new());
        let mut end_to_end = Vec::with_capacity(self.frames.len());
        for frame in &self.frames {
            for (slot, stage) in per_stage.iter_mut().zip(Stage::ALL) {
                slot.push(frame.stage(stage));
            }
            end_to_end.push(frame.end_to_end());
        }
        let rows = Stage::ALL
            .into_iter()
            .zip(per_stage)
            .map(|(stage, samples)| StageRow {
                stage,
                stats: Percentiles::from_samples(&samples).unwrap_or_default(),
            })
            .collect();
        LatencyReport {
            frames: self.frames.len(),
            rows,
            end_to_end: Percentiles::from_samples(&end_to_end).unwrap_or_default(),
        }
    }
}

impl Default for TraceRing {
    fn default() -> Self {
        Self::new(1024)
    }
}

/// Records markers for the frame currently in flight.
#[derive(Debug)]
pub struct FrameClock {
    origin: Instant,
    frame_id: u64,
    marks: [Option<Instant>; MARKER_COUNT],
}

impl FrameClock {
    /// Clock whose origin is now.
    pub fn new() -> Self {
        Self::with_origin(Instant::now())
    }

    /// Clock sharing an existing origin, e.g. one captured at process start.
    pub fn with_origin(origin: Instant) -> Self {
        Self {
            origin,
            frame_id: 0,
            marks: [None; MARKER_COUNT],
        }
    }

    /// Starts a new frame and clears previous marks.
    pub fn frame(&mut self, frame_id: u64) {
        self.frame_id = frame_id;
        self.marks = [None; MARKER_COUNT];
    }

    /// Records a marker at `Instant::now()`.
    pub fn mark(&mut self, marker: Marker) {
        self.marks[marker.index()] = Some(Instant::now());
    }

    /// Records a marker at an explicit time; used by replay and tests.
    pub fn mark_at(&mut self, marker: Marker, at: Instant) {
        self.marks[marker.index()] = Some(at);
    }

    /// Records a marker `offset` after the origin; used by replay and tests.
    pub fn mark_after(&mut self, marker: Marker, offset: Duration) {
        self.marks[marker.index()] = Some(self.origin + offset);
    }

    /// Current frame id.
    pub fn frame_id(&self) -> u64 {
        self.frame_id
    }

    /// Converts the marks into a validated trace and clears them.
    pub fn finish(&mut self) -> Result<FrameTrace, TraceError> {
        let mut t = [0; MARKER_COUNT];
        for marker in Marker::ALL {
            let at = self.marks[marker.index()].ok_or(TraceError::Missing(marker))?;
            t[marker.index()] = at.saturating_duration_since(self.origin).as_nanos() as u64;
        }
        self.marks = [None; MARKER_COUNT];
        FrameTrace::new(self.frame_id, t)
    }
}

impl Default for FrameClock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace(frame_id: u64, t: [Ns; MARKER_COUNT]) -> FrameTrace {
        FrameTrace::new(frame_id, t).expect("monotonic markers")
    }

    #[test]
    fn stages_sum_to_end_to_end() {
        let frame = trace(1, [0, 100, 400, 450, 500, 900, 1000]);
        assert_eq!(frame.stage(Stage::InputAge), 100);
        assert_eq!(frame.stage(Stage::Sim), 300);
        assert_eq!(frame.stage(Stage::Prepare), 50);
        assert_eq!(frame.stage(Stage::Submit), 50);
        assert_eq!(frame.stage(Stage::Queue), 400);
        assert_eq!(frame.stage(Stage::Present), 100);
        let sum: Ns = Stage::ALL.into_iter().map(|s| frame.stage(s)).sum();
        assert_eq!(sum, frame.end_to_end());
    }

    #[test]
    fn out_of_order_marker_is_rejected() {
        let error = FrameTrace::new(1, [0, 100, 400, 350, 500, 900, 1000]).unwrap_err();
        assert_eq!(
            error,
            TraceError::OutOfOrder {
                later: Marker::SubmitStart,
                earlier: Marker::SimEnd,
            }
        );
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let stats = Percentiles::from_samples(&[4, 1, 3, 2]).unwrap();
        assert_eq!(stats.count, 4);
        assert_eq!(stats.min, 1);
        assert_eq!(stats.p50, 2);
        assert_eq!(stats.p90, 4);
        assert_eq!(stats.p99, 4);
        assert_eq!(stats.max, 4);
        assert!(Percentiles::from_samples(&[]).is_none());
    }

    #[test]
    fn ring_keeps_the_newest_frames() {
        let mut ring = TraceRing::new(3);
        for id in 0..5 {
            ring.push(trace(id, [0, 1, 2, 3, 4, 5, 6]));
        }
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.iter().next().map(FrameTrace::frame_id), Some(2));
        assert_eq!(ring.report().frames, 3);
    }

    #[test]
    fn report_renders_all_stages_and_csv_rows() {
        let mut ring = TraceRing::new(8);
        ring.push(trace(
            0,
            [
                0, 1_000_000, 2_000_000, 3_000_000, 4_000_000, 5_000_000, 6_000_000,
            ],
        ));
        let report = ring.report();

        let text = report.render_text();
        assert!(text.contains("input age"));
        assert!(text.contains("queue"));
        assert!(text.contains("end to end"));

        let csv = report.render_csv();
        assert_eq!(csv.lines().count(), 1 + Stage::ALL.len() + 1);
        assert!(csv.starts_with("stage,frames,p50_ms,p90_ms,p99_ms,max_ms\n"));
        assert!(csv.contains("end_to_end,1,6.00"));
    }

    #[test]
    fn present_policy_flags_extra_frames() {
        assert!(PresentPolicy::default().is_low_latency());
        assert_eq!(PresentPolicy::default().added_frames(), 0);
        assert_eq!(PresentPolicy::default().validate(), Ok(()));

        let deep = PresentPolicy {
            queue_depth: 3,
            vsync: true,
            late_latch: false,
        };
        assert!(!deep.is_low_latency());
        assert_eq!(deep.added_frames(), 3);
        assert_eq!(deep.validate(), Ok(()));

        let zero = PresentPolicy {
            queue_depth: 0,
            ..PresentPolicy::LOW_LATENCY
        };
        assert_eq!(zero.validate(), Err(PolicyError::ZeroQueueDepth));
    }

    #[test]
    fn report_warns_when_policy_is_not_low_latency() {
        let mut ring = TraceRing::new(4);
        ring.push(trace(0, [0, 1, 2, 3, 4, 5, 6]));
        let report = ring.report();

        let quiet = report.render_text_with_policy(Some(PresentPolicy::LOW_LATENCY));
        assert!(quiet.contains("queue depth 1"));
        assert!(!quiet.contains("warning:"));

        let loud = report.render_text_with_policy(Some(PresentPolicy {
            queue_depth: 2,
            ..PresentPolicy::LOW_LATENCY
        }));
        assert!(loud.contains("warning:"));
    }

    #[test]
    fn clock_builds_a_trace_from_offsets() {
        let mut clock = FrameClock::new();
        clock.frame(7);
        for (marker, offset_ms) in [
            (Marker::Input, 0),
            (Marker::SimStart, 2),
            (Marker::SimEnd, 4),
            (Marker::SubmitStart, 5),
            (Marker::SubmitEnd, 6),
            (Marker::PresentStart, 7),
            (Marker::PresentEnd, 14),
        ] {
            clock.mark_after(marker, Duration::from_millis(offset_ms));
        }
        let frame = clock.finish().unwrap();
        assert_eq!(frame.frame_id(), 7);
        assert_eq!(frame.end_to_end(), 14_000_000);
        assert_eq!(frame.stage(Stage::Queue), 1_000_000);
    }

    #[test]
    fn clock_reports_missing_markers() {
        let mut clock = FrameClock::new();
        clock.frame(1);
        clock.mark_after(Marker::Input, Duration::from_millis(1));
        assert_eq!(
            clock.finish().unwrap_err(),
            TraceError::Missing(Marker::SimStart)
        );
    }
}
