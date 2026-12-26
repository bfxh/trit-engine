//! Severity, findings, check config, report and health records.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// How bad a finding is. `Error` is "this scene is wrong", `Warning` is "this
/// scene will be wrong under the next tick", `Info` is "someone should look".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Worth knowing, may be intentional.
    Info,
    /// Not wrong yet, but a defect waiting for one more tick.
    Warning,
    /// Wrong now.
    Error,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        })
    }
}

/// One detected problem.
#[derive(Clone, Copy, Debug)]
pub struct Finding {
    /// What was detected.
    pub kind: Kind,
    /// How bad it is.
    pub severity: Severity,
    /// Body the finding is about (for `CameraLow`, the id is 0).
    pub id: u64,
    /// The other body, for pair findings.
    pub other: Option<u64>,
    /// How much: penetration depth, sink depth, distance moved, clearance
    /// shortfall — always a positive millimetre count.
    pub amount_mm: i64,
}

/// Thresholds. Defaults are millimetre values that mean something at human scale;
/// a game with 10 cm props should not reuse the 5 cm float threshold unchanged.
#[derive(Clone, Copy, Debug)]
pub struct CheckConfig {
    /// Ground plane height, millimetres (world up is +y).
    pub ground_mm: i64,
    /// Slack before a body counts as sunk.
    pub sunk_eps_mm: i64,
    /// How far above the ground a body may sit before it counts as floating.
    pub float_mm: i64,
    /// Overlap slack: touching faces are not interpenetration.
    pub overlap_eps_mm: i64,
    /// A tick may move a body up to this many of its own widths before it counts
    /// as tunneling (2 = two body widths per tick is the limit).
    pub tunnel_widths: i64,
    /// Anything moving further than this in one tick is a teleport, whatever its
    /// size.
    pub teleport_mm: i64,
    /// Minimum eye height above the ground: near plane plus a margin.
    pub min_eye_mm: i64,
    /// Above this many bodies the broad phase switches from all pairs to a
    /// uniform grid. Small scenes keep the simpler path on purpose.
    ///
    /// The default was 24 until M1.65; a measured sweep (§5.43) put the real
    /// crossover at ~700 bodies for a dense row, because building the grid costs
    /// more than 20 us until then — 24 made a 131-body audit 13x slower than the
    /// double loop it was supposed to replace. Workload-dependent, so callers
    /// that know their shape may still override it.
    pub grid_min_bodies: usize,
    /// Consecutive ticks without progress before a body counts as stuck.
    ///
    /// 30 at 60 Hz is half a second: long enough that pressing into a wall for
    /// one jump does not trip it, short enough to see a real wedge.
    pub stuck_ticks: u32,
    /// Cap on retained findings; the counters still count everything.
    pub max_findings: usize,
}

impl Default for CheckConfig {
    fn default() -> Self {
        Self {
            ground_mm: 0,
            sunk_eps_mm: 5,
            float_mm: 50,
            overlap_eps_mm: 1,
            tunnel_widths: 2,
            teleport_mm: 5_000,
            min_eye_mm: 300,
            grid_min_bodies: 768,
            stuck_ticks: 30,
            max_findings: 64,
        }
    }
}

/// Findings for one frame, plus what was actually examined.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub(super) bodies: u64,
    pub(super) statics: u64,
    pub(super) possible_pairs: u64,
    pub(super) tested_pairs: u64,
    pub(super) static_pairs: u64,
    pub(super) cross_space_pairs: u64,
    pub(super) suppressed: u64,
    pub(super) findings: Vec<Finding>,
}

impl Report {
    /// Bodies examined.
    pub fn bodies(&self) -> u64 {
        self.bodies
    }

    /// Pieces of level geometry examined.
    pub fn statics(&self) -> u64 {
        self.statics
    }

    /// Pairs the scene has in total, `n * (n - 1) / 2` before any broad phase.
    pub fn possible_pairs(&self) -> u64 {
        self.possible_pairs
    }

    /// Pairs the broad phase actually handed to the narrow phase.
    pub fn tested_pairs(&self) -> u64 {
        self.tested_pairs
    }

    /// Body-versus-geometry tests performed, after the per-space filter.
    pub fn static_pairs(&self) -> u64 {
        self.static_pairs
    }

    /// Pairs skipped because the two bodies live in different spaces.
    ///
    /// Non-zero is not an error, but it means the number is a lower bound: the
    /// engine cannot compare a body in one frame with a body in another without a
    /// transform, and this crate does not own the frame graph.
    pub fn cross_space_pairs(&self) -> u64 {
        self.cross_space_pairs
    }

    /// Findings retained after the cap.
    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    /// Findings dropped by `max_findings`.
    pub fn suppressed(&self) -> u64 {
        self.suppressed
    }

    /// No `Error` or `Warning` finding. `Info` does not make a scene dirty.
    pub fn is_clean(&self) -> bool {
        !self
            .findings
            .iter()
            .any(|f| f.severity >= Severity::Warning)
    }

    /// How many retained findings of `kind`.
    pub fn count(&self, kind: Kind) -> usize {
        self.findings.iter().filter(|f| f.kind == kind).count()
    }

    /// Append a finding produced outside the narrow phase.
    ///
    /// Exists for the world bridge: a static sweep is recorded by the edit that
    /// made it — only the world still has the old box — and is folded in here so
    /// it lands in the same report, under the same cap, as everything else.
    pub fn record(&mut self, finding: Finding, config: &CheckConfig) {
        if self.findings.len() < config.max_findings {
            self.findings.push(finding);
        } else {
            self.suppressed += 1;
        }
    }

    /// One line, for assertions and logs.
    pub fn summary(&self) -> String {
        if self.findings.is_empty() {
            // Geometry only appears in the line when it was examined: a body-only
            // scene keeps the exact wording it had before M1.76, so existing
            // logs and assertions do not silently change meaning.
            let statics = if self.statics > 0 {
                format!(
                    ", {} statics, {} static pairs",
                    self.statics, self.static_pairs
                )
            } else {
                String::new()
            };
            return format!(
                "clean: {} bodies, {} pairs{}, {} cross-space pairs skipped",
                self.bodies, self.tested_pairs, statics, self.cross_space_pairs
            );
        }
        let mut parts = Vec::new();
        let mut kinds: Vec<Kind> = self.findings.iter().map(|f| f.kind).collect();
        kinds.sort_by_key(|k| k.slot());
        kinds.dedup();
        for kind in kinds {
            parts.push(format!("{} x{}", kind.name(), self.count(kind)));
        }
        let mut text = parts.join(", ");
        if self.suppressed > 0 {
            text.push_str(&format!(" (+{} suppressed)", self.suppressed));
        }
        text
    }
}

/// Accumulates findings across frames, so a 240-frame run reports one line instead
/// of 240.
#[derive(Clone, Debug, Default)]
pub struct Health {
    pub(super) frames: u64,
    pub(super) counts: [u64; 13],
    pub(super) worst: [i64; 13],
    pub(super) suppressed: u64,
    pub(super) pairs: u64,
    pub(super) static_pairs: u64,
    pub(super) cross_space: u64,
}

impl Health {
    /// Fold one frame's report in.
    pub fn observe(&mut self, report: &Report) {
        self.frames += 1;
        self.pairs += report.tested_pairs();
        self.static_pairs += report.static_pairs();
        self.cross_space += report.cross_space_pairs();
        self.suppressed += report.suppressed();
        for finding in report.findings() {
            let slot = finding.kind.slot();
            self.counts[slot] += 1;
            self.worst[slot] = self.worst[slot].max(finding.amount_mm);
        }
    }

    /// Frames observed.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Total findings of `kind`.
    pub fn count(&self, kind: Kind) -> u64 {
        self.counts[kind.slot()]
    }

    /// Worst `amount_mm` seen for `kind`.
    pub fn worst(&self, kind: Kind) -> i64 {
        self.worst[kind.slot()]
    }

    /// Total overlap tests performed across all frames.
    pub fn pairs(&self) -> u64 {
        self.pairs
    }

    /// Total body-versus-geometry tests across all frames.
    pub fn static_pairs(&self) -> u64 {
        self.static_pairs
    }

    /// Pairs skipped across all frames.
    pub fn cross_space_pairs(&self) -> u64 {
        self.cross_space
    }

    /// No `Error`/`Warning` kind was ever seen.
    pub fn is_clean(&self) -> bool {
        Kind::ALL
            .iter()
            .all(|kind| kind.severity() == Severity::Info || self.count(*kind) == 0)
    }

    /// One line per offending kind, or "clean".
    pub fn summary(&self) -> String {
        if self.is_clean() {
            return format!(
                "clean over {} frames ({} pair tests, {} cross-space skipped)",
                self.frames, self.pairs, self.cross_space
            );
        }
        let mut parts = Vec::new();
        for kind in Kind::ALL {
            let count = self.count(kind);
            if count > 0 {
                parts.push(format!(
                    "{} x{} (worst {} mm)",
                    kind.name(),
                    count,
                    self.worst(kind)
                ));
            }
        }
        parts.join(", ")
    }
}
