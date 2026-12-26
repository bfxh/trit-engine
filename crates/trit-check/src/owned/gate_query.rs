//! `Gate`: read-only queries over zones, scenes and verdict summaries.
//!
//! Split out of `owned.rs` in round 107; same code, own module.

use super::*;

impl Gate {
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
