//! Stats records and the high-level `Sim` facade.
//!
//! Split out of `sim.rs` in round 107; same code, own module.

use super::*;

/// What one space did in one step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpaceStats {
    /// Movers advanced.
    pub bodies: u64,
    /// Contacts resolved across all movers.
    pub slides: u64,
    /// Total depenetration, millimetres.
    pub pushed_mm: i64,
    /// Movers that lost part of their requested step.
    pub blocked: u64,
    /// Movers separated from another mover this step.
    pub pushed: u64,
    /// Movers a body sweep cut short this step.
    pub clamped: u64,
    /// Momentum exchanges applied between bodies this step.
    pub impulses: u64,
    /// Touching pairs observed after the step (contacts off: 0).
    pub contacts: u64,
}

/// What the whole world did in one step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepStats {
    /// Spaces stepped.
    pub spaces: u64,
    /// Movers advanced.
    pub bodies: u64,
    /// Contacts resolved.
    pub slides: u64,
    /// Total depenetration, millimetres.
    pub pushed_mm: i64,
    /// Movers that lost part of their requested step.
    pub blocked: u64,
    /// Movers separated from another mover.
    pub pushed: u64,
    /// Movers a body sweep cut short.
    pub clamped: u64,
    /// Momentum exchanges applied between bodies.
    pub impulses: u64,
    /// Touching pairs observed after the step (contacts off: 0).
    pub contacts: u64,
}

impl StepStats {
    pub(super) fn add(&mut self, space: SpaceStats) {
        self.spaces += 1;
        self.bodies += space.bodies;
        self.slides += space.slides;
        self.pushed_mm += space.pushed_mm;
        self.blocked += space.blocked;
        self.pushed += space.pushed;
        self.clamped += space.clamped;
        self.impulses += space.impulses;
        self.contacts += space.contacts;
    }
}

/// A set of spaces, each with its own statics and movers, stepped together.
#[derive(Debug)]
pub struct Sim {
    pub(super) cell_mm: i64,
    pub(super) max_slides: u8,
    pub(super) push_passes: u8,
    pub(super) swept: bool,
    pub(super) sweep_passes: u8,
    pub(super) impulses: bool,
    pub(super) contacts: bool,
    pub(super) spaces: Vec<SpaceSim>,
}

impl Sim {
    /// Build a sim whose static grids use `cell_mm` cells.
    pub fn new(cell_mm: i64) -> Self {
        Self {
            cell_mm: cell_mm.max(SKIN_MM * 2),
            max_slides: 4,
            push_passes: 16,
            swept: true,
            sweep_passes: 3,
            impulses: true,
            contacts: false,
            spaces: Vec::new(),
        }
    }

    /// Turn the body sweep on or off (on by default).
    ///
    /// Off is the pre-M1.59 behaviour — bodies only get separated after the fact,
    /// so a fast pair swaps sides inside one step. It exists for A/B numbers and
    /// for reproducing old results, not as a shipping mode.
    pub fn with_swept(mut self, swept: bool) -> Self {
        self.swept = swept;
        self
    }

    /// Whether the body sweep runs each step.
    pub fn swept(&self) -> bool {
        self.swept
    }

    /// Sweep passes per step (default 3; 0 disables the sweep).
    ///
    /// One pass stops a pair but does not propagate down a queue: a chain of `n`
    /// bodies needs `n - 1` passes to come to rest in one step. Extra passes cost
    /// one broad phase each and stop early once nothing changes.
    pub fn with_sweep_passes(mut self, passes: u8) -> Self {
        self.sweep_passes = passes;
        self
    }

    /// Sweep passes per step.
    pub fn sweep_passes(&self) -> u8 {
        self.sweep_passes
    }

    /// Turn the momentum exchange on or off (on by default).
    ///
    /// Off is the M1.59 behaviour: bodies stop each other dead and keep their own
    /// velocities, so nothing is ever pushed. Kept for A/B numbers.
    pub fn with_impulses(mut self, impulses: bool) -> Self {
        self.impulses = impulses;
        self
    }

    /// Whether contacts trade momentum.
    pub fn impulses(&self) -> bool {
        self.impulses
    }

    /// Record end-of-step touching pairs (off by default).
    ///
    /// On, each space rebuilds a grown mover grid once per step and queries its
    /// static grid per mover; off, that work does not run and
    /// [`Sim::contacts`] stays empty. This is an observation layer, not a solver
    /// input: turning it on cannot change where a body ends up.
    pub fn with_contacts(mut self, contacts: bool) -> Self {
        self.contacts = contacts;
        self
    }

    /// Whether end-of-step contacts are recorded.
    pub fn contacts_enabled(&self) -> bool {
        self.contacts
    }

    /// Touching pairs from the most recent step, across every space.
    ///
    /// Sorted per space; empty when contacts are off.
    pub fn contacts(&self) -> impl Iterator<Item = &Contact> {
        self.spaces.iter().flat_map(|space| space.contacts.iter())
    }

    /// Contacts resolved per mover per step (default 4: a corner needs 2).
    pub fn with_max_slides(mut self, max_slides: u8) -> Self {
        self.max_slides = max_slides.max(1);
        self
    }

    /// Overlap-resolution passes between movers per step (default 2, 0 disables).
    /// Depenetration rounds per step. The default is 16: each round is a Jacobi
    /// sweep, which converges without the oscillation a sequential sweep shows on
    /// a row of bodies, but needs more rounds to reach zero (a queue that a
    /// 2-round sequential sweep cleared needs ~16). Rounds stop as soon as no
    /// pair overlaps, so a world that never overlaps pays one broad phase.
    pub fn with_push_passes(mut self, passes: u8) -> Self {
        self.push_passes = passes;
        self
    }

    /// Contacts resolved per mover per step.
    pub fn max_slides(&self) -> u8 {
        self.max_slides
    }

    /// Overlap-resolution passes between movers per step.
    pub fn push_passes(&self) -> u8 {
        self.push_passes
    }

    /// The space for `space`, created empty on first use.
    ///
    /// Creating on demand is the whole multi-scene story here: the caller's
    /// scene ids go straight in, and a scene that was never touched costs
    /// nothing.
    pub fn space_mut(&mut self, space: u64) -> &mut SpaceSim {
        if let Some(index) = self.spaces.iter().position(|sim| sim.space == space) {
            return &mut self.spaces[index];
        }
        self.spaces.push(SpaceSim::new(space, self.cell_mm));
        self.spaces.last_mut().expect("just pushed")
    }

    /// The space for `space`, if it exists.
    pub fn space(&self, space: u64) -> Option<&SpaceSim> {
        self.spaces.iter().find(|sim| sim.space == space)
    }

    /// Every space, in creation order.
    pub fn spaces(&self) -> &[SpaceSim] {
        &self.spaces
    }

    /// Drop a space and everything in it.
    pub fn remove_space(&mut self, space: u64) -> bool {
        let before = self.spaces.len();
        self.spaces.retain(|sim| sim.space != space);
        self.spaces.len() != before
    }

    /// Advance every space by `dt_ns`.
    ///
    /// Spaces are independent: the loop is over spaces, and no mover ever sees
    /// another space's grid. Cost is linear in bodies plus the first-step grid
    /// rebuild per space.
    pub fn step(&mut self, dt_ns: u64) -> StepStats {
        let mut stats = StepStats::default();
        let options = StepOptions {
            max_slides: self.max_slides,
            push_passes: self.push_passes,
            swept: self.swept,
            sweep_passes: self.sweep_passes,
            impulses: self.impulses,
            contacts: self.contacts,
        };
        for space in &mut self.spaces {
            stats.add(space.step(dt_ns, options));
        }
        stats
    }
}
