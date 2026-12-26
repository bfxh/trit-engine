//! World-level check: body/static/bounds extraction and the incremental `Checker`.
//!
//! Split out of `owned.rs` in round 107; same code, own module.

use super::*;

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
pub(super) fn record_sweeps(
    world: &World,
    only_zone: Option<u64>,
    config: &CheckConfig,
    report: &mut Report,
) {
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
pub(super) fn record_stuck(
    world: &World,
    only_zone: Option<u64>,
    config: &CheckConfig,
    report: &mut Report,
) {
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
    pub(super) scratch: Vec<Body>,
    pub(super) geometry: Vec<StaticBody>,
    pub(super) bounds: Vec<Bounds>,
    pub(super) report: Report,
    pub(super) scene_reports: Vec<Report>,
    pub(super) health: Health,
    pub(super) cursor: usize,
    pub(super) scene_cursor: usize,
    pub(super) last_audit: Option<(usize, usize)>,
    pub(super) zone_checks: u64,
    pub(super) full_sweeps: u64,
    pub(super) cycles: u64,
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

pub(super) fn push_zone(zone: &Zone, out: &mut Vec<Body>) {
    for body in zone.bodies() {
        let center = Point::new(body.center_mm[0], body.center_mm[1], body.center_mm[2]);
        let mut checked = Body::new_box(body.id, zone.id(), center, body.half_mm)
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

pub(super) fn push_zone_statics(zone: &Zone, out: &mut Vec<StaticBody>) {
    for geometry in zone.statics() {
        out.push(
            StaticBody::new(geometry.id(), zone.id(), geometry.aabb())
                .with_shape(geometry.shape())
                .with_filter(geometry.layer(), geometry.mask()),
        );
    }
}
