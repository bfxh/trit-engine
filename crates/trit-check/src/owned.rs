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
//! own counters ([`trit_world::ZoneSolve`]) next to the geometry the tick left
//! behind. That is the difference between "clean because nothing happened" and
//! "clean because the solver quietly fixed it" — the checker alone cannot tell
//! those apart.
//!
//! Two things the bridge has to be honest about:
//!
//! - **Zone ids become spaces.** A body's `space` is its zone, so two zones at the
//!   same coordinates are counted as cross-space pairs, not interpenetration.
//! - **Boxes are folded, capsules are not.** A world box carries three half-extents;
//!   the adapter keeps the smallest one, so a thin slab is checked as the cube that
//!   fits inside it. That under-reports a box overlap rather than inventing one.
//!   A capsule keeps its `Shape::Capsule`, and the narrow phase uses the rounded
//!   segment instead of the envelope. Level geometry does **not** go through the
//!   box folding (M1.76): a static keeps its own three-axis box.

use trit_world::{World, WorldSet, Zone, ZoneSolve};

use crate::{
    check_bounded, Body, Bounds, Camera, CheckConfig, Health, Kind, Point, Report, StaticBody,
};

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

/// The level geometry behind a world, in zone order.
///
/// A world's statics carry three half extents and a stable id; the checker gets
/// them unchanged instead of folding them into a cube, because a door is
/// 100 mm thick and rounding it up to a cube would report overlaps that are not
/// there.
pub fn statics_of(world: &World) -> Vec<StaticBody> {
    let mut statics = Vec::new();
    for zone in world.zones() {
        push_zone_statics(zone, &mut statics);
    }
    statics
}

/// The volume each zone's bodies must stay inside, in zone order.
pub fn bounds_of(world: &World) -> Vec<Bounds> {
    world
        .bounds_all()
        .into_iter()
        .map(|(zone, aabb)| Bounds::new(zone, aabb))
        .collect()
}

/// Run the whole check set over an owned world, geometry included.
pub fn check_world(world: &World, camera: Option<&Camera>, config: &CheckConfig) -> Report {
    let mut report = check_bounded(
        &bodies_of(world),
        &statics_of(world),
        &bounds_of(world),
        camera,
        config,
    );
    record_sweeps(world, None, config, &mut report);
    record_stuck(world, None, config, &mut report);
    report
}

/// Fold the geometry edits the last tick took responsibility for into `report`.
///
/// A sweep cannot come out of `check_with`: a checker looking at one frame has no
/// old box. The edit does, so the world keeps the record and this is where it
/// becomes a finding — same report, same cap, same severity table.
fn record_sweeps(world: &World, only_zone: Option<u64>, config: &CheckConfig, report: &mut Report) {
    for sweep in world.static_sweeps() {
        if only_zone.is_some_and(|zone| zone != sweep.zone) {
            continue;
        }
        report.record(
            crate::Finding {
                kind: Kind::StaticSweep,
                severity: Kind::StaticSweep.severity(),
                id: sweep.body,
                other: Some(sweep.geometry),
                amount_mm: sweep.travelled_mm,
            },
            config,
        );
    }
}

/// Fold the bodies the world says have stopped making progress into `report`.
///
/// Like sweeps this is history the frame does not have: `check_with` compares one
/// snapshot and cannot tell a body that is resting from one that has been
/// pushing a wall for half a second.
fn record_stuck(world: &World, only_zone: Option<u64>, config: &CheckConfig, report: &mut Report) {
    for stuck in world.stuck_bodies(config.stuck_ticks) {
        if only_zone.is_some_and(|zone| zone != stuck.zone) {
            continue;
        }
        report.record(
            crate::Finding {
                kind: Kind::Stuck,
                severity: Kind::Stuck.severity(),
                id: stuck.body,
                other: None,
                amount_mm: i64::from(stuck.ticks),
            },
            config,
        );
    }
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
    geometry: Vec<StaticBody>,
    bounds: Vec<Bounds>,
    report: Report,
    scene_reports: Vec<Report>,
    health: Health,
    cursor: usize,
    scene_cursor: usize,
    last_audit: Option<(usize, usize)>,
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
        self.geometry.clear();
        self.bounds.clear();
        for zone in world.zones() {
            push_zone(zone, &mut self.scratch);
            push_zone_statics(zone, &mut self.geometry);
            if let Some(aabb) = world.bounds(zone.id()) {
                self.bounds.push(Bounds::new(zone.id(), aabb));
            }
        }
        self.report = check_bounded(&self.scratch, &self.geometry, &self.bounds, camera, config);
        record_sweeps(world, None, config, &mut self.report);
        record_stuck(world, None, config, &mut self.report);
        self.health.observe(&self.report);
        self.zone_checks += world.zones().len() as u64;
        self.full_sweeps += 1;
        self.cycles += 1;
        self.cursor = 0;
        self.scene_cursor = 0;
        self.last_audit = None;
        &self.report
    }

    /// Audit every scene of a set in one call, one report per scene.
    ///
    /// Per scene, not one merged report: a finding's `space` is a zone id, and
    /// every world numbers its zones from 1, so merging two scenes would silently
    /// alias "zone 1 body 7" of scene A with "zone 1 body 7" of scene B. The
    /// returned slice is in scene load order; [`Checker::report`] keeps the last
    /// scene's report for the single-world API.
    ///
    /// No camera: an eye belongs to one scene. Gating or auditing that scene alone
    /// is the honest way to run `camera-inside`.
    pub fn observe_set(&mut self, set: &WorldSet, config: &CheckConfig) -> &[Report] {
        self.scene_reports.clear();
        for world in set.worlds() {
            self.scratch.clear();
            self.geometry.clear();
            self.bounds.clear();
            for zone in world.zones() {
                push_zone(zone, &mut self.scratch);
                push_zone_statics(zone, &mut self.geometry);
                if let Some(aabb) = world.bounds(zone.id()) {
                    self.bounds.push(Bounds::new(zone.id(), aabb));
                }
            }
            let mut report =
                check_bounded(&self.scratch, &self.geometry, &self.bounds, None, config);
            record_sweeps(world, None, config, &mut report);
            record_stuck(world, None, config, &mut report);
            self.health.observe(&report);
            self.zone_checks += world.zones().len() as u64;
            self.full_sweeps += 1;
            self.scene_reports.push(report);
        }
        self.cycles += 1;
        self.cursor = 0;
        self.scene_cursor = 0;
        self.last_audit = None;
        &self.scene_reports
    }

    /// One report per scene from the last [`Checker::observe_set`], load order.
    pub fn scene_reports(&self) -> &[Report] {
        &self.scene_reports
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
        self.geometry.clear();
        self.bounds.clear();
        if let Some(zone) = world.zones().get(index) {
            push_zone(zone, &mut self.scratch);
            push_zone_statics(zone, &mut self.geometry);
            if let Some(aabb) = world.bounds(zone.id()) {
                self.bounds.push(Bounds::new(zone.id(), aabb));
            }
            self.report =
                check_bounded(&self.scratch, &self.geometry, &self.bounds, camera, config);
            record_sweeps(world, Some(zone.id()), config, &mut self.report);
            record_stuck(world, Some(zone.id()), config, &mut self.report);
        } else {
            self.report =
                check_bounded(&self.scratch, &self.geometry, &self.bounds, camera, config);
        }
        self.health.observe(&self.report);
        self.zone_checks += 1;
        self.scene_cursor = 0;
        self.last_audit = Some((0, index));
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
        self.scene_cursor = 0;
        if self.cursor == 0 {
            self.cycles += 1;
        }
        &self.report
    }

    /// Audit the next `(scene, zone)` in a set rotation and advance the cursor.
    ///
    /// One scene's zone per call: with `s` scenes and `z` zones each, `s·z` calls
    /// cover the whole set, and a defect in one scene's zone is seen on that
    /// turn. Empty scenes are skipped without consuming a turn. The camera check
    /// is never run here — an eye belongs to one scene, so `camera-inside` stays
    /// the caller's job on the scene that owns the eye.
    pub fn observe_next_set(&mut self, set: &WorldSet, config: &CheckConfig) -> &Report {
        let scenes = set.len();
        if scenes == 0 {
            self.report = Report::default();
            self.last_audit = None;
            self.scene_cursor = 0;
            self.cursor = 0;
            return &self.report;
        }

        let mut scene_index = self.scene_cursor.min(scenes - 1);
        let mut found = None;
        for _ in 0..scenes {
            let world = set.get(scene_index).expect("scene");
            if !world.zones().is_empty() {
                found = Some((scene_index, world.zones().len()));
                break;
            }
            scene_index = (scene_index + 1) % scenes;
            self.cursor = 0;
        }

        let Some((scene_index, zones)) = found else {
            self.report = Report::default();
            self.last_audit = None;
            self.scene_cursor = 0;
            self.cursor = 0;
            return &self.report;
        };

        let zone_index = self.cursor % zones;
        let world = set.get(scene_index).expect("scene");
        self.observe_zone(world, zone_index, None, config);
        self.last_audit = Some((scene_index, zone_index));
        if zone_index + 1 == zones {
            self.cursor = 0;
            self.scene_cursor = (scene_index + 1) % scenes;
            if self.scene_cursor == 0 {
                self.cycles += 1;
            }
        } else {
            self.cursor = zone_index + 1;
            self.scene_cursor = scene_index;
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

    /// Next scene index a set rotation will audit.
    pub fn scene_cursor(&self) -> usize {
        self.scene_cursor
    }

    /// The `(scene, zone)` audited by the last call, when it audited one.
    pub fn last_audit(&self) -> Option<(usize, usize)> {
        self.last_audit
    }
}

fn push_zone(zone: &Zone, out: &mut Vec<Body>) {
    for body in zone.bodies() {
        let center = Point::new(body.center_mm[0], body.center_mm[1], body.center_mm[2]);
        let mut checked = Body::new(body.id, zone.id(), center, smallest_half(body.half_mm))
            .with_filter(body.layer, body.mask);
        if let Some(capsule) = body.shape.capsule() {
            checked = checked.with_capsule(capsule);
        }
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

fn push_zone_statics(zone: &Zone, out: &mut Vec<StaticBody>) {
    for geometry in zone.statics() {
        out.push(
            StaticBody::new(geometry.id(), zone.id(), geometry.aabb())
                .with_filter(geometry.layer(), geometry.mask()),
        );
    }
}

/// What a gate can judge in one pass: one world, or several worlds ticked as one.
///
/// The gate only needs three things from a source — how many worlds, each world,
/// and how many ticks the source has run — so a set does not have to flatten
/// itself into a fake world with colliding zone ids.
pub trait SceneSource {
    /// Worlds in this source.
    fn scene_count(&self) -> usize;
    /// One world by index.
    fn scene(&self, index: usize) -> &World;
    /// Ticks this source has run (one tick advances every scene once).
    fn tick_count(&self) -> u64;
    /// Whether there is at least one tick to judge.
    fn has_tick(&self) -> bool;
}

impl SceneSource for World {
    fn scene_count(&self) -> usize {
        1
    }

    fn scene(&self, index: usize) -> &World {
        assert_eq!(index, 0, "a single world has one scene");
        self
    }

    fn tick_count(&self) -> u64 {
        self.ticks()
    }

    fn has_tick(&self) -> bool {
        self.last_stats().is_some()
    }
}

impl SceneSource for WorldSet {
    fn scene_count(&self) -> usize {
        self.len()
    }

    fn scene(&self, index: usize) -> &World {
        self.get(index).expect("scene index in range")
    }

    fn tick_count(&self) -> u64 {
        self.ticks()
    }

    fn has_tick(&self) -> bool {
        self.last_stats().is_some()
    }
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
    config: CheckConfig,
    scratch: Vec<Body>,
    geometry: Vec<StaticBody>,
    bounds: Vec<Bounds>,
    ticks: u64,
    resolved: u64,
    residual: u64,
    unexplained: u64,
    crossed: u64,
    out_of_bounds: u64,
    worst_residual_mm: i64,
    worst_unexplained_mm: i64,
    worst_crossed_mm: i64,
    last_tick: Option<u64>,
    skipped: u64,
    worst_residual_zone: Option<u64>,
    worst_unexplained_zone: Option<u64>,
    worst_crossed_zone: Option<u64>,
    worst_zone: Option<u64>,
    worst_scene: Option<u32>,
    scenes: Vec<SceneGate>,
    zones: Vec<ZoneGate>,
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
            geometry: Vec::new(),
            bounds: Vec::new(),
            ticks: 0,
            resolved: 0,
            residual: 0,
            unexplained: 0,
            crossed: 0,
            out_of_bounds: 0,
            worst_residual_mm: 0,
            worst_unexplained_mm: 0,
            worst_crossed_mm: 0,
            last_tick: None,
            skipped: 0,
            worst_residual_zone: None,
            worst_unexplained_zone: None,
            worst_crossed_zone: None,
            worst_zone: None,
            worst_scene: None,
            scenes: Vec::new(),
            zones: Vec::new(),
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
        self.observe_source(world)
    }

    /// Judge one world as it stands, one check per zone (scene `0`).
    ///
    /// Each zone is checked against its own solver counters
    /// ([`trit_world::World::zone_solve`]), so a push in one zone cannot excuse an
    /// overlap in another. Does not track ticks or skipped work — that is
    /// [`Gate::observe`]'s job; this entry is for a caller that wants the verdict
    /// without the bookkeeping.
    pub fn judge(&mut self, world: &World) -> GateVerdict {
        self.judge_source(world)
    }

    /// Judge every scene of a set in one tick.
    ///
    /// A set is one game tick over several worlds, so the gate produces one total
    /// ledger: all zones of all scenes, each judged against its own scene's solver,
    /// plus a [`SceneGate`] row per scene. Zone ids repeat across scenes; the scene
    /// index is what tells them apart.
    pub fn judge_set(&mut self, set: &WorldSet) -> GateVerdict {
        self.judge_source(set)
    }

    /// Judge the last tick of a set, with the same skipped-tick bookkeeping.
    pub fn observe_set(&mut self, set: &WorldSet) -> Option<GateVerdict> {
        self.observe_source(set)
    }

    /// Judge the last tick of any scene source, with skipped-tick bookkeeping.
    pub fn observe_source<S: SceneSource>(&mut self, source: &S) -> Option<GateVerdict> {
        if !source.has_tick() {
            return None;
        }
        let tick = source.tick_count();
        if let Some(last) = self.last_tick {
            if tick <= last {
                return None;
            }
            self.skipped += tick - last - 1;
        }
        self.last_tick = Some(tick);
        Some(self.judge_source(source))
    }

    fn judge_source<S: SceneSource>(&mut self, source: &S) -> GateVerdict {
        self.zones.clear();
        self.scenes.clear();
        let mut worst: Option<GateVerdict> = None;
        for index in 0..source.scene_count() {
            let world = source.scene(index);
            let scene = index as u32;
            let mut scene_worst: Option<GateVerdict> = None;
            let mut scene_pushed = 0u64;
            let mut scene_pushed_mm = 0i64;
            let mut scene_dirty = 0u64;
            for zone in world.zones() {
                self.scratch.clear();
                self.geometry.clear();
                self.bounds.clear();
                push_zone(zone, &mut self.scratch);
                push_zone_statics(zone, &mut self.geometry);
                if let Some(aabb) = world.bounds(zone.id()) {
                    self.bounds.push(Bounds::new(zone.id(), aabb));
                }
                let mut report = check_bounded(
                    &self.scratch,
                    &self.geometry,
                    &self.bounds,
                    None,
                    &self.config,
                );
                // A moving piece of geometry keeps its old box only in the edit;
                // without this fold the gate would see a clean end state and miss
                // that the platform ran through a body.
                record_sweeps(world, Some(zone.id()), &self.config, &mut report);
                let solve = world.zone_solve(zone.id()).unwrap_or_default();
                let pushed = solve.pushed > 0;
                let verdict = verdict_for(zone.id(), &report, pushed);
                match verdict {
                    GateVerdict::Residual { depth_mm, .. } => {
                        if depth_mm > self.worst_residual_mm {
                            self.worst_residual_mm = depth_mm;
                            self.worst_residual_zone = Some(zone.id());
                        }
                    }
                    GateVerdict::Unexplained { depth_mm, .. } => {
                        if depth_mm > self.worst_unexplained_mm {
                            self.worst_unexplained_mm = depth_mm;
                            self.worst_unexplained_zone = Some(zone.id());
                        }
                    }
                    GateVerdict::Crossed { travel_mm, .. } => {
                        if travel_mm > self.worst_crossed_mm {
                            self.worst_crossed_mm = travel_mm;
                            self.worst_crossed_zone = Some(zone.id());
                        }
                    }
                    GateVerdict::Clean
                    | GateVerdict::Resolved
                    | GateVerdict::OutOfBounds { .. } => {}
                }
                self.zones.push(ZoneGate {
                    scene,
                    zone: zone.id(),
                    verdict,
                    solve,
                });
                scene_pushed += solve.pushed;
                scene_pushed_mm += solve.pushed_mm;
                if !verdict.is_ok() {
                    scene_dirty += 1;
                }
                if severity(&verdict) > scene_worst.as_ref().map_or((0, 0, 0), severity) {
                    scene_worst = Some(verdict);
                }
                if severity(&verdict) > worst.as_ref().map_or((0, 0, 0), severity) {
                    worst = Some(verdict);
                    self.worst_scene = Some(scene);
                    self.worst_zone = Some(zone.id());
                }
            }
            self.scenes.push(SceneGate {
                scene,
                verdict: scene_worst.unwrap_or(GateVerdict::Clean),
                zones: world.zones().len() as u64,
                dirty_zones: scene_dirty,
                pushed: scene_pushed,
                pushed_mm: scene_pushed_mm,
            });
        }
        self.ticks += 1;
        let verdict = worst.unwrap_or(GateVerdict::Clean);
        match verdict {
            GateVerdict::Clean => {}
            GateVerdict::Resolved => self.resolved += 1,
            GateVerdict::Residual { .. } => self.residual += 1,
            GateVerdict::Unexplained { .. } => self.unexplained += 1,
            GateVerdict::Crossed { .. } => self.crossed += 1,
            GateVerdict::OutOfBounds { .. } => self.out_of_bounds += 1,
        }
        verdict
    }

    /// Each zone's verdict from the last judged tick, in scene then zone order.
    pub fn zones(&self) -> &[ZoneGate] {
        &self.zones
    }

    /// Each scene's line from the last judged tick, in load order.
    pub fn scenes(&self) -> &[SceneGate] {
        &self.scenes
    }

    /// One scene's line from the last judged tick.
    pub fn scene(&self, scene: u32) -> Option<&SceneGate> {
        self.scenes.iter().find(|line| line.scene == scene)
    }

    /// Zones whose verdict was not `clean` or `resolved` in the last tick.
    pub fn dirty_zones(&self) -> u64 {
        self.zones
            .iter()
            .filter(|zone| !zone.verdict.is_ok())
            .count() as u64
    }

    /// Zone whose verdict carried the last judged tick.
    ///
    /// Meaningful on its own only when gating one world: zone ids repeat across
    /// scenes. With a set, use [`Gate::worst_at`] or [`Gate::worst_scene`].
    pub fn worst_zone(&self) -> Option<u64> {
        self.worst_zone
    }

    /// Scene whose verdict carried the last judged tick.
    pub fn worst_scene(&self) -> Option<u32> {
        self.worst_scene
    }

    /// `(scene, zone)` that carried the last judged tick.
    pub fn worst_at(&self) -> Option<(u32, u64)> {
        match (self.worst_scene, self.worst_zone) {
            (Some(scene), Some(zone)) => Some((scene, zone)),
            _ => None,
        }
    }

    /// One zone's line from the last judged tick.
    pub fn zone(&self, scene: u32, zone: u64) -> Option<&ZoneGate> {
        self.zones
            .iter()
            .find(|gate| gate.scene == scene && gate.zone == zone)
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

    /// Ticks where a body crossed geometry in one step.
    pub fn crossed(&self) -> u64 {
        self.crossed
    }

    /// Ticks with a body outside its zone's bounds.
    pub fn out_of_bounds(&self) -> u64 {
        self.out_of_bounds
    }

    /// Deepest surviving overlap, millimetres.
    pub fn worst_residual_mm(&self) -> i64 {
        self.worst_residual_mm
    }

    /// Deepest unaccounted overlap, millimetres.
    pub fn worst_unexplained_mm(&self) -> i64 {
        self.worst_unexplained_mm
    }

    /// Longest single crossing, millimetres.
    pub fn worst_crossed_mm(&self) -> i64 {
        self.worst_crossed_mm
    }

    /// Zone holding the deepest residual overlap ever seen.
    pub fn worst_residual_zone(&self) -> Option<u64> {
        self.worst_residual_zone
    }

    /// Zone holding the deepest unaccounted overlap ever seen.
    pub fn worst_unexplained_zone(&self) -> Option<u64> {
        self.worst_unexplained_zone
    }

    /// Zone holding the longest crossing ever seen.
    pub fn worst_crossed_zone(&self) -> Option<u64> {
        self.worst_crossed_zone
    }

    /// Ticks that happened between observations. `0` means every tick was seen.
    pub fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Every tick was seen and none ended with residual overlap, an unaccounted
    /// overlap, a crossing, or a body outside its bounds.
    pub fn is_ok(&self) -> bool {
        self.residual == 0
            && self.unexplained == 0
            && self.crossed == 0
            && self.out_of_bounds == 0
            && self.skipped == 0
    }

    /// One line for a log.
    pub fn summary(&self) -> String {
        if self.is_ok() {
            format!(
                "{} ticks: {} resolved by the solver, no residual overlap, no crossing, none skipped",
                self.ticks, self.resolved
            )
        } else {
            format!(
                "{} ticks: {} resolved, {} residual (worst {} mm), {} unexplained (worst {} mm), {} crossed (worst {} mm), {} out of bounds, {} skipped",
                self.ticks,
                self.resolved,
                self.residual,
                self.worst_residual_mm,
                self.unexplained,
                self.worst_unexplained_mm,
                self.crossed,
                self.worst_crossed_mm,
                self.out_of_bounds,
                self.skipped
            ) + &format!(", {} zones dirty", self.dirty_zones())
        }
    }
}

/// Judge one zone's report against the solver's own push count.
///
/// The order is deliberate: leaving the level beats crossing geometry, and
/// crossing beats every overlap story. A body can cross a wall, or a moving wall
/// can cross a body, and end the tick with no overlap — the end state is clean,
/// so overlap counts alone cannot see it.
fn verdict_for(zone: u64, report: &Report, pushed: bool) -> GateVerdict {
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
fn severity(verdict: &GateVerdict) -> (u8, i64, u64) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Finding;

    fn finding(kind: Kind, amount_mm: i64) -> Finding {
        Finding {
            kind,
            severity: kind.severity(),
            id: 1,
            other: None,
            amount_mm,
        }
    }

    #[test]
    fn a_crossing_is_not_hidden_by_a_clean_end_state() {
        let mut report = Report::default();
        report.record(finding(Kind::Interpenetration, 30), &CheckConfig::default());
        report.record(finding(Kind::PassThrough, 340), &CheckConfig::default());
        report.record(
            finding(Kind::StaticPassThrough, 420),
            &CheckConfig::default(),
        );
        let verdict = verdict_for(7, &report, true);
        assert_eq!(
            verdict,
            GateVerdict::Crossed {
                crossings: 2,
                travel_mm: 420,
                zone: Some(7),
            }
        );
        assert_eq!(verdict.name(), "crossed");
        assert!(!verdict.is_ok(), "a crossing is never a passing tick");

        let mut gate = Gate::new(CheckConfig::default());
        assert!(gate.is_ok());
        gate.crossed += 1;
        assert!(!gate.is_ok());
    }

    #[test]
    fn leaving_the_level_outranks_a_crossing() {
        let mut report = Report::default();
        report.record(finding(Kind::PassThrough, 340), &CheckConfig::default());
        report.record(finding(Kind::OutOfBounds, 12), &CheckConfig::default());
        assert_eq!(
            verdict_for(9, &report, true),
            GateVerdict::OutOfBounds {
                bodies: 1,
                zone: Some(9),
            }
        );
    }
}
