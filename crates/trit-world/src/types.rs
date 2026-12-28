//! World constants, hit targets, overlaps, ray hits and the core `World` / `Zone` / `Body` records.

use super::obb::{axes_millionths, is_rotated, rotated_extents_mm};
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

/// Default Coulomb friction for a body and a static wall, per mille.
///
/// Matches the default friction of a `BodyDesc` in `trit-physics` (0.5). The
/// default body and default static wall therefore combine to 500‰ in both
/// solvers.
pub const DEFAULT_BODY_FRICTION_PERMILLE: u16 = 500;

/// Default Coulomb friction of a static box or capsule, per mille.
///
/// Static geometry predates per-static friction and keeps the historical
/// 500‰ when no override is stored.
pub const DEFAULT_STATIC_FRICTION_PERMILLE: u16 = 500;

/// Largest accepted Coulomb friction, per mille.
pub const MAX_BODY_FRICTION_PERMILLE: u16 = 1_000;

/// Combine two surface frictions the way `trit-physics` combines its
/// coefficients: the geometric mean `floor(sqrt(a · b))`, per mille.
pub fn combine_friction_permille(a: u16, b: u16) -> u16 {
    crate::joints::isqrt(
        i128::from(a.min(MAX_BODY_FRICTION_PERMILLE))
            * i128::from(b.min(MAX_BODY_FRICTION_PERMILLE)),
    ) as u16
}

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
    pub(super) grid_updates: u64,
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
    /// Per-static Coulomb friction, per mille.
    ///
    /// Absent means [`DEFAULT_STATIC_FRICTION_PERMILLE`]. Used when a rotated
    /// OBB contacts that static; keyed by the world-wide static id.
    pub(super) static_frictions: HashMap<u64, u16>,
    /// The previous tick's box for a moving platform, for view interpolation.
    ///
    /// Only platforms get an entry. A hand-moved door is a teleport and must not
    /// be smeared across the frame; a platform's motion is animation.
    pub(super) static_prev: HashMap<u64, Aabb>,
    /// Deterministic integer force fields (runtime state, see ields.rs).
    pub(super) fields: Vec<crate::fields::WorldField>,
    /// Next field id handed out by World::add_field.
    pub(super) next_field: u64,
    /// Integer joints (rigid rods, hinges, springs; runtime state, see `joints.rs`).
    pub(super) joints: Vec<crate::joints::WorldJoint>,
    /// Next joint id handed out by World::add_joint.
    pub(super) next_joint: u64,
    /// Warm-start impulses left by the previous tick, keyed by joint id.
    /// Runtime solver state only: never serialized, dropped when a joint is
    /// removed or edited.
    pub(super) joint_warm: std::collections::BTreeMap<u64, crate::joints::JointWarmState>,
    /// Warm-start impulses for OBB contacts, keyed by `(zone, body_a, body_b)`
    /// (a static wall uses body id 0 for `a`). Runtime solver state only.
    pub(super) obb_warm:
        std::collections::BTreeMap<(u64, u64, u64), crate::world_solver::ObbWarmManifold>,
    /// Whether low-speed bodies are allowed to fall asleep (opt-in, off by default).
    pub(super) sleep_enabled: bool,
    /// Bodies currently asleep, keyed by `(zone, body_id)`.
    pub(super) sleeping: std::collections::BTreeSet<(u64, u64)>,
    /// Consecutive low-speed ticks per body, keyed by `(zone, body_id)`. Runtime state only.
    pub(super) sleep_idle: std::collections::BTreeMap<(u64, u64), u32>,
    /// Derived bodies (cloth proxies) living in the integer body table.
    /// Runtime state only: never serialized or saved, so scene files cannot
    /// leak ghosts; the owner recreates them from its own state.
    pub(super) derived_bodies: std::collections::BTreeSet<u64>,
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
    /// Body ids in the order the body grid's slots were filled. When the
    /// current body table matches (same length and ids), a tick patches only
    /// the bodies whose box changed with [`Grid::update`]; otherwise the grid
    /// is rebuilt once. Empty until the first build.
    pub(super) grid_ids: Vec<u64>,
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
    /// Every shape integrates its orientation from its angular velocity; a box
    /// or capsule is no longer pinned to identity. The `trit-sim` collider
    /// remains the axis-aligned envelope while the angular state, inertia
    /// tensor and contact impulses respond in 3D (see the angular dynamics
    /// notes on [`World::body_inertia_diagonal`]). This is integrated angular
    /// state, not an oriented-box narrow phase.
    pub orientation_q30: [i32; 4],
    /// Orientation at the end of the previous tick, for view interpolation.
    pub prev_orientation_q30: [i32; 4],
    /// Angular velocity in milliradians per second, world axes.
    ///
    /// Carried by every shape. Set by [`World::set_body_spin`], changed by the
    /// contact grip impulse (a sphere rolling, a sliding or tumbling box),
    /// by [`World::apply_body_impulse_at_point`] and
    /// [`World::apply_body_angular_impulse`], and integrated into
    /// `orientation_q30` once per tick. Inertia is derived from the shape and
    /// mass at the moment of an impulse (box, sphere and capsule formulas in
    /// [`World::body_inertia_diagonal`]); it is not stored on the body.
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
    /// Coulomb friction of this body's surface, per mille (`0..=1000`).
    ///
    /// Resolved OBB contacts combine the two surfaces with the integer square
    /// root of their product: `isqrt(fa · fb)`, matching the `sqrt(fa · fb)`
    /// rule of `trit-physics`. A static wall participates with the default
    /// [`DEFAULT_BODY_FRICTION_PERMILLE`], so the default pair is 500‰ in both
    /// solvers. Set with [`World::set_body_friction`].
    pub friction_permille: u16,
}

impl Body {
    /// Whether this body is a sphere: a capsule with no cylindrical section.
    ///
    /// The collider is rotationally symmetric, so the kinematic rolling rules
    /// and the closed-form sphere inertia apply. Boxes and segmented capsules
    /// also carry orientation and spin, through their own inertia tensor.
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
    /// For a rotated box this keeps the unrotated half extents, matching the
    /// envelope `trit-sim` sweeps; use [`Body::broad_aabb`] for the rotated
    /// box's true axis-aligned envelope.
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

    /// The axis-aligned envelope of the body's real shape.
    ///
    /// A box with a non-identity orientation returns the envelope of its
    /// rotated corners (half extents rounded up to whole millimetres), so a
    /// broad-phase grid keyed by this box never drops a rotated box whose
    /// corner reaches outside the unrotated extents. Capsules stay vertical in
    /// the authoritative layer, so their envelope is unchanged.
    pub fn broad_aabb(&self) -> Aabb {
        if !matches!(self.shape, Shape::Box) || !is_rotated(self.orientation_q30) {
            return self.aabb();
        }
        let axes = axes_millionths(self.orientation_q30);
        let ext = rotated_extents_mm(self.half_mm, &axes);
        Aabb::new(
            [
                self.center_mm[0] - ext[0],
                self.center_mm[1] - ext[1],
                self.center_mm[2] - ext[2],
            ],
            [
                self.center_mm[0] + ext[0],
                self.center_mm[1] + ext[1],
                self.center_mm[2] + ext[2],
            ],
        )
    }
}
