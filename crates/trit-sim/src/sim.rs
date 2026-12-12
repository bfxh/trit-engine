//! A world that owns its bodies, so the tick does not have to.
//!
//! [`move_and_slide`](crate::move_and_slide) answers "where does this one box
//! end up". A frame loop needs one more layer: the body table, the static
//! geometry it may hit, and the fact that two scenes are two coordinate spaces
//! and must never collide with each other. That is this module.
//!
//! ```text
//! let mut sim = Sim::new(2_000);
//! sim.space_mut(7).add_static(Aabb::cube([3_000, 250, 0], 250));
//! sim.space_mut(7).add_body(1, Aabb::cube([0, 75, 0], 75), [216_000, 0, 0]);
//! sim.step(8_333_333);            // one 120 Hz tick
//! assert_eq!(sim.space(7).unwrap().mover(1).unwrap().body().max[0], 2_999);
//! ```
//!
//! What it deliberately is not: no broad phase across spaces, no rotation, no
//! moving obstacles, and no momentum transfer between bodies. Bodies do stop each
//! other: the step is swept, so two boxes closing faster than their gap end the
//! step touching instead of passing through (see [`SpaceSim::swept_pass`]).

use trit_spatial::{sweep_toi_axis, Aabb, Capsule, Grid, Shape};

use crate::slide::{capsule_box, capsule_toi};
use crate::{LayerFilter, MoveResult, Slider, SKIN_MM};

/// One body that moves: its box, its velocity, and what the last step did.
#[derive(Clone, Debug)]
pub struct Mover {
    id: u64,
    body: Aabb,
    prev: Aabb,
    shape: Shape,
    velocity_mm_s: [i64; 3],
    mass: u32,
    /// Collision category bits (which layers this body *is*).
    layer: u16,
    /// Collision mask bits (which layers this body *reacts to*).
    mask: u16,
    asked: [i64; 3],
    /// What the body sweep allowed, before statics had their say.
    plan: [i64; 3],
    /// Consecutive steps that asked to move and moved at most a millimetre.
    blocked_ticks: u32,
    last: MoveResult,
}

impl Mover {
    /// Stable id, assigned by the caller.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Box as of the last completed step.
    pub fn body(&self) -> Aabb {
        self.body
    }

    /// Narrow-phase shape. The box is always the shape's bounding box.
    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// Box before the last completed step, for swept checks.
    pub fn prev(&self) -> Aabb {
        self.prev
    }

    /// Velocity, millimetres per second.
    pub fn velocity(&self) -> [i64; 3] {
        self.velocity_mm_s
    }

    /// Mass used when this body trades momentum with another (0 = immovable).
    pub fn mass(&self) -> u32 {
        self.mass
    }

    /// Collision category bits.
    pub fn layer(&self) -> u16 {
        self.layer
    }

    /// Collision mask bits.
    pub fn mask(&self) -> u16 {
        self.mask
    }

    /// Whether this body reacts to `other`'s layer, and it to this body's.
    pub fn interacts_with(&self, other: &Mover) -> bool {
        interacts(self.layer, self.mask, other.layer, other.mask)
    }

    /// What the last step did to this mover.
    pub fn last(&self) -> &MoveResult {
        &self.last
    }

    /// Whether the last step lost any part of the requested movement.
    pub fn was_blocked(&self) -> bool {
        self.last.delta != self.asked
    }

    /// The movement the last step asked for, before anything blocked it.
    pub fn asked(&self) -> [i64; 3] {
        self.asked
    }

    /// Consecutive steps that asked for movement and got nowhere.
    ///
    /// "Asked" is the step's own scaled velocity, so a body that stopped asking
    /// (input released, velocity eaten by a wall and not re-applied) resets to
    /// zero. A player holding forward against a wall is the case this is for.
    pub fn blocked_ticks(&self) -> u32 {
        self.blocked_ticks
    }

    /// Whether another body cut this mover's request in the sweep, before statics.
    ///
    /// `was_blocked` also covers walls; this one is only true when a body stopped
    /// the mover short of where it asked to go.
    pub fn clamped(&self) -> bool {
        self.plan != self.asked
    }
}

/// The other side of a contact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContactOther {
    /// Another mover in the same space.
    Body(u64),
    /// A static box, by its stable id.
    Static(u64),
}

impl ContactOther {
    /// The body id or the static index.
    pub fn id(&self) -> u64 {
        match self {
            Self::Body(id) => *id,
            Self::Static(id) => *id,
        }
    }

    fn rank(&self) -> u8 {
        match self {
            Self::Body(_) => 0,
            Self::Static(_) => 1,
        }
    }
}

/// A pair that ended a step touching (or within the skin the solver leaves).
///
/// `body` is always the mover; `other` is the other mover or the static box.
/// `depth_mm` is positive for interpenetration, zero for flush and negative for
/// the skin gap the slider leaves. This is an **end-of-step** observation: a body
/// that crossed something and ended clear is not reported here (the swept pass
/// stops that from happening in the first place).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Contact {
    /// Space (zone) the pair belongs to.
    pub space: u64,
    /// The mover on this side.
    pub body: u64,
    /// The other side.
    pub other: ContactOther,
    /// Overlap on the separating axis; negative is a gap, down to two skins.
    pub depth_mm: i64,
    /// Dominant axis of `normal` (0 = x, 1 = y, 2 = z). Kept for callers that
    /// only need to know which face was hit; capsules can have a diagonal normal.
    pub axis: u8,
    /// Contact normal, a unit vector scaled by 1000, pointing from `other` to
    /// `body`. For an axis-aligned box this is exactly one of the six axis
    /// directions; for a capsule it is the exact rounded normal.
    pub normal: [i64; 3],
}

/// A static obstacle with an id that survives edits to the space.
///
/// The solver's grid still uses insertion indices internally; contacts and
/// queries translate those back to this id, so removing one wall does not
/// rename every wall after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticBody {
    id: u64,
    aabb: Aabb,
    shape: Shape,
    layer: u16,
    mask: u16,
}

/// The historical name for [`StaticBody`], when every static was a box.
///
/// Kept as an alias so callers that only build boxes do not need to change.
pub type StaticBox = StaticBody;

/// The default layer: everything with no filter reacts to it.
pub const LAYER_DEFAULT: u16 = 1;

/// Whether two layer/mask pairs react to each other.
///
/// Both directions must agree, which is the rule every engine with this feature
/// uses: a bullet that ignores walls is not a wall that ignores bullets, and
/// letting one side opt out alone makes the pair's outcome depend on which body
/// the solver happened to visit first.
pub fn interacts(a_layer: u16, a_mask: u16, b_layer: u16, b_mask: u16) -> bool {
    (a_layer & b_mask) != 0 && (b_layer & a_mask) != 0
}

impl StaticBody {
    /// A box with the caller's id, reacting to everything.
    pub fn new(id: u64, aabb: Aabb) -> Self {
        Self {
            id,
            aabb,
            shape: Shape::Box,
            layer: LAYER_DEFAULT,
            mask: u16::MAX,
        }
    }

    /// A box with an explicit layer and mask.
    pub fn new_filtered(id: u64, aabb: Aabb, layer: u16, mask: u16) -> Self {
        Self {
            id,
            aabb,
            shape: Shape::Box,
            layer,
            mask,
        }
    }

    /// A vertical capsule with the caller's id, reacting to everything.
    pub fn new_capsule(id: u64, center: [i64; 3], capsule: Capsule) -> Self {
        Self::new_capsule_filtered(id, center, capsule, LAYER_DEFAULT, u16::MAX)
    }

    /// A vertical capsule with an explicit layer and mask.
    pub fn new_capsule_filtered(
        id: u64,
        center: [i64; 3],
        capsule: Capsule,
        layer: u16,
        mask: u16,
    ) -> Self {
        Self {
            id,
            aabb: capsule.aabb(center),
            shape: Shape::Capsule(capsule),
            layer,
            mask,
        }
    }

    /// The same body with a new layer and mask, shape unchanged.
    pub fn with_filter(self, layer: u16, mask: u16) -> Self {
        Self {
            layer,
            mask,
            ..self
        }
    }

    /// The same body moved so its centre is `center`, keeping its shape.
    ///
    /// A capsule's envelope is derived from its centre, so this is the only
    /// translation that can preserve both the shape and the broad-phase box.
    /// A box is simply shifted by the difference; its half extents stay put.
    pub fn moved_to(self, center: [i64; 3]) -> Self {
        match self.shape {
            Shape::Box => {
                let old = self.aabb.center();
                let delta = [center[0] - old[0], center[1] - old[1], center[2] - old[2]];
                Self {
                    aabb: self.aabb.translated(delta),
                    ..self
                }
            }
            Shape::Capsule(capsule) => Self {
                aabb: capsule.aabb(center),
                ..self
            },
        }
    }

    /// The collision shape.
    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// The capsule, if this is one.
    pub fn capsule(&self) -> Option<Capsule> {
        self.shape.capsule()
    }

    /// The envelope the broad phase indexes.
    pub fn aabb(&self) -> Aabb {
        self.aabb
    }

    /// Collision category bits.
    pub fn layer(&self) -> u16 {
        self.layer
    }

    /// Collision mask bits.
    pub fn mask(&self) -> u16 {
        self.mask
    }

    /// Whether this box reacts to `layer` / `mask`.
    pub fn interacts_with(&self, layer: u16, mask: u16) -> bool {
        interacts(self.layer, self.mask, layer, mask)
    }

    /// Stable id, assigned by the space or by the caller.
    pub fn id(&self) -> u64 {
        self.id
    }
}

/// Per-step switches, passed through `Sim` so `SpaceSim` does not take eight
/// arguments.
#[derive(Clone, Copy, Debug)]
struct StepOptions {
    max_slides: u8,
    push_passes: u8,
    swept: bool,
    sweep_passes: u8,
    impulses: bool,
    contacts: bool,
}

/// One coordinate space: its statics, its movers, and the grid over the statics.
#[derive(Debug)]
pub struct SpaceSim {
    space: u64,
    statics: Vec<StaticBody>,
    next_static: u64,
    grid: Grid,
    dirty: bool,
    rebuilds: u64,
    movers: Vec<Mover>,
    slider: Slider,
    /// Rebuilt every step: movers move every step, so there is nothing to cache.
    mover_grid: Grid,
    /// What this space's last step did. `Sim::step` sums these, but the sum
    /// cannot answer "which zone pushed"; the per-space copy can.
    last: SpaceStats,
    /// Touching pairs after the last step, sorted; empty unless contacts are on.
    contacts: Vec<Contact>,
}

impl SpaceSim {
    fn new(space: u64, cell_mm: i64) -> Self {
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

    /// Add a static box with a space-assigned id. The grid is rebuilt at the
    /// start of the next step.
    pub fn add_static(&mut self, aabb: Aabb) -> &mut Self {
        let id = self.next_static;
        self.next_static += 1;
        self.add_static_id(id, aabb)
    }

    /// Add a static box with a caller-supplied id.
    ///
    /// The space keeps ids stable across removals; a duplicate id is allowed
    /// but makes [`SpaceSim::remove_static`] remove every box with that id.
    pub fn add_static_id(&mut self, id: u64, aabb: Aabb) -> &mut Self {
        self.next_static = self.next_static.max(id.saturating_add(1));
        self.statics.push(StaticBox::new(id, aabb));
        self.dirty = true;
        self
    }

    /// Add a vertical capsule with a caller-supplied id.
    pub fn add_static_capsule_id(
        &mut self,
        id: u64,
        center: [i64; 3],
        capsule: Capsule,
    ) -> &mut Self {
        self.next_static = self.next_static.max(id.saturating_add(1));
        self.statics
            .push(StaticBody::new_capsule(id, center, capsule));
        self.dirty = true;
        self
    }

    /// Add a vertical capsule with an explicit layer and mask.
    pub fn add_static_capsule_id_filtered(
        &mut self,
        id: u64,
        center: [i64; 3],
        capsule: Capsule,
        layer: u16,
        mask: u16,
    ) -> &mut Self {
        self.next_static = self.next_static.max(id.saturating_add(1));
        self.statics.push(StaticBody::new_capsule_filtered(
            id, center, capsule, layer, mask,
        ));
        self.dirty = true;
        self
    }

    /// Move one static body by id, keeping its id; true if it was there.
    ///
    /// A box may change size; a capsule may only translate, because its envelope
    /// is fixed by `radius` and `half_height`. Passing a different envelope for
    /// a capsule returns `false` rather than silently turning it into a box.
    ///
    /// This is a teleport, not a kinematic body: the box gets no velocity and
    /// does not carry a mover standing on it. A body that ends up inside the new
    /// box is separated by the next step's depenetration.
    pub fn set_static_aabb(&mut self, id: u64, aabb: Aabb) -> bool {
        let Some(wall) = self.statics.iter_mut().find(|wall| wall.id() == id) else {
            return false;
        };
        if let Shape::Capsule(capsule) = wall.shape() {
            if capsule.aabb(aabb.center()) != aabb {
                return false;
            }
        }
        wall.aabb = aabb;
        self.dirty = true;
        true
    }

    /// Remove every static box with `id`; true if one was removed.
    pub fn remove_static(&mut self, id: u64) -> bool {
        let before = self.statics.len();
        self.statics.retain(|wall| wall.id() != id);
        let removed = self.statics.len() != before;
        if removed {
            self.dirty = true;
        }
        removed
    }

    /// Replace every static box, assigning ids `0..n`.
    pub fn set_statics(&mut self, statics: Vec<Aabb>) -> &mut Self {
        self.statics = statics
            .into_iter()
            .enumerate()
            .map(|(id, aabb)| StaticBox::new(id as u64, aabb))
            .collect();
        self.next_static = self.statics.len() as u64;
        self.dirty = true;
        self
    }

    /// Add a mover with mass 1. Ids are the caller's; duplicates are allowed but
    /// make [`SpaceSim::mover`] return the first one.
    pub fn add_body(&mut self, id: u64, body: Aabb, velocity_mm_s: [i64; 3]) -> &mut Self {
        self.add_body_mass(id, body, velocity_mm_s, 1)
    }

    /// Add a mover with an explicit mass. `0` means immovable: it still moves if
    /// it has velocity, but it never loses or gains any of it in a collision.
    pub fn add_body_mass(
        &mut self,
        id: u64,
        body: Aabb,
        velocity_mm_s: [i64; 3],
        mass: u32,
    ) -> &mut Self {
        let empty = MoveResult {
            from: body,
            to: body,
            delta: [0; 3],
            slides: 0,
            pushed_mm: 0,
            hit: false,
        };
        self.movers.push(Mover {
            id,
            body,
            prev: body,
            shape: Shape::Box,
            velocity_mm_s,
            mass,
            layer: LAYER_DEFAULT,
            mask: u16::MAX,
            asked: [0; 3],
            blocked_ticks: 0,
            plan: [0; 3],
            last: empty,
        });
        self
    }

    /// Add a vertical capsule mover with mass 1.
    ///
    /// The stored box is the capsule's AABB, so grids, rendering and triggers
    /// need no new case. The narrow phase uses the rounded shape.
    pub fn add_capsule(
        &mut self,
        id: u64,
        center: [i64; 3],
        capsule: Capsule,
        velocity_mm_s: [i64; 3],
    ) -> &mut Self {
        self.add_capsule_mass(id, center, capsule, velocity_mm_s, 1)
    }

    /// [`SpaceSim::add_capsule`] with an explicit mass.
    pub fn add_capsule_mass(
        &mut self,
        id: u64,
        center: [i64; 3],
        capsule: Capsule,
        velocity_mm_s: [i64; 3],
        mass: u32,
    ) -> &mut Self {
        let body = capsule.aabb(center);
        let empty = MoveResult {
            from: body,
            to: body,
            delta: [0; 3],
            slides: 0,
            pushed_mm: 0,
            hit: false,
        };
        self.movers.push(Mover {
            id,
            body,
            prev: body,
            shape: Shape::Capsule(capsule),
            velocity_mm_s,
            mass,
            layer: LAYER_DEFAULT,
            mask: u16::MAX,
            asked: [0; 3],
            blocked_ticks: 0,
            plan: [0; 3],
            last: empty,
        });
        self
    }

    /// Move a capsule and replace its shape in one teleport.
    ///
    /// Crouch/stand changes the segment length; the caller keeps the feet where
    /// they are by computing the new centre.
    pub fn teleport_capsule(&mut self, id: u64, center: [i64; 3], capsule: Capsule) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            let body = capsule.aabb(center);
            mover.body = body;
            mover.prev = body;
            mover.shape = Shape::Capsule(capsule);
            true
        } else {
            false
        }
    }

    /// Change a mover's velocity; the step applies it next tick.
    pub fn set_velocity(&mut self, id: u64, velocity_mm_s: [i64; 3]) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            mover.velocity_mm_s = velocity_mm_s;
            true
        } else {
            false
        }
    }

    /// Put a mover's box somewhere else without touching its velocity.
    ///
    /// This is a carry, not a move: the previous box is left alone so the next
    /// step's sweep starts from where the body actually was, and the caller that
    /// carried it (a platform) is responsible for not putting it inside a wall.
    pub fn place_body(&mut self, id: u64, body: Aabb) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            mover.body = body;
            true
        } else {
            false
        }
    }

    /// Put a mover's box somewhere else and forget the old box.
    ///
    /// Unlike [`SpaceSim::place_body`], the next step starts from the new box:
    /// this is a teleport/resize, not a carry. A character controller uses it for
    /// a step-up or a crouch, where the body really is at the new place and
    /// sweeping from the old one would collide with the obstacle it stepped over.
    pub fn teleport_body(&mut self, id: u64, body: Aabb) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            mover.body = body;
            mover.prev = body;
            true
        } else {
            false
        }
    }

    /// Change a mover's mass.
    pub fn set_mass(&mut self, id: u64, mass: u32) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            mover.mass = mass;
            true
        } else {
            false
        }
    }

    /// Change which layers a mover is and reacts to.
    ///
    /// Takes effect on the next step; a contact already made this step stands.
    pub fn set_body_filter(&mut self, id: u64, layer: u16, mask: u16) -> bool {
        if let Some(mover) = self.movers.iter_mut().find(|mover| mover.id == id) {
            mover.layer = layer;
            mover.mask = mask;
            true
        } else {
            false
        }
    }

    /// Change which layers a static box is and reacts to.
    ///
    /// Takes effect on the next step; queries see the old filter until the grid
    /// is rebuilt, which is what the world's own static grid handles.
    pub fn set_static_filter(&mut self, id: u64, layer: u16, mask: u16) -> bool {
        let mut found = false;
        for wall in &mut self.statics {
            if wall.id == id {
                wall.layer = layer;
                wall.mask = mask;
                found = true;
            }
        }
        found
    }

    /// Drop a mover by id.
    pub fn remove_body(&mut self, id: u64) -> bool {
        let before = self.movers.len();
        self.movers.retain(|mover| mover.id != id);
        self.movers.len() != before
    }

    /// Rebuild the static grid if statics changed since the last rebuild.
    fn ensure_grid(&mut self) {
        if !self.dirty {
            return;
        }
        self.grid.clear();
        for wall in &self.statics {
            self.grid.insert(wall.aabb());
        }
        self.dirty = false;
        self.rebuilds += 1;
    }

    /// Advance every mover in this space by `dt_ns`.
    fn step(&mut self, dt_ns: u64, options: StepOptions) -> SpaceStats {
        let StepOptions {
            max_slides,
            push_passes,
            swept,
            sweep_passes,
            impulses,
            contacts,
        } = options;
        self.ensure_grid();
        let mut stats = SpaceStats::default();
        for mover in self.movers.iter_mut() {
            mover.prev = mover.body;
            mover.asked = scale(mover.velocity_mm_s, dt_ns);
            mover.plan = mover.asked;
        }
        if swept {
            let (clamped, impulses) = self.swept_pass(sweep_passes, impulses);
            stats.clamped = clamped;
            stats.impulses = impulses;
        }
        let Self {
            grid,
            movers,
            slider,
            statics,
            ..
        } = self;
        let shaped_statics = statics.iter().any(|wall| wall.shape().is_capsule());
        for mover in movers.iter_mut() {
            let filter = LayerFilter::new(statics, mover.layer, mover.mask);
            mover.last = match mover.shape {
                Shape::Box if shaped_statics => {
                    slider.slide_filtered_shapes(grid, mover.prev, mover.plan, max_slides, filter)
                }
                Shape::Box => {
                    slider.slide_filtered(grid, mover.prev, mover.plan, max_slides, filter)
                }
                Shape::Capsule(capsule) => slider.capsule_filtered(
                    grid,
                    mover.prev.center(),
                    capsule,
                    mover.plan,
                    max_slides,
                    filter,
                ),
            };
            mover.body = mover.last.to;
            // A static eats the velocity it blocked, not just the millimetres.
            // Without this a body pressed against a wall keeps reporting speed it
            // never spends, and the next push it receives starts from a lie.
            for axis in 0..3 {
                if mover.plan[axis] != 0 && mover.last.delta[axis] != mover.plan[axis] {
                    mover.velocity_mm_s[axis] = 0;
                }
            }
            let wanted = mover.asked != [0, 0, 0];
            let moved = mover.last.delta;
            let moved_sq = moved[0] * moved[0] + moved[1] * moved[1] + moved[2] * moved[2];
            if wanted && moved_sq <= 1 {
                mover.blocked_ticks = mover.blocked_ticks.saturating_add(1);
            } else {
                mover.blocked_ticks = 0;
            }
            stats.bodies += 1;
            stats.slides += u64::from(mover.last.slides);
            stats.pushed_mm += mover.last.pushed_mm;
            if mover.last.delta != mover.asked {
                stats.blocked += 1;
            }
        }
        let (pushed, separated_mm) = self.resolve_pushes(max_slides, push_passes);
        stats.pushed = pushed;
        // `pushed_mm` is the depenetration this step actually applied: pair
        // separation plus anything a wall clamp had to undo. It used to count
        // only the clamp, so a heap of bodies reported `pushed = 10, pushed_mm = 0`.
        stats.pushed_mm += separated_mm;
        if contacts {
            self.observe_contacts();
            stats.contacts = self.contacts.len() as u64;
        } else {
            self.contacts.clear();
        }
        self.last = stats;
        stats
    }

    /// Rebuild the touching pairs after the step.
    ///
    /// Broad phase is a grid of the mover boxes grown by [`SKIN_MM`], then an
    /// exact `contact` on the real boxes. Statics use the space's static grid the
    /// same way. This is deliberately an observation, not a fifth solver pass:
    /// the pair is already resting where the solver put it.
    fn observe_contacts(&mut self) {
        self.contacts.clear();
        self.mover_grid.clear();
        // Each side of a body pair keeps one skin, so a stopped pair can sit
        // `2 * SKIN_MM` apart. Query one further: the grown boxes must overlap
        // strictly for `Grid` to return them.
        let eps = SKIN_MM * 2;
        let reach = eps + 1;
        for mover in &self.movers {
            self.mover_grid.insert(mover.body.expanded(reach));
        }
        for (ia, ib) in self.mover_grid.pairs() {
            let a = &self.movers[ia as usize];
            let b = &self.movers[ib as usize];
            if !a.interacts_with(b) {
                continue;
            }
            let (body, other, depth, axis, normal) =
                if let Some((distance, normal)) = capsule_pair_distance(a, b) {
                    if distance > eps as f64 {
                        continue;
                    }
                    let (body, other, normal) = if a.id <= b.id {
                        (a.id, b.id, normal)
                    } else {
                        (b.id, a.id, [-normal[0], -normal[1], -normal[2]])
                    };
                    (
                        body,
                        other,
                        -(distance.round() as i64),
                        dominant_axis(normal),
                        normal_mm(normal),
                    )
                } else {
                    let Some((depth, axis)) = a.body.contact(&b.body, eps) else {
                        continue;
                    };
                    let (body, other, body_box, other_box) = if a.id <= b.id {
                        (a.id, b.id, &a.body, &b.body)
                    } else {
                        (b.id, a.id, &b.body, &a.body)
                    };
                    let sign = if body_box.center()[axis] >= other_box.center()[axis] {
                        1
                    } else {
                        -1
                    };
                    let mut normal = [0i64; 3];
                    normal[axis] = sign * 1_000;
                    (body, other, depth, axis as u8, normal)
                };
            self.contacts.push(Contact {
                space: self.space,
                body,
                other: ContactOther::Body(other),
                depth_mm: depth,
                axis,
                normal,
            });
        }
        let Self {
            grid,
            movers,
            contacts,
            statics,
            ..
        } = self;
        let mut ids = Vec::new();
        for mover in movers.iter() {
            grid.query_into(mover.body.expanded(reach), &mut ids);
            for &index in ids.iter() {
                let Some(wall) = statics.get(index as usize) else {
                    continue;
                };
                if !wall.interacts_with(mover.layer, mover.mask) {
                    continue;
                }
                let wall_box = wall.aabb();
                let wall_shape = wall.shape();
                let (depth, axis, normal) = if mover.shape.is_capsule() || wall_shape.is_capsule() {
                    let (gap, normal) = crate::slide::static_gap(
                        mover.shape,
                        &mover.body,
                        center_f64(&mover.body),
                        &wall_box,
                        wall_shape,
                    );
                    if gap > eps as f64 {
                        continue;
                    }
                    (
                        -(gap.round() as i64),
                        dominant_axis(normal),
                        normal_mm(normal),
                    )
                } else {
                    let Some((depth, axis)) = mover.body.contact(&wall_box, eps) else {
                        continue;
                    };
                    let sign = if mover.body.center()[axis] >= wall_box.center()[axis] {
                        1
                    } else {
                        -1
                    };
                    let mut normal = [0i64; 3];
                    normal[axis] = sign * 1_000;
                    (depth, axis as u8, normal)
                };
                contacts.push(Contact {
                    space: self.space,
                    body: mover.id,
                    other: ContactOther::Static(wall.id()),
                    depth_mm: depth,
                    axis,
                    normal,
                });
            }
        }
        contacts.sort_unstable_by_key(|contact| {
            (contact.body, contact.other.rank(), contact.other.id())
        });
    }

    /// Cut every mover's request at the first time another body is in the way.
    ///
    /// Broad phase is the swept box (`prev ∪ prev + plan`), narrow phase is
    /// [`sweep_toi_axis`] on the relative motion, so a pair that would cross
    /// completely inside one step is caught: that is the case an end-of-step
    /// overlap check cannot see at all.
    ///
    /// Four decisions worth naming:
    ///
    /// - **Repeated until nothing changes, at most `passes` times.** One pass is
    ///   order-independent but does not propagate down a queue: the second body
    ///   still plans as if the first had kept going, so it drives into it. Each
    ///   extra pass re-measures against the plans the previous pass produced, which
    ///   is one link of chain per pass — the same budget story as the
    ///   depenetration passes.
    /// - **Positions are split evenly, momentum is not.** Both sides lose their
    ///   share of the step, so a 1 kg body stops a 9 kg one just as well as the
    ///   other way round. What speeds are left afterwards is a separate question,
    ///   answered by [`Self::apply_impulse`]: an inelastic exchange weighted by
    ///   mass, which is what makes a pusher push instead of merely stop.
    /// - **Touching blocks, overlapping does not.** A pair that is already touching
    ///   reports a time of impact of zero; that is a hard stop, not a pass. A pair
    ///   that is already *inside* each other is left to the depenetration pass,
    ///   because freezing it at time zero would make the overlap permanent.
    /// - **The time of impact is measured on the straight request**, not on the
    ///   path `move_and_slide` would take, because that path is only known after
    ///   statics are resolved. A body sliding along a wall is therefore stopped
    ///   by things it would have slid past.
    fn swept_pass(&mut self, passes: u8, impulses: bool) -> (u64, u64) {
        if self.movers.len() < 2 || passes == 0 {
            return (0, 0);
        }
        let mut touched = vec![false; self.movers.len()];
        let mut impulse_count = 0;
        for _ in 0..passes {
            self.mover_grid.clear();
            for mover in &self.movers {
                let swept = mover.prev.union(&mover.prev.translated(mover.plan));
                self.mover_grid.insert(swept);
            }
            let pairs = self.mover_grid.pairs();
            if pairs.is_empty() {
                break;
            }
            // Per mover: the smallest time of impact and how it arrived. A box
            // pair records a face axis; a capsule pair records the exact normal
            // (which can be diagonal) so the plan is clipped by a plane, not a
            // box slab.
            let mut limit = vec![1.0f32; self.movers.len()];
            let mut face = vec![usize::MAX; self.movers.len()];
            let mut plane: Vec<Option<[f64; 3]>> = vec![None; self.movers.len()];
            // Pairs that arrive inside this pass, for the momentum exchange.
            let mut contacts: Vec<(usize, usize, usize)> = Vec::new();
            let mut capsule_contacts: Vec<(usize, usize, [f64; 3])> = Vec::new();
            for (ia, ib) in pairs {
                let (ia, ib) = (ia as usize, ib as usize);
                let (a, b) = (&self.movers[ia], &self.movers[ib]);
                if !a.interacts_with(b) {
                    continue;
                }
                if a.shape.is_capsule() || b.shape.is_capsule() {
                    let Some((t, normal)) = capsule_pair_toi(a, b) else {
                        continue;
                    };
                    if t < 1.0 {
                        capsule_contacts.push((ia, ib, normal));
                    }
                    let t = t as f32;
                    if t < limit[ia] {
                        limit[ia] = t;
                        face[ia] = usize::MAX;
                        plane[ia] = Some(normal);
                    }
                    if t < limit[ib] {
                        limit[ib] = t;
                        face[ib] = usize::MAX;
                        plane[ib] = Some([-normal[0], -normal[1], -normal[2]]);
                    }
                    continue;
                }
                let rel = [
                    a.plan[0] - b.plan[0],
                    a.plan[1] - b.plan[1],
                    a.plan[2] - b.plan[2],
                ];
                if rel == [0, 0, 0] {
                    // Same motion, or both still: nothing can be learned from a sweep.
                    continue;
                }
                let Some((mut t, axis)) = sweep_toi_axis(&a.prev, rel, &b.prev) else {
                    continue;
                };
                if t <= 0.0 {
                    // Zero time of impact is either "they touch" (a hard stop) or
                    // "they already overlap" (depenetration's problem).
                    if a.prev.overlaps(&b.prev) {
                        continue;
                    }
                    t = 0.0;
                }
                if t < 1.0 {
                    contacts.push((ia, ib, axis));
                }
                if t < limit[ia] {
                    limit[ia] = t;
                    face[ia] = axis;
                    plane[ia] = None;
                }
                // The b side arrives through the opposite face of the same slab.
                if t < limit[ib] {
                    limit[ib] = t;
                    face[ib] = axis;
                    plane[ib] = None;
                }
            }
            let mut any = false;
            for index in 0..self.movers.len() {
                if limit[index] >= 1.0 {
                    continue;
                }
                let mover = &mut self.movers[index];
                let plan = match plane[index] {
                    Some(normal) => clamp_to_normal(mover.plan, limit[index], normal),
                    None => clamp_to(mover.plan, limit[index], face[index]),
                };
                if plan == mover.plan {
                    continue;
                }
                mover.plan = plan;
                touched[index] = true;
                any = true;
            }
            if impulses {
                for (ia, ib, axis) in contacts {
                    impulse_count += u64::from(self.apply_impulse(ia, ib, axis));
                }
                for (ia, ib, normal) in capsule_contacts {
                    impulse_count += u64::from(self.apply_impulse_normal(ia, ib, normal));
                }
            }
            if !any {
                break;
            }
        }
        let clamped = touched.iter().filter(|touched| **touched).count() as u64;
        (clamped, impulse_count)
    }

    /// Trade normal velocity between two bodies that just met: one inelastic
    /// exchange weighted by mass, no restitution, no friction.
    ///
    /// Only the component along the face they met through changes; the rest of
    /// each velocity survives, so a body shoved sideways keeps sliding. Mass 0 is
    /// infinite: it keeps its velocity and the other side matches it. Returns
    /// whether anything happened — a pair already separating is left alone, which
    /// is also what stops the repeated passes from trading the same contact twice.
    fn apply_impulse(&mut self, ia: usize, ib: usize, axis: usize) -> bool {
        let (a, b) = (&self.movers[ia], &self.movers[ib]);
        let (ma, mb) = (a.mass, b.mass);
        if ma == 0 && mb == 0 {
            return false;
        }
        // Which side is `a` on? That decides which sign of motion closes the gap.
        let sign: i64 = if a.prev.center()[axis] <= b.prev.center()[axis] {
            1
        } else {
            -1
        };
        let va = a.velocity_mm_s[axis];
        let vb = b.velocity_mm_s[axis];
        if (va - vb) * sign <= 0 {
            return false;
        }
        // The immovable side dictates: mass 0 keeps its velocity and the other
        // side takes it, which is exactly "a wall made of a body".
        let common = if ma == 0 {
            va
        } else if mb == 0 {
            vb
        } else {
            let total = ma as i128 + mb as i128;
            ((ma as i128 * va as i128 + mb as i128 * vb as i128) / total) as i64
        };
        self.movers[ia].velocity_mm_s[axis] = common;
        self.movers[ib].velocity_mm_s[axis] = common;
        true
    }

    /// The same inelastic exchange along an arbitrary unit normal.
    ///
    /// `normal` points from `b` toward `a`. The pair is approaching when the
    /// relative velocity along that normal is negative; a separating pair is
    /// left alone. Only the normal component changes, so a capsule shoved
    /// sideways keeps its tangential velocity.
    fn apply_impulse_normal(&mut self, ia: usize, ib: usize, normal: [f64; 3]) -> bool {
        let (a, b) = (&self.movers[ia], &self.movers[ib]);
        let (ma, mb) = (a.mass, b.mass);
        if ma == 0 && mb == 0 {
            return false;
        }
        let va = a.velocity_mm_s[0] as f64 * normal[0]
            + a.velocity_mm_s[1] as f64 * normal[1]
            + a.velocity_mm_s[2] as f64 * normal[2];
        let vb = b.velocity_mm_s[0] as f64 * normal[0]
            + b.velocity_mm_s[1] as f64 * normal[1]
            + b.velocity_mm_s[2] as f64 * normal[2];
        if va - vb >= 0.0 {
            return false;
        }
        let common = if ma == 0 {
            va
        } else if mb == 0 {
            vb
        } else {
            let total = ma as f64 + mb as f64;
            (ma as f64 * va + mb as f64 * vb) / total
        };
        // Update only the normal component; the tangential part survives.
        let delta_a = [
            normal[0] * (common - va),
            normal[1] * (common - va),
            normal[2] * (common - va),
        ];
        let delta_b = [
            normal[0] * (common - vb),
            normal[1] * (common - vb),
            normal[2] * (common - vb),
        ];
        for axis in 0..3 {
            self.movers[ia].velocity_mm_s[axis] =
                (self.movers[ia].velocity_mm_s[axis] as f64 + delta_a[axis]).round() as i64;
            self.movers[ib].velocity_mm_s[axis] =
                (self.movers[ib].velocity_mm_s[axis] as f64 + delta_b[axis]).round() as i64;
        }
        true
    }

    /// Separate movers that ended the step overlapping, then push them back out
    /// of any wall they were shoved into.
    ///
    /// This is the backstop, not the main response: [`Self::swept_pass`] already
    /// stops anything that would arrive, so what is left here is what no sweep can
    /// see — bodies that were created overlapping, or pushed into each other by a
    /// clamp. It separates them and never claims they stopped each other, which is
    /// why `StepStats::pushed` is a count, not a proof of contact.
    fn resolve_pushes(&mut self, max_slides: u8, push_passes: u8) -> (u64, i64) {
        if self.movers.len() < 2 || push_passes == 0 {
            return (0, 0);
        }
        let mut pushed = vec![false; self.movers.len()];
        // Corrections are accumulated for the whole pass and applied at once
        // (Jacobi, not Gauss-Seidel). Applying each pair as it is found lets the
        // later pairs undo the earlier ones: a row of overlapping bodies then
        // oscillates between "separated" and "overlapping by the same amount"
        // forever, no matter how many passes are bought. M1.66's gate caught
        // exactly that — 10 bodies born 10 mm apart settled at a permanent 4 mm.
        let mut delta = vec![[0i64; 3]; self.movers.len()];
        let mut applied_mm = 0i64;
        for _ in 0..push_passes {
            self.mover_grid.clear();
            for mover in &self.movers {
                self.mover_grid.insert(mover.body);
            }
            let pairs = self.mover_grid.pairs();
            if pairs.is_empty() {
                break;
            }
            delta.fill([0; 3]);
            let mut any = false;
            for (ia, ib) in pairs {
                let (ia, ib) = (ia as usize, ib as usize);
                if !self.movers[ia].interacts_with(&self.movers[ib]) {
                    continue;
                }
                if let Some((distance, normal)) =
                    capsule_pair_distance(&self.movers[ia], &self.movers[ib])
                {
                    let depth = SKIN_MM as f64 - distance;
                    if depth <= 0.0 {
                        continue;
                    }
                    let depth = depth.ceil() as i64;
                    let half = depth / 2;
                    let rest = depth - half;
                    let shift_a = normal_shift(normal, half);
                    let shift_b = normal_shift(normal, rest);
                    for axis in 0..3 {
                        delta[ia][axis] += shift_a[axis];
                        delta[ib][axis] -= shift_b[axis];
                    }
                    pushed[ia] = true;
                    pushed[ib] = true;
                    any = true;
                    continue;
                }
                if self.movers[ia].shape.is_capsule() || self.movers[ib].shape.is_capsule() {
                    continue;
                }
                let (a, b) = (self.movers[ia].body, self.movers[ib].body);
                let Some((depth, axis, sign)) = b.separation(&a) else {
                    continue;
                };
                if depth <= 0 {
                    continue;
                }
                // Half each, remainder to the later body so both always move.
                let half = depth / 2;
                let rest = depth - half;
                delta[ib][axis] += sign * rest;
                delta[ia][axis] -= sign * half;
                pushed[ia] = true;
                pushed[ib] = true;
                any = true;
            }
            if !any {
                break;
            }
            for (mover, correction) in self.movers.iter_mut().zip(delta.iter()) {
                if *correction != [0, 0, 0] {
                    mover.body = mover.body.translated(*correction);
                    applied_mm += correction.iter().map(|by| by.abs()).sum::<i64>();
                }
            }
        }
        let Self {
            grid,
            movers,
            slider,
            statics,
            ..
        } = self;
        let shaped_statics = statics.iter().any(|wall| wall.shape().is_capsule());
        let mut count = 0;
        for (index, mover) in movers.iter_mut().enumerate() {
            if !pushed[index] {
                continue;
            }
            count += 1;
            // A push can put a mover inside a wall; zero-delta slide is the
            // depenetration pass, and it must not pretend the mover moved.
            let filter = LayerFilter::new(statics, mover.layer, mover.mask);
            let clamp = match mover.shape {
                Shape::Box if shaped_statics => {
                    slider.slide_filtered_shapes(grid, mover.body, [0; 3], max_slides, filter)
                }
                Shape::Box => slider.slide_filtered(grid, mover.body, [0; 3], max_slides, filter),
                Shape::Capsule(capsule) => slider.capsule_filtered(
                    grid,
                    mover.body.center(),
                    capsule,
                    [0; 3],
                    max_slides,
                    filter,
                ),
            };
            mover.body = clamp.to;
            mover.last.to = clamp.to;
            mover.last.pushed_mm += clamp.pushed_mm;
            applied_mm += clamp.pushed_mm;
        }
        (count, applied_mm)
    }
}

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
    fn add(&mut self, space: SpaceStats) {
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
    cell_mm: i64,
    max_slides: u8,
    push_passes: u8,
    swept: bool,
    sweep_passes: u8,
    impulses: bool,
    contacts: bool,
    spaces: Vec<SpaceSim>,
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

/// Shorten one axis at `t`, then give back the skin so contact never becomes
/// overlap. Truncation, not rounding: rounding up would land inside the other box.
fn center_f64(boxed: &Aabb) -> [f64; 3] {
    let center = boxed.center();
    [center[0] as f64, center[1] as f64, center[2] as f64]
}

fn dominant_axis(normal: [f64; 3]) -> u8 {
    let mut axis = 0;
    for candidate in 1..3 {
        if normal[candidate].abs() > normal[axis].abs() {
            axis = candidate;
        }
    }
    axis as u8
}

fn normal_mm(normal: [f64; 3]) -> [i64; 3] {
    [
        (normal[0] * 1_000.0).round() as i64,
        (normal[1] * 1_000.0).round() as i64,
        (normal[2] * 1_000.0).round() as i64,
    ]
}

fn normal_shift(normal: [f64; 3], amount: i64) -> [i64; 3] {
    let mut shift = [0i64; 3];
    for axis in 0..3 {
        shift[axis] = (normal[axis] * amount as f64).round() as i64;
    }
    shift
}

/// Distance between two vertical capsules and the normal from `b` toward `a`.
///
/// Both segments run along Y, so the horizontal offset is constant and only the
/// vertical gap between the two segments varies. The surface distance subtracts
/// both radii. When the segments overlap completely the closest points are
/// ambiguous; the bounding boxes' least-penetration axis supplies a stable push
/// direction, matching what the depenetration pass needs.
pub(crate) fn capsule_capsule_distance(
    a_center: [f64; 3],
    a: Capsule,
    b_center: [f64; 3],
    b: Capsule,
) -> (f64, [f64; 3]) {
    let dx = a_center[0] - b_center[0];
    let dz = a_center[2] - b_center[2];
    let horizontal = (dx * dx + dz * dz).sqrt();
    let a_min = a_center[1] - a.half_height_mm as f64;
    let a_max = a_center[1] + a.half_height_mm as f64;
    let b_min = b_center[1] - b.half_height_mm as f64;
    let b_max = b_center[1] + b.half_height_mm as f64;
    let (vertical_gap, vertical_sign) = if a_max < b_min {
        // `a` is below `b`; the normal from `b` toward `a` points down.
        (b_min - a_max, -1.0)
    } else if b_max < a_min {
        // `a` is above `b`; the normal from `b` toward `a` points up.
        (a_min - b_max, 1.0)
    } else {
        (0.0, 1.0)
    };
    let segment_distance = (horizontal * horizontal + vertical_gap * vertical_gap).sqrt();
    let gap = segment_distance - a.radius_mm as f64 - b.radius_mm as f64;
    if segment_distance > 1.0e-9 {
        let normal = [
            dx / segment_distance,
            vertical_sign * vertical_gap / segment_distance,
            dz / segment_distance,
        ];
        (gap, normal)
    } else {
        let a_box = a.aabb([
            a_center[0].round() as i64,
            a_center[1].round() as i64,
            a_center[2].round() as i64,
        ]);
        let b_box = b.aabb([
            b_center[0].round() as i64,
            b_center[1].round() as i64,
            b_center[2].round() as i64,
        ]);
        let Some((_, axis, sign)) = a_box.separation(&b_box) else {
            return (gap, [0.0, 1.0, 0.0]);
        };
        let mut normal = [0.0; 3];
        normal[axis] = sign as f64;
        (gap, normal)
    }
}

pub(crate) fn capsule_capsule_toi(
    a_center: [f64; 3],
    a: Capsule,
    b_center: [f64; 3],
    b: Capsule,
    delta: [f64; 3],
) -> Option<(f64, [f64; 3])> {
    if delta == [0.0, 0.0, 0.0] {
        return None;
    }
    let mut t = 0.0f64;
    for _ in 0..24 {
        let at = [
            a_center[0] + delta[0] * t,
            a_center[1] + delta[1] * t,
            a_center[2] + delta[2] * t,
        ];
        let (gap, normal) = capsule_capsule_distance(at, a, b_center, b);
        let approach = delta[0] * normal[0] + delta[1] * normal[1] + delta[2] * normal[2];
        if gap <= SKIN_MM as f64 {
            if approach < -1.0e-9 {
                return Some((t, normal));
            }
            return None;
        }
        if approach >= -1.0e-9 {
            return None;
        }
        let dt = (gap - SKIN_MM as f64) / -approach;
        if dt <= 1.0e-9 {
            return Some((t, normal));
        }
        t += dt;
        if t >= 1.0 {
            return None;
        }
    }
    None
}

/// Signed gap between a capsule mover and a box mover, and the normal from the
/// box toward the capsule. `None` means this pair has no capsule side.
///
/// Positive is a gap, zero is flush, negative is overlap. This is the same
/// closest-point distance the static slider uses, so a capsule's body contact
/// is the same rounded shape as its wall contact.
fn capsule_pair_distance(a: &Mover, b: &Mover) -> Option<(f64, [f64; 3])> {
    match (a.shape, b.shape) {
        (Shape::Capsule(capsule), Shape::Box) => {
            Some(capsule_box(center_f64(&a.body), capsule, &b.body))
        }
        (Shape::Box, Shape::Capsule(capsule)) => {
            let (distance, normal) = capsule_box(center_f64(&b.body), capsule, &a.body);
            // capsule_box points from a (the box) toward b (the capsule);
            // the pair contract points from b back toward a.
            Some((distance, [-normal[0], -normal[1], -normal[2]]))
        }
        (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => Some(capsule_capsule_distance(
            center_f64(&a.body),
            a_capsule,
            center_f64(&b.body),
            b_capsule,
        )),
        _ => None,
    }
}

/// Earliest time the capsule side reaches the box side, plus the normal that
/// pushes the capsule away from the box.
fn capsule_pair_toi(a: &Mover, b: &Mover) -> Option<(f64, [f64; 3])> {
    match (a.shape, b.shape) {
        (Shape::Capsule(capsule), Shape::Box) => {
            let (gap, _) = capsule_box(center_f64(&a.prev), capsule, &b.prev);
            if gap < 0.0 {
                // Already inside: depenetration owns this, not the sweep.
                return None;
            }
            let rel = [
                (a.plan[0] - b.plan[0]) as f64,
                (a.plan[1] - b.plan[1]) as f64,
                (a.plan[2] - b.plan[2]) as f64,
            ];
            if rel == [0.0, 0.0, 0.0] {
                return None;
            }
            capsule_toi(center_f64(&a.prev), capsule, rel, &b.prev).filter(|(time, _)| *time < 1.0)
        }
        (Shape::Box, Shape::Capsule(capsule)) => {
            let (gap, _) = capsule_box(center_f64(&b.prev), capsule, &a.prev);
            if gap < 0.0 {
                return None;
            }
            let rel = [
                (b.plan[0] - a.plan[0]) as f64,
                (b.plan[1] - a.plan[1]) as f64,
                (b.plan[2] - a.plan[2]) as f64,
            ];
            if rel == [0.0, 0.0, 0.0] {
                return None;
            }
            capsule_toi(center_f64(&b.prev), capsule, rel, &a.prev)
                .filter(|(time, _)| *time < 1.0)
                .map(|(time, normal)| (time, [-normal[0], -normal[1], -normal[2]]))
        }
        (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => {
            let (gap, _) = capsule_capsule_distance(
                center_f64(&a.prev),
                a_capsule,
                center_f64(&b.prev),
                b_capsule,
            );
            if gap < 0.0 {
                return None;
            }
            let rel = [
                (a.plan[0] - b.plan[0]) as f64,
                (a.plan[1] - b.plan[1]) as f64,
                (a.plan[2] - b.plan[2]) as f64,
            ];
            if rel == [0.0, 0.0, 0.0] {
                return None;
            }
            capsule_capsule_toi(
                center_f64(&a.prev),
                a_capsule,
                center_f64(&b.prev),
                b_capsule,
                rel,
            )
            .filter(|(time, _)| *time < 1.0)
        }
        _ => None,
    }
}

fn clamp_to_normal(delta: [i64; 3], t: f32, normal: [f64; 3]) -> [i64; 3] {
    // `t == 0` is a pair already touching: keep the tangential part of this
    // frame's request instead of freezing the mover against the surface.
    let factor = if t <= 0.0 { 1.0 } else { t as f64 };
    let mut out = [0i64; 3];
    for axis in 0..3 {
        out[axis] = (delta[axis] as f64 * factor).round() as i64;
    }
    let into = out[0] as f64 * normal[0] + out[1] as f64 * normal[1] + out[2] as f64 * normal[2];
    if into < 0.0 {
        // Remove the component that goes into the surface, then keep one skin
        // of clearance, exactly like the axis-aligned clamp does.
        for axis in 0..3 {
            out[axis] -= (normal[axis] * into).round() as i64;
            out[axis] += (normal[axis] * SKIN_MM as f64).round() as i64;
        }
    }
    out
}

fn clamp_to(delta: [i64; 3], t: f32, face: usize) -> [i64; 3] {
    let mut out = [0i64; 3];
    for axis in 0..3 {
        let d = delta[axis];
        if d == 0 {
            continue;
        }
        let n = (d as f64 * t as f64) as i64;
        let n = if axis == face && n != 0 {
            n - d.signum() * SKIN_MM
        } else {
            n
        };
        out[axis] = if d > 0 { n.max(0) } else { n.min(0) };
    }
    out
}

/// `velocity * dt` in millimetres, rounded to nearest, through i128 so a fast
/// body over a long frame cannot wrap.
///
/// Rounding, not truncation, because the leftover matters: 120 Hz and 60 Hz must
/// cover the same distance over the same wall time, and truncating loses up to a
/// millimetre per step — 60 mm after one second at 120 mm/s. With rounding the
/// two rates agree exactly whenever the per-step distance is a whole millimetre.
fn scale(velocity_mm_s: [i64; 3], dt_ns: u64) -> [i64; 3] {
    let dt = dt_ns as i128;
    let half = 500_000_000i128;
    let axis = |v: i64| {
        let n = v as i128 * dt;
        (if n >= 0 {
            (n + half) / 1_000_000_000
        } else {
            (n - half) / 1_000_000_000
        }) as i64
    };
    [
        axis(velocity_mm_s[0]),
        axis(velocity_mm_s[1]),
        axis(velocity_mm_s[2]),
    ]
}

#[cfg(test)]
mod layers {
    use trit_spatial::Aabb;

    use crate::{Sim, LAYER_DEFAULT};

    const WALL: u16 = 2;
    const BULLET: u16 = 4;

    fn cube(center: [i64; 3], half: i64) -> Aabb {
        Aabb::new(
            [center[0] - half, center[1] - half, center[2] - half],
            [center[0] + half, center[1] + half, center[2] + half],
        )
    }

    /// One tick of 100 ms at 60 m/s: 6 m, several times the wall.
    fn fly(sim: &mut Sim) {
        sim.step(100_000_000);
    }

    fn arena() -> Sim {
        let mut sim = Sim::new(2_000);
        sim.space_mut(7)
            .add_static_id(9, cube([3_000, 500, 0], 250));
        assert!(sim.space_mut(7).set_static_filter(9, WALL, u16::MAX));
        // Flush against the wall face at 2 750: a held key makes no progress
        // from the first tick, which is what the blocked-tick tests assert.
        sim.space_mut(7)
            .add_body(1, cube([2_450, 500, 0], 300), [60_000, 0, 0]);
        sim
    }

    #[test]
    fn a_bullet_passes_a_wall_it_ignores() {
        let mut sim = arena();
        assert!(sim.space_mut(7).set_body_filter(1, BULLET, LAYER_DEFAULT));
        fly(&mut sim);
        let body = sim.space(7).unwrap().mover(1).unwrap().body();
        assert!(body.min[0] > 3_000, "bullet stopped at {:?}", body);
    }

    #[test]
    fn a_body_on_a_layer_the_wall_reacts_to_is_stopped() {
        let mut sim = arena();
        fly(&mut sim);
        let body = sim.space(7).unwrap().mover(1).unwrap().body();
        assert!(body.max[0] <= 2_750, "body reached {:?}", body);
    }

    #[test]
    fn one_side_ignoring_is_not_enough() {
        // The bullet reacts to the wall, the wall does not react to the bullet:
        // the pair still does not interact. Otherwise the outcome would depend
        // on which body the solver visited first.
        let mut sim = Sim::new(2_000);
        sim.space_mut(7)
            .add_static_id(9, cube([3_000, 500, 0], 250));
        assert!(sim.space_mut(7).set_static_filter(9, WALL, 1));
        sim.space_mut(7)
            .add_body(1, cube([0, 500, 0], 300), [60_000, 0, 0]);
        assert!(sim.space_mut(7).set_body_filter(1, BULLET, u16::MAX));
        fly(&mut sim);
        let body = sim.space(7).unwrap().mover(1).unwrap().body();
        assert!(body.min[0] > 3_000, "bullet stopped at {:?}", body);
    }

    #[test]
    fn ignored_pairs_do_not_touch() {
        let mut sim = Sim::new(2_000).with_contacts(true);
        sim.space_mut(7)
            .add_body_mass(1, cube([500, 500, 0], 300), [0; 3], 0);
        sim.space_mut(7)
            .add_body_mass(2, cube([700, 500, 0], 300), [0; 3], 0);
        assert!(sim.space_mut(7).set_body_filter(1, 1, 1));
        assert!(sim.space_mut(7).set_body_filter(2, 2, 2));
        sim.step(8_333_333);
        assert!(sim.space(7).unwrap().contacts().is_empty());
    }

    #[test]
    fn a_body_held_against_a_wall_counts_blocked_ticks() {
        let mut sim = arena();
        for _ in 0..5 {
            assert!(sim.space_mut(7).set_velocity(1, [60_000, 0, 0]));
            sim.step(100_000_000);
        }
        assert_eq!(sim.space(7).unwrap().mover(1).unwrap().blocked_ticks(), 5);
    }

    #[test]
    fn releasing_the_key_resets_the_count() {
        let mut sim = arena();
        for _ in 0..3 {
            assert!(sim.space_mut(7).set_velocity(1, [60_000, 0, 0]));
            sim.step(100_000_000);
        }
        assert_eq!(sim.space(7).unwrap().mover(1).unwrap().blocked_ticks(), 3);
        assert!(sim.space_mut(7).set_velocity(1, [-60_000, 0, 0]));
        sim.step(100_000_000);
        assert_eq!(sim.space(7).unwrap().mover(1).unwrap().blocked_ticks(), 0);
    }

    #[test]
    fn ignored_pairs_do_not_push() {
        let mut sim = Sim::new(2_000);
        sim.space_mut(7)
            .add_body_mass(1, cube([500, 500, 0], 300), [0; 3], 1);
        sim.space_mut(7)
            .add_body_mass(2, cube([700, 500, 0], 300), [0; 3], 1);
        assert!(sim.space_mut(7).set_body_filter(1, 1, 1));
        assert!(sim.space_mut(7).set_body_filter(2, 2, 2));
        sim.step(8_333_333);
        let space = sim.space(7).unwrap();
        assert_eq!(space.mover(1).unwrap().body().center(), [500, 500, 0]);
        assert_eq!(space.mover(2).unwrap().body().center(), [700, 500, 0]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP_120: u64 = 8_333_333;

    /// 216 m/s at 120 Hz = 1 800 mm of ask per step.
    fn fast() -> [i64; 3] {
        [216_000, 0, 0]
    }

    fn wall(x: i64) -> Aabb {
        Aabb::new([x, 0, -1_500], [x + 500, 2_000, 1_500])
    }

    #[test]
    fn a_space_stops_its_own_bodies_at_the_skin() {
        let mut sim = Sim::new(2_000);
        sim.space_mut(7).add_static(wall(3_000));
        sim.space_mut(7)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast());

        for _ in 0..4 {
            sim.step(STEP_120);
        }
        let mover = sim.space(7).expect("space").mover(1).expect("mover");
        assert_eq!(mover.body().max[0], 3_000 - SKIN_MM);
        // M1.60: the wall took the velocity too, so the body stops asking.
        assert_eq!(mover.velocity(), [0, 0, 0]);
        assert!(!mover.was_blocked(), "nothing left to ask for");
        assert_eq!(mover.last().pushed_mm, 0);
    }

    #[test]
    fn a_wall_in_one_space_never_touches_a_body_in_another() {
        let mut sim = Sim::new(2_000);
        sim.space_mut(1).add_static(wall(3_000));
        // Same numbers, different space: nothing in its way.
        sim.space_mut(2)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast());

        for _ in 0..4 {
            sim.step(STEP_120);
        }
        assert!(
            sim.space(1).expect("space 1").mover(1).is_none(),
            "space 1 has no bodies"
        );
        let free = sim.space(2).expect("space 2").mover(1).expect("mover");
        assert_eq!(free.body().center()[0], 4 * 1_800);
        assert!(!free.was_blocked());
    }

    #[test]
    fn the_grid_is_rebuilt_for_edits_not_for_ticks() {
        let mut sim = Sim::new(2_000);
        sim.space_mut(3).add_static(wall(3_000));
        sim.space_mut(3)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast());

        sim.step(STEP_120);
        assert_eq!(sim.space(3).expect("space").rebuilds(), 1);
        for _ in 0..10 {
            sim.step(STEP_120);
        }
        assert_eq!(
            sim.space(3).expect("space").rebuilds(),
            1,
            "ten steps, one rebuild"
        );

        sim.space_mut(3).add_static(wall(9_000));
        sim.step(STEP_120);
        assert_eq!(sim.space(3).expect("space").rebuilds(), 2);
    }

    #[test]
    fn the_same_wall_time_moves_the_same_distance_at_60_and_120_hz() {
        let mut fast_hz = Sim::new(2_000);
        fast_hz
            .space_mut(0)
            .add_body(1, Aabb::cube([0, 500, 0], 150), [120_000, 0, 0]);
        for _ in 0..120 {
            fast_hz.step(STEP_120);
        }
        let mut slow_hz = Sim::new(2_000);
        slow_hz
            .space_mut(0)
            .add_body(1, Aabb::cube([0, 500, 0], 150), [120_000, 0, 0]);
        for _ in 0..60 {
            slow_hz.step(STEP_120 * 2);
        }
        let a = fast_hz.space(0).expect("a").mover(1).expect("a").body();
        let b = slow_hz.space(0).expect("b").mover(1).expect("b").body();
        assert!(
            (a.center()[0] - b.center()[0]).abs() <= 1,
            "{} vs {}",
            a.center()[0],
            b.center()[0]
        );
    }

    #[test]
    fn spawn_overlap_is_separated_by_the_backstop() {
        // The sweep cannot help: both bodies are inside each other before the
        // step and neither moves, so there is no time of impact to find.
        let mut sim = Sim::new(2_000);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 500, 0], 150), [0, 0, 0])
            .add_body(2, Aabb::cube([200, 500, 0], 150), [0, 0, 0]);
        let stats = sim.step(STEP_120);
        assert_eq!(stats.pushed, 2);
        assert_eq!(stats.clamped, 0, "no motion, nothing to sweep");
        let a = sim.space(1).expect("space").mover(1).expect("a").body();
        let b = sim.space(1).expect("space").mover(2).expect("b").body();
        assert!(!a.overlaps(&b), "{:?} vs {:?}", a, b);
    }

    #[test]
    fn without_passes_the_overlap_stays() {
        let mut sim = Sim::new(2_000).with_push_passes(0);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 500, 0], 150), [0, 0, 0])
            .add_body(2, Aabb::cube([200, 500, 0], 150), [0, 0, 0]);
        let stats = sim.step(STEP_120);
        assert_eq!(stats.pushed, 0);
        let a = sim.space(1).expect("space").mover(1).expect("a").body();
        let b = sim.space(1).expect("space").mover(2).expect("b").body();
        assert!(a.overlaps(&b), "no passes, still overlapping");
    }

    #[test]
    fn a_full_crossing_inside_one_step_is_stopped() {
        // M1.58 wrote this case down as a limit: they cross and end apart, so
        // depenetration saw nothing. The sweep sees the path, not the end state.
        let mut sim = Sim::new(2_000);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast())
            .add_body(2, Aabb::cube([1_000, 500, 0], 150), [-216_000, 0, 0]);
        let stats = sim.step(STEP_120);
        assert_eq!(stats.clamped, 2, "both sides lose their share");
        assert_eq!(
            stats.pushed, 0,
            "nothing to separate: they never overlapped"
        );
        let a = sim.space(1).expect("space").mover(1).expect("a");
        let b = sim.space(1).expect("space").mover(2).expect("b");
        assert!(a.body().center()[0] < b.body().center()[0], "no swap");
        assert!(!a.body().overlaps(&b.body()));
        let gap = b.body().min[0] - a.body().max[0];
        assert!(
            (SKIN_MM..=2 * SKIN_MM).contains(&gap),
            "gap {} should be the skin plus truncation",
            gap
        );
        assert!(a.clamped() && b.clamped());
        assert!(a.was_blocked() && b.was_blocked());
    }

    #[test]
    fn an_immovable_body_blocks_a_fast_one_and_does_not_move() {
        let mut sim = Sim::new(2_000);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast());
        sim.space_mut(1)
            .add_body_mass(2, Aabb::cube([1_000, 500, 0], 150), [0, 0, 0], 0);
        for _ in 0..4 {
            sim.step(STEP_120);
        }
        let space = sim.space(1).expect("space");
        let a = space.mover(1).expect("a").body();
        let b = space.mover(2).expect("b").body();
        assert_eq!(b.center(), [1_000, 500, 0], "mass 0 never moves");
        assert_eq!(a.center()[0], 1_000 - 150 - 150 - SKIN_MM);
        assert!(a.center()[0] < 1_000, "it never got past the blocker");
        let still = space.mover(2).expect("b");
        assert_eq!(still.velocity(), [0, 0, 0], "and it keeps its velocity");
        let pusher = space.mover(1).expect("a");
        assert_eq!(pusher.velocity(), [0, 0, 0], "the pusher is stopped dead");
    }

    #[test]
    fn a_pusher_moves_the_body_it_hits() {
        // Equal masses, inelastic: 1 800 mm/step splits into 900 each, and the
        // pair then travels together — this is the whole point of the impulse.
        let mut sim = Sim::new(2_000);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast())
            .add_body(2, Aabb::cube([1_000, 500, 0], 150), [0, 0, 0]);
        let first = sim.step(STEP_120);
        assert_eq!(first.impulses, 1);
        let space = sim.space(1).expect("space");
        assert_eq!(space.mover(1).expect("a").velocity()[0], 108_000);
        assert_eq!(space.mover(2).expect("b").velocity()[0], 108_000);
        // The pair is touching (to the skin) and the box has not moved yet: the
        // exchange pays out on the next step.
        let box_before = space.mover(2).expect("b").body().center()[0];
        assert_eq!(box_before, 1_000);
        for _ in 0..3 {
            sim.step(STEP_120);
        }
        let space = sim.space(1).expect("space");
        let a = space.mover(1).expect("a").body();
        let b = space.mover(2).expect("b").body();
        assert!(
            b.center()[0] > 2_000,
            "the box was pushed: {}",
            b.center()[0]
        );
        assert_eq!(
            b.min[0] - a.max[0],
            SKIN_MM,
            "and the pusher stayed in contact instead of overlapping"
        );
    }

    #[test]
    fn a_heavy_body_takes_less_of_the_velocity() {
        let mut sim = Sim::new(2_000);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast());
        sim.space_mut(1)
            .add_body_mass(2, Aabb::cube([1_000, 500, 0], 150), [0, 0, 0], 9);
        let stats = sim.step(STEP_120);
        assert_eq!(stats.impulses, 1);
        let space = sim.space(1).expect("space");
        // (1·1 800 + 9·0) / 10 = 180 mm/s common speed.
        assert_eq!(space.mover(1).expect("a").velocity()[0], 21_600);
        assert_eq!(space.mover(2).expect("b").velocity()[0], 21_600);
    }

    #[test]
    fn turning_impulses_off_gives_the_m159_behaviour_back() {
        let mut sim = Sim::new(2_000).with_impulses(false);
        assert!(!sim.impulses());
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast())
            .add_body(2, Aabb::cube([1_000, 500, 0], 150), [0, 0, 0]);
        let stats = sim.step(STEP_120);
        assert_eq!(stats.impulses, 0);
        let space = sim.space(1).expect("space");
        assert_eq!(space.mover(1).expect("a").velocity()[0], 216_000);
        assert_eq!(space.mover(2).expect("b").velocity()[0], 0);
    }

    #[test]
    fn a_body_the_sweep_misses_does_not_block() {
        // Same x motion, far apart in z: the swept boxes never meet.
        let mut sim = Sim::new(2_000);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast())
            .add_body(2, Aabb::cube([1_000, 500, 4_000], 150), [-216_000, 0, 0]);
        let stats = sim.step(STEP_120);
        assert_eq!(stats.clamped, 0);
        let space = sim.space(1).expect("space");
        assert!(space.mover(1).expect("a").body().center()[0] > 1_000);
    }

    #[test]
    fn turning_the_sweep_off_brings_the_old_crossing_back() {
        let mut sim = Sim::new(2_000).with_swept(false);
        assert!(!sim.swept());
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast())
            .add_body(2, Aabb::cube([1_000, 500, 0], 150), [-216_000, 0, 0]);
        let stats = sim.step(STEP_120);
        assert_eq!(stats.clamped, 0);
        let space = sim.space(1).expect("space");
        let a = space.mover(1).expect("a").body();
        let b = space.mover(2).expect("b").body();
        assert!(a.center()[0] > b.center()[0], "they swapped sides");
    }

    #[test]
    fn a_diagonal_approach_is_stopped_on_the_face_it_hits() {
        let mut sim = Sim::new(2_000);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 0, 0], 150), [216_000, 216_000, 0])
            .add_body(2, Aabb::cube([1_200, 1_200, 0], 150), [0, 0, 0]);
        let stats = sim.step(STEP_120);
        assert_eq!(stats.clamped, 1, "the still body has nothing to lose");
        let space = sim.space(1).expect("space");
        let a = space.mover(1).expect("a").body();
        let b = space.mover(2).expect("b").body();
        assert!(!a.overlaps(&b), "{:?} vs {:?}", a, b);
        assert!(a.max[0] < b.min[0], "the face it hit is separated");
        assert!(
            (a.center()[0] - a.center()[1]).abs() <= SKIN_MM,
            "kept the 45° angle"
        );
    }

    #[test]
    fn a_row_born_overlapping_separates_and_stays_separated() {
        // Ten bodies of half-extent 100 born 10 mm apart: every pair overlaps, and
        // a sequential sweep settled at a permanent 4 mm. Jacobi rounds converge.
        let mut sim = Sim::new(2_000);
        for i in 0..10u64 {
            sim.space_mut(1)
                .add_body(i, Aabb::cube([i as i64 * 10, 100, 0], 100), [0, 0, 0]);
        }
        let first = sim.step(STEP_120);
        assert_eq!(first.pushed, 10, "every body took part");
        assert!(first.pushed_mm > 0, "the separation is counted");
        let mut last = first;
        for _ in 0..8 {
            last = sim.step(STEP_120);
        }
        assert_eq!(last.pushed, 0, "nothing left to separate");
        assert_eq!(last.pushed_mm, 0, "and nothing to report");
        let mut xs: Vec<i64> = sim
            .space(1)
            .expect("space")
            .movers()
            .iter()
            .map(|mover| mover.body().center()[0])
            .collect();
        xs.sort_unstable();
        for pair in xs.windows(2) {
            assert_eq!(pair[1] - pair[0], 200, "touching, not overlapping: {xs:?}");
        }
    }

    #[test]
    fn a_short_row_converges_even_with_two_passes() {
        // Fewer rounds per step is slower, not stuck: four bodies need four steps
        // with two Jacobi rounds where sixteen rounds take one.
        let mut sim = Sim::new(2_000).with_push_passes(2);
        for i in 0..4u64 {
            sim.space_mut(1)
                .add_body(i, Aabb::cube([i as i64 * 10, 100, 0], 100), [0, 0, 0]);
        }
        for _ in 0..8 {
            sim.step(STEP_120);
        }
        let mut xs: Vec<i64> = sim
            .space(1)
            .expect("space")
            .movers()
            .iter()
            .map(|mover| mover.body().center()[0])
            .collect();
        xs.sort_unstable();
        for pair in xs.windows(2) {
            assert_eq!(pair[1] - pair[0], 200, "{xs:?}");
        }
    }

    #[test]
    fn pushed_mm_reports_pair_separation_not_only_wall_clamps() {
        // Two bodies overlapping by 50 mm and nothing else: the only millimetres
        // this step applies are the separation, and they must be reported.
        let mut sim = Sim::new(2_000);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 100, 0], 100), [0, 0, 0]);
        sim.space_mut(1)
            .add_body(2, Aabb::cube([150, 100, 0], 100), [0, 0, 0]);
        let stats = sim.step(STEP_120);
        assert_eq!(stats.pushed, 2);
        assert_eq!(stats.pushed_mm, 50, "25 mm each, 50 mm in total");
        assert_eq!(stats.clamped, 0, "no walls involved");
    }

    #[test]
    fn a_queue_piles_up_behind_a_stopped_leader_without_overlapping() {
        // Leader parked at x = 10 000, three followers 1 000 mm apart, each a bit
        // slower than the one behind it, so every pair has relative motion and the
        // chain has something to resolve.
        fn run(swept: bool) -> Vec<Aabb> {
            let mut sim = Sim::new(2_000).with_swept(swept);
            sim.space_mut(1)
                .add_body(0, Aabb::cube([10_000, 500, 0], 150), [0, 0, 0]);
            sim.space_mut(1)
                .add_body(1, Aabb::cube([1_000, 500, 0], 150), [216_000, 0, 0])
                .add_body(2, Aabb::cube([2_000, 500, 0], 150), [180_000, 0, 0])
                .add_body(3, Aabb::cube([3_000, 500, 0], 150), [144_000, 0, 0]);
            for _ in 0..10 {
                sim.step(STEP_120);
                let bodies: Vec<Aabb> = sim
                    .space(1)
                    .expect("space")
                    .movers()
                    .iter()
                    .map(|mover| mover.body())
                    .collect();
                for pair in bodies.windows(2) {
                    assert!(
                        !pair[0].overlaps(&pair[1]),
                        "step ended overlapping: {:?} vs {:?}",
                        pair[0],
                        pair[1]
                    );
                }
            }
            sim.space(1)
                .expect("space")
                .movers()
                .iter()
                .map(|mover| mover.body())
                .collect()
        }

        let bodies = run(true);
        assert!(
            bodies[1..]
                .windows(2)
                .all(|pair| pair[0].min[0] < pair[1].min[0]),
            "the followers kept their order"
        );
        assert_eq!(bodies[0].center()[0], 10_000, "the leader never moves");
        assert!(
            bodies[1..]
                .iter()
                .all(|body| body.max[0] <= bodies[0].min[0]),
            "nobody got past the leader"
        );

        let naive = run(false);
        assert!(
            naive[1..].iter().any(|body| body.min[0] > 10_000),
            "without the sweep the queue drives straight through the leader"
        );
    }

    #[test]
    fn stats_count_what_the_step_did() {
        let mut sim = Sim::new(2_000);
        sim.space_mut(1)
            .add_static(wall(3_000))
            .add_body(1, Aabb::cube([2_800, 500, 0], 150), fast())
            .add_body(2, Aabb::cube([0, 500, 4_000], 150), fast());
        sim.space_mut(2)
            .add_body(3, Aabb::cube([0, 500, 0], 150), fast());

        let stats = sim.step(STEP_120);
        assert_eq!(stats.spaces, 2);
        assert_eq!(stats.bodies, 3);
        assert_eq!(stats.slides, 1);
        assert_eq!(stats.blocked, 1);
        assert_eq!(stats.pushed_mm, 0);
        assert_eq!(stats.clamped, 0, "the two bodies are 4 m apart in z");
    }

    #[test]
    fn removing_spaces_and_bodies_is_clean() {
        let mut sim = Sim::new(2_000);
        sim.space_mut(1)
            .add_body(1, Aabb::cube([0, 500, 0], 150), fast());
        assert!(sim.space_mut(1).remove_body(1));
        assert!(!sim.space_mut(1).remove_body(1));
        assert!(sim.remove_space(1));
        assert!(!sim.remove_space(1));
        assert!(sim.spaces().is_empty());
        assert_eq!(sim.step(STEP_120), StepStats::default());
    }
}
