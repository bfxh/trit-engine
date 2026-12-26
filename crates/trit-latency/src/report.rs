//! Present policy, percentiles and latency report records.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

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

pub(super) fn nearest_rank(sorted: &[Ns], pct: usize) -> Ns {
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
    /// Frames whose sample arrived after the tick started (late latch).
    pub late_latch_frames: usize,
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
        if self.late_latch_frames > 0 {
            out.push_str(&format!(
                "late latch: {}/{} frames sampled after tick start (input age reads 0 there by design)\n",
                self.late_latch_frames, self.frames
            ));
            out.push_str(
                "  shares are of the frame (tick start to photon); end to end counts from the sample,\n  so it is shorter than the frame by however late the sample arrived\n",
            );
        }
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
        // Share of the frame, not of `end to end`: with a late latch the sample
        // arrives mid-frame, so stage durations legitimately sum past it.
        let total = self.rows.iter().map(|row| row.stats.p50).sum::<Ns>().max(1) as f64;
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
            if self.late_latch_frames > 0 {
                "—"
            } else {
                "100.0%"
            }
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

pub(super) fn csv_row(name: &str, frames: usize, stats: &Percentiles) -> String {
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

pub(super) fn ms(ns: Ns) -> f64 {
    ns as f64 / 1_000_000.0
}
