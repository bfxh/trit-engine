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
mod world_bodies;
mod world_platforms;
mod world_queries;
mod world_solver;
mod world_statics;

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
