//! `SpaceSim`: construction and read-only accessors.
//!
//! Split out of `sim.rs` in round 107; same code, own module.

use super::*;

impl SpaceSim {
    pub(super) fn new(space: u64, cell_mm: i64) -> Self {
        Self {
            space,
            statics: Vec::new(),
            next_static: 0,
            grid: Grid::new(cell_mm),
            dirty: false,
            rebuilds: 0,
            movers: Vec::new(),
            slider: Slider::new(),
            mover_grid: Grid::new(cell_mm),
            last: SpaceStats::default(),
            contacts: Vec::new(),
        }
    }

    /// The space key this sim belongs to.
    pub fn space(&self) -> u64 {
        self.space
    }

    /// Static obstacles, in this space's millimetres.
    pub fn statics(&self) -> &[StaticBody] {
        &self.statics
    }

    /// Movers, in insertion order.
    pub fn movers(&self) -> &[Mover] {
        &self.movers
    }

    /// What this space's last step did.
    pub fn last(&self) -> SpaceStats {
        self.last
    }

    /// Touching pairs after the last step, sorted by `(body, other)`.
    ///
    /// Empty unless [`Sim::with_contacts`] was enabled.
    pub fn contacts(&self) -> &[Contact] {
        &self.contacts
    }

    /// One mover by id.
    pub fn mover(&self, id: u64) -> Option<&Mover> {
        self.movers.iter().find(|mover| mover.id == id)
    }

    /// How many times the static grid has been rebuilt.
    ///
    /// Statics do not move, so this should track edits, not ticks: a world of
    /// 500 walls costs one rebuild, and then nothing per frame.
    pub fn rebuilds(&self) -> u64 {
        self.rebuilds
    }
}
