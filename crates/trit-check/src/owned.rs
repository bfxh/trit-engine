//! Checking the world the loop owns (`trit-world`).
//!
//! `trit-check` grew up on a caller-built body list ([`check`]); once the loop
//! owns a [`World`](trit_world::World) that list no longer exists anywhere but
//! inside the runtime. This module is the one-way bridge: world in, the same
//! [`Report`] out.
//!
//! Two ways to call it:
//!
//! - [`check_world`] / [`bodies_of`] — stateless, one report, allocates a body
//!   list per call. Fine for tests and one-off audits.
//! - [`Checker`] — keeps the body list, the last report and the health history;
//!   can check the whole world ([`Checker::observe`]) or **one zone per frame**
//!   ([`Checker::observe_next`]), so the steady-state cost is one zone and the
//!   coverage is complete after one cycle. This is the "watchdog" shape: every
//!   frame pays a slice, no frame pays the audit.
//!
//! The third mode is a **gate** on one tick: [`Gate::observe`] reads the solver's
//! own counters ([`WorldStats::solver`]) next to the geometry the tick left
//! behind. That is the difference between "clean because nothing happened" and
//! "clean because the solver quietly fixed it" — the checker alone cannot tell
//! those apart.
//!
//! Two things the bridge has to be honest about:
//!
//! - **Zone ids become spaces.** A body's `space` is its zone, so two zones at the
//!   same coordinates are counted as cross-space pairs, not interpenetration.
//! - **`trit-check` is cube-only.** A world body carries three half-extents; the
//!   adapter keeps the smallest one, so a thin slab is checked as the cube that
//!   fits inside it. That under-reports an overlap rather than inventing one, and
//!   it is a real limitation, not a rounding detail.

use trit_world::{World, WorldStats, Zone};

use crate::{check, Body, Camera, CheckConfig, Health, Kind, Point, Report};

/// The check bodies behind a world, in zone order.
///
/// Allocates; call it once per frame at most. The opposite direction (writing the
/// checked positions back into the world) does not exist on purpose — the checker
/// observes.
pub fn bodies_of(world: &World) -> Vec<Body> {
    let mut bodies = Vec::with_capacity(world.body_count());
    for zone in world.zones() {
        push_zone(zone, &mut bodies);
    }
    bodies
}

/// Run the whole check set over an owned world.
pub fn check_world(world: &World, camera: Option<&Camera>, config: &CheckConfig) -> Report {
    check(&bodies_of(world), camera, config)
}

/// A checker that keeps its scratch and its history.
///
/// `observe` audits everything, `observe_next` audits one zone and advances a
/// cursor — with `z` zones, `z` consecutive calls cover the whole world, and a
/// defect in one zone is seen on that zone's turn, at the latest one cycle later.
/// The body list is reused, so a steady-state watchdog run does not allocate one
/// per frame (the reported findings still live in a fresh [`Report`]).
#[derive(Debug, Default)]
pub struct Checker {
    scratch: Vec<Body>,
    report: Report,
    health: Health,
    cursor: usize,
    zone_checks: u64,
    full_sweeps: u64,
    cycles: u64,
}

impl Checker {
    /// An empty checker; the body scratch grows to the first world it sees.
    pub fn new() -> Self {
        Self::default()
    }

    /// Audit the whole world in one call.
    pub fn observe(
        &mut self,
        world: &World,
        camera: Option<&Camera>,
        config: &CheckConfig,
    ) -> &Report {
        self.scratch.clear();
        for zone in world.zones() {
            push_zone(zone, &mut self.scratch);
        }
        self.report = check(&self.scratch, camera, config);
        self.health.observe(&self.report);
        self.zone_checks += world.zones().len() as u64;
        self.full_sweeps += 1;
        self.cycles += 1;
        self.cursor = 0;
        &self.report
    }

    /// Audit one zone by index (creation order). The camera is the caller's
    /// business here: pass it only when the zone is the one that closes a cycle.
    pub fn observe_zone(
        &mut self,
        world: &World,
        index: usize,
        camera: Option<&Camera>,
        config: &CheckConfig,
    ) -> &Report {
        self.scratch.clear();
        if let Some(zone) = world.zones().get(index) {
            push_zone(zone, &mut self.scratch);
        }
        self.report = check(&self.scratch, camera, config);
        self.health.observe(&self.report);
        self.zone_checks += 1;
        &self.report
    }

    /// Audit the next zone in the rotation and advance the cursor.
    ///
    /// The camera check runs once per cycle, on the zone that starts it — a
    /// camera is not part of any zone, so repeating it every zone would multiply
    /// the finding by the zone count.
    pub fn observe_next(
        &mut self,
        world: &World,
        camera: Option<&Camera>,
        config: &CheckConfig,
    ) -> &Report {
        let zones = world.zones().len();
        if zones == 0 {
            self.report = Report::default();
            return &self.report;
        }
        let index = self.cursor % zones;
        self.observe_zone(world, index, if index == 0 { camera } else { None }, config);
        self.cursor = (index + 1) % zones;
        if self.cursor == 0 {
            self.cycles += 1;
        }
        &self.report
    }

    /// Folded history of every report this checker produced.
    pub fn health(&self) -> &Health {
        &self.health
    }

    /// The most recent report.
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// Capacity of the reused body list — the "does it allocate per frame" knob.
    pub fn scratch_capacity(&self) -> usize {
        self.scratch.capacity()
    }

    /// Zones audited since creation.
    pub fn zone_checks(&self) -> u64 {
        self.zone_checks
    }

    /// Whole-world audits.
    pub fn full_sweeps(&self) -> u64 {
        self.full_sweeps
    }

    /// Complete coverages (a whole-world audit, or `z` zone turns).
    pub fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Next zone index a rotation will audit.
    pub fn cursor(&self) -> usize {
        self.cursor
    }
}

fn push_zone(zone: &Zone, out: &mut Vec<Body>) {
    for body in zone.bodies() {
        let center = Point::new(body.center_mm[0], body.center_mm[1], body.center_mm[2]);
        let mut checked = Body::new(body.id, zone.id(), center, smallest_half(body.half_mm));
        if body.prev_center_mm != body.center_mm {
            checked = checked.moved_from(Point::new(
                body.prev_center_mm[0],
                body.prev_center_mm[1],
                body.prev_center_mm[2],
            ));
        }
        out.push(checked);
    }
}

fn smallest_half(half_mm: [i64; 3]) -> i64 {
    half_mm[0].min(half_mm[1]).min(half_mm[2])
}

/// What one tick left behind, judged against what the solver says it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateVerdict {
    /// Nothing overlapped and the solver reports no depenetration.
    Clean,
    /// Nothing overlaps, and the solver reports it pushed bodies apart.
    Resolved,
    /// The solver pushed, but overlap survived the push.
    Residual {
        pairs: u64,
        depth_mm: i64,
        /// Zone holding the deepest surviving overlap.
        zone: Option<u64>,
    },
    /// Geometry overlaps while the solver reports no push at all.
    Unexplained {
        pairs: u64,
        depth_mm: i64,
        /// Zone holding the deepest unaccounted overlap.
        zone: Option<u64>,
    },
}

impl GateVerdict {
    /// A name for tables and logs.
    pub fn name(&self) -> &'static str {
        match self {
            GateVerdict::Clean => "clean",
            GateVerdict::Resolved => "resolved",
            GateVerdict::Residual { .. } => "residual",
            GateVerdict::Unexplained { .. } => "unexplained",
        }
    }

    /// The tick is acceptable: either nothing overlapped, or the solver says it
    /// fixed exactly that.
    pub fn is_ok(&self) -> bool {
        matches!(self, GateVerdict::Clean | GateVerdict::Resolved)
    }
}

/// A per-tick gate over an owned world: geometry plus the solver's own counters.
///
/// The point is to stop a "clean" verdict from hiding work: a world that ends
/// every tick with zero overlap can be clean because nothing happened, or because
/// the solver pushed bodies apart. [`Gate`] separates the two, and calls out the
/// two cases that should never happen — overlap that survived a push, and overlap
/// that no push accounts for.
///
/// Costs one full check per tick, with a reused body list. That is a debug/CI
/// tool, not a production per-frame gate; [`Checker::observe_next`] is the cheap
/// sampler for production.
#[derive(Debug)]
pub struct Gate {
    config: CheckConfig,
    scratch: Vec<Body>,
    ticks: u64,
    resolved: u64,
    residual: u64,
    unexplained: u64,
    worst_residual_mm: i64,
    worst_unexplained_mm: i64,
    last_tick: Option<u64>,
    skipped: u64,
    worst_residual_zone: Option<u64>,
    worst_unexplained_zone: Option<u64>,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new(CheckConfig::default())
    }
}

impl Gate {
    /// A gate with the given thresholds.
    pub fn new(config: CheckConfig) -> Self {
        Self {
            config,
            scratch: Vec::new(),
            ticks: 0,
            resolved: 0,
            residual: 0,
            unexplained: 0,
            worst_residual_mm: 0,
            worst_unexplained_mm: 0,
            last_tick: None,
            skipped: 0,
            worst_residual_zone: None,
            worst_unexplained_zone: None,
        }
    }

    /// Judge the latest tick the world ran, reading the world's own stats.
    ///
    /// This is the entry that cannot be fed the wrong numbers: the stats come from
    /// `World::last_stats()`, not from the caller. `None` means there is nothing to
    /// judge — the world has not ticked yet, or this gate already judged that tick
    /// (calling twice does not double-count).
    ///
    /// Ticks that happen between two observations are counted in [`Gate::skipped`].
    /// A gate that did not see every tick cannot certify the run, so a gap makes
    /// [`Gate::is_ok`] false rather than vanishing.
    pub fn observe(&mut self, world: &World) -> Option<GateVerdict> {
        let stats = world.last_stats()?;
        let tick = world.ticks();
        if let Some(last) = self.last_tick {
            if tick <= last {
                return None;
            }
            self.skipped += tick - last - 1;
        }
        self.last_tick = Some(tick);
        Some(self.judge(world, &stats))
    }

    /// Judge a tick whose stats the caller already holds.
    ///
    /// For loops that take `World::tick`'s return value directly. Nothing checks
    /// that the stats and the world belong to the same tick — prefer
    /// [`Gate::observe`] unless the caller really is the loop that just ticked.
    pub fn judge(&mut self, world: &World, stats: &WorldStats) -> GateVerdict {
        self.scratch.clear();
        for zone in world.zones() {
            push_zone(zone, &mut self.scratch);
        }
        let report = check(&self.scratch, None, &self.config);
        let mut pairs = 0u64;
        let mut depth_mm = 0i64;
        let mut zone = None;
        for finding in report.findings() {
            if finding.kind == Kind::Interpenetration {
                pairs += 1;
                if finding.amount_mm > depth_mm {
                    depth_mm = finding.amount_mm;
                    // Findings carry body ids, not spaces; the scratch list is
                    // the bridge. World body ids are unique across zones.
                    zone = self
                        .scratch
                        .iter()
                        .find(|body| body.id == finding.id)
                        .map(|body| body.space);
                }
            }
        }

        self.ticks += 1;
        let pushed = stats.solver.pushed > 0;
        match (pairs > 0, pushed) {
            (false, false) => GateVerdict::Clean,
            (false, true) => {
                self.resolved += 1;
                GateVerdict::Resolved
            }
            (true, true) => {
                self.residual += 1;
                if depth_mm > self.worst_residual_mm {
                    self.worst_residual_mm = depth_mm;
                    self.worst_residual_zone = zone;
                }
                GateVerdict::Residual {
                    pairs,
                    depth_mm,
                    zone,
                }
            }
            (true, false) => {
                self.unexplained += 1;
                if depth_mm > self.worst_unexplained_mm {
                    self.worst_unexplained_mm = depth_mm;
                    self.worst_unexplained_zone = zone;
                }
                GateVerdict::Unexplained {
                    pairs,
                    depth_mm,
                    zone,
                }
            }
        }
    }

    /// Bodies the internal body list can hold without reallocating.
    pub fn scratch_capacity(&self) -> usize {
        self.scratch.capacity()
    }

    /// Ticks judged.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// Ticks whose overlap the solver resolved.
    pub fn resolved(&self) -> u64 {
        self.resolved
    }

    /// Ticks with overlap that survived a push.
    pub fn residual(&self) -> u64 {
        self.residual
    }

    /// Ticks with overlap and no push at all.
    pub fn unexplained(&self) -> u64 {
        self.unexplained
    }

    /// Deepest surviving overlap, millimetres.
    pub fn worst_residual_mm(&self) -> i64 {
        self.worst_residual_mm
    }

    /// Deepest unaccounted overlap, millimetres.
    pub fn worst_unexplained_mm(&self) -> i64 {
        self.worst_unexplained_mm
    }

    /// Zone holding the deepest residual overlap ever seen.
    pub fn worst_residual_zone(&self) -> Option<u64> {
        self.worst_residual_zone
    }

    /// Zone holding the deepest unaccounted overlap ever seen.
    pub fn worst_unexplained_zone(&self) -> Option<u64> {
        self.worst_unexplained_zone
    }

    /// Ticks that happened between observations. `0` means every tick was seen.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Every tick was seen and none ended in a state the solver cannot account for.
    pub fn is_ok(&self) -> bool {
        self.residual == 0 && self.unexplained == 0 && self.skipped == 0
    }

    /// One line for a log.
    pub fn summary(&self) -> String {
        if self.is_ok() {
            format!(
                "{} ticks: {} resolved by the solver, no residual overlap, none skipped",
                self.ticks, self.resolved
            )
        } else {
            format!(
                "{} ticks: {} resolved, {} residual (worst {} mm), {} unexplained (worst {} mm), {} skipped",
                self.ticks,
                self.resolved,
                self.residual,
                self.worst_residual_mm,
                self.unexplained,
                self.worst_unexplained_mm,
                self.skipped
            )
        }
    }
}
