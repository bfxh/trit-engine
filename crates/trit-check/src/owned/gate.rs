//! Gate verdicts, zone/scene gates, `Gate` struct and free verdict helpers.
//!
//! Split out of `owned.rs` in round 107; same code, own module.

use super::*;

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
    /// A body and geometry crossed paths in one tick. The end state can be clean
    /// because they are now on opposite sides, so overlap counts alone cannot see it.
    Crossed {
        /// Pass-through findings (body-body, body-static, or a geometry sweep).
        crossings: u64,
        /// Longest single crossing, millimetres.
        travel_mm: i64,
        /// Zone holding the longest crossing.
        zone: Option<u64>,
    },
    /// A body is outside the zone's bounds. No push can ever account for this:
    /// bounds are not geometry, so nothing in the solver pushes against them.
    OutOfBounds {
        bodies: u64,
        /// Zone whose bounds were left.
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
            GateVerdict::Crossed { .. } => "crossed",
            GateVerdict::OutOfBounds { .. } => "out-of-bounds",
        }
    }

    /// The tick is acceptable: nothing overlapped, no body crossed geometry, and
    /// the solver either did nothing or fixed exactly the overlap it reports.
    pub fn is_ok(&self) -> bool {
        matches!(self, GateVerdict::Clean | GateVerdict::Resolved)
    }
}

/// A per-tick gate over an owned world: geometry plus the solver's own counters.
///
/// The point is to stop a "clean" verdict from hiding work: a world that ends
/// every tick with zero overlap can be clean because nothing happened, or because
/// the solver pushed bodies apart. [`Gate`] separates the two, and calls out the
/// three cases that should never happen — overlap that survived a push, overlap
/// that no push accounts for, and a body that crossed geometry while the end state
/// stayed clean.
///
/// Costs one full check per tick, with a reused body list. That is a debug/CI
/// tool, not a production per-frame gate; [`Checker::observe_next`] is the cheap
/// sampler for production.
/// One zone's verdict from the last tick the gate judged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZoneGate {
    /// Scene index, as [`Gate::observe_set`] loaded it (`0` when gating one world).
    pub scene: u32,
    /// The zone id, as the world assigned it. Zone ids repeat across scenes.
    pub zone: u64,
    /// That zone's verdict.
    pub verdict: GateVerdict,
    /// The solver counters this verdict was judged against. Carried here so a
    /// "residual in zone 3" line can say how hard that zone tried, without the
    /// caller reaching back into a world that has already ticked again.
    pub solve: ZoneSolve,
}

impl ZoneGate {
    /// Depenetration this zone applied in the judged step, millimetres.
    ///
    /// Zero with a dirty verdict is the interesting shape: geometry overlaps and
    /// the solver did not push there at all.
    pub fn pushed_mm(&self) -> i64 {
        self.solve.pushed_mm
    }
}

/// One scene's line from the last tick the gate judged.
///
/// A scene is a whole world, so this is the worst of its zones plus that scene's
/// own push total — the "8 个场景里哪个在烧钱" question answered in one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneGate {
    /// Scene index, in `WorldSet` load order.
    pub scene: u32,
    /// The worst zone verdict in this scene (`clean` when it has no zones).
    pub verdict: GateVerdict,
    /// Zones in the scene.
    pub zones: u64,
    /// Zones whose verdict was not `clean` or `resolved`.
    pub dirty_zones: u64,
    /// Bodies this scene's solver separated in the judged tick.
    pub pushed: u64,
    /// Depenetration this scene applied, millimetres.
    pub pushed_mm: i64,
}

#[derive(Debug)]
pub struct Gate {
    pub(super) config: CheckConfig,
    pub(super) scratch: Vec<Body>,
    pub(super) geometry: Vec<StaticBody>,
    pub(super) bounds: Vec<Bounds>,
    pub(super) ticks: u64,
    pub(super) resolved: u64,
    pub(super) residual: u64,
    pub(super) unexplained: u64,
    pub(super) crossed: u64,
    pub(super) out_of_bounds: u64,
    pub(super) worst_residual_mm: i64,
    pub(super) worst_unexplained_mm: i64,
    pub(super) worst_crossed_mm: i64,
    pub(super) last_tick: Option<u64>,
    pub(super) skipped: u64,
    pub(super) worst_residual_zone: Option<u64>,
    pub(super) worst_unexplained_zone: Option<u64>,
    pub(super) worst_crossed_zone: Option<u64>,
    pub(super) worst_zone: Option<u64>,
    pub(super) worst_scene: Option<u32>,
    pub(super) scenes: Vec<SceneGate>,
    pub(super) zones: Vec<ZoneGate>,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new(CheckConfig::default())
    }
}

/// Judge one zone's report against the solver's own push count.
///
/// The order is deliberate: leaving the level beats crossing geometry, and
/// crossing beats every overlap story. A body can cross a wall, or a moving wall
/// can cross a body, and end the tick with no overlap — the end state is clean,
/// so overlap counts alone cannot see it.
pub(super) fn verdict_for(zone: u64, report: &Report, pushed: bool) -> GateVerdict {
    let mut pairs = 0u64;
    let mut depth_mm = 0i64;
    let mut outside = 0u64;
    let mut crossings = 0u64;
    let mut travel_mm = 0i64;
    for finding in report.findings() {
        match finding.kind {
            Kind::OutOfBounds => outside += 1,
            // Geometry counts the same as a body pair here: a body left inside a
            // wall is overlap the solver should have separated, and the whole
            // point of the gate is to catch it while the scene looks static.
            Kind::Interpenetration | Kind::StaticOverlap => {
                pairs += 1;
                depth_mm = depth_mm.max(finding.amount_mm);
            }
            Kind::PassThrough | Kind::StaticPassThrough | Kind::StaticSweep => {
                crossings += 1;
                travel_mm = travel_mm.max(finding.amount_mm);
            }
            _ => {}
        }
    }
    if outside > 0 {
        return GateVerdict::OutOfBounds {
            bodies: outside,
            zone: Some(zone),
        };
    }
    if crossings > 0 {
        return GateVerdict::Crossed {
            crossings,
            travel_mm,
            zone: Some(zone),
        };
    }
    match (pairs > 0, pushed) {
        (false, false) => GateVerdict::Clean,
        (false, true) => GateVerdict::Resolved,
        (true, true) => GateVerdict::Residual {
            pairs,
            depth_mm,
            zone: Some(zone),
        },
        (true, false) => GateVerdict::Unexplained {
            pairs,
            depth_mm,
            zone: Some(zone),
        },
    }
}

/// Ordering for "worst zone wins": unexplained beats residual beats resolved
/// beats clean; deeper wins inside a class.
pub(super) fn severity(verdict: &GateVerdict) -> (u8, i64, u64) {
    match *verdict {
        GateVerdict::Clean => (0, 0, 0),
        GateVerdict::Resolved => (1, 0, 0),
        GateVerdict::Residual { depth_mm, zone, .. } => (2, depth_mm, zone.unwrap_or(0)),
        GateVerdict::Unexplained { depth_mm, zone, .. } => (3, depth_mm, zone.unwrap_or(0)),
        // Crossing survives a clean end state; overlap at least leaves a witness.
        GateVerdict::Crossed {
            travel_mm, zone, ..
        } => (4, travel_mm, zone.unwrap_or(0)),
        // Leaving the level beats every overlap story: no push can undo it.
        GateVerdict::OutOfBounds { bodies, zone } => (5, bodies as i64, zone.unwrap_or(0)),
    }
}
