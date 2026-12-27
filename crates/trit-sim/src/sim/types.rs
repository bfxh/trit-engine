//! Sim data types: movers, contacts, static bodies, step options and `SpaceSim` itself.

use super::*;

/// One body that moves: its box, its velocity, and what the last step did.
#[derive(Clone, Debug)]
pub struct Mover {
    pub(super) id: u64,
    pub(super) body: Aabb,
    pub(super) prev: Aabb,
    pub(super) shape: Shape,
    pub(super) velocity_mm_s: [i64; 3],
    pub(super) mass: u32,
    /// Collision category bits (which layers this body *is*).
    pub(super) layer: u16,
    /// Collision mask bits (which layers this body *reacts to*).
    pub(super) mask: u16,
    pub(super) asked: [i64; 3],
    /// What the body sweep allowed, before statics had their say.
    pub(super) plan: [i64; 3],
    /// Consecutive steps that asked to move and moved at most a millimetre.
    pub(super) blocked_ticks: u32,
    pub(super) last: MoveResult,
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

    pub(super) fn rank(&self) -> u8 {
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
    pub(super) id: u64,
    pub(super) aabb: Aabb,
    pub(super) shape: Shape,
    pub(super) layer: u16,
    pub(super) mask: u16,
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
pub(super) struct StepOptions {
    pub(super) max_slides: u8,
    pub(super) push_passes: u8,
    pub(super) swept: bool,
    pub(super) sweep_passes: u8,
    pub(super) impulses: bool,
    pub(super) contacts: bool,
}

/// One coordinate space: its statics, its movers, and the grid over the statics.
#[derive(Debug)]
pub struct SpaceSim {
    pub(super) space: u64,
    pub(super) statics: Vec<StaticBody>,
    pub(super) next_static: u64,
    pub(super) grid: Grid,
    pub(super) dirty: bool,
    pub(super) rebuilds: u64,
    pub(super) movers: Vec<Mover>,
    pub(super) slider: Slider,
    /// Rebuilt every step: movers move every step, so there is nothing to cache.
    pub(super) mover_grid: Grid,
    /// What this space's last step did. `Sim::step` sums these, but the sum
    /// cannot answer "which zone pushed"; the per-space copy can.
    pub(super) last: SpaceStats,
    /// Touching pairs after the last step, sorted; empty unless contacts are on.
    pub(super) contacts: Vec<Contact>,
    /// Sorted, deduplicated `(min_id, max_id)` body pairs that neither collide
    /// nor push each other. Empty by default; a joint with
    /// `collide_connected = false` installs its pair here through
    /// `set_ignored_pairs`.
    pub(super) ignored_pairs: Vec<(u64, u64)>,
}

/// Canonical pair key, lower id first.
pub(super) fn pair_key(a: u64, b: u64) -> (u64, u64) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

/// Whether `a` and `b` are in the sorted ignored-pair table.
pub(super) fn pair_is_ignored(pairs: &[(u64, u64)], a: u64, b: u64) -> bool {
    !pairs.is_empty() && pairs.binary_search(&pair_key(a, b)).is_ok()
}
