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
//! Two things the bridge has to be honest about:
//!
//! - **Zone ids become spaces.** A body's `space` is its zone, so two zones at the
//!   same coordinates are counted as cross-space pairs, not interpenetration.
//! - **`trit-check` is cube-only.** A world body carries three half-extents; the
//!   adapter keeps the smallest one, so a thin slab is checked as the cube that
//!   fits inside it. That under-reports an overlap rather than inventing one, and
//!   it is a real limitation, not a rounding detail.

use trit_world::{World, Zone};

use crate::{check, Body, Camera, CheckConfig, Health, Point, Report};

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
