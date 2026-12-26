//! World constants, hit targets, overlaps, ray hits and the core `World` / `Zone` / `Body` records.

use super::*;

/// Q30 scale for [`Body::orientation_q30`]: one means `1 << 30`.
pub const QUAT_ONE: i32 = 1 << 30;

/// Identity orientation in Q30, `[x, y, z, w]`.
pub const IDENTITY_ORIENTATION_Q30: [i32; 4] = [0, 0, 0, QUAT_ONE];

/// Largest accepted body spin, milliradians per second.
///
/// A cap keeps the fixed-point orientation integrator from doing unbounded
/// sub-steps on a corrupt scene or an absurd gameplay value.
pub const MAX_BODY_SPIN_MRAD_S: i64 = 100_000;

/// Default tangential grip for a sphere on a static support, per mille.
///
/// Static geometry has no velocity of its own, so a sphere that touches a
/// static top with grip `1000` is pulled into rolling by the contact impulse.
/// Set a static's grip to `0` for an ice-like surface.
pub const DEFAULT_STATIC_ROLLING_GRIP_PERMILLE: u16 = 1_000;

/// One side of a world query: a body id or a static box's insertion index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitTarget {
    /// A body, by its world-wide id.
    Body(u64),
    /// A static box, by its stable id.
    Static(u64),
}

/// Boxes a [`World::overlaps`] query touched in one zone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZoneOverlap {
    /// The zone that was queried.
    pub zone: u64,
    /// Body ids, in body-table order.
    pub bodies: Vec<u64>,
    /// Static ids, in static-table order.
    pub statics: Vec<u64>,
}

impl ZoneOverlap {
    /// Whether the query touched nothing.
    pub fn is_empty(&self) -> bool {
        self.bodies.is_empty() && self.statics.is_empty()
    }
}

/// The nearest box a [`World::raycast`] hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    /// The zone that was queried.
    pub zone: u64,
    /// What was hit.
    pub target: HitTarget,
    /// Distance along the ray's direction; millimetres for a unit direction.
    pub t: f32,
}

/// The world: zones, their statics, their bodies.
///
/// Bodies are stored twice on purpose — the authoritative [`Body`] record here,
/// and the solver's mover in [`Sim`] — and [`World::tick`] copies the solver's
/// answer back. The alternative (one copy behind an accessor) would make every
/// read take a lock on the solver's internals; the copy is 48 bytes per body.
#[derive(Debug)]
pub struct World {
    pub(super) sim: Sim,
    pub(super) cell_mm: i64,
    pub(super) zones: Vec<Zone>,
    pub(super) ticks: u64,
    pub(super) grid_rebuilds: u64,
    pub(super) next_body: u64,
    pub(super) next_static: u64,
    pub(super) last_stats: Option<WorldStats>,
    pub(super) triggers: Vec<Trigger>,
    /// Bodies inside each trigger after the last tick, sorted by id.
    pub(super) trigger_inside: HashMap<u64, Vec<u64>>,
    pub(super) trigger_events: Vec<TriggerEvent>,
    pub(super) next_trigger: u64,
    /// Touching pairs copied from the solver's last step; empty unless enabled.
    pub(super) contacts: Vec<Contact>,
    /// The same pairs one tick earlier, for the Begin / Stay / End diff.
    pub(super) prev_contacts: Vec<Contact>,
    /// Edges produced by the most recent tick; empty unless contacts are enabled.
    pub(super) contact_events: Vec<ContactEvent>,
    /// Crossings recorded by `move_static` since the last tick.
    pub(super) pending_sweeps: Vec<StaticSweep>,
    /// The crossings the most recent tick took responsibility for.
    pub(super) static_sweeps: Vec<StaticSweep>,
    /// The volume each zone's bodies must stay inside; absent means unbounded.
    pub(super) bounds: HashMap<u64, Aabb>,
    /// Static boxes that move every tick and carry what stands on them.
    pub(super) platforms: HashMap<u64, Platform>,
    /// Package asset id per static box, keyed by the world-wide static id.
    ///
    /// Kept beside `StaticBox` instead of inside it: the solver owns that struct
    /// and has no business knowing about packages or renderers. Absent means the
    /// frame default, exactly like `Body::asset == 0`.
    pub(super) static_assets: HashMap<u64, u64>,
    /// Per-static rolling grip for sphere contact impulses, per mille.
    ///
    /// Absent means [`DEFAULT_STATIC_ROLLING_GRIP_PERMILLE`]. Keyed by the
    /// world-wide static id, like `static_assets`.
    pub(super) static_rolling_grips: HashMap<u64, u16>,
    /// The previous tick's box for a moving platform, for view interpolation.
    ///
    /// Only platforms get an entry. A hand-moved door is a teleport and must not
    /// be smeared across the frame; a platform's motion is animation.
    pub(super) static_prev: HashMap<u64, Aabb>,
    /// Deterministic integer force fields (runtime state, see ields.rs).
    pub(super) fields: Vec<crate::fields::WorldField>,
    /// Next field id handed out by World::add_field.
    pub(super) next_field: u64,
}

/// One scene: statics, bodies, broad phase.
#[derive(Debug)]
pub struct Zone {
    pub(super) id: u64,
    pub(super) bodies: Vec<Body>,
    pub(super) statics: Vec<StaticBody>,
    pub(super) grid: Grid,
    /// Static boxes, for queries that must not wait for a tick. The solver has
    /// its own copy; this one only serves [`World::overlaps`] / [`World::raycast`].
    pub(super) static_grid: Grid,
}

/// A body the world owns.
///
/// Millimetres and millimetres per second throughout; `mass` is the solver's
/// (0 = infinite, i.e. immovable but still a body).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Body {
    /// Stable id inside the zone.
    pub id: u64,
    /// Half-extents in millimetres.
    pub half_mm: [i64; 3],
    /// Centre at the end of the last tick.
    pub center_mm: [i64; 3],
    /// Centre at the end of the tick before that (for interpolation).
    pub prev_center_mm: [i64; 3],
    /// Velocity the solver ended the tick with (contacts change it).
    pub velocity_mm_s: [i64; 3],
    /// Orientation of this body's local axes in world space, Q30 unit
    /// quaternion `[x, y, z, w]`.
    ///
    /// Only a sphere (`Shape::Capsule` with `half_height_mm == 0`) may carry a
    /// non-identity value. A box or a vertical capsule stays at identity: its
    /// collider is axis-aligned, so drawing it rotated would be a shape the
    /// solver does not have. This is a kinematic orientation, not a rigid-body
    /// inertia state.
    pub orientation_q30: [i32; 4],
    /// Orientation at the end of the previous tick, for view interpolation.
    pub prev_orientation_q30: [i32; 4],
    /// Angular velocity in milliradians per second, world axes.
    ///
    /// Set by [`World::set_body_spin`] in free flight, by the kinematic rolling
    /// rule while a sphere is supported without grip, or by the M1.123 contact
    /// impulse while a sphere is supported with `rolling_grip_permille > 0`.
    /// There is no persistent angular-momentum state or inertia tensor; the
    /// impulse computes `I = 2/5 m R²` for the sphere at the contact.
    pub angular_velocity_mrad_s: [i64; 3],
    /// Contact-tangent velocity of the platform carrying this body at the end
    /// of the last tick.
    ///
    /// Zero when the body is not riding. A platform translates its rider by its
    /// own delta, with the sideways part scaled by the platform's
    /// `friction_permille`, so this value is not added to `velocity_mm_s` while
    /// the ride lasts; when the support ends, it is added once so a jump or a
    /// step off keeps the platform's momentum. On a capsule platform the
    /// horizontal part is projected onto the spherical cap, so the recorded
    /// value can point down-slope instead of copying the platform's horizontal
    /// velocity. A sphere with a positive `rolling_grip_permille` uses a
    /// contact impulse on its own velocity and spin instead, so its value is
    /// zero: the platform motion is already in `velocity_mm_s` and must not be
    /// inherited twice.
    /// It is transient state, not scene data.
    pub support_velocity_mm_s: [i64; 3],
    /// Mass; 0 means immovable.
    pub mass: u32,
    /// Collision category bits.
    pub layer: u16,
    /// Collision mask bits: which layers this body reacts to.
    pub mask: u16,
    /// Consecutive ticks this body asked to move and got nowhere.
    pub stuck_ticks: u32,
    /// Collision shape. `half_mm` always mirrors its extents, so interpolation
    /// and drawing do not have to branch on the shape.
    pub shape: Shape,
    /// Package asset id this body draws with, or `0` for the frame default.
    ///
    /// The world stores an integer because it must not know a package, a file
    /// path or a renderer. A level pack resolves the number to a name/path; a
    /// standalone world leaves it zero.
    pub asset: u64,
}

impl Body {
    /// Whether this body is a sphere: a capsule with no cylindrical section.
    ///
    /// The collider is rotationally symmetric, so a non-identity orientation
    /// does not describe a shape the solver cannot handle. This is the only
    /// shape allowed to spin in the current engine.
    pub fn is_sphere(&self) -> bool {
        matches!(self.shape, Shape::Capsule(capsule) if capsule.half_height_mm == 0)
    }

    /// Sphere radius, or `None` for a box or a capsule with a segment.
    pub fn sphere_radius_mm(&self) -> Option<i64> {
        match self.shape {
            Shape::Capsule(capsule) if capsule.half_height_mm == 0 => Some(capsule.radius_mm),
            _ => None,
        }
    }

    /// The body as an axis-aligned box.
    ///
    /// For a capsule this is its bounding box; the rounded narrow phase lives in
    /// `trit-sim`, which is the only layer allowed to know the shape's geometry.
    pub fn aabb(&self) -> Aabb {
        if let Shape::Capsule(capsule) = self.shape {
            return capsule.aabb(self.center_mm);
        }
        Aabb::new(
            [
                self.center_mm[0] - self.half_mm[0],
                self.center_mm[1] - self.half_mm[1],
                self.center_mm[2] - self.half_mm[2],
            ],
            [
                self.center_mm[0] + self.half_mm[0],
                self.center_mm[1] + self.half_mm[1],
                self.center_mm[2] + self.half_mm[2],
            ],
        )
    }
}
