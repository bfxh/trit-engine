//! `Zone` impl, `WorldSet` and `SetStats`.

use super::*;

impl Zone {
    /// This zone's id.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Bodies, in spawn order.
    pub fn bodies(&self) -> &[Body] {
        &self.bodies
    }

    /// Statics, in insertion order.
    pub fn statics(&self) -> &[StaticBody] {
        &self.statics
    }

    /// The broad phase over this zone's bodies, as of the end of the last tick.
    pub fn grid(&self) -> &Grid {
        &self.grid
    }

    /// A body by id.
    pub fn body(&self, id: u64) -> Option<&Body> {
        self.bodies.iter().find(|body| body.id == id)
    }

    /// A body's velocity, as a convenience for readers.
    pub fn velocity_of(&self, id: u64) -> Option<[i64; 3]> {
        self.body(id).map(|body| body.velocity_mm_s)
    }
}

/// Several worlds ticked as one game tick, without merging their spaces.
///
/// A scene is a whole [`World`]: its own zones, bodies, geometry, bounds, ticks.
/// Scenes never collide with each other — two scenes at the same coordinates are
/// two different games, not two objects inside one another — and ids may repeat
/// across scenes. That is why this type batches **ticks and ledgers**, not
/// geometry: the check layer judges each scene on its own and says which scene.
///
/// The one thing it does guarantee is phase: `tick` advances every scene exactly
/// once, so `scene.ticks()` is equal across scenes and `WorldSet::ticks()` is the
/// number of game ticks, not the sum of per-scene ticks.
#[derive(Debug, Default)]
pub struct WorldSet {
    pub(super) worlds: Vec<World>,
    pub(super) ticks: u64,
    pub(super) last: Option<SetStats>,
}

/// The ledger of one [`WorldSet::tick`]: every scene's counters, summed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SetStats {
    /// Scenes ticked.
    pub scenes: u64,
    /// Zones across every scene.
    pub zones: u64,
    /// Game ticks so far (one per scene per tick).
    pub ticks: u64,
    /// Bodies across every scene.
    pub bodies: u64,
    /// Zone grids fully rebuilt by this tick.
    pub grid_rebuilds: u64,
    /// Body boxes patched into zone grids incrementally by this tick.
    pub grid_updates: u64,
    /// Bodies asleep at the end of this tick, summed across scenes.
    pub sleeping_bodies: u64,
    /// Body iterations skipped as asleep, summed across scenes.
    pub solver_skipped: u64,
    /// The solver's counters, summed across scenes.
    pub solver: StepStats,
}

impl WorldSet {
    /// An empty set: no scenes, no ticks.
    pub fn new() -> Self {
        Self::default()
    }

    /// A scene with the given broad-phase cell size, returning its index.
    ///
    /// Index, not zone id: every world numbers its own zones, so the index is the
    /// only stable name for a scene here.
    pub fn add_scene(&mut self, cell_mm: i64) -> usize {
        self.worlds.push(World::new(cell_mm));
        self.worlds.len() - 1
    }

    /// Adopt an already-built world as a scene.
    ///
    /// The set clock is raised to the adopted world's tick count when that is
    /// higher. A world can arrive already simulated; the set must not claim to
    /// be behind a scene it owns. Adopting a younger world leaves the clock
    /// alone, because scenes may be attached after the loop has already run.
    pub fn add(&mut self, world: World) -> usize {
        self.ticks = self.ticks.max(world.ticks());
        self.worlds.push(world);
        self.worlds.len() - 1
    }

    /// Take a scene out, shifting the indices after it down by one.
    ///
    /// Removal is index-shifting, like a `Vec`: a caller that keeps indices must
    /// renumber, which is why `Runtime` wraps this layer in stable scene handles.
    /// The set's tick count does not change — it is the loop's tick count, not a
    /// sum over scenes, and a scene added later starts at its own zero.
    pub fn remove(&mut self, index: usize) -> Option<World> {
        if index >= self.worlds.len() {
            return None;
        }
        Some(self.worlds.remove(index))
    }

    /// Scenes loaded.
    pub fn len(&self) -> usize {
        self.worlds.len()
    }

    /// Whether no scene is loaded.
    pub fn is_empty(&self) -> bool {
        self.worlds.is_empty()
    }

    /// Scenes, in load order.
    pub fn worlds(&self) -> &[World] {
        &self.worlds
    }

    /// Scenes, mutably, in load order.
    pub fn worlds_mut(&mut self) -> &mut [World] {
        &mut self.worlds
    }

    /// One scene by index.
    pub fn get(&self, index: usize) -> Option<&World> {
        self.worlds.get(index)
    }

    /// One scene by index, mutably.
    pub fn get_mut(&mut self, index: usize) -> Option<&mut World> {
        self.worlds.get_mut(index)
    }

    /// Game ticks this set has run.
    ///
    /// One set tick ticks every scene once, so scenes present since their zero
    /// have the same count. The set clock is never behind a scene: [`WorldSet::add`]
    /// raises it to an adopted world's tick count, while a scene attached later
    /// can still be behind after the set has advanced.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// The last tick's summed ledger, or `None` before the first tick.
    pub fn last_stats(&self) -> Option<SetStats> {
        self.last
    }

    /// Bodies across every scene.
    pub fn body_count(&self) -> usize {
        self.worlds.iter().map(World::body_count).sum()
    }

    /// Zones across every scene.
    pub fn zone_count(&self) -> usize {
        self.worlds.iter().map(|world| world.zones().len()).sum()
    }

    /// One scene's solver counters for one of its zones.
    pub fn zone_solve(&self, scene: usize, zone: u64) -> Option<ZoneSolve> {
        self.worlds
            .get(scene)
            .and_then(|world| world.zone_solve(zone))
    }

    /// Advance every scene by the same step, once, and sum what they did.
    ///
    /// There is no per-scene dt on purpose: a set is one game loop. Scenes that
    /// need different rates run in different sets.
    pub fn tick(&mut self, dt_ns: u64) -> SetStats {
        self.ticks += 1;
        let mut stats = SetStats {
            scenes: self.worlds.len() as u64,
            ticks: self.ticks,
            ..SetStats::default()
        };
        for world in &mut self.worlds {
            let scene = world.tick(dt_ns);
            stats.zones += world.zones().len() as u64;
            stats.bodies += scene.bodies;
            stats.grid_rebuilds += scene.grid_rebuilds;
            stats.grid_updates += scene.grid_updates;
            stats.sleeping_bodies += scene.sleeping_bodies;
            stats.solver_skipped += scene.solver_skipped;
            stats.solver.spaces += scene.solver.spaces;
            stats.solver.bodies += scene.solver.bodies;
            stats.solver.slides += scene.solver.slides;
            stats.solver.pushed_mm += scene.solver.pushed_mm;
            stats.solver.blocked += scene.solver.blocked;
            stats.solver.pushed += scene.solver.pushed;
            stats.solver.clamped += scene.solver.clamped;
            stats.solver.impulses += scene.solver.impulses;
            stats.solver.contacts += scene.solver.contacts;
        }
        self.last = Some(stats);
        stats
    }
}
