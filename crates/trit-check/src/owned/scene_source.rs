//! `SceneSource` trait and its `World` / `WorldSet` impls.
//!
//! Split out of `owned.rs` in round 107; same code, own module.

use super::*;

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
