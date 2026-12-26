//! `Gate`: construction, observation and judging entry points.
//!
//! Split out of `owned.rs` in round 107; same code, own module.

use super::*;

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

    pub(super) fn judge_source<S: SceneSource>(&mut self, source: &S) -> GateVerdict {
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
}
