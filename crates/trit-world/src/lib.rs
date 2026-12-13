//! **L2 · world** — the thing the loop owns: zones, bodies, statics and grids.
//!
//! Until now the *caller* owned the world: a demo kept its body list, rebuilt its
//! grid, called the solver, and only then handed the frame loop a list of
//! instances. That works for one demo and fails for an engine, because "which
//! scene is the camera in", "who rebuilds the broad phase" and "what does the
//! renderer get" end up spread across the caller.
//!
//! [`World`] is that ownership moved down one layer:
//!
//! - **Zones are scenes.** Each zone has its own statics, bodies and grid; zones
//!   never see each other. Zone ids are the caller's, created on first use.
//! - **The grid is rebuilt, not patched.** Bodies move every tick, and a stale
//!   broad phase is a wrong answer that looks like a physics bug; rebuilding is
//!   the same trade the view adapter already made for its frame snapshot (§5.29 measured the
//!   cost).
//! - **The world does not know what a frame is.** No frame snapshot, no draw
//!   instance, no clock: `tick(dt_ns)` in, [`Body`]s out, and the loop above
//!   decides what to draw.
//!
//! What it does *not* own: rendering, input, the frame clock, or persistence.
//! Those are the layers above and below.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::HashMap;

mod level_pack;
mod scene_file;

pub use level_pack::{Asset, LevelPack, PackError, PackMeta};
pub use scene_file::{SceneError, SCENE_VERSION};

pub use trit_sim::{interacts, Contact, ContactOther, StaticBody, StaticBox, LAYER_DEFAULT};
use trit_sim::{Sim, SpaceStats, StepStats};
use trit_spatial::{sweep_toi, Grid};
pub use trit_spatial::{Aabb, Capsule, Ray, Shape};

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
    sim: Sim,
    cell_mm: i64,
    zones: Vec<Zone>,
    ticks: u64,
    grid_rebuilds: u64,
    next_body: u64,
    next_static: u64,
    last_stats: Option<WorldStats>,
    triggers: Vec<Trigger>,
    /// Bodies inside each trigger after the last tick, sorted by id.
    trigger_inside: HashMap<u64, Vec<u64>>,
    trigger_events: Vec<TriggerEvent>,
    next_trigger: u64,
    /// Touching pairs copied from the solver's last step; empty unless enabled.
    contacts: Vec<Contact>,
    /// The same pairs one tick earlier, for the Begin / Stay / End diff.
    prev_contacts: Vec<Contact>,
    /// Edges produced by the most recent tick; empty unless contacts are enabled.
    contact_events: Vec<ContactEvent>,
    /// Crossings recorded by `move_static` since the last tick.
    pending_sweeps: Vec<StaticSweep>,
    /// The crossings the most recent tick took responsibility for.
    static_sweeps: Vec<StaticSweep>,
    /// The volume each zone's bodies must stay inside; absent means unbounded.
    bounds: HashMap<u64, Aabb>,
    /// Static boxes that move every tick and carry what stands on them.
    platforms: HashMap<u64, Platform>,
    /// Package asset id per static box, keyed by the world-wide static id.
    ///
    /// Kept beside `StaticBox` instead of inside it: the solver owns that struct
    /// and has no business knowing about packages or renderers. Absent means the
    /// frame default, exactly like `Body::asset == 0`.
    static_assets: HashMap<u64, u64>,
    /// Per-static rolling grip for sphere contact impulses, per mille.
    ///
    /// Absent means [`DEFAULT_STATIC_ROLLING_GRIP_PERMILLE`]. Keyed by the
    /// world-wide static id, like `static_assets`.
    static_rolling_grips: HashMap<u64, u16>,
    /// The previous tick's box for a moving platform, for view interpolation.
    ///
    /// Only platforms get an entry. A hand-moved door is a teleport and must not
    /// be smeared across the frame; a platform's motion is animation.
    static_prev: HashMap<u64, Aabb>,
}

/// One scene: statics, bodies, broad phase.
#[derive(Debug)]
pub struct Zone {
    id: u64,
    bodies: Vec<Body>,
    statics: Vec<StaticBody>,
    grid: Grid,
    /// Static boxes, for queries that must not wait for a tick. The solver has
    /// its own copy; this one only serves [`World::overlaps`] / [`World::raycast`].
    static_grid: Grid,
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

/// Whether a Q30 quaternion is close enough to unit length for the contract.
fn quat_is_unit(q: [i32; 4]) -> bool {
    let norm_sq: i128 = q
        .iter()
        .map(|value| (*value as i128) * (*value as i128))
        .sum();
    let norm = norm_sq.isqrt();
    (norm - QUAT_ONE as i128).abs() <= QUAT_ONE as i128 / 1_000
}

/// Normalise a Q30 quaternion, rounding to the nearest Q30 component.
///
/// The sign is canonicalised to `w >= 0`; `q` and `-q` are the same rotation,
/// and a stable sign keeps the scene text deterministic.
fn normalize_quat(mut q: [i128; 4]) -> [i32; 4] {
    let norm_sq: i128 = q.iter().map(|value| value * value).sum();
    if norm_sq == 0 {
        return IDENTITY_ORIENTATION_Q30;
    }
    let norm = norm_sq.isqrt();
    if norm == 0 {
        return IDENTITY_ORIENTATION_Q30;
    }
    if q[3] < 0 {
        for value in &mut q {
            *value = -*value;
        }
    }
    let scale = QUAT_ONE as i128;
    [
        ((q[0] * scale + norm / 2) / norm) as i32,
        ((q[1] * scale + norm / 2) / norm) as i32,
        ((q[2] * scale + norm / 2) / norm) as i32,
        ((q[3] * scale + norm / 2) / norm) as i32,
    ]
}

/// Multiply two Q30 quaternions and normalise the result.
fn quat_mul(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    let (ax, ay, az, aw) = (a[0] as i128, a[1] as i128, a[2] as i128, a[3] as i128);
    let (bx, by, bz, bw) = (b[0] as i128, b[1] as i128, b[2] as i128, b[3] as i128);
    let scale = QUAT_ONE as i128;
    normalize_quat([
        (aw * bx + ax * bw + ay * bz - az * by) / scale,
        (aw * by - ax * bz + ay * bw + az * bx) / scale,
        (aw * bz + ax * by - ay * bx + az * bw) / scale,
        (aw * bw - ax * bx - ay * by - az * bz) / scale,
    ])
}

/// Integrate a world-axis angular velocity into a Q30 orientation.
///
/// The tick is split so each sub-step is at most 50 mrad. At that size the
/// small-angle delta `[θx/2, θy/2, θz/2, 1]` is accurate enough for a visual
/// orientation while staying pure integer arithmetic (no `sin`/`cos` platform
/// drift). This is a kinematic integrator, not a rigid-body inertia solve.
fn integrate_orientation(mut orientation: [i32; 4], spin: [i64; 3], dt_ns: u64) -> [i32; 4] {
    if dt_ns == 0 || spin == [0; 3] {
        return orientation;
    }
    let speed_sq: i128 = spin
        .iter()
        .map(|value| (*value as i128) * (*value as i128))
        .sum();
    let speed = speed_sq.isqrt();
    if speed == 0 {
        return orientation;
    }
    let max_step_ns = (50_i128 * 1_000_000_000 / speed).max(1) as u64;
    let mut remaining = dt_ns;
    while remaining > 0 {
        let step = remaining.min(max_step_ns);
        let ax = spin[0] as i128 * step as i128 / 1_000_000_000;
        let ay = spin[1] as i128 * step as i128 / 1_000_000_000;
        let az = spin[2] as i128 * step as i128 / 1_000_000_000;
        let delta = normalize_quat([
            ax * QUAT_ONE as i128 / 2_000,
            ay * QUAT_ONE as i128 / 2_000,
            az * QUAT_ONE as i128 / 2_000,
            QUAT_ONE as i128,
        ]);
        orientation = quat_mul(delta, orientation);
        remaining -= step;
    }
    orientation
}

/// The solver's counters for one zone's last step.
///
/// [`WorldStats::solver`] sums every zone, so it can say *that* something was
/// pushed but not *where*. This is the per-zone slice; a check gate uses it to
/// judge each zone against its own solver, instead of blaming the world.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZoneSolve {
    /// Movers this zone separated from another mover in the last step.
    pub pushed: u64,
    /// Depenetration this zone applied in the last step, millimetres.
    pub pushed_mm: i64,
}

impl ZoneSolve {
    fn of(stats: SpaceStats) -> Self {
        Self {
            pushed: stats.pushed,
            pushed_mm: stats.pushed_mm,
        }
    }
}

/// A non-solid volume that reports bodies entering and leaving it.
///
/// Triggers do not touch the solver: they are gameplay volumes (checkpoints,
/// doors, damage zones), not obstacles. A body is inside when its box strictly
/// overlaps the trigger's box; a body exactly on the boundary is outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trigger {
    /// Stable id, unique across the world.
    pub id: u64,
    /// Zone the volume lives in. It only sees that zone's bodies.
    pub zone: u64,
    /// The volume, in the same millimetre frame as the bodies.
    pub aabb: Aabb,
}

/// Which way a body crossed a trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerPhase {
    /// The body was outside after the previous tick and is inside after this one.
    Enter,
    /// The body was inside after the previous tick and is outside after this one.
    Exit,
}

/// One body crossing one trigger during one [`World::tick`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TriggerEvent {
    /// The trigger that changed.
    pub trigger: u64,
    /// The body that entered or left.
    pub body: u64,
    /// Direction of the crossing.
    pub phase: TriggerPhase,
}

/// A piece of geometry whose one-edit move crossed a body.
///
/// [`World::move_static`] is a teleport: the box is somewhere else on the next
/// read and nothing sweeps it. If the box's path went through a body, that body
/// was never blocked, never touched, and never had a chance to react — the door
/// went through the player. Only the edit knows both boxes, so the record is made
/// there and handed to the next [`World::tick`] (the same one-tick shape as
/// [`ContactEvent`]).
///
/// It is a *crossing*: a body that ends inside the new box is an overlap
/// ([`crate::Zone::statics`] / the checker's `static-overlap`), not a sweep, and
/// is not reported here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticSweep {
    /// Zone the geometry lives in.
    pub zone: u64,
    /// The geometry that moved, by its stable id.
    pub geometry: u64,
    /// The body its path crossed.
    pub body: u64,
    /// How far the box had travelled when it first reached the body, millimetres.
    pub travelled_mm: i64,
}

/// Whether a contact just began, persisted, or ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContactPhase {
    /// The pair was not touching after the previous tick.
    Begin,
    /// The pair was already touching after the previous tick.
    Stay,
    /// The pair was touching after the previous tick and is not now.
    End,
}

/// A [`Contact`] with the edge it made this tick.
///
/// `contact` is the pair as of the current tick for `Begin` / `Stay`, and the
/// last state it had for `End` (the pair is gone, so there is no current state).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactEvent {
    /// The pair, with its depth, dominant axis and exact normal.
    pub contact: Contact,
    /// The edge this pair made.
    pub phase: ContactPhase,
}

/// What one [`World::tick`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldStats {
    /// Ticks run so far.
    pub ticks: u64,
    /// Bodies across all zones.
    pub bodies: u64,
    /// Zones whose grid was rebuilt by this tick.
    pub grid_rebuilds: u64,
    /// The solver's own counters for the step.
    pub solver: StepStats,
}

impl Default for World {
    fn default() -> Self {
        Self::new(2_000)
    }
}

/// Order contacts by the pair alone; depth, axis and normal change every tick.
fn pair_cmp(a: &Contact, b: &Contact) -> std::cmp::Ordering {
    (a.space, a.body, a.other).cmp(&(b.space, b.body, b.other))
}

/// Merge two pair-sorted contact lists into one edge per pair.
fn diff_contacts(prev: &[Contact], current: &[Contact]) -> Vec<ContactEvent> {
    use std::cmp::Ordering;
    let mut events = Vec::with_capacity(prev.len().max(current.len()));
    let (mut i, mut j) = (0, 0);
    while i < prev.len() && j < current.len() {
        let event = match pair_cmp(&prev[i], &current[j]) {
            Ordering::Less => {
                let event = ContactEvent {
                    contact: prev[i],
                    phase: ContactPhase::End,
                };
                i += 1;
                event
            }
            Ordering::Greater => {
                let event = ContactEvent {
                    contact: current[j],
                    phase: ContactPhase::Begin,
                };
                j += 1;
                event
            }
            Ordering::Equal => {
                let event = ContactEvent {
                    contact: current[j],
                    phase: ContactPhase::Stay,
                };
                i += 1;
                j += 1;
                event
            }
        };
        events.push(event);
    }
    for contact in &prev[i..] {
        events.push(ContactEvent {
            contact: *contact,
            phase: ContactPhase::End,
        });
    }
    for contact in &current[j..] {
        events.push(ContactEvent {
            contact: *contact,
            phase: ContactPhase::Begin,
        });
    }
    events
}

fn rebuild_static_grid(zone: &mut Zone) {
    zone.static_grid.clear();
    for wall in &zone.statics {
        zone.static_grid.insert(wall.aabb());
    }
}

/// Record the bodies a single geometry edit passed through.
///
/// `shape` is the sweeper's collision shape, not merely its envelope: a moving
/// capsule has rounded ends and a different first-contact distance than the box
/// that encloses it. `sweep_toi` grows the target by the sweeper's half extents,
/// so a box edit asks the exact question the solver would have asked had it
/// swept the box: "while this box travelled from `old` to `new`, did it reach
/// that body?" Bodies inside either end shape are excluded — those are overlaps,
/// and the checker already has a kind for them; reporting them here too would
/// double-count one defect.
struct SweepEdit {
    zone: u64,
    geometry: u64,
    old: Aabb,
    new: Aabb,
    shape: Shape,
    layer: u16,
    mask: u16,
}

fn collect_sweeps(edit: SweepEdit, bodies: &[Body], except: &[u64], out: &mut Vec<StaticSweep>) {
    let SweepEdit {
        zone,
        geometry,
        old,
        new,
        shape,
        layer,
        mask,
    } = edit;
    let from = old.center();
    let to = new.center();
    let delta = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    if delta == [0, 0, 0] {
        return;
    }
    for body in bodies {
        if except.contains(&body.id) || !interacts(layer, mask, body.layer, body.mask) {
            continue;
        }
        // The envelope is not the shape. A capsule's rounded corner can be
        // inside the box's envelope and outside the capsule; using the envelope
        // here both invents crossings that never happened and lets an
        // envelope-only overlap at the destination hide a crossing that did.
        if geometry_overlaps_body(shape, &old, body) || geometry_overlaps_body(shape, &new, body) {
            continue;
        }
        let Some(toi) = geometry_sweep_toi(shape, &old, delta, body) else {
            continue;
        };
        if toi <= 0.0 {
            continue;
        }
        let travelled =
            ((delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]) as f64).sqrt() * toi;
        out.push(StaticSweep {
            zone,
            geometry,
            body: body.id,
            travelled_mm: travelled as i64,
        });
    }
}

/// Whether a moving geometry's real shape shares volume with a body.
fn geometry_overlaps_body(shape: Shape, geometry: &Aabb, body: &Body) -> bool {
    match shape {
        Shape::Box => body_overlaps_box(body, geometry),
        Shape::Capsule(capsule) => body_overlaps_capsule(body, geometry.center(), capsule),
    }
}

/// Whether a body's real shape shares volume with a vertical capsule.
fn body_overlaps_capsule(body: &Body, center: [i64; 3], capsule: Capsule) -> bool {
    let center = [center[0] as f64, center[1] as f64, center[2] as f64];
    match body.shape {
        Shape::Box => capsule_box_gap(center, capsule, &body.aabb()) < 0.0,
        Shape::Capsule(body_capsule) => {
            capsule_capsule_gap(
                center,
                capsule,
                [
                    body.center_mm[0] as f64,
                    body.center_mm[1] as f64,
                    body.center_mm[2] as f64,
                ],
                body_capsule,
            ) < 0.0
        }
    }
}

/// Earliest fraction of a moving geometry's path that reaches a body's real shape.
fn geometry_sweep_toi(shape: Shape, old: &Aabb, delta: [i64; 3], body: &Body) -> Option<f64> {
    match shape {
        Shape::Box => body_sweep_toi(old, delta, body),
        Shape::Capsule(capsule) => {
            let center = old.center();
            swept_capsule_shape_toi(
                [center[0] as f64, center[1] as f64, center[2] as f64],
                capsule,
                [delta[0] as f64, delta[1] as f64, delta[2] as f64],
                body,
            )
        }
    }
}

/// Whether a body's real shape shares volume with a static box.
fn body_overlaps_box(body: &Body, boxed: &Aabb) -> bool {
    match body.shape {
        Shape::Box => body.aabb().overlaps(boxed),
        Shape::Capsule(capsule) => {
            capsule_box_gap(
                [
                    body.center_mm[0] as f64,
                    body.center_mm[1] as f64,
                    body.center_mm[2] as f64,
                ],
                capsule,
                boxed,
            ) < 0.0
        }
    }
}

/// Earliest fraction of a box edit's path that reaches a body's real shape.
///
/// A box keeps the exact slab sweep. A capsule is swept in the box's frame:
/// the box is fixed at `old`, so the capsule travels the opposite delta. The
/// capsule's signed gap to the box is convex along a straight path, which is
/// what makes the ternary minimum plus binary root below safe.
fn body_sweep_toi(old: &Aabb, delta: [i64; 3], body: &Body) -> Option<f64> {
    match body.shape {
        Shape::Box => sweep_toi(old, delta, &body.aabb()).map(f64::from),
        Shape::Capsule(capsule) => {
            let start = [
                body.center_mm[0] as f64,
                body.center_mm[1] as f64,
                body.center_mm[2] as f64,
            ];
            let relative = [-delta[0] as f64, -delta[1] as f64, -delta[2] as f64];
            swept_capsule_box_toi(start, capsule, relative, old)
        }
    }
}

/// Signed gap from a vertical capsule's segment to a box, in millimetres.
///
/// Negative means overlap. When the segment is inside the box the closest
/// point is ambiguous, so the result is simply negative; callers only need the
/// sign at the ends and a root along a path, not a depenetration normal.
fn capsule_box_gap(center: [f64; 3], capsule: Capsule, boxed: &Aabb) -> f64 {
    let half_h = capsule.half_height_mm as f64;
    let radius = capsule.radius_mm as f64;
    let segment_min = center[1] - half_h;
    let segment_max = center[1] + half_h;
    let cy = if (boxed.max[1] as f64) < segment_min {
        segment_min
    } else if (boxed.min[1] as f64) > segment_max {
        segment_max
    } else {
        center[1].clamp(boxed.min[1] as f64, boxed.max[1] as f64)
    };
    let qx = center[0].clamp(boxed.min[0] as f64, boxed.max[0] as f64);
    let qy = cy.clamp(boxed.min[1] as f64, boxed.max[1] as f64);
    let qz = center[2].clamp(boxed.min[2] as f64, boxed.max[2] as f64);
    let dx = center[0] - qx;
    let dy = cy - qy;
    let dz = center[2] - qz;
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    if len > 1.0e-9 {
        len - radius
    } else {
        -1.0
    }
}

fn swept_capsule_box_toi(
    start: [f64; 3],
    capsule: Capsule,
    delta: [f64; 3],
    boxed: &Aabb,
) -> Option<f64> {
    if delta == [0.0, 0.0, 0.0] {
        return None;
    }
    let gap = |t: f64| {
        capsule_box_gap(
            [
                start[0] + delta[0] * t,
                start[1] + delta[1] * t,
                start[2] + delta[2] * t,
            ],
            capsule,
            boxed,
        )
    };
    if gap(0.0) <= 0.0 {
        return Some(0.0);
    }
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..80 {
        let third = (high - low) / 3.0;
        let a = low + third;
        let b = high - third;
        if gap(a) < gap(b) {
            high = b;
        } else {
            low = a;
        }
    }
    let closest = (low + high) / 2.0;
    if gap(closest) > 0.0 {
        return None;
    }
    let (mut low, mut high) = (0.0, closest);
    for _ in 0..60 {
        let mid = (low + high) / 2.0;
        if gap(mid) <= 0.0 {
            high = mid;
        } else {
            low = mid;
        }
    }
    Some(high)
}

/// Signed gap between two vertical capsules, in millimetres.
///
/// Both segments are vertical, so the closest points have a fixed horizontal
/// distance and only the vertical interval gap can vary. Negative means the
/// swept spheres share volume.
fn capsule_capsule_gap(a_center: [f64; 3], a: Capsule, b_center: [f64; 3], b: Capsule) -> f64 {
    let dx = a_center[0] - b_center[0];
    let dz = a_center[2] - b_center[2];
    let a_min = a_center[1] - a.half_height_mm as f64;
    let a_max = a_center[1] + a.half_height_mm as f64;
    let b_min = b_center[1] - b.half_height_mm as f64;
    let b_max = b_center[1] + b.half_height_mm as f64;
    let dy = if a_max < b_min {
        b_min - a_max
    } else if b_max < a_min {
        a_min - b_max
    } else {
        0.0
    };
    (dx * dx + dy * dy + dz * dz).sqrt() - (a.radius_mm + b.radius_mm) as f64
}

/// Earliest time in `0..=1` at which a moving capsule touches a body.
///
/// A box body uses the exact capsule-to-box gap; a capsule body uses the
/// two-segment gap above. Both gaps are distances between convex sets along a
/// straight path, so the ternary minimum plus binary root is safe. This mirrors
/// the checker's sampled static sweep but shares the same integer geometry the
/// solver uses.
fn swept_capsule_shape_toi(
    start: [f64; 3],
    capsule: Capsule,
    delta: [f64; 3],
    body: &Body,
) -> Option<f64> {
    if delta == [0.0, 0.0, 0.0] {
        return None;
    }
    let gap = |t: f64| {
        let center = [
            start[0] + delta[0] * t,
            start[1] + delta[1] * t,
            start[2] + delta[2] * t,
        ];
        match body.shape {
            Shape::Box => capsule_box_gap(center, capsule, &body.aabb()),
            Shape::Capsule(body_capsule) => capsule_capsule_gap(
                center,
                capsule,
                [
                    body.center_mm[0] as f64,
                    body.center_mm[1] as f64,
                    body.center_mm[2] as f64,
                ],
                body_capsule,
            ),
        }
    };
    if gap(0.0) <= 0.0 {
        return Some(0.0);
    }
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..80 {
        let third = (high - low) / 3.0;
        let a = low + third;
        let b = high - third;
        if gap(a) < gap(b) {
            high = b;
        } else {
            low = a;
        }
    }
    let closest = (low + high) / 2.0;
    if gap(closest) > 0.0 {
        return None;
    }
    let (mut low, mut high) = (0.0, closest);
    for _ in 0..60 {
        let mid = (low + high) / 2.0;
        if gap(mid) <= 0.0 {
            high = mid;
        } else {
            low = mid;
        }
    }
    Some(high)
}

/// How close a body's bottom has to be to a platform's top face to ride it.
pub const RIDE_SKIN_MM: i64 = 2;

/// Tangential grip used for a sphere-sphere contact, per mille.
///
/// Sphere pairs have no scene field yet; a contact transfers tangential
/// momentum with full grip. A per-pair material is a later contract change.
const SPHERE_PAIR_GRIP_PERMILLE: u16 = 1_000;

/// Linear / angular velocity pair after a sphere-sphere impulse.
type SpherePairImpulse = ([i64; 3], [i64; 3], [i64; 3], [i64; 3]);

/// A body that has been asking to move and getting nowhere.
///
/// The counter lives in the solver (it is the only place that knows what the
/// caller asked for), is copied to [`Body::stuck_ticks`] at the end of every
/// tick, and is read by the checker through the world bridge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StuckBody {
    /// Zone the body is in.
    pub zone: u64,
    /// Body id.
    pub body: u64,
    /// Consecutive ticks without progress.
    pub ticks: u32,
}

/// A static body that moves every tick and carries the bodies standing on it.
///
/// This is the first thing in the world that moves without being pushed: its
/// velocity is level animation, not physics. A rider is translated by the same
/// delta the platform moves, with the sideways part scaled by the platform's
/// `friction_permille`; there is still no torque and no relative-velocity
/// solver. A body the platform sweeps through is recorded as a
/// [`StaticSweep`] exactly like a hand-moved door. The static body keeps its own
/// shape: a capsule platform moves as a capsule, not as its envelope box.
///
/// A sphere with a non-zero `rolling_grip_permille` is the exception: its
/// horizontal motion gets a tangential contact impulse on both velocity and
/// spin, and the positional carry only covers the residual. Rolling can
/// therefore change where the sphere goes after it leaves the platform, and an
/// existing spin can start it moving on a stationary platform. The vertical
/// delta is still carried, which keeps lifts from launching a rider. See
/// [`World::rolling_grip_impulse`].
///
/// The carry does not change the rider's solver velocity, so it cannot be
/// applied twice. Instead, the platform velocity is copied to
/// [`Body::support_velocity_mm_s`] while the ride lasts and added to the rider's
/// velocity once when that support ends; see [`World::tick`]. A gripped sphere
/// has no support velocity because its velocity already contains the platform
/// motion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    /// Zone it belongs to.
    pub zone: u64,
    /// Static body id, usable with [`World::remove_static`].
    pub id: u64,
    /// Velocity, millimetres per second.
    pub velocity_mm_s: [i64; 3],
    /// Fraction of the platform's horizontal delta that reaches a rider, per
    /// mille: 1000 is static friction (full carry), 0 is a frictionless top.
    /// Vertical motion is always carried; only the sideways component slips.
    pub friction_permille: u16,
    /// How strongly a supported sphere's contact slip is cancelled by a
    /// tangential impulse, per mille.
    ///
    /// `0` keeps the M1.122 kinematic carry: the sphere is translated
    /// positionally and only its spin is derived. A positive value applies the
    /// M1.123 contact impulse to both the sphere's linear and angular velocity;
    /// the positional carry then only covers the residual platform delta. The
    /// platform surface velocity already includes `friction_permille`, so a
    /// frictionless top falls back to the M1.122 path instead of pulling the
    /// sphere. Vertical motion is always carried, never turned into velocity.
    pub rolling_grip_permille: u16,
}

impl World {
    /// An empty world whose per-zone grids use `cell_mm` cells.
    pub fn new(cell_mm: i64) -> Self {
        Self {
            sim: Sim::new(cell_mm),
            cell_mm: cell_mm.max(trit_sim::SKIN_MM * 2),
            zones: Vec::new(),
            ticks: 0,
            grid_rebuilds: 0,
            next_body: 1,
            next_static: 1,
            last_stats: None,
            triggers: Vec::new(),
            trigger_inside: HashMap::new(),
            trigger_events: Vec::new(),
            next_trigger: 1,
            contacts: Vec::new(),
            prev_contacts: Vec::new(),
            contact_events: Vec::new(),
            pending_sweeps: Vec::new(),
            static_sweeps: Vec::new(),
            bounds: HashMap::new(),
            platforms: HashMap::new(),
            static_assets: HashMap::new(),
            static_rolling_grips: HashMap::new(),
            static_prev: HashMap::new(),
        }
    }

    /// The solver's counters for `zone`'s last step.
    ///
    /// `None` means the zone has no solver space (it was never spawned into, or
    /// was removed); a zone that exists always has one after its first tick.
    pub fn zone_solve(&self, zone: u64) -> Option<ZoneSolve> {
        self.sim
            .space(zone)
            .map(|space| ZoneSolve::of(space.last()))
    }

    /// Set (or clear) the volume `zone`'s bodies must stay inside.
    ///
    /// Bounds are a level rule, not geometry: the solver never pushes against
    /// them, so a body outside them keeps going. The checker reports it as
    /// `out-of-bounds`; a game that wants a floor under the void adds real
    /// geometry or teleports the body back itself.
    pub fn set_bounds(&mut self, zone: u64, bounds: Option<Aabb>) {
        match bounds {
            Some(aabb) => {
                self.bounds.insert(zone, aabb);
            }
            None => {
                self.bounds.remove(&zone);
            }
        }
    }

    /// The volume `zone`'s bodies must stay inside, if one was set.
    pub fn bounds(&self, zone: u64) -> Option<Aabb> {
        self.bounds.get(&zone).copied()
    }

    /// Every zone's bounds, in zone id order.
    pub fn bounds_all(&self) -> Vec<(u64, Aabb)> {
        let mut all: Vec<(u64, Aabb)> = self.bounds.iter().map(|(k, v)| (*k, *v)).collect();
        all.sort_unstable_by_key(|(zone, _)| *zone);
        all
    }

    /// Add a moving platform: a static box with a velocity and riders.
    ///
    /// `velocity_mm_s` is applied every tick; `[0; 3]` is an ordinary static box
    /// that happens to be listed as a platform. Riders are found by standing on
    /// the top face at the start of the tick, so a platform that moves out from
    /// under a body leaves it where it is.
    pub fn add_platform(
        &mut self,
        zone: u64,
        aabb: Aabb,
        velocity_mm_s: [i64; 3],
        layer: u16,
        mask: u16,
    ) -> u64 {
        let id = self.add_static_filtered(zone, aabb, layer, mask);
        self.install_platform(zone, id, velocity_mm_s);
        id
    }

    /// Add a moving platform whose static body is a vertical capsule.
    ///
    /// The capsule keeps its shape while it moves; the platform's rideable top
    /// is the disc at the envelope's top, so a body's centre must fall inside the
    /// capsule radius. Everything else — velocity, layer, mask, sweep record —
    /// is the same as [`World::add_platform`].
    pub fn add_capsule_platform(
        &mut self,
        zone: u64,
        center: [i64; 3],
        capsule: Capsule,
        velocity_mm_s: [i64; 3],
        layer: u16,
        mask: u16,
    ) -> u64 {
        let id = self.add_static_capsule_filtered_asset(zone, center, capsule, layer, mask, 0);
        self.install_platform(zone, id, velocity_mm_s);
        id
    }

    fn install_platform(&mut self, zone: u64, id: u64, velocity_mm_s: [i64; 3]) {
        self.static_prev.remove(&id);
        self.platforms.insert(
            id,
            Platform {
                zone,
                id,
                velocity_mm_s,
                friction_permille: 1_000,
                rolling_grip_permille: 0,
            },
        );
    }

    /// Change a platform's velocity. `false` for an id that is not one.
    pub fn set_platform_velocity(&mut self, id: u64, velocity_mm_s: [i64; 3]) -> bool {
        if let Some(platform) = self.platforms.get_mut(&id) {
            platform.velocity_mm_s = velocity_mm_s;
            true
        } else {
            false
        }
    }

    /// Change a platform's sideways friction, per mille. Values above 1000 are
    /// clamped; 1000 is full static carry, 0 is frictionless. `false` for an id
    /// that is not a platform.
    pub fn set_platform_friction(&mut self, id: u64, friction_permille: u16) -> bool {
        if let Some(platform) = self.platforms.get_mut(&id) {
            platform.friction_permille = friction_permille.min(1_000);
            true
        } else {
            false
        }
    }

    /// Change how strongly a platform's horizontal motion pulls a supported
    /// sphere into the sphere's own velocity, per mille. Values above 1000 are
    /// clamped; `0` keeps the kinematic carry, `1000` makes the sphere track
    /// the platform horizontally. `false` for an id that is not a platform.
    pub fn set_platform_rolling_grip(&mut self, id: u64, grip_permille: u16) -> bool {
        if let Some(platform) = self.platforms.get_mut(&id) {
            platform.rolling_grip_permille = grip_permille.min(1_000);
            true
        } else {
            false
        }
    }

    /// Bodies that have been stuck for at least `min_ticks`, in zone then id order.
    pub fn stuck_bodies(&self, min_ticks: u32) -> Vec<StuckBody> {
        let mut stuck = Vec::new();
        if min_ticks == 0 {
            return stuck;
        }
        for zone in &self.zones {
            for body in &zone.bodies {
                if body.stuck_ticks >= min_ticks {
                    stuck.push(StuckBody {
                        zone: zone.id,
                        body: body.id,
                        ticks: body.stuck_ticks,
                    });
                }
            }
        }
        stuck.sort_unstable_by_key(|stuck| (stuck.zone, stuck.body));
        stuck
    }

    /// The platform with `id`, if that static box is one.
    pub fn platform(&self, id: u64) -> Option<Platform> {
        self.platforms.get(&id).copied()
    }

    /// The solver, for settings (`swept`, `push_passes`, …) that are not per zone.
    pub fn sim(&self) -> &Sim {
        &self.sim
    }

    /// Rebuild with a solver that resolves overlaps in at most `passes` rounds.
    ///
    /// `0` turns depenetration off: overlapping bodies stay overlapping, and
    /// [`WorldStats::solver`] reports `pushed == 0` while the geometry says
    /// otherwise — which is exactly what a check gate has to be able to see.
    pub fn with_push_passes(mut self, passes: u8) -> Self {
        self.sim = self.sim.with_push_passes(passes);
        self
    }

    /// Record end-of-step touching pairs (off by default).
    ///
    /// Forwards to [`trit_sim::Sim::with_contacts`]. The pairs are available as
    /// [`World::contacts`] after the next tick; turning this on cannot change
    /// where a body ends up.
    pub fn with_contacts(mut self, enabled: bool) -> Self {
        self.sim = self.sim.with_contacts(enabled);
        self
    }

    /// Touching pairs from the most recent [`World::tick`], across all zones.
    ///
    /// `Contact::space` is the zone id. Empty when contacts were not enabled.
    pub fn contacts(&self) -> &[Contact] {
        &self.contacts
    }

    /// Every body and static box that overlaps `query` in `zone`.
    ///
    /// Bodies go through the zone's body grid; statics through the zone's own
    /// static grid, so neither waits for a tick. Empty for an unknown zone.
    /// Results are indices into the body table / static list, not copies.
    ///
    /// The grids are only the broad phase: a capsule body is tested by its
    /// rounded shape, so a query in its envelope corner but outside the radius is
    /// not a hit. Box bodies and box statics keep the exact AABB test.
    pub fn overlaps(&self, zone: u64, query: Aabb) -> ZoneOverlap {
        self.overlaps_inner(zone, query, None)
    }

    /// [`World::overlaps`] for a query on `layer` that reacts to `mask`.
    ///
    /// The filter is the query's, not the boxes': a camera on its own layer can
    /// ask what it would collide with and get the same answer the solver would
    /// give a body that size.
    pub fn overlaps_filtered(&self, zone: u64, query: Aabb, layer: u16, mask: u16) -> ZoneOverlap {
        self.overlaps_inner(zone, query, Some((layer, mask)))
    }

    /// Every body and static box that overlaps a vertical capsule query.
    ///
    /// The capsule's AABB is only the broad phase. Bodies and statics are then
    /// tested by their real shape: a box uses the rounded capsule-box distance,
    /// a capsule uses the segment gap plus both radii. `center` is the query
    /// capsule's center, in the same millimetre space as the zone.
    pub fn overlaps_capsule(&self, zone: u64, center: [i64; 3], query: Capsule) -> ZoneOverlap {
        self.overlaps_capsule_inner(zone, center, query, None)
    }

    /// [`World::overlaps_capsule`] for a query on `layer` that reacts to `mask`.
    pub fn overlaps_capsule_filtered(
        &self,
        zone: u64,
        center: [i64; 3],
        query: Capsule,
        layer: u16,
        mask: u16,
    ) -> ZoneOverlap {
        self.overlaps_capsule_inner(zone, center, query, Some((layer, mask)))
    }

    fn overlaps_capsule_inner(
        &self,
        zone: u64,
        center: [i64; 3],
        query: Capsule,
        filter: Option<(u16, u16)>,
    ) -> ZoneOverlap {
        let Some(zone_ref) = self.zone(zone) else {
            return ZoneOverlap {
                zone,
                ..ZoneOverlap::default()
            };
        };
        let broad = query.aabb(center);
        let bodies = zone_ref
            .grid
            .query(broad)
            .into_iter()
            .filter_map(|index| zone_ref.bodies.get(index as usize))
            .filter(|body| match filter {
                Some((layer, mask)) => interacts(body.layer, body.mask, layer, mask),
                None => true,
            })
            .filter(|body| match body.shape {
                Shape::Box => query.overlaps_aabb(center, &body.aabb()),
                Shape::Capsule(other) => query.overlaps_capsule(center, &other, body.center_mm),
            })
            .map(|body| body.id)
            .collect();
        let statics = zone_ref
            .static_grid
            .query(broad)
            .into_iter()
            .filter_map(|index| zone_ref.statics.get(index as usize))
            .filter(|wall| match filter {
                Some((layer, mask)) => wall.interacts_with(layer, mask),
                None => true,
            })
            .filter(|wall| match wall.shape() {
                Shape::Box => query.overlaps_aabb(center, &wall.aabb()),
                Shape::Capsule(other) => {
                    query.overlaps_capsule(center, &other, wall.aabb().center())
                }
            })
            .map(StaticBox::id)
            .collect();
        ZoneOverlap {
            zone,
            bodies,
            statics,
        }
    }

    fn overlaps_inner(&self, zone: u64, query: Aabb, filter: Option<(u16, u16)>) -> ZoneOverlap {
        let Some(zone_ref) = self.zone(zone) else {
            return ZoneOverlap {
                zone,
                ..ZoneOverlap::default()
            };
        };
        let bodies = zone_ref
            .grid
            .query(query)
            .into_iter()
            .filter_map(|index| zone_ref.bodies.get(index as usize))
            .filter(|body| match filter {
                Some((layer, mask)) => interacts(body.layer, body.mask, layer, mask),
                None => true,
            })
            .filter(|body| match body.shape {
                Shape::Box => query.overlaps(&body.aabb()),
                Shape::Capsule(capsule) => capsule.overlaps_aabb(body.center_mm, &query),
            })
            .map(|body| body.id)
            .collect();
        let statics = zone_ref
            .static_grid
            .query(query)
            .into_iter()
            .filter_map(|index| zone_ref.statics.get(index as usize))
            .filter(|wall| match filter {
                Some((layer, mask)) => wall.interacts_with(layer, mask),
                None => true,
            })
            .filter(|wall| match wall.shape() {
                Shape::Box => query.overlaps(&wall.aabb()),
                Shape::Capsule(capsule) => capsule.overlaps_aabb(wall.aabb().center(), &query),
            })
            .map(StaticBox::id)
            .collect();
        ZoneOverlap {
            zone,
            bodies,
            statics,
        }
    }

    /// The nearest body or static box along `ray` in `zone`, within `max_t`.
    ///
    /// Both sides are grid marches (3D DDA), so an empty stretch costs cells,
    /// not boxes. Ties go to the body: a body standing exactly on a wall is
    /// still the thing the ray hit first. `t` is in the ray direction's units,
    /// millimetres for a unit direction / [`Ray::through`].
    ///
    /// Capsules are tested by their rounded shape on both channels. A zone that
    /// contains one falls back to walking that channel, because the DDA can
    /// only return the nearest envelope candidate and cannot continue past a
    /// corner miss; all-box zones keep the grid path.
    pub fn raycast(&self, zone: u64, ray: &Ray, max_t: f32) -> Option<RayHit> {
        let zone_ref = self.zone(zone)?;
        let shaped_body = zone_ref.bodies.iter().any(|body| body.shape.is_capsule());
        let body = if shaped_body {
            // A capsule's envelope can be hit where its rounded cap is not. The
            // body grid returns only the nearest envelope candidate and cannot
            // continue past a miss, so a zone with a capsule walks its bodies.
            zone_ref
                .bodies
                .iter()
                .filter_map(|body| {
                    let t = match body.shape {
                        Shape::Box => ray.hit(&body.aabb()),
                        Shape::Capsule(capsule) => capsule.ray_hit(body.center_mm, ray),
                    }?;
                    (t <= max_t).then_some((body.id, t))
                })
                .min_by(|(_, a), (_, b)| a.total_cmp(b))
        } else {
            zone_ref
                .grid
                .raycast(ray, max_t)
                .and_then(|(index, t)| zone_ref.bodies.get(index as usize).map(|body| (body.id, t)))
        };
        let capsule = zone_ref
            .statics
            .iter()
            .any(|wall| wall.shape().is_capsule());
        let wall = if capsule {
            // A capsule's envelope can be hit where its rounded corner is not.
            // The grid has no way to say "continue past this candidate", so a
            // zone with a shaped static falls back to walking its walls.
            zone_ref
                .statics
                .iter()
                .filter_map(|wall| {
                    let t = match wall.shape() {
                        Shape::Box => ray.hit(&wall.aabb()),
                        Shape::Capsule(capsule) => capsule.ray_hit(wall.aabb().center(), ray),
                    }?;
                    (t <= max_t).then_some((wall.id(), t))
                })
                .min_by(|(_, a), (_, b)| a.total_cmp(b))
        } else {
            zone_ref
                .static_grid
                .raycast(ray, max_t)
                .and_then(|(index, t)| {
                    zone_ref
                        .statics
                        .get(index as usize)
                        .map(|wall| (wall.id(), t))
                })
        };
        Self::nearest_ray_hit(zone, body, wall)
    }

    /// [`World::raycast`] for a ray on `layer` that reacts to `mask`.
    ///
    /// Walks the zone's boxes instead of the grid: the grid can only answer
    /// "nearest of everything", so skipping a filtered hit would need a second
    /// cast from just past it, and a ray grazing a face makes that cast start
    /// inside the next box. Linear is slower but exact; a game that casts on its
    /// own layer does it a few times a frame, not per pixel.
    pub fn raycast_filtered(
        &self,
        zone: u64,
        ray: &Ray,
        max_t: f32,
        layer: u16,
        mask: u16,
    ) -> Option<RayHit> {
        let zone_ref = self.zone(zone)?;
        let mut best: Option<(HitTarget, f32)> = None;
        let mut consider = |target: HitTarget, t: f32| {
            if t > max_t {
                return;
            }
            // A body wins a tie: standing exactly on a wall is still the thing
            // the ray reached first, same rule as the unfiltered cast.
            let replace = match best {
                None => true,
                Some((HitTarget::Static(_), best_t)) => t <= best_t,
                Some((HitTarget::Body(_), best_t)) => t < best_t,
            };
            if replace {
                best = Some((target, t));
            }
        };
        for wall in &zone_ref.statics {
            if !wall.interacts_with(layer, mask) {
                continue;
            }
            let t = match wall.shape() {
                Shape::Box => ray.hit(&wall.aabb()),
                Shape::Capsule(capsule) => capsule.ray_hit(wall.aabb().center(), ray),
            };
            if let Some(t) = t {
                consider(HitTarget::Static(wall.id()), t);
            }
        }
        for body in &zone_ref.bodies {
            if !interacts(body.layer, body.mask, layer, mask) {
                continue;
            }
            let t = match body.shape {
                Shape::Box => ray.hit(&body.aabb()),
                Shape::Capsule(capsule) => capsule.ray_hit(body.center_mm, ray),
            };
            if let Some(t) = t {
                consider(HitTarget::Body(body.id), t);
            }
        }
        best.map(|(target, t)| RayHit { zone, target, t })
    }

    fn nearest_ray_hit(
        zone: u64,
        body: Option<(u64, f32)>,
        wall: Option<(u64, f32)>,
    ) -> Option<RayHit> {
        match (body, wall) {
            (Some((_, t)), Some((index, wall_t))) if wall_t < t => Some(RayHit {
                zone,
                target: HitTarget::Static(index),
                t: wall_t,
            }),
            (Some((id, t)), _) => Some(RayHit {
                zone,
                target: HitTarget::Body(id),
                t,
            }),
            (None, Some((index, t))) => Some(RayHit {
                zone,
                target: HitTarget::Static(index),
                t,
            }),
            (None, None) => None,
        }
    }

    /// Begin / Stay / End edges produced by the most recent [`World::tick`].
    ///
    /// One event per pair per tick, ordered by `(space, body, other)`. Like
    /// trigger events this is "the last tick's", not a queue: reading does not
    /// drain it, and a tick with no changes produces an empty slice. Disabling
    /// contacts drops the history, so re-enabling reports `Begin` even for a
    /// pair that never stopped touching.
    pub fn contact_events(&self) -> &[ContactEvent] {
        &self.contact_events
    }

    /// The statistics of the most recent [`World::tick`], if any.
    ///
    /// One tick per call: a frame that runs two fixed steps keeps only the last
    /// step's counters. A gate that needs every step has to tick the world itself.
    pub fn last_stats(&self) -> Option<WorldStats> {
        self.last_stats
    }

    /// The zone for `id`, created empty on first use — the same on-demand rule the
    /// solver uses, so a scene that was never touched costs nothing.
    pub fn zone_mut(&mut self, id: u64) -> &mut Zone {
        if let Some(index) = self.zones.iter().position(|zone| zone.id == id) {
            return &mut self.zones[index];
        }
        self.zones.push(Zone {
            id,
            bodies: Vec::new(),
            statics: Vec::new(),
            grid: Grid::new(self.cell_mm),
            static_grid: Grid::new(self.cell_mm),
        });
        self.zones.last_mut().expect("just pushed")
    }

    /// The zone for `id`, if it exists.
    pub fn zone(&self, id: u64) -> Option<&Zone> {
        self.zones.iter().find(|zone| zone.id == id)
    }

    /// Every zone, in creation order.
    pub fn zones(&self) -> &[Zone] {
        &self.zones
    }

    /// Ticks run so far.
    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    /// Grid rebuilds since creation (one per zone per tick).
    pub fn grid_rebuilds(&self) -> u64 {
        self.grid_rebuilds
    }

    /// Every body in every zone.
    pub fn bodies(&self) -> impl Iterator<Item = &Body> {
        self.zones.iter().flat_map(|zone| zone.bodies.iter())
    }

    /// How many bodies the world holds.
    pub fn body_count(&self) -> usize {
        self.zones.iter().map(|zone| zone.bodies.len()).sum()
    }

    /// Add a static box to `zone` (created on demand) and get its stable id.
    ///
    /// The id is world-wide, not per zone. Removing another static never renames
    /// this one, so a door or a destructible wall can be held by id.
    pub fn add_static(&mut self, zone: u64, aabb: Aabb) -> u64 {
        self.add_static_filtered(zone, aabb, LAYER_DEFAULT, u16::MAX)
    }

    /// Add a static box that draws with a package asset id.
    ///
    /// `0` means "no package asset"; the frame's default is used, matching
    /// [`Body::asset`]. The solver never sees the id.
    pub fn add_static_asset(&mut self, zone: u64, aabb: Aabb, asset: u64) -> u64 {
        self.add_static_filtered_asset(zone, aabb, LAYER_DEFAULT, u16::MAX, asset)
    }

    /// Add level geometry on an explicit layer and mask.
    pub fn add_static_filtered(&mut self, zone: u64, aabb: Aabb, layer: u16, mask: u16) -> u64 {
        self.add_static_filtered_asset(zone, aabb, layer, mask, 0)
    }

    /// Add a static vertical capsule with a package asset id.
    pub fn add_static_capsule_asset(
        &mut self,
        zone: u64,
        center: [i64; 3],
        capsule: Capsule,
        asset: u64,
    ) -> u64 {
        self.add_static_capsule_filtered_asset(
            zone,
            center,
            capsule,
            LAYER_DEFAULT,
            u16::MAX,
            asset,
        )
    }

    /// Add a static vertical capsule with a layer, mask and package asset id.
    pub fn add_static_capsule_filtered_asset(
        &mut self,
        zone: u64,
        center: [i64; 3],
        capsule: Capsule,
        layer: u16,
        mask: u16,
        asset: u64,
    ) -> u64 {
        let id = self.next_static;
        self.next_static += 1;
        {
            let zone_ref = self.zone_mut(zone);
            zone_ref.statics.push(StaticBody::new_capsule_filtered(
                id, center, capsule, layer, mask,
            ));
            zone_ref.static_grid.insert(capsule.aabb(center));
        }
        if asset != 0 {
            self.static_assets.insert(id, asset);
        }
        self.sim
            .space_mut(zone)
            .add_static_capsule_id_filtered(id, center, capsule, layer, mask);
        id
    }

    /// Add level geometry with a layer, mask and package asset id.
    pub fn add_static_filtered_asset(
        &mut self,
        zone: u64,
        aabb: Aabb,
        layer: u16,
        mask: u16,
        asset: u64,
    ) -> u64 {
        let id = self.next_static;
        self.next_static += 1;
        {
            let zone_ref = self.zone_mut(zone);
            zone_ref
                .statics
                .push(StaticBox::new_filtered(id, aabb, layer, mask));
            zone_ref.static_grid.insert(aabb);
        }
        if asset != 0 {
            self.static_assets.insert(id, asset);
        }
        // The zone's list is for gameplay queries; the solver keeps its own copy
        // in the static grid. Forgetting this line is exactly the bug the wall
        // test caught: the body sailed through at 3.4 m.
        self.sim.space_mut(zone).add_static_id(id, aabb);
        self.sim.space_mut(zone).set_static_filter(id, layer, mask);
        id
    }

    /// The package asset id of a static box, or `None` for the frame default.
    ///
    /// Static ids are world-wide, so the zone is not part of the lookup. Removal
    /// clears the entry; a stale id can never keep an asset alive.
    pub fn static_asset(&self, id: u64) -> Option<u64> {
        self.static_assets.get(&id).copied()
    }

    /// The rolling grip of a static support, per mille.
    ///
    /// Returns `None` for an id that is not a static in this world. A static
    /// without an override reports [`DEFAULT_STATIC_ROLLING_GRIP_PERMILLE`].
    pub fn static_rolling_grip(&self, id: u64) -> Option<u16> {
        let exists = self
            .zones
            .iter()
            .any(|zone| zone.statics.iter().any(|wall| wall.id() == id));
        exists.then(|| self.static_rolling_grip_value(id))
    }

    /// The effective grip without the existence check; the scene writer
    /// already has a static in hand, so serializing must not rescan every zone
    /// for every record.
    pub(crate) fn static_rolling_grip_value(&self, id: u64) -> u16 {
        self.static_rolling_grips
            .get(&id)
            .copied()
            .unwrap_or(DEFAULT_STATIC_ROLLING_GRIP_PERMILLE)
    }

    /// Change how strongly a static support pulls a touching sphere into
    /// rolling, per mille. Values above 1000 are clamped; `0` is frictionless.
    /// `false` for an id that is not a static in `zone`.
    pub fn set_static_rolling_grip(&mut self, zone: u64, id: u64, grip_permille: u16) -> bool {
        let exists = self
            .zone(zone)
            .is_some_and(|zone| zone.statics.iter().any(|wall| wall.id() == id));
        if !exists {
            return false;
        }
        let grip = grip_permille.min(1_000);
        if grip == DEFAULT_STATIC_ROLLING_GRIP_PERMILLE {
            self.static_rolling_grips.remove(&id);
        } else {
            self.static_rolling_grips.insert(id, grip);
        }
        true
    }

    /// Change which package asset a static box draws with; `0` clears it.
    pub fn set_static_asset(&mut self, zone: u64, id: u64, asset: u64) -> bool {
        let exists = self
            .zone(zone)
            .is_some_and(|zone| zone.statics.iter().any(|wall| wall.id() == id));
        if !exists {
            return false;
        }
        if asset == 0 {
            self.static_assets.remove(&id);
        } else {
            self.static_assets.insert(id, asset);
        }
        true
    }

    /// The previous tick's box for a moving platform, for interpolation.
    ///
    /// `None` for a static that has never moved as a platform, including a plain
    /// wall and a door moved by [`World::move_static`]. Static ids are
    /// world-wide, so the zone is not part of the lookup.
    pub fn static_prev_aabb(&self, id: u64) -> Option<Aabb> {
        self.static_prev.get(&id).copied()
    }

    /// Remove a static box from `zone` by id; true if it was there.
    ///
    /// The solver drops it on the next step and the query grid is rebuilt now,
    /// so [`World::raycast`] / [`World::overlaps`] stop seeing it immediately.
    /// Contacts that already reference it produce their `End` on the next tick.
    pub fn remove_static(&mut self, zone: u64, id: u64) -> bool {
        let removed = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let before = zone_ref.statics.len();
            zone_ref.statics.retain(|wall| wall.id() != id);
            if zone_ref.statics.len() == before {
                false
            } else {
                rebuild_static_grid(zone_ref);
                true
            }
        };
        if !removed {
            return false;
        }
        self.sim.space_mut(zone).remove_static(id);
        self.platforms.remove(&id);
        self.static_assets.remove(&id);
        self.static_rolling_grips.remove(&id);
        self.static_prev.remove(&id);
        true
    }

    /// Move a static body by id, keeping its id; true if it was there.
    ///
    /// A box may be resized. A capsule may only be translated: its envelope half
    /// extents are fixed by `radius` and `half_height`, so a different envelope
    /// is rejected rather than silently turning it into a box.
    ///
    /// The query grid is rebuilt now; the solver sees the new body on the next
    /// step. This is a teleport rather than a moving platform: the body has no
    /// velocity, does not carry a body standing on it, and a body left inside
    /// the new body is pushed out by depenetration.
    pub fn move_static(&mut self, zone: u64, id: u64, aabb: Aabb) -> bool {
        let mut sweeps = Vec::new();
        let new_aabb;
        let moved = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(index) = zone_ref.statics.iter().position(|wall| wall.id() == id) else {
                return false;
            };
            let previous = zone_ref.statics[index];
            let old = previous.aabb();
            let next = if previous.shape().is_capsule() {
                // A capsule's envelope is a function of its shape; only a
                // translation can keep both the shape and the broad-phase box.
                // Resizing would silently turn the capsule into a box, so it is
                // rejected instead.
                if (0..3).any(|axis| old.half(axis) != aabb.half(axis)) {
                    return false;
                }
                previous.moved_to(aabb.center())
            } else {
                StaticBox::new_filtered(id, aabb, previous.layer(), previous.mask())
            };
            let new = next.aabb();
            new_aabb = new;
            zone_ref.statics[index] = next;
            rebuild_static_grid(zone_ref);
            collect_sweeps(
                SweepEdit {
                    zone,
                    geometry: id,
                    old,
                    new,
                    shape: previous.shape(),
                    layer: previous.layer(),
                    mask: previous.mask(),
                },
                &zone_ref.bodies,
                &[],
                &mut sweeps,
            );
            true
        };
        if !moved {
            return false;
        }
        // A hand move is a teleport: never interpolate a door slide as if it
        // were a platform. The next platform tick will establish a fresh pair.
        self.static_prev.remove(&id);
        self.pending_sweeps.extend(sweeps);
        self.sim.space_mut(zone).set_static_aabb(id, new_aabb);
        true
    }

    /// Crossings the most recent tick took responsibility for.
    ///
    /// One tick of latency, like [`World::contact_events`]: an edit made between
    /// two ticks is reported by the next tick, because before it the world has
    /// not decided what that tick means. A tick with no edits clears the list.
    pub fn static_sweeps(&self) -> &[StaticSweep] {
        &self.static_sweeps
    }

    /// Add a non-solid trigger volume to `zone` (created on demand).
    ///
    /// The volume never blocks anything; it only makes [`World::tick`] compare
    /// the bodies inside it against the previous tick and emit
    /// [`TriggerEvent`]s for the difference.
    pub fn add_trigger(&mut self, zone: u64, aabb: Aabb) -> u64 {
        self.zone_mut(zone);
        let id = self.next_trigger;
        self.next_trigger += 1;
        self.triggers.push(Trigger { id, zone, aabb });
        self.trigger_inside.insert(id, Vec::new());
        id
    }

    /// Remove a trigger. It reports no exits; the caller asked for it to be gone.
    pub fn remove_trigger(&mut self, id: u64) -> bool {
        let Some(index) = self.triggers.iter().position(|trigger| trigger.id == id) else {
            return false;
        };
        self.triggers.remove(index);
        self.trigger_inside.remove(&id);
        true
    }

    /// Every trigger, in creation order.
    pub fn triggers(&self) -> &[Trigger] {
        &self.triggers
    }

    /// The trigger with `id`, if it exists.
    pub fn trigger(&self, id: u64) -> Option<&Trigger> {
        self.triggers.iter().find(|trigger| trigger.id == id)
    }

    /// Bodies inside `id` after the last tick, sorted by id.
    ///
    /// `None` means no such trigger. This is the state *after* the events of the
    /// last tick were computed, so an `Enter` event's body is already in here.
    pub fn trigger_bodies(&self, id: u64) -> Option<&[u64]> {
        self.trigger_inside.get(&id).map(Vec::as_slice)
    }

    /// Crossings produced by the most recent [`World::tick`].
    ///
    /// Events are not drained by reading them: a frame that runs no tick keeps
    /// the previous tick's events, and a caller that reads twice sees the same
    /// slice. Order is trigger creation order, then body id.
    pub fn trigger_events(&self) -> &[TriggerEvent] {
        &self.trigger_events
    }

    /// Spawn a body in `zone` and get its id. Reacts to every layer.
    pub fn spawn(&mut self, zone: u64, body: Aabb, velocity_mm_s: [i64; 3], mass: u32) -> u64 {
        self.spawn_filtered(zone, body, velocity_mm_s, mass, LAYER_DEFAULT, u16::MAX)
    }

    /// Spawn a body on an explicit layer and mask.
    ///
    /// A pair reacts only when each side's mask contains the other's layer, so a
    /// bullet that should pass a wall still has to be on a layer the wall has in
    /// its mask — otherwise the wall's answer alone decides.
    pub fn spawn_filtered(
        &mut self,
        zone: u64,
        body: Aabb,
        velocity_mm_s: [i64; 3],
        mass: u32,
        layer: u16,
        mask: u16,
    ) -> u64 {
        self.spawn_filtered_asset(zone, body, velocity_mm_s, mass, layer, mask, 0)
    }

    /// [`World::spawn_filtered`] with an asset id for the renderer.
    ///
    /// `0` means "no package asset"; the frame's default is used. The world does
    /// not resolve the id: [`crate::LevelPack`] owns the id -> path table.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_filtered_asset(
        &mut self,
        zone: u64,
        body: Aabb,
        velocity_mm_s: [i64; 3],
        mass: u32,
        layer: u16,
        mask: u16,
        asset: u64,
    ) -> u64 {
        // Ids are world-wide, not per zone: two zones both holding "body 1" would
        // collide the moment a frame draws both.
        let id = self.next_body;
        self.next_body += 1;
        {
            let zone = self.zone_mut(zone);
            let center = body.center();
            let half = [body.half(0), body.half(1), body.half(2)];
            zone.bodies.push(Body {
                id,
                half_mm: half,
                center_mm: center,
                prev_center_mm: center,
                velocity_mm_s,
                orientation_q30: IDENTITY_ORIENTATION_Q30,
                prev_orientation_q30: IDENTITY_ORIENTATION_Q30,
                angular_velocity_mrad_s: [0; 3],
                support_velocity_mm_s: [0; 3],
                mass,
                layer,
                mask,
                stuck_ticks: 0,
                shape: Shape::Box,
                asset,
            });
            zone.grid.insert(body);
            id
        };
        self.sim
            .space_mut(zone)
            .add_body_mass(id, body, velocity_mm_s, mass);
        self.sim.space_mut(zone).set_body_filter(id, layer, mask);
        id
    }

    /// Spawn a vertical capsule in `zone`.
    ///
    /// `center` is the capsule's centre (not its feet); `capsule.half_extents()`
    /// becomes `Body::half_mm`, so every existing AABB consumer still sees a
    /// correct bounding box while the solver uses the rounded shape.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_capsule_filtered_asset(
        &mut self,
        zone: u64,
        center: [i64; 3],
        capsule: Capsule,
        velocity_mm_s: [i64; 3],
        mass: u32,
        layer: u16,
        mask: u16,
        asset: u64,
    ) -> u64 {
        let id = self.next_body;
        self.next_body += 1;
        let aabb = capsule.aabb(center);
        {
            let zone = self.zone_mut(zone);
            zone.bodies.push(Body {
                id,
                half_mm: capsule.half_extents(),
                center_mm: center,
                prev_center_mm: center,
                velocity_mm_s,
                orientation_q30: IDENTITY_ORIENTATION_Q30,
                prev_orientation_q30: IDENTITY_ORIENTATION_Q30,
                angular_velocity_mrad_s: [0; 3],
                support_velocity_mm_s: [0; 3],
                mass,
                layer,
                mask,
                stuck_ticks: 0,
                shape: Shape::Capsule(capsule),
                asset,
            });
            zone.grid.insert(aabb);
        }
        self.sim
            .space_mut(zone)
            .add_capsule_mass(id, center, capsule, velocity_mm_s, mass);
        self.sim.space_mut(zone).set_body_filter(id, layer, mask);
        id
    }

    /// [`World::spawn_capsule_filtered_asset`] with no package asset.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_capsule_filtered(
        &mut self,
        zone: u64,
        center: [i64; 3],
        capsule: Capsule,
        velocity_mm_s: [i64; 3],
        mass: u32,
        layer: u16,
        mask: u16,
    ) -> u64 {
        self.spawn_capsule_filtered_asset(
            zone,
            center,
            capsule,
            velocity_mm_s,
            mass,
            layer,
            mask,
            0,
        )
    }

    /// Remove a body from a zone.
    pub fn despawn(&mut self, zone: u64, id: u64) -> bool {
        let removed = {
            let Some(zone) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let before = zone.bodies.len();
            zone.bodies.retain(|body| body.id != id);
            zone.bodies.len() != before
        };
        if !removed {
            return false;
        }
        self.sim.space_mut(zone).remove_body(id);
        // Queries read the body grid; leaving the dead box there would hand out
        // an index that no longer exists until the next tick rebuild.
        self.rebuild_body_grid(zone);
        true
    }

    fn rebuild_body_grid(&mut self, zone: u64) {
        if let Some(zone) = self.zones.iter_mut().find(|z| z.id == zone) {
            zone.grid.clear();
            for body in &zone.bodies {
                zone.grid.insert(body.aabb());
            }
        }
    }

    /// Change which layers a body is and reacts to; next tick onwards.
    pub fn set_body_filter(&mut self, zone: u64, id: u64, layer: u16, mask: u16) -> bool {
        let found = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
                return false;
            };
            body.layer = layer;
            body.mask = mask;
            true
        };
        if found {
            self.sim.space_mut(zone).set_body_filter(id, layer, mask);
        }
        found
    }

    /// Change which package asset a body draws with (`0` = frame default).
    pub fn set_body_asset(&mut self, zone: u64, id: u64, asset: u64) -> bool {
        let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
            return false;
        };
        let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
            return false;
        };
        body.asset = asset;
        true
    }

    /// Change which layers a static box is and reacts to; next tick onwards.
    pub fn set_static_filter(&mut self, zone: u64, id: u64, layer: u16, mask: u16) -> bool {
        let found = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(index) = zone_ref.statics.iter().position(|wall| wall.id() == id) else {
                return false;
            };
            let previous = zone_ref.statics[index];
            zone_ref.statics[index] = previous.with_filter(layer, mask);
            true
        };
        if found {
            self.sim.space_mut(zone).set_static_filter(id, layer, mask);
        }
        found
    }

    /// Set a body's velocity by id.
    pub fn set_velocity(&mut self, zone: u64, id: u64, velocity_mm_s: [i64; 3]) -> bool {
        let found = {
            let Some(zone) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            match zone.bodies.iter_mut().find(|body| body.id == id) {
                Some(body) => {
                    body.velocity_mm_s = velocity_mm_s;
                    true
                }
                None => false,
            }
        };
        found && self.sim.space_mut(zone).set_velocity(id, velocity_mm_s)
    }

    /// Set a sphere's angular velocity, milliradians per second, world axes.
    ///
    /// Returns `false` for a missing body or a shape whose collider would
    /// change under rotation (a box or a capsule with a non-zero segment).
    /// Values are clamped to [`MAX_BODY_SPIN_MRAD_S`] per component. While the
    /// sphere is supported, the kinematic rolling rule overwrites this on the
    /// next tick; in free flight the value persists.
    pub fn set_body_spin(&mut self, zone: u64, id: u64, spin_mrad_s: [i64; 3]) -> bool {
        let spin =
            spin_mrad_s.map(|value| value.clamp(-MAX_BODY_SPIN_MRAD_S, MAX_BODY_SPIN_MRAD_S));
        let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
            return false;
        };
        let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
            return false;
        };
        if !body.is_sphere() {
            return false;
        }
        body.angular_velocity_mrad_s = spin;
        true
    }

    /// A sphere's current spin, or `None` for a non-sphere or missing body.
    pub fn body_spin(&self, zone: u64, id: u64) -> Option<[i64; 3]> {
        self.zone(zone)
            .and_then(|zone| zone.body(id))
            .filter(|body| body.is_sphere())
            .map(|body| body.angular_velocity_mrad_s)
    }

    /// Move a body to a new centre and forget the old one.
    ///
    /// This is a teleport, not a velocity: the next [`World::tick`] starts the
    /// body's sweep from the new box. A character controller uses it for a
    /// step-up, where the body really has climbed onto the step.
    pub fn teleport_body(&mut self, zone: u64, id: u64, center_mm: [i64; 3]) -> bool {
        let (aabb, shape) = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
                return false;
            };
            body.center_mm = center_mm;
            body.prev_center_mm = center_mm;
            body.support_velocity_mm_s = [0; 3];
            (body.aabb(), body.shape)
        };
        match shape {
            Shape::Capsule(capsule) => self
                .sim
                .space_mut(zone)
                .teleport_capsule(id, center_mm, capsule),
            Shape::Box => self.sim.space_mut(zone).teleport_body(id, aabb),
        }
    }

    /// Change a body's half extents while keeping its feet at the same height.
    ///
    /// Used by crouch / stand: the centre moves down or up by the change in
    /// height, so the contact with the floor is preserved. Returns `false` for a
    /// missing body or a negative extent.
    pub fn set_body_half_keep_feet(&mut self, zone: u64, id: u64, half_mm: [i64; 3]) -> bool {
        if half_mm.iter().any(|extent| *extent < 0) {
            return false;
        }
        self.set_body_shape_keep_feet(zone, id, Shape::Box, half_mm)
    }

    /// Change a body's capsule while keeping its feet at the same height.
    pub fn set_body_capsule_keep_feet(&mut self, zone: u64, id: u64, capsule: Capsule) -> bool {
        self.set_body_shape_keep_feet(zone, id, Shape::Capsule(capsule), capsule.half_extents())
    }

    fn set_body_shape_keep_feet(
        &mut self,
        zone: u64,
        id: u64,
        shape: Shape,
        half_mm: [i64; 3],
    ) -> bool {
        if half_mm.iter().any(|extent| *extent < 0) {
            return false;
        }
        let (aabb, center) = {
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == zone) else {
                return false;
            };
            let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) else {
                return false;
            };
            let feet = body.center_mm[1] - body.half_mm[1];
            body.shape = shape;
            body.half_mm = half_mm;
            body.center_mm[1] = feet + half_mm[1];
            body.prev_center_mm = body.center_mm;
            body.support_velocity_mm_s = [0; 3];
            if !matches!(shape, Shape::Capsule(capsule) if capsule.half_height_mm == 0) {
                body.orientation_q30 = IDENTITY_ORIENTATION_Q30;
                body.prev_orientation_q30 = IDENTITY_ORIENTATION_Q30;
                body.angular_velocity_mrad_s = [0; 3];
            }
            (body.aabb(), body.center_mm)
        };
        match shape {
            Shape::Capsule(capsule) => self
                .sim
                .space_mut(zone)
                .teleport_capsule(id, center, capsule),
            Shape::Box => self.sim.space_mut(zone).teleport_body(id, aabb),
        }
    }

    /// Advance every zone by `dt_ns`, then rebuild its grid.
    pub fn tick(&mut self, dt_ns: u64) -> WorldStats {
        // Platforms move first: a rider has to be carried before the solver
        // integrates it, or every lift starts with the body one delta inside the
        // floor and the step spends itself depenetrating.
        let support_before = self.advance_platforms(dt_ns);
        // The edits made since the previous tick become this tick's record, the
        // same one-tick shape contacts use: a tick that saw no edits reports none.
        self.static_sweeps = std::mem::take(&mut self.pending_sweeps);
        let solver = self.sim.step(dt_ns);
        let mut current: Vec<Contact> = self.sim.contacts().copied().collect();
        if self.sim.contacts_enabled() {
            current.sort_by(pair_cmp);
            self.contact_events = diff_contacts(&self.prev_contacts, &current);
            self.prev_contacts = current.clone();
        } else {
            self.prev_contacts.clear();
            self.contact_events.clear();
        }
        self.contacts = current;
        self.ticks += 1;
        let mut rebuilds = 0u64;
        let mut bodies = 0u64;
        for zone in &mut self.zones {
            let Some(space) = self.sim.space(zone.id) else {
                continue;
            };
            for body in &mut zone.bodies {
                let Some(mover) = space.mover(body.id) else {
                    continue;
                };
                body.prev_center_mm = body.center_mm;
                body.center_mm = mover.body().center();
                body.velocity_mm_s = mover.velocity();
                body.stuck_ticks = mover.blocked_ticks();
                bodies += 1;
            }
            zone.grid.clear();
            for body in &zone.bodies {
                zone.grid.insert(body.aabb());
            }
            rebuilds += 1;
        }
        self.grid_rebuilds += rebuilds;
        self.apply_static_contacts();
        self.apply_sphere_contacts();
        self.rebuild_support(support_before, dt_ns > 0);
        self.integrate_spins(dt_ns);
        self.observe_triggers();
        let stats = WorldStats {
            ticks: self.ticks,
            bodies,
            grid_rebuilds: rebuilds,
            solver,
        };
        self.last_stats = Some(stats);
        stats
    }

    /// Component-wise velocity addition without wrapping on extreme inputs.
    fn add_velocity(a: [i64; 3], b: [i64; 3]) -> [i64; 3] {
        [
            a[0].saturating_add(b[0]),
            a[1].saturating_add(b[1]),
            a[2].saturating_add(b[2]),
        ]
    }

    /// Whether a body is standing on a platform's top surface.
    ///
    /// A box platform uses its rectangular top: a box rides when its envelope
    /// overlaps the footprint, and a capsule rides when its bottom point — the
    /// centre in x/z — is over that footprint. A capsule platform's top is a
    /// spherical cap, not the envelope's flat top: at horizontal distance `d`
    /// from its axis the surface is `centre_y + half_height + sqrt(r² - d²)`.
    /// A box rider touches the highest point under its footprint; a capsule
    /// rider touches the platform's top sphere with its own bottom sphere. A
    /// box rider's centre must stay over the disc so it cannot overhang; a
    /// capsule rider's centre may sit outside the disc because its bottom sphere
    /// still reaches the cap.
    fn rides_platform(body: &Body, platform: &StaticBox) -> bool {
        let top = platform.aabb();
        let aabb = body.aabb();
        match platform.shape() {
            Shape::Box => {
                let vertical = (aabb.min[1] - top.max[1]).abs() <= RIDE_SKIN_MM;
                if !vertical {
                    return false;
                }
                match body.shape {
                    Shape::Box => {
                        aabb.max[0] > top.min[0]
                            && aabb.min[0] < top.max[0]
                            && aabb.max[2] > top.min[2]
                            && aabb.min[2] < top.max[2]
                    }
                    Shape::Capsule(_) => {
                        body.center_mm[0] >= top.min[0]
                            && body.center_mm[0] <= top.max[0]
                            && body.center_mm[2] >= top.min[2]
                            && body.center_mm[2] <= top.max[2]
                    }
                }
            }
            Shape::Capsule(capsule) => {
                let center = top.center();
                let dx = body.center_mm[0] as i128 - center[0] as i128;
                let dz = body.center_mm[2] as i128 - center[2] as i128;
                let radius = capsule.radius_mm as i128;
                let distance_sq = dx * dx + dz * dz;
                // A box may overhang, so its centre must stay over the disc. A
                // capsule's bottom sphere can touch the cap from outside the
                // disc; its reach is the two radii together.
                let limit = match body.shape {
                    Shape::Box => radius,
                    Shape::Capsule(body_capsule) => radius + body_capsule.radius_mm as i128,
                };
                if distance_sq > limit * limit {
                    return false;
                }
                let surface_y = match body.shape {
                    Shape::Box => {
                        // The cap is highest where it is closest to the axis;
                        // a flat box bottom rests on that highest point.
                        let nearest_x = center[0].clamp(aabb.min[0], aabb.max[0]) as i128;
                        let nearest_z = center[2].clamp(aabb.min[2], aabb.max[2]) as i128;
                        let ndx = nearest_x - center[0] as i128;
                        let ndz = nearest_z - center[2] as i128;
                        let nearest_sq = ndx * ndx + ndz * ndz;
                        center[1] as i128
                            + capsule.half_height_mm as i128
                            + (radius * radius - nearest_sq).max(0).isqrt()
                    }
                    Shape::Capsule(body_capsule) => {
                        let body_radius = body_capsule.radius_mm as i128;
                        let reach = radius + body_radius;
                        let separation_sq = reach * reach - distance_sq;
                        center[1] as i128
                            + capsule.half_height_mm as i128
                            + separation_sq.max(0).isqrt()
                            - body_radius
                    }
                };
                (aabb.min[1] as i128 - surface_y).abs() <= RIDE_SKIN_MM as i128
            }
        }
    }

    /// The platform velocity a rider can inherit at its contact.
    ///
    /// A box platform's top is flat, so the whole velocity is tangent after
    /// `friction_permille` scales it. A capsule platform's cap is curved: the
    /// horizontal part of the platform velocity is projected onto the contact
    /// tangent plane. The vertical part still lifts the rider because the carry
    /// is positional. The projection can give the recorded velocity a vertical
    /// component; that is the down-slope exit from the cap. A sphere's spin is
    /// separate: [`World::rolling_spin`] turns this tangent velocity into an
    /// angular velocity, while a box or segmented capsule never rotates.
    fn support_velocity(
        body: &Body,
        platform: &StaticBody,
        velocity: [i64; 3],
        friction_permille: u16,
    ) -> [i64; 3] {
        let friction = friction_permille.min(1_000) as i128;
        let hx = velocity[0] as i128 * friction / 1_000;
        let hz = velocity[2] as i128 * friction / 1_000;
        let Shape::Capsule(capsule) = platform.shape() else {
            return [hx as i64, velocity[1], hz as i64];
        };
        if hx == 0 && hz == 0 {
            return [0, velocity[1], 0];
        }
        let top = platform.aabb();
        let center = top.center();
        let radius = capsule.radius_mm as i128;
        if radius <= 0 {
            return velocity;
        }
        let (nx, ny, nz) = match body.shape {
            Shape::Capsule(body_capsule) => {
                let bottom_y = body.center_mm[1] as i128 - body_capsule.half_height_mm as i128;
                (
                    body.center_mm[0] as i128 - center[0] as i128,
                    bottom_y - (center[1] as i128 + capsule.half_height_mm as i128),
                    body.center_mm[2] as i128 - center[2] as i128,
                )
            }
            Shape::Box => {
                let aabb = body.aabb();
                let nearest_x = center[0].clamp(aabb.min[0], aabb.max[0]) as i128;
                let nearest_z = center[2].clamp(aabb.min[2], aabb.max[2]) as i128;
                let ndx = nearest_x - center[0] as i128;
                let ndz = nearest_z - center[2] as i128;
                let cap = (radius * radius - ndx * ndx - ndz * ndz).max(0).isqrt();
                (ndx, cap, ndz)
            }
        };
        let norm_sq = nx * nx + ny * ny + nz * nz;
        if norm_sq == 0 {
            return velocity;
        }
        let dot = hx * nx + hz * nz;
        [
            (hx - dot * nx / norm_sq) as i64,
            (velocity[1] as i128 - dot * ny / norm_sq) as i64,
            (hz - dot * nz / norm_sq) as i64,
        ]
    }

    /// Unit contact normal, in millionths, pointing from the platform surface
    /// to the body centre. A box platform's top is flat; a capsule platform's
    /// top is the sphere at `centre_y + half_height + radius`.
    fn contact_normal_millionths(body: &Body, platform: &StaticBody) -> Option<[i128; 3]> {
        const SCALE: i128 = 1_000_000;
        match platform.shape() {
            Shape::Box => Some([0, SCALE, 0]),
            Shape::Capsule(capsule) => {
                let top = platform.aabb();
                let center = top.center();
                let top_y = center[1] as i128 + capsule.half_height_mm as i128;
                let normal = [
                    body.center_mm[0] as i128 - center[0] as i128,
                    body.center_mm[1] as i128 - top_y,
                    body.center_mm[2] as i128 - center[2] as i128,
                ];
                let norm_sq = normal.iter().map(|value| value * value).sum::<i128>();
                if norm_sq == 0 {
                    return None;
                }
                let norm = norm_sq.isqrt();
                if norm == 0 {
                    return None;
                }
                Some([
                    normal[0] * SCALE / norm,
                    normal[1] * SCALE / norm,
                    normal[2] * SCALE / norm,
                ])
            }
        }
    }

    /// The M1.123 contact impulse for a sphere on a platform.
    ///
    /// This is a tangential impulse at the contact point, not a positional
    /// carry. `support_velocity` is the platform surface velocity, already
    /// scaled by `friction_permille`. The sphere's contact velocity is
    /// `v + ω × r` with `r = -R n`; the tangential part of its difference from
    /// the platform is reduced by `grip_permille`.
    ///
    /// For a sphere, `I = 2/5 m R²`, so the effective tangential mass is
    /// `2m/7`: the impulse needed to cancel the slip is `-(2m/7) v_slip`. The
    /// same impulse is applied to both linear and angular velocity, which is
    /// what lets an existing spin push the sphere and a moving platform spin
    /// it up. It is one impulse per tick, not a Coulomb normal-force solve:
    /// the world has no gravity or normal impulse. A grip of 0 is not passed
    /// here; it keeps the M1.122 kinematic carry.
    fn rolling_grip_impulse(
        body: &Body,
        platform: &StaticBody,
        support_velocity: [i64; 3],
        grip_permille: u16,
    ) -> Option<([i64; 3], [i64; 3])> {
        let normal = Self::contact_normal_millionths(body, platform)?;
        Self::tangent_contact_impulse(body, normal, support_velocity, grip_permille)
    }

    /// Apply a tangential contact impulse to a sphere.
    ///
    /// `normal` is a unit vector scaled by 1e6, pointing from the surface into
    /// the sphere. `surface_velocity` is the velocity of the other surface at
    /// the contact. For a static support it is zero; a platform passes its
    /// friction-scaled support velocity. The same `J` updates linear and angular
    /// velocity, so a rolling sphere can push itself and a moving surface can
    /// spin it up. One impulse per tick, not a Coulomb normal-force solve.
    fn tangent_contact_impulse(
        body: &Body,
        normal: [i128; 3],
        surface_velocity: [i64; 3],
        grip_permille: u16,
    ) -> Option<([i64; 3], [i64; 3])> {
        const SCALE: i128 = 1_000_000;
        let radius = body.sphere_radius_mm()?;
        let mass = body.mass as i128;
        if radius <= 0 || mass <= 0 {
            return None;
        }
        let r = [
            -radius as i128 * normal[0] / SCALE,
            -radius as i128 * normal[1] / SCALE,
            -radius as i128 * normal[2] / SCALE,
        ];
        let omega = body.angular_velocity_mrad_s.map(|value| value as i128);
        let velocity = body.velocity_mm_s.map(|value| value as i128);
        let contact = [
            velocity[0] + (omega[1] * r[2] - omega[2] * r[1]) / 1_000,
            velocity[1] + (omega[2] * r[0] - omega[0] * r[2]) / 1_000,
            velocity[2] + (omega[0] * r[1] - omega[1] * r[0]) / 1_000,
        ];
        let relative = [
            contact[0] - surface_velocity[0] as i128,
            contact[1] - surface_velocity[1] as i128,
            contact[2] - surface_velocity[2] as i128,
        ];
        let dot =
            (relative[0] * normal[0] + relative[1] * normal[1] + relative[2] * normal[2]) / SCALE;
        let tangent = [
            relative[0] - normal[0] * dot / SCALE,
            relative[1] - normal[1] * dot / SCALE,
            relative[2] - normal[2] * dot / SCALE,
        ];
        let grip = grip_permille.min(1_000) as i128;
        // J = -v_t * 2m/7 * grip/1000.
        let impulse = [
            -tangent[0] * 2 * mass * grip / (7 * 1_000),
            -tangent[1] * 2 * mass * grip / (7 * 1_000),
            -tangent[2] * 2 * mass * grip / (7 * 1_000),
        ];
        let next_velocity = [
            (velocity[0] + impulse[0] / mass) as i64,
            (velocity[1] + impulse[1] / mass) as i64,
            (velocity[2] + impulse[2] / mass) as i64,
        ];
        let inertia = 2 * mass * radius as i128 * radius as i128 / 5;
        if inertia == 0 {
            return None;
        }
        let torque = [
            r[1] * impulse[2] - r[2] * impulse[1],
            r[2] * impulse[0] - r[0] * impulse[2],
            r[0] * impulse[1] - r[1] * impulse[0],
        ];
        let next_omega = [
            (omega[0] + torque[0] * 1_000 / inertia).clamp(
                -(MAX_BODY_SPIN_MRAD_S as i128),
                MAX_BODY_SPIN_MRAD_S as i128,
            ) as i64,
            (omega[1] + torque[1] * 1_000 / inertia).clamp(
                -(MAX_BODY_SPIN_MRAD_S as i128),
                MAX_BODY_SPIN_MRAD_S as i128,
            ) as i64,
            (omega[2] + torque[2] * 1_000 / inertia).clamp(
                -(MAX_BODY_SPIN_MRAD_S as i128),
                MAX_BODY_SPIN_MRAD_S as i128,
            ) as i64,
        ];
        Some((next_velocity, next_omega))
    }

    /// Unit normal from a static surface to a sphere, if it is within the
    /// contact skin. Any static face is valid now: floor tops, side walls and
    /// ceilings all use the same tangential impulse. A sphere whose centre is
    /// inside the static envelope returns `None`; the solver owns depenetration.
    fn static_contact_normal_millionths(
        body: &Body,
        wall: &StaticBody,
        skin_mm: i64,
        center: [i64; 3],
    ) -> Option<[i128; 3]> {
        const SCALE: i128 = 1_000_000;
        let radius = body.sphere_radius_mm()?;
        let (delta, limit) = match wall.shape() {
            Shape::Box => {
                let aabb = wall.aabb();
                let closest = [
                    center[0].clamp(aabb.min[0], aabb.max[0]),
                    center[1].clamp(aabb.min[1], aabb.max[1]),
                    center[2].clamp(aabb.min[2], aabb.max[2]),
                ];
                (
                    [
                        center[0] as i128 - closest[0] as i128,
                        center[1] as i128 - closest[1] as i128,
                        center[2] as i128 - closest[2] as i128,
                    ],
                    radius as i128 + skin_mm as i128,
                )
            }
            Shape::Capsule(capsule) => {
                let aabb = wall.aabb();
                let axis = aabb.center();
                let low = axis[1] as i128 - capsule.half_height_mm as i128;
                let high = axis[1] as i128 + capsule.half_height_mm as i128;
                let nearest_y = (center[1] as i128).clamp(low, high);
                (
                    [
                        center[0] as i128 - axis[0] as i128,
                        center[1] as i128 - nearest_y,
                        center[2] as i128 - axis[2] as i128,
                    ],
                    radius as i128 + capsule.radius_mm as i128 + skin_mm as i128,
                )
            }
        };
        let norm_sq = delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2];
        if norm_sq == 0 {
            return None;
        }
        let norm = norm_sq.isqrt();
        if norm > limit {
            return None;
        }
        Some([
            delta[0] * SCALE / norm,
            delta[1] * SCALE / norm,
            delta[2] * SCALE / norm,
        ])
    }

    /// Give every sphere touching a static surface the M1.123 tangential
    /// impulse. Static surfaces have zero velocity, so this turns sliding into
    /// rolling and lets an existing spin push the sphere.
    ///
    /// All static contacts are applied in static-table order, not only the
    /// upward one; a ball in a floor-wall corner therefore gets both tangential
    /// constraints in one Gauss-Seidel pass. Platforms are skipped: they have
    /// their own support path and must not receive the impulse twice. The query
    /// is expanded by [`RIDE_SKIN_MM`] because the solver leaves a small gap at
    /// rest.
    fn apply_static_contacts(&mut self) {
        let mut driven: Vec<(u64, u64, [i64; 3], [i64; 3])> = Vec::new();
        for zone in &self.zones {
            for body in &zone.bodies {
                if !body.is_sphere() || body.mass == 0 {
                    continue;
                }
                let radius = body.sphere_radius_mm().unwrap_or(0);
                if radius <= 0 {
                    continue;
                }
                // Use the pre-solver centre: the sphere may have rolled a long
                // way off a curved cap during this tick, but the contact that
                // applied the impulse is the one at the start of the step.
                let center = body.prev_center_mm;
                let skin = RIDE_SKIN_MM;
                let query = Aabb::new(
                    [
                        center[0] - radius - skin,
                        center[1] - radius - skin,
                        center[2] - radius - skin,
                    ],
                    [
                        center[0] + radius + skin,
                        center[1] + radius + skin,
                        center[2] + radius + skin,
                    ],
                );
                let mut local = *body;
                for index in zone.static_grid.query(query) {
                    let Some(wall) = zone.statics.get(index as usize) else {
                        continue;
                    };
                    if self.platforms.contains_key(&wall.id())
                        || !wall.interacts_with(body.layer, body.mask)
                    {
                        continue;
                    }
                    let Some(normal) =
                        Self::static_contact_normal_millionths(&local, wall, skin, center)
                    else {
                        continue;
                    };
                    let grip = self
                        .static_rolling_grips
                        .get(&wall.id())
                        .copied()
                        .unwrap_or(DEFAULT_STATIC_ROLLING_GRIP_PERMILLE);
                    if grip == 0 {
                        continue;
                    }
                    if let Some((velocity, omega)) =
                        Self::tangent_contact_impulse(&local, normal, [0; 3], grip)
                    {
                        local.velocity_mm_s = velocity;
                        local.angular_velocity_mrad_s = omega;
                    }
                }
                if local.velocity_mm_s != body.velocity_mm_s
                    || local.angular_velocity_mrad_s != body.angular_velocity_mrad_s
                {
                    driven.push((
                        zone.id,
                        body.id,
                        local.velocity_mm_s,
                        local.angular_velocity_mrad_s,
                    ));
                }
            }
        }
        for (zone, id, velocity, omega) in driven {
            self.sim.space_mut(zone).set_velocity(id, velocity);
            if let Some(zone_ref) = self.zones.iter_mut().find(|zone_ref| zone_ref.id == zone) {
                if let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) {
                    body.velocity_mm_s = velocity;
                    body.angular_velocity_mrad_s = omega;
                }
            }
        }
    }

    /// Tangential impulse between two spheres.
    ///
    /// `normal` points from `b` into `a`. The contact points are `-Ra n` on a
    /// and `+Rb n` on b; both linear and angular velocities change, with equal
    /// and opposite impulses. The effective tangential mass of two spheres is
    /// `2·ma·mb / (7·(ma+mb))`; `grip` is applied as a fraction of that. This is
    /// one ideal impulse per pair per tick, not a persistent Coulomb contact.
    fn sphere_pair_impulse(
        a: &Body,
        b: &Body,
        normal: [i128; 3],
        grip_permille: u16,
    ) -> Option<SpherePairImpulse> {
        const SCALE: i128 = 1_000_000;
        let radius_a = a.sphere_radius_mm()?;
        let radius_b = b.sphere_radius_mm()?;
        let mass_a = a.mass as i128;
        let mass_b = b.mass as i128;
        if radius_a <= 0 || radius_b <= 0 || mass_a <= 0 || mass_b <= 0 {
            return None;
        }
        let ra = [
            -radius_a as i128 * normal[0] / SCALE,
            -radius_a as i128 * normal[1] / SCALE,
            -radius_a as i128 * normal[2] / SCALE,
        ];
        let rb = [
            radius_b as i128 * normal[0] / SCALE,
            radius_b as i128 * normal[1] / SCALE,
            radius_b as i128 * normal[2] / SCALE,
        ];
        let omega_a = a.angular_velocity_mrad_s.map(|value| value as i128);
        let omega_b = b.angular_velocity_mrad_s.map(|value| value as i128);
        let velocity_a = a.velocity_mm_s.map(|value| value as i128);
        let velocity_b = b.velocity_mm_s.map(|value| value as i128);
        let contact_a = [
            velocity_a[0] + (omega_a[1] * ra[2] - omega_a[2] * ra[1]) / 1_000,
            velocity_a[1] + (omega_a[2] * ra[0] - omega_a[0] * ra[2]) / 1_000,
            velocity_a[2] + (omega_a[0] * ra[1] - omega_a[1] * ra[0]) / 1_000,
        ];
        let contact_b = [
            velocity_b[0] + (omega_b[1] * rb[2] - omega_b[2] * rb[1]) / 1_000,
            velocity_b[1] + (omega_b[2] * rb[0] - omega_b[0] * rb[2]) / 1_000,
            velocity_b[2] + (omega_b[0] * rb[1] - omega_b[1] * rb[0]) / 1_000,
        ];
        let relative = [
            contact_a[0] - contact_b[0],
            contact_a[1] - contact_b[1],
            contact_a[2] - contact_b[2],
        ];
        let dot =
            (relative[0] * normal[0] + relative[1] * normal[1] + relative[2] * normal[2]) / SCALE;
        let tangent = [
            relative[0] - normal[0] * dot / SCALE,
            relative[1] - normal[1] * dot / SCALE,
            relative[2] - normal[2] * dot / SCALE,
        ];
        let grip = grip_permille.min(1_000) as i128;
        // J = -v_t * 2·ma·mb/(7·(ma+mb)) * grip/1000.
        let denominator = 7 * (mass_a + mass_b) * 1_000;
        let impulse = [
            -tangent[0] * 2 * mass_a * mass_b * grip / denominator,
            -tangent[1] * 2 * mass_a * mass_b * grip / denominator,
            -tangent[2] * 2 * mass_a * mass_b * grip / denominator,
        ];
        let next_velocity_a = [
            (velocity_a[0] + impulse[0] / mass_a) as i64,
            (velocity_a[1] + impulse[1] / mass_a) as i64,
            (velocity_a[2] + impulse[2] / mass_a) as i64,
        ];
        let next_velocity_b = [
            (velocity_b[0] - impulse[0] / mass_b) as i64,
            (velocity_b[1] - impulse[1] / mass_b) as i64,
            (velocity_b[2] - impulse[2] / mass_b) as i64,
        ];
        let inertia_a = 2 * mass_a * radius_a as i128 * radius_a as i128 / 5;
        let inertia_b = 2 * mass_b * radius_b as i128 * radius_b as i128 / 5;
        if inertia_a == 0 || inertia_b == 0 {
            return None;
        }
        let torque_a = [
            ra[1] * impulse[2] - ra[2] * impulse[1],
            ra[2] * impulse[0] - ra[0] * impulse[2],
            ra[0] * impulse[1] - ra[1] * impulse[0],
        ];
        let torque_b = [
            rb[1] * -impulse[2] - rb[2] * -impulse[1],
            rb[2] * -impulse[0] - rb[0] * -impulse[2],
            rb[0] * -impulse[1] - rb[1] * -impulse[0],
        ];
        let clamp_spin = |value: i128| {
            value.clamp(
                -(MAX_BODY_SPIN_MRAD_S as i128),
                MAX_BODY_SPIN_MRAD_S as i128,
            ) as i64
        };
        Some((
            next_velocity_a,
            [
                clamp_spin(omega_a[0] + torque_a[0] * 1_000 / inertia_a),
                clamp_spin(omega_a[1] + torque_a[1] * 1_000 / inertia_a),
                clamp_spin(omega_a[2] + torque_a[2] * 1_000 / inertia_a),
            ],
            next_velocity_b,
            [
                clamp_spin(omega_b[0] + torque_b[0] * 1_000 / inertia_b),
                clamp_spin(omega_b[1] + torque_b[1] * 1_000 / inertia_b),
                clamp_spin(omega_b[2] + torque_b[2] * 1_000 / inertia_b),
            ],
        ))
    }

    /// Apply tangential friction between touching spheres.
    ///
    /// Pairs are visited once, in body-table order, and the first pair's impulse
    /// is visible to the next pair through the local body table. Only the
    /// tangent is touched; the normal response and depenetration stay in
    /// `trit-sim`. The body grid is the broad phase, expanded by [`RIDE_SKIN_MM`].
    fn apply_sphere_contacts(&mut self) {
        const SCALE: i128 = 1_000_000;
        let mut driven: Vec<(u64, u64, [i64; 3], [i64; 3])> = Vec::new();
        for zone in &self.zones {
            let mut local = zone.bodies.clone();
            // The live body grid was rebuilt after the solver, so it holds
            // end-of-step centres. A fast pair can be touching at the start and
            // far apart at the end; build a small start-of-step sphere grid for
            // the broad phase instead of querying the live one.
            let mut start_grid = Grid::new(zone.grid.cell_mm());
            let mut sphere_indices: Vec<usize> = Vec::new();
            for (index, body) in local.iter().enumerate() {
                if !body.is_sphere() || body.mass == 0 {
                    continue;
                }
                let radius = body.sphere_radius_mm().unwrap_or(0);
                if radius <= 0 {
                    continue;
                }
                start_grid.insert(Aabb::cube(body.prev_center_mm, radius + RIDE_SKIN_MM));
                sphere_indices.push(index);
            }
            for slot in 0..sphere_indices.len() {
                let i = sphere_indices[slot];
                let radius = local[i].sphere_radius_mm().unwrap_or(0);
                if radius <= 0 {
                    continue;
                }
                let query = Aabb::cube(local[i].prev_center_mm, radius + RIDE_SKIN_MM);
                for index in start_grid.query(query) {
                    let j = sphere_indices[index as usize];
                    if j <= i {
                        continue;
                    }
                    let other = local[j];
                    if !other.is_sphere() || other.mass == 0 {
                        continue;
                    }
                    if !interacts(local[i].layer, local[i].mask, other.layer, other.mask) {
                        continue;
                    }
                    let radius_a = local[i].sphere_radius_mm().unwrap_or(0);
                    let radius_b = other.sphere_radius_mm().unwrap_or(0);
                    if radius_a <= 0 || radius_b <= 0 {
                        continue;
                    }
                    // Contact geometry comes from the start of the step, as
                    // with static contacts: the solver may already have moved
                    // the pair apart by `velocity * dt`.
                    let delta = [
                        local[i].prev_center_mm[0] as i128 - other.prev_center_mm[0] as i128,
                        local[i].prev_center_mm[1] as i128 - other.prev_center_mm[1] as i128,
                        local[i].prev_center_mm[2] as i128 - other.prev_center_mm[2] as i128,
                    ];
                    let norm_sq = delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2];
                    if norm_sq == 0 {
                        continue;
                    }
                    let norm = norm_sq.isqrt();
                    if norm > radius_a as i128 + radius_b as i128 + RIDE_SKIN_MM as i128 {
                        continue;
                    }
                    let normal = [
                        delta[0] * SCALE / norm,
                        delta[1] * SCALE / norm,
                        delta[2] * SCALE / norm,
                    ];
                    if let Some((va, wa, vb, wb)) = Self::sphere_pair_impulse(
                        &local[i],
                        &other,
                        normal,
                        SPHERE_PAIR_GRIP_PERMILLE,
                    ) {
                        local[i].velocity_mm_s = va;
                        local[i].angular_velocity_mrad_s = wa;
                        local[j].velocity_mm_s = vb;
                        local[j].angular_velocity_mrad_s = wb;
                    }
                }
            }
            for (index, original) in zone.bodies.iter().enumerate() {
                let updated = &local[index];
                if updated.velocity_mm_s != original.velocity_mm_s
                    || updated.angular_velocity_mrad_s != original.angular_velocity_mrad_s
                {
                    driven.push((
                        zone.id,
                        original.id,
                        updated.velocity_mm_s,
                        updated.angular_velocity_mrad_s,
                    ));
                }
            }
        }
        for (zone, id, velocity, omega) in driven {
            self.sim.space_mut(zone).set_velocity(id, velocity);
            if let Some(zone_ref) = self.zones.iter_mut().find(|zone_ref| zone_ref.id == zone) {
                if let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) {
                    body.velocity_mm_s = velocity;
                    body.angular_velocity_mrad_s = omega;
                }
            }
        }
    }

    /// Move every platform by `velocity * dt` and carry its riders.
    ///
    /// Riders are found on the *old* shape: a body whose bottom sits on the top
    /// surface and whose centre is over the rideable footprint (a rectangle for
    /// a box platform, a spherical cap for a capsule platform). They move by the
    /// platform's delta, not by its velocity — the carry is positional, and the
    /// solver still integrates each body's own velocity on top. The sideways
    /// part of that delta is scaled by `friction_permille`; vertical motion is
    /// always carried. A body the platform sweeps through without standing on
    /// it is not carried; it becomes
    /// a [`StaticSweep`].
    ///
    /// A sphere with a positive effective `rolling_grip_permille` is the
    /// exception: its horizontal motion is an impulse at the contact, applied
    /// to both linear and angular velocity, not a velocity blend. The carry
    /// then only covers the residual `delta - v_new·dt`, so the platform still
    /// moves the sphere with it while the solver integrates the new velocity;
    /// a stationary platform applies the impulse but carries nothing, which is
    /// what lets a spinning ball start moving. The vertical delta is always
    /// carried, so lifts never become vertical velocity.
    ///
    /// Returns the support map as it was at the start of the tick. The map is
    /// fed to [`World::rebuild_support`] after the solver has run, which is the
    /// only place that can tell whether the carry actually kept the body on the
    /// platform.
    fn advance_platforms(&mut self, dt_ns: u64) -> HashMap<(u64, u64), [i64; 3]> {
        let mut riding_before = HashMap::new();
        for zone in &self.zones {
            for body in &zone.bodies {
                if body.support_velocity_mm_s != [0; 3] {
                    riding_before.insert((zone.id, body.id), body.support_velocity_mm_s);
                }
            }
        }
        if self.platforms.is_empty() || dt_ns == 0 {
            return riding_before;
        }
        let mut ids: Vec<u64> = self.platforms.keys().copied().collect();
        ids.sort_unstable();
        let mut sweeps = Vec::new();
        let mut moved: Vec<(u64, u64, Aabb)> = Vec::new();
        let mut carried: Vec<(u64, Vec<(u64, Aabb)>)> = Vec::new();
        let mut driven: Vec<(u64, u64, [i64; 3], [i64; 3])> = Vec::new();
        let mut prevs: Vec<(u64, Aabb)> = Vec::new();
        for id in ids {
            let Some(platform) = self.platforms.get(&id).copied() else {
                continue;
            };
            let delta = platform
                .velocity_mm_s
                .map(|v| (v as i128 * dt_ns as i128 / 1_000_000_000) as i64);
            let Some(zone_ref) = self.zones.iter_mut().find(|z| z.id == platform.zone) else {
                continue;
            };
            let Some(index) = zone_ref.statics.iter().position(|wall| wall.id() == id) else {
                continue;
            };
            let previous = zone_ref.statics[index];
            let old = previous.aabb();
            // Record the pair even when this tick's delta rounds to zero: the
            // platform stopped, so the view must stop between the same two
            // boxes, not replay last tick's motion.
            prevs.push((id, old));
            if delta == [0, 0, 0] && platform.rolling_grip_permille == 0 {
                continue;
            }
            let mut new = old;
            for axis in 0..3 {
                new.min[axis] += delta[axis];
                new.max[axis] += delta[axis];
            }
            let mut riders: Vec<(u64, Aabb)> = Vec::new();
            for body in &zone_ref.bodies {
                if !interacts(previous.layer(), previous.mask(), body.layer, body.mask) {
                    continue;
                }
                if Self::rides_platform(body, &previous) {
                    let support = Self::support_velocity(
                        body,
                        &previous,
                        platform.velocity_mm_s,
                        platform.friction_permille,
                    );
                    let grip = platform.rolling_grip_permille.min(1_000);
                    let impulse = if body.is_sphere() && grip > 0 && platform.friction_permille > 0
                    {
                        Self::rolling_grip_impulse(body, &previous, support, grip)
                    } else {
                        None
                    };
                    if let Some((velocity, omega)) = impulse {
                        // The impulse already carries the platform's tangent
                        // motion in both v and ω. Remove only the part the
                        // solver will integrate from the positional carry, so
                        // the platform does not move the sphere twice. A
                        // stationary platform has no carry: the impulse is
                        // free to start a spinning ball.
                        riding_before.insert((platform.zone, body.id), [0; 3]);
                        driven.push((platform.zone, body.id, velocity, omega));
                        let dt = dt_ns as i128;
                        let residual = |delta: i64, velocity: i64| -> i64 {
                            if delta == 0 {
                                0
                            } else {
                                (delta as i128 - velocity as i128 * dt / 1_000_000_000) as i64
                            }
                        };
                        let mut carried = body.aabb();
                        for (axis, value) in [
                            residual(delta[0], velocity[0]),
                            delta[1],
                            residual(delta[2], velocity[2]),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            carried.min[axis] += value;
                            carried.max[axis] += value;
                        }
                        riders.push((body.id, carried));
                        continue;
                    }
                    riding_before.insert((platform.zone, body.id), support);
                    let friction = platform.friction_permille.min(1_000) as i128;
                    let carried_delta = [
                        (delta[0] as i128 * friction / 1_000) as i64,
                        delta[1],
                        (delta[2] as i128 * friction / 1_000) as i64,
                    ];
                    let mut carried = body.aabb();
                    for axis in 0..3 {
                        carried.min[axis] += carried_delta[axis];
                        carried.max[axis] += carried_delta[axis];
                    }
                    riders.push((body.id, carried));
                }
            }
            let rider_ids: Vec<u64> = riders.iter().map(|(id, _)| *id).collect();
            let next = previous.moved_to(new.center());
            let new = next.aabb();
            zone_ref.statics[index] = next;
            rebuild_static_grid(zone_ref);
            collect_sweeps(
                SweepEdit {
                    zone: platform.zone,
                    geometry: id,
                    old,
                    new,
                    shape: previous.shape(),
                    layer: previous.layer(),
                    mask: previous.mask(),
                },
                &zone_ref.bodies,
                &rider_ids,
                &mut sweeps,
            );
            carried.push((platform.zone, riders));
            moved.push((platform.zone, id, new));
        }
        for (id, old) in prevs {
            self.static_prev.insert(id, old);
        }
        for (zone, id, aabb) in moved {
            self.sim.space_mut(zone).set_static_aabb(id, aabb);
        }
        // Positions live in the solver; the world's own copies catch up at the
        // end of `tick`. Moving them here as well would make the solver overwrite
        // the carry in the same tick.
        for (zone, riders) in carried {
            let space = self.sim.space_mut(zone);
            for (id, aabb) in riders {
                space.place_body(id, aabb);
            }
        }
        // A gripped sphere's horizontal motion and spin are integrated by the
        // solver / orientation step from this impulse; a non-gripped rider
        // keeps its old velocity.
        for (zone, id, velocity, omega) in driven {
            self.sim.space_mut(zone).set_velocity(id, velocity);
            if let Some(zone_ref) = self.zones.iter_mut().find(|zone_ref| zone_ref.id == zone) {
                if let Some(body) = zone_ref.bodies.iter_mut().find(|body| body.id == id) {
                    body.velocity_mm_s = velocity;
                    body.angular_velocity_mrad_s = omega;
                }
            }
        }
        self.pending_sweeps.extend(sweeps);
        riding_before
    }

    /// Recompute which bodies a platform is actually supporting after a tick.
    ///
    /// `before` is the support map captured before the carry. A body that was
    /// supported then but is not supported now has just left (jumped, stepped
    /// off, was stopped by a wall, or lost its platform); its last support
    /// velocity is added to its own velocity exactly once. A body that is still
    /// supported keeps its own solver velocity and only records the platform
    /// velocity, so the next carry cannot double-apply it. `inherit` is false
    /// for a zero-dt tick, which must not invent momentum.
    /// Kinematic rolling spin for a supported sphere.
    ///
    /// The effective centre velocity is the body's own velocity plus the
    /// residual platform tangent velocity recorded by
    /// [`Self::support_velocity`]. For a gripped sphere that residual is zero:
    /// the platform motion is already in the body's velocity. For a sphere of
    /// radius `R` on a surface with unit normal `n`, rolling without slipping
    /// gives `ω = (n × v_t) / R`; this is the same expression in milliradians
    /// per second. It stays a visual/kinematic rule for the no-grip path:
    /// M1.123's contact impulse changes both velocity and spin, and a gripped
    /// sphere does not call this function. A non-sphere returns zero because
    /// its collider is not rotationally symmetric.
    fn rolling_spin(body: &Body, platform: &StaticBody, support_velocity: [i64; 3]) -> [i64; 3] {
        let Some(radius) = body.sphere_radius_mm() else {
            return [0; 3];
        };
        let normal: [i128; 3] = match platform.shape() {
            Shape::Box => [0, 1, 0],
            Shape::Capsule(capsule) => {
                let top = platform.aabb();
                let center = top.center();
                let top_y = center[1] as i128 + capsule.half_height_mm as i128;
                [
                    body.center_mm[0] as i128 - center[0] as i128,
                    body.center_mm[1] as i128 - top_y,
                    body.center_mm[2] as i128 - center[2] as i128,
                ]
            }
        };
        let norm_sq = normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2];
        if norm_sq == 0 || radius <= 0 {
            return [0; 3];
        }
        let velocity = Self::add_velocity(body.velocity_mm_s, support_velocity);
        let vx = velocity[0] as i128;
        let vy = velocity[1] as i128;
        let vz = velocity[2] as i128;
        let dot = vx * normal[0] + vy * normal[1] + vz * normal[2];
        let tx = vx - dot * normal[0] / norm_sq;
        let ty = vy - dot * normal[1] / norm_sq;
        let tz = vz - dot * normal[2] / norm_sq;
        let cross = [
            normal[1] * tz - normal[2] * ty,
            normal[2] * tx - normal[0] * tz,
            normal[0] * ty - normal[1] * tx,
        ];
        let denominator = radius as i128 * norm_sq.isqrt();
        if denominator == 0 {
            return [0; 3];
        }
        cross.map(|value| {
            (value * 1_000 / denominator).clamp(
                -(MAX_BODY_SPIN_MRAD_S as i128),
                MAX_BODY_SPIN_MRAD_S as i128,
            ) as i64
        })
    }

    fn rebuild_support(&mut self, before: HashMap<(u64, u64), [i64; 3]>, inherit: bool) {
        let mut after = HashMap::new();
        let mut rolling = HashMap::new();
        let mut ids: Vec<u64> = self.platforms.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let Some(platform) = self.platforms.get(&id).copied() else {
                continue;
            };
            let Some(zone_ref) = self.zones.iter().find(|zone| zone.id == platform.zone) else {
                continue;
            };
            let Some(wall) = zone_ref.statics.iter().find(|wall| wall.id() == id) else {
                continue;
            };
            for body in &zone_ref.bodies {
                if !interacts(wall.layer(), wall.mask(), body.layer, body.mask) {
                    continue;
                }
                if Self::rides_platform(body, wall) {
                    let support = Self::support_velocity(
                        body,
                        wall,
                        platform.velocity_mm_s,
                        platform.friction_permille,
                    );
                    let grip = platform.rolling_grip_permille.min(1_000);
                    if body.is_sphere() && grip > 0 && platform.friction_permille > 0 {
                        // The contact impulse already changed both velocity and
                        // spin; a second kinematic spin here would overwrite it.
                        after.insert((platform.zone, body.id), [0; 3]);
                    } else {
                        after.insert((platform.zone, body.id), support);
                        if body.is_sphere() {
                            rolling.insert(
                                (platform.zone, body.id),
                                Self::rolling_spin(body, wall, support),
                            );
                        }
                    }
                }
            }
        }

        let mut inherited = Vec::new();
        for zone in &mut self.zones {
            for body in &mut zone.bodies {
                let key = (zone.id, body.id);
                let was = before.get(&key).copied().unwrap_or([0; 3]);
                let now = after.get(&key).copied().unwrap_or([0; 3]);
                body.support_velocity_mm_s = now;
                if let Some(spin) = rolling.get(&key) {
                    body.angular_velocity_mrad_s = *spin;
                }
                if inherit && was != [0; 3] && !after.contains_key(&key) {
                    body.velocity_mm_s = Self::add_velocity(body.velocity_mm_s, was);
                    inherited.push((zone.id, body.id, body.velocity_mm_s));
                }
            }
        }
        for (zone, body, velocity) in inherited {
            self.sim.space_mut(zone).set_velocity(body, velocity);
        }
    }

    /// Advance every sphere's orientation by its spin and remember the previous
    /// sample for view interpolation.
    ///
    /// Non-spheres are pinned to identity here, not just at spawn: their
    /// collider has no orientation, so a stray scene value cannot leak into a
    /// rendered box or capsule that the solver does not match.
    fn integrate_spins(&mut self, dt_ns: u64) {
        for zone in &mut self.zones {
            for body in &mut zone.bodies {
                body.prev_orientation_q30 = body.orientation_q30;
                if body.is_sphere() {
                    body.orientation_q30 = integrate_orientation(
                        body.orientation_q30,
                        body.angular_velocity_mrad_s,
                        dt_ns,
                    );
                } else {
                    body.orientation_q30 = IDENTITY_ORIENTATION_Q30;
                    body.angular_velocity_mrad_s = [0; 3];
                }
            }
        }
    }

    /// Diff every trigger against the tick that just ran.
    ///
    /// Broad phase is the zone's body grid (rebuilt above), so a trigger costs
    /// the nearby bodies, not the whole zone. The result is deterministic:
    /// triggers in creation order, exits before enters, body ids sorted.
    fn observe_triggers(&mut self) {
        let Self {
            zones,
            triggers,
            trigger_inside,
            trigger_events,
            ..
        } = self;
        trigger_events.clear();
        for trigger in triggers.iter() {
            let Some(zone) = zones.iter().find(|zone| zone.id == trigger.zone) else {
                continue;
            };
            let mut now: Vec<u64> = zone
                .grid
                .query(trigger.aabb)
                .into_iter()
                .filter_map(|index| zone.bodies.get(index as usize))
                .filter(|body| body.aabb().overlaps(&trigger.aabb))
                .map(|body| body.id)
                .collect();
            now.sort_unstable();
            now.dedup();
            let Some(was) = trigger_inside.get_mut(&trigger.id) else {
                continue;
            };
            for body in was.iter().copied() {
                if now.binary_search(&body).is_err() {
                    trigger_events.push(TriggerEvent {
                        trigger: trigger.id,
                        body,
                        phase: TriggerPhase::Exit,
                    });
                }
            }
            for body in now.iter().copied() {
                if was.binary_search(&body).is_err() {
                    trigger_events.push(TriggerEvent {
                        trigger: trigger.id,
                        body,
                        phase: TriggerPhase::Enter,
                    });
                }
            }
            *was = now;
        }
    }
}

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
    worlds: Vec<World>,
    ticks: u64,
    last: Option<SetStats>,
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
    /// Zone grids rebuilt by this tick.
    pub grid_rebuilds: u64,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn box_at(center: [i64; 3], half: i64) -> Aabb {
        Aabb::new(
            [center[0] - half, center[1] - half, center[2] - half],
            [center[0] + half, center[1] + half, center[2] + half],
        )
    }

    #[test]
    fn a_body_moves_and_the_grid_follows_it() {
        let mut world = World::new(2_000);
        let id = world.spawn(1, box_at([0, 0, 0], 250), [1_000, 0, 0], 1);

        let stats = world.tick(100_000_000);
        assert_eq!(stats.bodies, 1);
        assert_eq!(stats.grid_rebuilds, 1);
        let body = world.zone(1).unwrap().body(id).expect("body");
        assert_eq!(body.center_mm[0], 100, "1 m/s for 100 ms");
        assert_eq!(body.prev_center_mm[0], 0);

        let hits = world.zone(1).unwrap().grid().query(box_at([100, 0, 0], 10));
        assert_eq!(hits.len(), 1, "grid was rebuilt at the new position");
        assert_eq!(world.grid_rebuilds(), 1);
    }

    #[test]
    fn zones_do_not_collide_with_each_other() {
        let mut world = World::new(500);
        let mut ids = Vec::new();
        for zone in 0..2u64 {
            ids.push(world.spawn(zone, box_at([0, 0, 0], 250), [1_000, 0, 0], 1));
        }
        let stats = world.tick(100_000_000);
        assert_eq!(stats.bodies, 2);
        assert_eq!(stats.solver.spaces, 2);
        for (zone, id) in ids.iter().enumerate() {
            let body = world.zone(zone as u64).unwrap().body(*id).unwrap();
            assert_eq!(body.center_mm[0], 100, "zone {zone} moved on its own");
        }
    }

    #[test]
    fn a_wall_stops_a_body_and_the_solver_reports_it() {
        let mut world = World::new(500);
        world.add_static(7, box_at([900, 0, 0], 100)); // inner face at x = 800
        let id = world.spawn(7, box_at([0, 0, 0], 100), [1_000, 0, 0], 1);
        let mut blocked = 0;
        // 1 m/s with integer millimetres per step: give it plenty of steps.
        for _ in 0..200 {
            blocked += world.tick(16_666_666).solver.blocked;
        }
        let body = world.zone(7).unwrap().body(id).unwrap();
        // The solver keeps SKIN_MM of clearance, so "touching" is 680, not 700.
        assert_eq!(body.center_mm[0], 700 - trit_sim::SKIN_MM);
        assert!(blocked >= 1, "the solver counted the blocked steps");
    }

    #[test]
    fn despawning_removes_it_from_the_solver_too() {
        let mut world = World::new(500);
        let id = world.spawn(1, box_at([0, 0, 0], 100), [0, 0, 0], 1);
        assert!(world.despawn(1, id));
        assert_eq!(world.body_count(), 0);
        assert!(world.sim().space(1).unwrap().mover(id).is_none());
        assert!(!world.despawn(1, id));
    }

    #[test]
    fn setting_a_velocity_shows_up_next_tick() {
        let mut world = World::new(500);
        let id = world.spawn(3, box_at([0, 0, 0], 100), [0, 0, 0], 1);
        assert!(world.set_velocity(3, id, [0, 0, 2_000]));
        world.tick(50_000_000);
        let body = world.zone(3).unwrap().body(id).unwrap();
        assert_eq!(body.center_mm[2], 100, "2 m/s for 50 ms");
    }

    #[test]
    fn an_impulse_changes_the_velocity_the_world_reports() {
        // Two equal bodies, one moving: after the contact both should be moving,
        // and the copy in `Body` must follow the solver, not the spawn value.
        let mut world = World::new(500);
        world.spawn(1, box_at([0, 0, 0], 100), [1_000, 0, 0], 1);
        world.spawn(1, box_at([300, 0, 0], 100), [0, 0, 0], 1);
        for _ in 0..10 {
            world.tick(16_666_666);
        }
        let second = world.zone(1).unwrap().body(2).unwrap();
        assert!(
            second.center_mm[0] > 300,
            "pushed to {}",
            second.center_mm[0]
        );
        assert!(second.velocity_mm_s[0] > 0, "and kept the momentum");
    }
}
