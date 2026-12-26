//! Check input model: points, bodies, statics, bounds, camera and finding kinds.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// A point or offset in millimetres, integer like the rest of the engine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    /// X, millimetres.
    pub x: i64,
    /// Y (up), millimetres.
    pub y: i64,
    /// Z, millimetres.
    pub z: i64,
}

impl Point {
    /// The origin.
    pub const ZERO: Self = Self { x: 0, y: 0, z: 0 };

    /// Build a point from millimetres.
    pub const fn new(x: i64, y: i64, z: i64) -> Self {
        Self { x, y, z }
    }

    /// Chebyshev-style component maximum, used for "how far did it move".
    pub(super) fn max_abs(self) -> i64 {
        self.x.abs().max(self.y.abs()).max(self.z.abs())
    }
}

/// One axis-aligned body, in the reference space it lives in.
///
/// `space` is an opaque key the caller assigns (a frame id, a zone id, anything
/// consistent); bodies in different spaces are never compared, because a
/// camera-relative or frame-local coordinate is meaningless across spaces.
/// `shape` is a box by default; [`Body::with_capsule`] opts into the rounded
/// narrow phase.
#[derive(Clone, Copy, Debug)]
pub struct Body {
    /// Stable id for reporting.
    pub id: u64,
    /// Which reference space `center_mm` is measured in.
    pub space: u64,
    /// Centre in that space, millimetres.
    pub center_mm: Point,
    /// Centre at the previous simulation step, if the body moved.
    pub prev_center_mm: Option<Point>,
    /// Half extents on x, y and z, millimetres.
    ///
    /// For boxes these are the real half extents; a 300 x 900 x 300 prop is no
    /// longer folded into a 300 mm cube. For capsules all three entries follow
    /// the radius: the rounded shape's true envelope comes from [`Body::shape`],
    /// and every broad phase/ground/bounds test below asks [`Body::aabb`].
    pub half_mm: [i64; 3],
    /// Collision category bits.
    pub layer: u16,
    /// Collision mask bits: which layers this body reacts to.
    pub mask: u16,
    /// Collision shape. Defaults to the original cube.
    pub shape: Shape,
}

impl Body {
    /// A body with no motion history.
    pub fn new(id: u64, space: u64, center_mm: Point, half_mm: i64) -> Self {
        let half = half_mm.max(0);
        Self::new_box(id, space, center_mm, [half, half, half])
    }

    /// A box with a different half extent on each axis.
    ///
    /// Negative extents are clamped to zero at construction, so a malformed
    /// caller cannot build an inverted envelope.
    pub fn new_box(id: u64, space: u64, center_mm: Point, half_mm: [i64; 3]) -> Self {
        Self {
            id,
            space,
            center_mm,
            prev_center_mm: None,
            half_mm: half_mm.map(|half| half.max(0)),
            layer: 1,
            mask: u16::MAX,
            shape: Shape::Box,
        }
    }

    /// Replace a box's three half extents without touching its motion history.
    ///
    /// A capsule ignores this: [`Body::with_capsule`] owns its envelope.
    pub fn with_half_extents(mut self, half_mm: [i64; 3]) -> Self {
        self.half_mm = half_mm.map(|half| half.max(0));
        self
    }

    /// Make this body a vertical capsule. `half_mm` follows the radius, while
    /// [`Body::aabb`] and the narrow phase use the rounded shape.
    pub fn with_capsule(mut self, capsule: Capsule) -> Self {
        self.half_mm = [capsule.radius_mm.max(0); 3];
        self.shape = Shape::Capsule(capsule);
        self
    }

    /// Put the body on an explicit collision layer and mask.
    ///
    /// A pair is checked only when both sides' masks include the other's layer.
    /// Two overlapping bodies that ignore each other are not an interpenetration:
    /// reporting them would make a bullet passing a wall a bug.
    pub fn with_filter(mut self, layer: u16, mask: u16) -> Self {
        self.layer = layer;
        self.mask = mask;
        self
    }

    /// Attach the previous step's centre.
    pub fn moved_from(mut self, prev_center_mm: Point) -> Self {
        self.prev_center_mm = Some(prev_center_mm);
        self
    }

    /// The axis-aligned envelope this body occupies now.
    pub fn aabb(&self) -> Aabb {
        self.aabb_at(self.center_mm)
    }

    /// The envelope it occupied at the previous step, if it moved.
    pub fn prev_aabb(&self) -> Option<Aabb> {
        self.prev_center_mm.map(|prev| self.aabb_at(prev))
    }

    pub(super) fn aabb_at(&self, center: Point) -> Aabb {
        let at = [center.x, center.y, center.z];
        match self.shape {
            Shape::Box => {
                let half = self.half_mm;
                Aabb::new(
                    [at[0] - half[0], at[1] - half[1], at[2] - half[2]],
                    [at[0] + half[0], at[1] + half[1], at[2] + half[2]],
                )
            }
            Shape::Capsule(capsule) => capsule.aabb(at),
        }
    }

    /// Bottom of the real envelope, for the ground checks.
    pub(super) fn bottom_mm(&self) -> i64 {
        self.aabb().min[1]
    }

    /// The widest half extent, for the broad-phase cell size.
    pub(super) fn widest_half_mm(&self) -> i64 {
        let aabb = self.aabb();
        aabb.half(0).max(aabb.half(1)).max(aabb.half(2))
    }

    /// Half the body's narrowest width, for the tunneling threshold.
    ///
    /// A capsule is 300 mm wide and 900 mm tall; using the envelope's tallest
    /// half would let a 600 mm step pass the width test even though it can skip
    /// a thin wall. A box uses the smallest of its three extents for the same
    /// reason. The broad-phase cell size still uses
    /// [`Body::widest_half_mm`] — this one is only the "one body width per tick"
    /// diagnostic.
    pub(super) fn tunneling_half_mm(&self) -> i64 {
        match self.shape {
            Shape::Box => self.half_mm[0].min(self.half_mm[1]).min(self.half_mm[2]),
            Shape::Capsule(capsule) => capsule.radius_mm,
        }
    }
}

/// A piece of level geometry, as the checker sees it: a box that never moves.
///
/// Before M1.76 a check only knew bodies, so a prop standing *inside* a wall was
/// invisible — the scene was "clean" because nothing else was near it. Level
/// geometry is not a body: it has no mass, no velocity and no tick, and it is
/// three-axis (a 100 mm-thick door is not a cube), which is why it does not go
/// through [`Body`] and its body-shaped narrow phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticBody {
    /// Stable id for reporting, from the owner of the geometry.
    pub id: u64,
    /// Reference space the box is measured in; compared only inside it.
    pub space: u64,
    /// The envelope, millimetres.
    pub aabb: Aabb,
    /// Collision shape. Defaults to the original box.
    pub shape: Shape,
    /// Collision category bits.
    pub layer: u16,
    /// Collision mask bits.
    pub mask: u16,
}

impl StaticBody {
    /// Geometry occupying `aabb` in `space`.
    pub fn new(id: u64, space: u64, aabb: Aabb) -> Self {
        Self {
            id,
            space,
            aabb,
            shape: Shape::Box,
            layer: 1,
            mask: u16::MAX,
        }
    }

    /// A vertical capsule with its envelope in `space`.
    pub fn new_capsule(id: u64, space: u64, center: Point, capsule: Capsule) -> Self {
        Self {
            id,
            space,
            aabb: capsule.aabb([center.x, center.y, center.z]),
            shape: Shape::Capsule(capsule),
            layer: 1,
            mask: u16::MAX,
        }
    }

    /// Replace the shape, keeping the envelope and filters.
    pub fn with_shape(mut self, shape: Shape) -> Self {
        self.shape = shape;
        self
    }

    /// Geometry on an explicit collision layer and mask.
    pub fn with_filter(mut self, layer: u16, mask: u16) -> Self {
        self.layer = layer;
        self.mask = mask;
        self
    }
}

/// The box a body has to stay inside, in its reference space.
///
/// Not geometry: nothing pushes against it. A level's playable volume is defined
/// once, and leaving it is a bug in the level (a hole in the floor) or in the
/// spawn table, not a collision the solver should resolve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// Reference space the box is measured in; compared only inside it.
    pub space: u64,
    /// The allowed volume, millimetres.
    pub aabb: Aabb,
}

impl Bounds {
    /// Bounds occupying `aabb` in `space`.
    pub fn new(space: u64, aabb: Aabb) -> Self {
        Self { space, aabb }
    }
}

/// Where the eye is, and in which space.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    /// Reference space of `eye_mm`.
    pub space: u64,
    /// Eye position in that space, millimetres.
    pub eye_mm: Point,
}

/// What kind of problem a finding describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Bottom below the ground plane.
    Sunk,
    /// Bottom well above the ground plane.
    Floating,
    /// Two bodies share volume.
    Interpenetration,
    /// A body shares volume with level geometry: it is inside a wall, a floor or
    /// a door. Separate from [`Kind::Interpenetration`] because the fix is
    /// different — level geometry does not move out of the way, and a body that
    /// starts inside it is usually a spawn point that was never checked.
    StaticOverlap,
    /// One tick moved further than the body's own width.
    Tunneling,
    /// One tick moved further than any gameplay should.
    Teleport,
    /// Eye closer to the ground than the near plane allows.
    CameraLow,
    /// A body's swept volume crossed another body between two ticks while
    /// neither end of the tick overlaps. The overlap test cannot see this; the
    /// sweep can, and it is the difference between "moved far" and "went through".
    PassThrough,
    /// The same crossing, against level geometry: the body ended the tick on the
    /// far side of a wall with no overlap at either end. This is the wall-shaped
    /// hole in a scene that otherwise looks clean.
    StaticPassThrough,
    /// Level geometry was *moved* through a body in one edit: a sliding door
    /// teleported across a player, which blocked nothing and touched nothing.
    ///
    /// Only the world bridge can report this — a checker looking at one frame has
    /// no old box, so this kind never comes out of a body list alone.
    StaticSweep,
    /// A body is (partly) outside the level's bounds: it walked off the edge, fell
    /// through the floor's seam, or was spawned in the void.
    ///
    /// Bounds are not geometry: nothing in the solver pushes a body back, so a
    /// body outside them stays outside until gameplay notices. That is exactly
    /// why it needs a check of its own rather than a wall.
    OutOfBounds,
    /// The eye is inside level geometry: the camera clipped into a wall, or a
    /// spawn placed it there. A body inside a wall is `static-overlap`; the
    /// camera is not a body and the fix is different (move the camera, not the
    /// collider), so it gets its own kind.
    CameraInside,
    /// A body has asked to move for N ticks and moved at most a millimetre each
    /// time: held against a wall, wedged in a corner, or pushing a door that
    /// never opens.
    ///
    /// Only the world bridge can report this, because the count is history: a
    /// single frame cannot tell "stopped" from "stuck".
    Stuck,
}

impl Kind {
    /// Every kind, in report order.
    pub const ALL: [Kind; 13] = [
        Kind::Interpenetration,
        Kind::StaticOverlap,
        Kind::PassThrough,
        Kind::StaticPassThrough,
        Kind::StaticSweep,
        Kind::Sunk,
        Kind::Tunneling,
        Kind::CameraLow,
        Kind::Teleport,
        Kind::Floating,
        Kind::OutOfBounds,
        Kind::CameraInside,
        Kind::Stuck,
    ];

    /// Short name for tables and logs.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Sunk => "sunk",
            Kind::Floating => "floating",
            Kind::Interpenetration => "interpenetration",
            Kind::StaticOverlap => "static-overlap",
            Kind::Tunneling => "tunneling",
            Kind::Teleport => "teleport",
            Kind::CameraLow => "camera-low",
            Kind::PassThrough => "pass-through",
            Kind::StaticPassThrough => "static-pass-through",
            Kind::StaticSweep => "static-sweep",
            Kind::OutOfBounds => "out-of-bounds",
            Kind::CameraInside => "camera-inside",
            Kind::Stuck => "stuck",
        }
    }

    /// Severity this kind carries.
    pub fn severity(self) -> Severity {
        match self {
            Kind::Floating => Severity::Info,
            Kind::Tunneling | Kind::Teleport | Kind::Stuck => Severity::Warning,
            Kind::Sunk
            | Kind::Interpenetration
            | Kind::StaticOverlap
            | Kind::CameraLow
            | Kind::PassThrough
            | Kind::StaticPassThrough
            | Kind::StaticSweep
            | Kind::OutOfBounds
            | Kind::CameraInside => Severity::Error,
        }
    }

    pub(super) fn slot(self) -> usize {
        match self {
            Kind::Interpenetration => 0,
            Kind::StaticOverlap => 1,
            Kind::Sunk => 2,
            Kind::Tunneling => 3,
            Kind::CameraLow => 4,
            Kind::Teleport => 5,
            Kind::Floating => 6,
            Kind::PassThrough => 7,
            Kind::StaticPassThrough => 8,
            Kind::StaticSweep => 9,
            Kind::OutOfBounds => 10,
            Kind::CameraInside => 11,
            Kind::Stuck => 12,
        }
    }
}
