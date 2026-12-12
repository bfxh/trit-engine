//! **L3 · inspection** — looks at positions after the fact and reports what is wrong. Reads the world; never moves it.
//!
//! Scene health checks: what a game must notice before the player does.
//!
//! A frame that renders is not the same as a frame that is correct. Cubes sink a
//! few centimetres into the ground after a bad spawn, two props end up in the same
//! place after a merge, a fast mover skips through a wall because nothing swept it,
//! the camera drops under its near plane and the world turns inside out. None of
//! that shows up in a hash, a frame time, or a pixel diff — they are all *valid*
//! frames of an *invalid* scene.
//!
//! So this crate looks at positions, not pixels. It answers questions with
//! millimetre integers, takes no dependencies, and is meant to be called in debug
//! builds on the instance list the frame was built from:
//!
//! ```text
//! let report = trit_check::check(&bodies, Some(&camera), &CheckConfig::default());
//! debug_assert!(report.is_clean(), "{}", report.summary());
//! ```
//!
//! Checks, and why each one exists:
//!
//! - **interpenetration** — two bodies share volume. Boxes use the cube overlap;
//!   capsules use the distance from the vertical segment, so an envelope overlap
//!   at a rounded corner is not a finding. Visually the worst of the set:
//!   z-fighting where they meet, and one of them is inside geometry the player
//!   cannot see, which usually means the spawn or the merge is wrong.
//! - **static-overlap** — a body shares volume with level geometry instead of
//!   another body. Separate kind because the answer is different: the wall will
//!   not move, so a body found inside it is either a spawn point nobody checked or
//!   a level that loaded around a player. This is the "穿模" a checker that only
//!   knows bodies cannot see at all — the scene looks empty next to the wall.
//! - **static-pass-through** — the body ended the tick on the far side of a wall
//!   with no overlap at either end. Same idea as `pass-through`, against geometry.
//! - **sunk** — the box bottom is under the ground plane. Cheapest possible
//!   regression: it survives every replay and every hash, and it is invisible until
//!   someone walks to that corner.
//! - **floating** — bottom well above the ground with no support concept here, so
//!   it is `Info`, not `Error`: plenty of legitimate things float, and the engine
//!   has no idea which.
//! - **tunneling** — one tick moved the body further than its own width, so an
//!   unswept move can pass through a wall between two samples. Nothing in this
//!   engine sweeps yet, which is exactly why the check reports it.
//! - **teleport** — a bigger jump than any gameplay should produce (bad frame id
//!   arithmetic, a reset that did not reset, a lerp fed a stale position).
//! - **camera clearance** — the eye is closer to the ground than the near plane
//!   allows. The rasterizer will happily draw a world that looks like it flipped.
//!
//! What is deliberately *not* here: NaN checks. Positions are integer millimetres
//! (`i64`), so a non-finite value cannot be represented in this engine — that class
//! of bug is ruled out by the type, not by a check. Rotation is also out of scope:
//! boxes are treated as axis-aligned and symmetric (`half_mm` on all three axes),
//! matching what the reference rasterizer draws. Capsules are vertical only, the
//! same contract as the solver. A rotated mesh needs OBB/SAT and belongs with the
//! asset that knows its orientation.
//!
//! Cost is O(n²) over bodies inside one reference space, with an early out on the
//! x axis. At the scene sizes this engine builds (tens of instances) it is a few
//! microseconds per frame; a real engine with thousands of props needs a broad
//! phase (grid, BVH) before this becomes usable, and §5.28 records the measured
//! numbers so that claim is not just a guess.

use std::fmt;

use trit_spatial::{sweep_toi, Aabb, Capsule, Grid, Shape};
use trit_world::interacts;

mod inspector;
mod owned;
mod scene;
pub use inspector::{FrameInspection, InspectionMode, Inspector};
pub use owned::{
    bodies_of, bounds_of, check_world, statics_of, Checker, Gate, GateVerdict, SceneGate,
    SceneSource, ZoneGate,
};
pub use scene::{Scene, World, WorldFinding, WorldKind, WorldReport};
/// Several worlds ticked as one game tick.
pub use trit_world::WorldSet;
/// The solver counters a zone's verdict was judged against.
pub use trit_world::ZoneSolve;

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
    fn max_abs(self) -> i64 {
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

    fn aabb_at(&self, center: Point) -> Aabb {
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
    fn bottom_mm(&self) -> i64 {
        self.aabb().min[1]
    }

    /// The widest half extent, for the broad-phase cell size.
    fn widest_half_mm(&self) -> i64 {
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
    fn tunneling_half_mm(&self) -> i64 {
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

    fn slot(self) -> usize {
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

/// How bad a finding is. `Error` is "this scene is wrong", `Warning` is "this
/// scene will be wrong under the next tick", `Info` is "someone should look".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Worth knowing, may be intentional.
    Info,
    /// Not wrong yet, but a defect waiting for one more tick.
    Warning,
    /// Wrong now.
    Error,
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        })
    }
}

/// One detected problem.
#[derive(Clone, Copy, Debug)]
pub struct Finding {
    /// What was detected.
    pub kind: Kind,
    /// How bad it is.
    pub severity: Severity,
    /// Body the finding is about (for `CameraLow`, the id is 0).
    pub id: u64,
    /// The other body, for pair findings.
    pub other: Option<u64>,
    /// How much: penetration depth, sink depth, distance moved, clearance
    /// shortfall — always a positive millimetre count.
    pub amount_mm: i64,
}

/// Thresholds. Defaults are millimetre values that mean something at human scale;
/// a game with 10 cm props should not reuse the 5 cm float threshold unchanged.
#[derive(Clone, Copy, Debug)]
pub struct CheckConfig {
    /// Ground plane height, millimetres (world up is +y).
    pub ground_mm: i64,
    /// Slack before a body counts as sunk.
    pub sunk_eps_mm: i64,
    /// How far above the ground a body may sit before it counts as floating.
    pub float_mm: i64,
    /// Overlap slack: touching faces are not interpenetration.
    pub overlap_eps_mm: i64,
    /// A tick may move a body up to this many of its own widths before it counts
    /// as tunneling (2 = two body widths per tick is the limit).
    pub tunnel_widths: i64,
    /// Anything moving further than this in one tick is a teleport, whatever its
    /// size.
    pub teleport_mm: i64,
    /// Minimum eye height above the ground: near plane plus a margin.
    pub min_eye_mm: i64,
    /// Above this many bodies the broad phase switches from all pairs to a
    /// uniform grid. Small scenes keep the simpler path on purpose.
    ///
    /// The default was 24 until M1.65; a measured sweep (§5.43) put the real
    /// crossover at ~700 bodies for a dense row, because building the grid costs
    /// more than 20 us until then — 24 made a 131-body audit 13x slower than the
    /// double loop it was supposed to replace. Workload-dependent, so callers
    /// that know their shape may still override it.
    pub grid_min_bodies: usize,
    /// Consecutive ticks without progress before a body counts as stuck.
    ///
    /// 30 at 60 Hz is half a second: long enough that pressing into a wall for
    /// one jump does not trip it, short enough to see a real wedge.
    pub stuck_ticks: u32,
    /// Cap on retained findings; the counters still count everything.
    pub max_findings: usize,
}

impl Default for CheckConfig {
    fn default() -> Self {
        Self {
            ground_mm: 0,
            sunk_eps_mm: 5,
            float_mm: 50,
            overlap_eps_mm: 1,
            tunnel_widths: 2,
            teleport_mm: 5_000,
            min_eye_mm: 300,
            grid_min_bodies: 768,
            stuck_ticks: 30,
            max_findings: 64,
        }
    }
}

/// Findings for one frame, plus what was actually examined.
#[derive(Clone, Debug, Default)]
pub struct Report {
    bodies: u64,
    statics: u64,
    possible_pairs: u64,
    tested_pairs: u64,
    static_pairs: u64,
    cross_space_pairs: u64,
    suppressed: u64,
    findings: Vec<Finding>,
}

impl Report {
    /// Bodies examined.
    pub fn bodies(&self) -> u64 {
        self.bodies
    }

    /// Pieces of level geometry examined.
    pub fn statics(&self) -> u64 {
        self.statics
    }

    /// Pairs the scene has in total, `n * (n - 1) / 2` before any broad phase.
    pub fn possible_pairs(&self) -> u64 {
        self.possible_pairs
    }

    /// Pairs the broad phase actually handed to the narrow phase.
    pub fn tested_pairs(&self) -> u64 {
        self.tested_pairs
    }

    /// Body-versus-geometry tests performed, after the per-space filter.
    pub fn static_pairs(&self) -> u64 {
        self.static_pairs
    }

    /// Pairs skipped because the two bodies live in different spaces.
    ///
    /// Non-zero is not an error, but it means the number is a lower bound: the
    /// engine cannot compare a body in one frame with a body in another without a
    /// transform, and this crate does not own the frame graph.
    pub fn cross_space_pairs(&self) -> u64 {
        self.cross_space_pairs
    }

    /// Findings retained after the cap.
    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    /// Findings dropped by `max_findings`.
    pub fn suppressed(&self) -> u64 {
        self.suppressed
    }

    /// No `Error` or `Warning` finding. `Info` does not make a scene dirty.
    pub fn is_clean(&self) -> bool {
        !self
            .findings
            .iter()
            .any(|f| f.severity >= Severity::Warning)
    }

    /// How many retained findings of `kind`.
    pub fn count(&self, kind: Kind) -> usize {
        self.findings.iter().filter(|f| f.kind == kind).count()
    }

    /// Append a finding produced outside the narrow phase.
    ///
    /// Exists for the world bridge: a static sweep is recorded by the edit that
    /// made it — only the world still has the old box — and is folded in here so
    /// it lands in the same report, under the same cap, as everything else.
    pub fn record(&mut self, finding: Finding, config: &CheckConfig) {
        if self.findings.len() < config.max_findings {
            self.findings.push(finding);
        } else {
            self.suppressed += 1;
        }
    }

    /// One line, for assertions and logs.
    pub fn summary(&self) -> String {
        if self.findings.is_empty() {
            // Geometry only appears in the line when it was examined: a body-only
            // scene keeps the exact wording it had before M1.76, so existing
            // logs and assertions do not silently change meaning.
            let statics = if self.statics > 0 {
                format!(
                    ", {} statics, {} static pairs",
                    self.statics, self.static_pairs
                )
            } else {
                String::new()
            };
            return format!(
                "clean: {} bodies, {} pairs{}, {} cross-space pairs skipped",
                self.bodies, self.tested_pairs, statics, self.cross_space_pairs
            );
        }
        let mut parts = Vec::new();
        let mut kinds: Vec<Kind> = self.findings.iter().map(|f| f.kind).collect();
        kinds.sort_by_key(|k| k.slot());
        kinds.dedup();
        for kind in kinds {
            parts.push(format!("{} x{}", kind.name(), self.count(kind)));
        }
        let mut text = parts.join(", ");
        if self.suppressed > 0 {
            text.push_str(&format!(" (+{} suppressed)", self.suppressed));
        }
        text
    }
}

/// Accumulates findings across frames, so a 240-frame run reports one line instead
/// of 240.
#[derive(Clone, Debug, Default)]
pub struct Health {
    frames: u64,
    counts: [u64; 13],
    worst: [i64; 13],
    suppressed: u64,
    pairs: u64,
    static_pairs: u64,
    cross_space: u64,
}

impl Health {
    /// Fold one frame's report in.
    pub fn observe(&mut self, report: &Report) {
        self.frames += 1;
        self.pairs += report.tested_pairs();
        self.static_pairs += report.static_pairs();
        self.cross_space += report.cross_space_pairs();
        self.suppressed += report.suppressed();
        for finding in report.findings() {
            let slot = finding.kind.slot();
            self.counts[slot] += 1;
            self.worst[slot] = self.worst[slot].max(finding.amount_mm);
        }
    }

    /// Frames observed.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Total findings of `kind`.
    pub fn count(&self, kind: Kind) -> u64 {
        self.counts[kind.slot()]
    }

    /// Worst `amount_mm` seen for `kind`.
    pub fn worst(&self, kind: Kind) -> i64 {
        self.worst[kind.slot()]
    }

    /// Total overlap tests performed across all frames.
    pub fn pairs(&self) -> u64 {
        self.pairs
    }

    /// Total body-versus-geometry tests across all frames.
    pub fn static_pairs(&self) -> u64 {
        self.static_pairs
    }

    /// Pairs skipped across all frames.
    pub fn cross_space_pairs(&self) -> u64 {
        self.cross_space
    }

    /// No `Error`/`Warning` kind was ever seen.
    pub fn is_clean(&self) -> bool {
        Kind::ALL
            .iter()
            .all(|kind| kind.severity() == Severity::Info || self.count(*kind) == 0)
    }

    /// One line per offending kind, or "clean".
    pub fn summary(&self) -> String {
        if self.is_clean() {
            return format!(
                "clean over {} frames ({} pair tests, {} cross-space skipped)",
                self.frames, self.pairs, self.cross_space
            );
        }
        let mut parts = Vec::new();
        for kind in Kind::ALL {
            let count = self.count(kind);
            if count > 0 {
                parts.push(format!(
                    "{} x{} (worst {} mm)",
                    kind.name(),
                    count,
                    self.worst(kind)
                ));
            }
        }
        parts.join(", ")
    }
}

/// Run every check over one frame, without level geometry.
///
/// Kept as the body-only entry so the dozens of callers that never had geometry
/// keep compiling and keep meaning the same thing. A scene that owns level
/// geometry should call [`check_with`] instead — otherwise a prop inside a wall
/// is simply not looked at.
pub fn check(bodies: &[Body], camera: Option<&Camera>, config: &CheckConfig) -> Report {
    check_with(bodies, &[], camera, config)
}

/// Run every check over one frame, bodies and level geometry.
///
/// Geometry gets its own two kinds ([`Kind::StaticOverlap`],
/// [`Kind::StaticPassThrough`]) rather than being mixed into the body pair checks:
/// the narrow phase is different (a static keeps its three half extents, a body
/// is a three-axis box or a vertical capsule), the failure means something
/// different, and a caller reading `interpenetration x0` should not have to
/// wonder whether walls were included.
pub fn check_with(
    bodies: &[Body],
    statics: &[StaticBody],
    camera: Option<&Camera>,
    config: &CheckConfig,
) -> Report {
    check_bounded(bodies, statics, &[], camera, config)
}

/// [`check_with`] plus the volume each body has to stay inside.
///
/// Bounds are separate from `statics` because they answer a different question:
/// geometry can be walked around, bounds cannot be walked out of without a bug.
pub fn check_bounded(
    bodies: &[Body],
    statics: &[StaticBody],
    bounds: &[Bounds],
    camera: Option<&Camera>,
    config: &CheckConfig,
) -> Report {
    let mut report = Report {
        bodies: bodies.len() as u64,
        statics: statics.len() as u64,
        possible_pairs: (bodies.len() as u64) * (bodies.len() as u64).saturating_sub(1) / 2,
        ..Report::default()
    };
    let push = |report: &mut Report, finding: Finding| {
        if report.findings.len() < config.max_findings {
            report.findings.push(finding);
        } else {
            report.suppressed += 1;
        }
    };

    for body in bodies {
        let bottom = body.bottom_mm();
        let ground = config.ground_mm;
        if bottom < ground - config.sunk_eps_mm {
            push(
                &mut report,
                Finding {
                    kind: Kind::Sunk,
                    severity: Kind::Sunk.severity(),
                    id: body.id,
                    other: None,
                    amount_mm: ground - bottom,
                },
            );
        } else if bottom > ground + config.float_mm {
            push(
                &mut report,
                Finding {
                    kind: Kind::Floating,
                    severity: Kind::Floating.severity(),
                    id: body.id,
                    other: None,
                    amount_mm: bottom - ground,
                },
            );
        }

        if let Some(prev) = body.prev_center_mm {
            let delta = Point::new(
                body.center_mm.x - prev.x,
                body.center_mm.y - prev.y,
                body.center_mm.z - prev.z,
            );
            let moved = delta.max_abs();
            let tunnel_limit = config.tunnel_widths.max(1) * body.tunneling_half_mm().max(1) * 2;
            if moved > tunnel_limit {
                push(
                    &mut report,
                    Finding {
                        kind: Kind::Tunneling,
                        severity: Kind::Tunneling.severity(),
                        id: body.id,
                        other: None,
                        amount_mm: moved,
                    },
                );
            }
            if moved > config.teleport_mm {
                push(
                    &mut report,
                    Finding {
                        kind: Kind::Teleport,
                        severity: Kind::Teleport.severity(),
                        id: body.id,
                        other: None,
                        amount_mm: moved,
                    },
                );
            }
        }
    }

    if let Some(camera) = camera {
        let clearance = camera.eye_mm.y - config.ground_mm;
        if clearance < config.min_eye_mm {
            push(
                &mut report,
                Finding {
                    kind: Kind::CameraLow,
                    severity: Kind::CameraLow.severity(),
                    id: 0,
                    other: None,
                    amount_mm: config.min_eye_mm - clearance,
                },
            );
        }
        // The eye is a point, not a box: being inside a wall is a different bug
        // from a body overlapping one, and the depth that matters is "how far
        // would the camera have to move to get out", i.e. the nearest face.
        let eye = [camera.eye_mm.x, camera.eye_mm.y, camera.eye_mm.z];
        for geometry in statics {
            if geometry.space != camera.space {
                continue;
            }
            let box_now = &geometry.aabb;
            let inside = match geometry.shape {
                Shape::Box => (0..3)
                    .all(|axis| eye[axis] > box_now.min[axis] && eye[axis] < box_now.max[axis]),
                // A capsule's envelope corner is not the shape: an eye there is
                // outside the rounded surface and must not report camera-inside.
                Shape::Capsule(capsule) => capsule.contains_point(box_now.center(), eye),
            };
            if !inside {
                continue;
            }
            let mut depth = i64::MAX;
            for axis in 0..3 {
                depth = depth.min(eye[axis] - box_now.min[axis]);
                depth = depth.min(box_now.max[axis] - eye[axis]);
            }
            push(
                &mut report,
                Finding {
                    kind: Kind::CameraInside,
                    severity: Kind::CameraInside.severity(),
                    id: 0,
                    other: Some(geometry.id),
                    amount_mm: depth.max(0),
                },
            );
        }
    }

    let pairs = candidate_pairs(bodies, config, &mut report);
    for (ia, ib) in pairs {
        let (a, b) = (&bodies[ia], &bodies[ib]);
        {
            if a.space != b.space || !interacts(a.layer, a.mask, b.layer, b.mask) {
                continue;
            }
            report.tested_pairs += 1;
            let (a_box, b_box) = (a.aabb(), b.aabb());
            if a_box.contact(&b_box, config.overlap_eps_mm).is_none() {
                continue;
            }
            let depth = pair_depth(a, b, &a_box, &b_box);
            if depth > config.overlap_eps_mm {
                push(
                    &mut report,
                    Finding {
                        kind: Kind::Interpenetration,
                        severity: Kind::Interpenetration.severity(),
                        id: a.id,
                        other: Some(b.id),
                        amount_mm: depth,
                    },
                );
            }
        }
    }

    // Swept pass: an overlap test at the two ends of a tick cannot see a body
    // that passed through a thin wall and came out the other side. The swept
    // broad phase is built on each body's whole path, so a crossing becomes a
    // pair even when neither end overlaps.
    for (ia, ib) in swept_pairs(bodies, config) {
        let (a, b) = (&bodies[ia], &bodies[ib]);
        if a.space != b.space || !interacts(a.layer, a.mask, b.layer, b.mask) {
            continue;
        }
        let a_prev = a.prev_center_mm.unwrap_or(a.center_mm);
        let b_prev = b.prev_center_mm.unwrap_or(b.center_mm);
        let a_delta = center_delta(a_prev, a.center_mm);
        let b_delta = center_delta(b_prev, b.center_mm);
        if a_delta == [0, 0, 0] && b_delta == [0, 0, 0] {
            continue;
        }
        // Both bodies can move. Sweeping only one of them against where the
        // other ended would miss two bodies closing on each other: each one's
        // own sweep can stop short of the other's *new* position. Work in the
        // relative frame instead — the faster body moves by `a - b`, the other
        // stays where it started this tick.
        let (mover, mover_prev, mover_delta, other, other_prev, other_delta) =
            if length_sq(a_delta) >= length_sq(b_delta) {
                (a, a_prev, a_delta, b, b_prev, b_delta)
            } else {
                (b, b_prev, b_delta, a, a_prev, a_delta)
            };
        // Both ends overlapping is the interpenetration case, already reported;
        // starting inside the other body is not a crossing either. The test is
        // shape-aware: a capsule whose *envelope* clips a box corner is not
        // inside it, and skipping the sweep there would hide a real crossing.
        if pair_depth_at(mover, mover_prev, other, other_prev) > config.overlap_eps_mm
            || pair_depth_at(mover, mover.center_mm, other, other.center_mm) > config.overlap_eps_mm
        {
            continue;
        }
        let delta = [
            mover_delta[0] - other_delta[0],
            mover_delta[1] - other_delta[1],
            mover_delta[2] - other_delta[2],
        ];
        if delta == [0, 0, 0] {
            continue;
        }
        if let Some(toi) = pair_sweep_toi(mover, mover_prev, delta, other, other_prev) {
            if toi > 0.0 {
                let travelled = ((delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2])
                    as f64)
                    .sqrt()
                    * toi as f64;
                push(
                    &mut report,
                    Finding {
                        kind: Kind::PassThrough,
                        severity: Kind::PassThrough.severity(),
                        id: mover.id,
                        other: Some(other.id),
                        amount_mm: travelled as i64,
                    },
                );
            }
        }
    }

    // Level geometry, last: it needs no broad phase. A zone holds tens of boxes,
    // and the per-space filter has already thrown away every other zone — a grid
    // here would cost more than the loop it replaces (the crossover measured for
    // bodies was ~700, §5.43, and geometry is an order of magnitude smaller).
    for body in bodies {
        for geometry in statics {
            if geometry.space != body.space
                || !interacts(body.layer, body.mask, geometry.layer, geometry.mask)
            {
                continue;
            }
            report.static_pairs += 1;
            let depth = body_static_depth(body, body.center_mm, geometry);
            if depth > config.overlap_eps_mm {
                push(
                    &mut report,
                    Finding {
                        kind: Kind::StaticOverlap,
                        severity: Kind::StaticOverlap.severity(),
                        id: body.id,
                        other: Some(geometry.id),
                        amount_mm: depth,
                    },
                );
                // Inside a wall is not also a crossing; one defect, one finding.
                continue;
            }
            let Some(prev_center) = body.prev_center_mm else {
                continue;
            };
            let Some(prev_box) = body.prev_aabb() else {
                continue;
            };
            // Starting inside the geometry is the overlap case, not a crossing —
            // and if it was reported last tick, this tick would only repeat it.
            // Shape-aware, so a capsule grazing a rounded corner still sweeps.
            if body_static_depth(body, prev_center, geometry) > config.overlap_eps_mm {
                continue;
            }
            let delta = [
                body.center_mm.x - prev_center.x,
                body.center_mm.y - prev_center.y,
                body.center_mm.z - prev_center.z,
            ];
            if delta == [0, 0, 0] {
                continue;
            }
            let toi = match (body.shape, geometry.shape) {
                (Shape::Box, Shape::Box) => sweep_toi(&prev_box, delta, &geometry.aabb),
                (Shape::Capsule(capsule), Shape::Box) => {
                    swept_capsule_box_toi(prev_center, delta, capsule, &geometry.aabb)
                }
                (Shape::Box, Shape::Capsule(capsule)) => {
                    let center = geometry.aabb.center();
                    swept_box_capsule_toi(
                        prev_center,
                        delta,
                        body.half_mm,
                        [center[0] as f64, center[1] as f64, center[2] as f64],
                        capsule,
                    )
                }
                (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => {
                    let center = geometry.aabb.center();
                    swept_capsule_capsule_toi(
                        prev_center,
                        delta,
                        a_capsule,
                        [center[0] as f64, center[1] as f64, center[2] as f64],
                        b_capsule,
                    )
                }
            };
            if let Some(toi) = toi {
                if toi > 0.0 {
                    let travelled =
                        ((delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2]) as f64)
                            .sqrt()
                            * toi as f64;
                    push(
                        &mut report,
                        Finding {
                            kind: Kind::StaticPassThrough,
                            severity: Kind::StaticPassThrough.severity(),
                            id: body.id,
                            other: Some(geometry.id),
                            amount_mm: travelled as i64,
                        },
                    );
                }
            }
        }
    }

    // Bounds last: they are not geometry, so nothing in the solver ever pushed a
    // body back inside them; the only place that can see the violation is here.
    for bounds in bounds {
        for body in bodies {
            if body.space != bounds.space {
                continue;
            }
            let box_now = body.aabb();
            let mut overshoot = 0;
            for axis in 0..3 {
                overshoot = overshoot
                    .max((bounds.aabb.min[axis] - box_now.min[axis]).max(0))
                    .max((box_now.max[axis] - bounds.aabb.max[axis]).max(0));
            }
            if overshoot > 0 {
                push(
                    &mut report,
                    Finding {
                        kind: Kind::OutOfBounds,
                        severity: Kind::OutOfBounds.severity(),
                        id: body.id,
                        other: None,
                        amount_mm: overshoot,
                    },
                );
            }
        }
    }

    report
}

/// Overlap depth for a pair, using the rounded shape when either side is a
/// capsule. A positive number is millimetres of shared volume; zero means the
/// envelopes touch or are apart.
fn pair_depth(a: &Body, b: &Body, a_box: &Aabb, b_box: &Aabb) -> i64 {
    match (a.shape, b.shape) {
        (Shape::Box, Shape::Box) => a_box.penetration(b_box),
        (Shape::Capsule(capsule), Shape::Box) => capsule_box_depth(a.center_mm, capsule, b_box),
        (Shape::Box, Shape::Capsule(capsule)) => capsule_box_depth(b.center_mm, capsule, a_box),
        (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => {
            capsule_capsule_depth(a.center_mm, a_capsule, b.center_mm, b_capsule)
        }
    }
}

/// [`pair_depth`] with explicit centres: the swept pass asks what the pair
/// looked like at the start of the tick, when both envelopes may have moved.
fn pair_depth_at(a: &Body, a_center: Point, b: &Body, b_center: Point) -> i64 {
    let a_box = a.aabb_at(a_center);
    let b_box = b.aabb_at(b_center);
    match (a.shape, b.shape) {
        (Shape::Box, Shape::Box) => a_box.penetration(&b_box),
        (Shape::Capsule(capsule), Shape::Box) => capsule_box_depth(a_center, capsule, &b_box),
        (Shape::Box, Shape::Capsule(capsule)) => capsule_box_depth(b_center, capsule, &a_box),
        (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => {
            capsule_capsule_depth(a_center, a_capsule, b_center, b_capsule)
        }
    }
}

/// Overlap depth between one body and one piece of static geometry.
fn body_static_depth(body: &Body, center: Point, geometry: &StaticBody) -> i64 {
    let geometry_center = geometry.aabb.center();
    let geometry_center = Point::new(geometry_center[0], geometry_center[1], geometry_center[2]);
    match (body.shape, geometry.shape) {
        (Shape::Box, Shape::Box) => body.aabb_at(center).penetration(&geometry.aabb),
        (Shape::Capsule(capsule), Shape::Box) => capsule_box_depth(center, capsule, &geometry.aabb),
        (Shape::Box, Shape::Capsule(capsule)) => {
            capsule_box_depth(geometry_center, capsule, &body.aabb_at(center))
        }
        (Shape::Capsule(body_capsule), Shape::Capsule(static_capsule)) => {
            capsule_capsule_depth(center, body_capsule, geometry_center, static_capsule)
        }
    }
}

/// Earliest crossing of a static box by a moving capsule, using the same
/// rounded distance as the overlap pass instead of the box envelope.
fn swept_capsule_box_toi(
    prev: Point,
    delta: [i64; 3],
    capsule: Capsule,
    boxed: &Aabb,
) -> Option<f32> {
    let min = [
        boxed.min[0] as f64,
        boxed.min[1] as f64,
        boxed.min[2] as f64,
    ];
    let max = [
        boxed.max[0] as f64,
        boxed.max[1] as f64,
        boxed.max[2] as f64,
    ];
    let reach = capsule.radius_mm as f64;
    swept_distance_toi(prev, delta, |center| {
        capsule_box_axis_distance(center, capsule, min, max) - reach
    })
}

/// Earliest crossing of a static capsule by a moving box. The box moves; the
/// capsule stays at `capsule_center`.
fn swept_box_capsule_toi(
    prev: Point,
    delta: [i64; 3],
    half_mm: [i64; 3],
    capsule_center: [f64; 3],
    capsule: Capsule,
) -> Option<f32> {
    let half = half_mm.map(|half| half.max(0) as f64);
    let reach = capsule.radius_mm as f64;
    swept_distance_toi(prev, delta, |center| {
        let min = [
            center[0] - half[0],
            center[1] - half[1],
            center[2] - half[2],
        ];
        let max = [
            center[0] + half[0],
            center[1] + half[1],
            center[2] + half[2],
        ];
        capsule_box_axis_distance(capsule_center, capsule, min, max) - reach
    })
}

/// Earliest crossing of a static capsule by a moving capsule.
fn swept_capsule_capsule_toi(
    prev: Point,
    delta: [i64; 3],
    capsule: Capsule,
    other_center: [f64; 3],
    other: Capsule,
) -> Option<f32> {
    let reach = (capsule.radius_mm + other.radius_mm) as f64;
    swept_distance_toi(prev, delta, |center| {
        capsule_capsule_axis_distance(center, capsule, other_center, other) - reach
    })
}

/// Distance from a vertical capsule segment to an axis-aligned box, turned into
/// overlap depth. When the segment itself enters the box the distance is zero
/// and the reported depth is only the radius: the checker wants a signal and a
/// relative severity, not a minimum translation vector.
fn capsule_box_depth(center: Point, capsule: Capsule, boxed: &Aabb) -> i64 {
    let bounds = [
        [
            boxed.min[0] as f64,
            boxed.min[1] as f64,
            boxed.min[2] as f64,
        ],
        [
            boxed.max[0] as f64,
            boxed.max[1] as f64,
            boxed.max[2] as f64,
        ],
    ];
    let distance = capsule_box_axis_distance(
        [center.x as f64, center.y as f64, center.z as f64],
        capsule,
        bounds[0],
        bounds[1],
    );
    depth_from(distance, capsule.radius_mm as f64)
}

/// Distance from the capsule's axis segment to a box. Subtracting the radius
/// turns it into overlap depth; the swept pass instead asks whether this
/// distance falls below the radius somewhere along the path.
fn capsule_box_axis_distance(
    center: [f64; 3],
    capsule: Capsule,
    min: [f64; 3],
    max: [f64; 3],
) -> f64 {
    let dx = axis_gap_f64(center[0], min[0], max[0]);
    let dz = axis_gap_f64(center[2], min[2], max[2]);
    let low = center[1] - capsule.half_height_mm as f64;
    let high = center[1] + capsule.half_height_mm as f64;
    let dy = if high < min[1] {
        min[1] - high
    } else if low > max[1] {
        low - max[1]
    } else {
        0.0
    };
    (dx * dx + dy * dy + dz * dz).sqrt()
}

/// Two vertical capsules: horizontal axis distance plus the gap between their
/// cylinder segments, compared with the two radii.
fn capsule_capsule_depth(a_center: Point, a: Capsule, b_center: Point, b: Capsule) -> i64 {
    let distance = capsule_capsule_axis_distance(
        [a_center.x as f64, a_center.y as f64, a_center.z as f64],
        a,
        [b_center.x as f64, b_center.y as f64, b_center.z as f64],
        b,
    );
    depth_from(distance, (a.radius_mm + b.radius_mm) as f64)
}

fn capsule_capsule_axis_distance(
    a_center: [f64; 3],
    a: Capsule,
    b_center: [f64; 3],
    b: Capsule,
) -> f64 {
    let dx = a_center[0] - b_center[0];
    let dz = a_center[2] - b_center[2];
    let a_low = a_center[1] - a.half_height_mm as f64;
    let a_high = a_center[1] + a.half_height_mm as f64;
    let b_low = b_center[1] - b.half_height_mm as f64;
    let b_high = b_center[1] + b.half_height_mm as f64;
    let gap_y = (b_low - a_high).max(a_low - b_high).max(0.0);
    (dx * dx + dz * dz + gap_y * gap_y).sqrt()
}

fn axis_gap_f64(value: f64, min: f64, max: f64) -> f64 {
    if value < min {
        min - value
    } else if value > max {
        value - max
    } else {
        0.0
    }
}

fn depth_from(distance: f64, reach: f64) -> i64 {
    let depth = reach - distance;
    if depth <= 0.0 {
        0
    } else {
        depth.floor() as i64
    }
}

fn center_delta(from: Point, to: Point) -> [i64; 3] {
    [to.x - from.x, to.y - from.y, to.z - from.z]
}

fn length_sq(delta: [i64; 3]) -> i128 {
    delta[0] as i128 * delta[0] as i128
        + delta[1] as i128 * delta[1] as i128
        + delta[2] as i128 * delta[2] as i128
}

/// Time of impact for a moving body against another body.
///
/// Box-box keeps the exact slab sweep. Once either side is a capsule the
/// envelope sweep is too pessimistic at the rounded corners: it would call a
/// near miss a crossing. The rounded narrow phase is a distance function, so
/// the sweep asks when that distance first falls below the radius (or the sum
/// of radii) along the path. Box-box is left on `sweep_toi` because an exact
/// slab answer is both cheaper and less code.
fn pair_sweep_toi(
    mover: &Body,
    prev: Point,
    delta: [i64; 3],
    other: &Body,
    other_prev: Point,
) -> Option<f32> {
    match (mover.shape, other.shape) {
        (Shape::Box, Shape::Box) => {
            sweep_toi(&mover.aabb_at(prev), delta, &other.aabb_at(other_prev))
        }
        (Shape::Capsule(capsule), Shape::Box) => {
            swept_capsule_box_toi(prev, delta, capsule, &other.aabb_at(other_prev))
        }
        (Shape::Box, Shape::Capsule(capsule)) => swept_box_capsule_toi(
            prev,
            delta,
            mover.half_mm,
            [
                other_prev.x as f64,
                other_prev.y as f64,
                other_prev.z as f64,
            ],
            capsule,
        ),
        (Shape::Capsule(a_capsule), Shape::Capsule(b_capsule)) => swept_capsule_capsule_toi(
            prev,
            delta,
            a_capsule,
            [
                other_prev.x as f64,
                other_prev.y as f64,
                other_prev.z as f64,
            ],
            b_capsule,
        ),
    }
}

/// First time the gap crosses zero along a linear path.
///
/// The gap is a distance to a convex shape minus a constant, hence convex in
/// the travel parameter. Ternary search finds its minimum, and a bisection on
/// the monotone half finds the first crossing. This is a diagnostic sweep, not
/// the solver's TOI: 80 + 60 steps of `f64` on the handful of pairs that
/// survive the broad phase is cheaper than a wrong verdict at a rounded corner.
fn swept_distance_toi<F>(prev: Point, delta: [i64; 3], mut gap: F) -> Option<f32>
where
    F: FnMut([f64; 3]) -> f64,
{
    if delta == [0, 0, 0] {
        return None;
    }
    let at = |t: f64| {
        [
            prev.x as f64 + delta[0] as f64 * t,
            prev.y as f64 + delta[1] as f64 * t,
            prev.z as f64 + delta[2] as f64 * t,
        ]
    };
    if gap(at(0.0)) <= 0.0 || gap(at(1.0)) <= 0.0 {
        return Some(0.0);
    }

    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..80 {
        let third = (high - low) / 3.0;
        let left = low + third;
        let right = high - third;
        if gap(at(left)) < gap(at(right)) {
            high = right;
        } else {
            low = left;
        }
    }
    let closest = (low + high) * 0.5;
    if gap(at(closest)) >= 0.0 {
        return None;
    }

    let (mut low, mut high) = (0.0, closest);
    for _ in 0..60 {
        let middle = (low + high) * 0.5;
        if gap(at(middle)) <= 0.0 {
            high = middle;
        } else {
            low = middle;
        }
    }
    Some(high as f32)
}

/// Pairs whose swept volumes share a cell. Same grid as the static phase, but
/// built on the union of each body's previous and current box.
fn swept_pairs(bodies: &[Body], config: &CheckConfig) -> Vec<(usize, usize)> {
    let swept = |body: &Body| -> Aabb {
        let now = body.aabb();
        match body.prev_center_mm {
            Some(prev) => now.union(&body.aabb_at(prev)),
            None => now,
        }
    };
    let boxes: Vec<Aabb> = bodies.iter().map(swept).collect();

    if bodies.len() < config.grid_min_bodies {
        let mut pairs = Vec::new();
        for (index, a) in boxes.iter().enumerate() {
            for (offset, b) in boxes[index + 1..].iter().enumerate() {
                if a.overlaps(b) {
                    pairs.push((index, index + 1 + offset));
                }
            }
        }
        return pairs;
    }

    let widest = boxes
        .iter()
        .map(|b| b.half(0).max(b.half(1)).max(b.half(2)))
        .max()
        .unwrap_or(1)
        .max(1);
    let mut grid = Grid::new(widest * 2);
    for &b in &boxes {
        grid.insert(b);
    }
    grid.pairs()
        .into_iter()
        .map(|(a, b)| (a as usize, b as usize))
        .collect()
}

/// Pairs the narrow phase has to look at.
///
/// Below `grid_min_bodies` this is every pair: fewer moving parts than a grid,
/// and small scenes finish in microseconds anyway. Above it a uniform grid
/// buckets bodies by their AABB and only neighbours in a cell become candidates,
/// which turns the O(n²) pair list into something that tracks the number of
/// bodies that actually touch. Candidate ≠ overlapping: the narrow phase still
/// decides.
fn candidate_pairs(
    bodies: &[Body],
    config: &CheckConfig,
    report: &mut Report,
) -> Vec<(usize, usize)> {
    if bodies.len() < config.grid_min_bodies {
        let mut pairs = Vec::with_capacity(bodies.len() * bodies.len() / 2);
        for (index, a) in bodies.iter().enumerate() {
            for (offset, b) in bodies[index + 1..].iter().enumerate() {
                if a.space != b.space {
                    report.cross_space_pairs += 1;
                    continue;
                }
                pairs.push((index, index + 1 + offset));
            }
        }
        return pairs;
    }

    let widest = bodies
        .iter()
        .map(Body::widest_half_mm)
        .max()
        .unwrap_or(1)
        .max(1);
    let mut grid = Grid::new(widest * 2);
    for body in bodies {
        grid.insert(body.aabb());
    }
    // Cross-space pairs never reach the grid: count them arithmetically so the
    // number means the same thing whichever broad phase ran.
    let mut per_space: std::collections::BTreeMap<u64, u64> = std::collections::BTreeMap::new();
    for body in bodies {
        *per_space.entry(body.space).or_default() += 1;
    }
    let same_space: u64 = per_space
        .values()
        .map(|n| n * n.saturating_sub(1) / 2)
        .sum();
    report.cross_space_pairs = report.possible_pairs - same_space;

    let mut pairs: Vec<(usize, usize)> = grid
        .pairs()
        .into_iter()
        .map(|(a, b)| (a as usize, b as usize))
        .filter(|&(a, b)| bodies[a].space == bodies[b].space)
        .collect();
    pairs.sort_unstable();
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cube(id: u64, x: i64, y: i64, z: i64, half: i64) -> Body {
        Body::new(id, 1, Point::new(x, y, z), half)
    }

    fn eye(y: i64) -> Camera {
        Camera {
            space: 1,
            eye_mm: Point::new(0, y, 0),
        }
    }

    #[test]
    fn a_scene_that_sits_correctly_is_clean() {
        let bodies = [
            cube(1, 0, 500, 0, 500),
            cube(2, 3_000, 500, 0, 500),
            cube(3, 0, 500, 3_000, 500),
        ];
        let report = check(&bodies, Some(&eye(4_000)), &CheckConfig::default());
        assert!(report.is_clean(), "{}", report.summary());
        assert_eq!(report.tested_pairs(), 3);
        assert_eq!(report.bodies(), 3);
    }

    #[test]
    fn a_cube_under_the_ground_reports_how_deep() {
        let bodies = [cube(7, 0, 300, 0, 500)];
        let report = check(&bodies, None, &CheckConfig::default());
        assert_eq!(report.count(Kind::Sunk), 1);
        let finding = report.findings()[0];
        assert_eq!(finding.id, 7);
        assert_eq!(finding.amount_mm, 200, "bottom is at -200 mm");
        assert_eq!(finding.severity, Severity::Error);
    }

    #[test]
    fn two_cubes_in_the_same_place_report_the_thinnest_axis() {
        // Overlaps are 400 mm in x, 980 in y, 800 in z: x separates them
        // cheapest, so the depth is 400 — not the largest overlap. Both bottoms
        // stay on the ground, so the pair is the only finding.
        let bodies = [cube(1, 0, 500, 0, 500), cube(2, 600, 520, 200, 500)];
        let report = check(&bodies, None, &CheckConfig::default());
        assert_eq!(report.count(Kind::Interpenetration), 1);
        let finding = report.findings()[0];
        assert_eq!(finding.id, 1);
        assert_eq!(finding.other, Some(2));
        assert_eq!(finding.amount_mm, 400);
    }

    fn capsule(id: u64, x: i64, y: i64, z: i64, radius: i64, half_height: i64) -> Body {
        Body::new(id, 1, Point::new(x, y, z), radius)
            .with_capsule(Capsule::new(radius, half_height))
    }

    #[test]
    fn a_tall_box_is_checked_at_its_real_height() {
        // The old checker folded this into a 50 mm cube centred at y = 500,
        // so a 20 mm cube at y = 800 was reported clean. The real box spans
        // y = 0..1000 and shares 30 mm of x with it.
        let tall = Body::new_box(1, 1, Point::new(0, 500, 0), [50, 500, 50]);
        let other = cube(2, 40, 800, 0, 20);
        let report = check(&[tall, other], None, &CheckConfig::default());
        assert_eq!(
            report.count(Kind::Interpenetration),
            1,
            "{}",
            report.summary()
        );
        let finding = report
            .findings()
            .iter()
            .find(|f| f.kind == Kind::Interpenetration)
            .expect("interpenetration");
        assert_eq!(finding.amount_mm, 30);
    }

    #[test]
    fn a_tall_box_inside_static_geometry_is_not_folded_into_a_cube() {
        // The same body against a static cube at y = 800: the old cube-shaped
        // body stopped at y = 550 and missed the wall entirely.
        let tall = Body::new_box(1, 1, Point::new(0, 500, 0), [50, 500, 50]);
        let wall = StaticBody::new(9, 1, Aabb::cube([40, 800, 0], 20));
        let report = check_with(&[tall], &[wall], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::StaticOverlap), 1, "{}", report.summary());
        let finding = report
            .findings()
            .iter()
            .find(|f| f.kind == Kind::StaticOverlap)
            .expect("static overlap");
        assert_eq!(finding.amount_mm, 30);
    }

    #[test]
    fn a_tall_box_sweep_reaches_a_capsule_a_cube_would_miss() {
        // The box moves 600 mm along x. Its real y span is 0..1000, which
        // contains the capsule segment at 700..900; a 50 mm cube centred at
        // y = 500 would pass underneath without touching.
        let mover = Body::new_box(1, 1, Point::new(600, 500, 0), [50, 500, 50])
            .moved_from(Point::new(0, 500, 0));
        let still = capsule(2, 400, 800, 0, 50, 100);
        let report = check(&[mover, still], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::PassThrough), 1, "{}", report.summary());
        let finding = report
            .findings()
            .iter()
            .find(|f| f.kind == Kind::PassThrough)
            .expect("pass-through");
        assert!(
            (295..=305).contains(&finding.amount_mm),
            "{}",
            finding.amount_mm
        );
    }

    #[test]
    fn a_capsule_does_not_overlap_a_box_at_its_rounded_corner() {
        // The capsule envelope and the box envelope share 10 mm in x and z, so
        // the old cube-only check would report an interpenetration. The actual
        // closest point on the capsule axis is 198 mm away — more than the
        // 150 mm radius.
        let bodies = [capsule(1, 0, 450, 0, 150, 300), cube(2, 220, 80, 220, 80)];
        assert!(bodies[0].aabb().overlaps(&bodies[1].aabb()));
        let report = check(&bodies, None, &CheckConfig::default());
        assert_eq!(
            report.count(Kind::Interpenetration),
            0,
            "{}",
            report.summary()
        );
        assert!(report.is_clean(), "{}", report.summary());
    }

    #[test]
    fn a_capsule_reports_the_rounded_overlap_it_really_has() {
        // Axis at x=0, box starts at x=120: 30 mm inside the radius. The box is
        // on the ground and so is the capsule, so the pair is the only finding.
        let bodies = [capsule(1, 0, 450, 0, 150, 300), cube(2, 200, 80, 0, 80)];
        let report = check(&bodies, None, &CheckConfig::default());
        assert_eq!(
            report.count(Kind::Interpenetration),
            1,
            "{}",
            report.summary()
        );
        assert_eq!(report.findings()[0].amount_mm, 30);

        // The same geometry as level geometry: the corner is a false positive,
        // the face is a real 30 mm overlap, and neither goes through the body
        // pair path.
        let corner = StaticBody::new(9, 1, Aabb::new([140, 0, 140], [300, 160, 300]));
        let report = check_with(&bodies[..1], &[corner], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::StaticOverlap), 0, "{}", report.summary());

        let face = StaticBody::new(9, 1, Aabb::new([120, 0, -80], [280, 160, 80]));
        let report = check_with(&bodies[..1], &[face], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::StaticOverlap), 1, "{}", report.summary());
        assert_eq!(report.findings()[0].amount_mm, 30);
    }

    #[test]
    fn capsule_tunneling_uses_the_300_mm_width_not_the_900_mm_height() {
        // The player capsule is 300 mm across and 900 mm tall. The envelope's
        // tallest half is 450, which with the default two-width limit would put
        // the threshold at 1800 and miss a 700 mm step; the narrow width is 300,
        // so the threshold is 600 and 700 is tunneling.
        let body = capsule(1, 700, 450, 0, 150, 300).moved_from(Point::new(0, 450, 0));
        let report = check(&[body], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::Tunneling), 1, "{}", report.summary());
        assert_eq!(report.findings()[0].amount_mm, 700);

        // Just under two widths is not a tunneling warning.
        let body = capsule(2, 599, 450, 0, 150, 300).moved_from(Point::new(0, 450, 0));
        let report = check(&[body], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::Tunneling), 0, "{}", report.summary());
    }

    #[test]
    fn two_capsules_can_have_overlapping_envelopes_without_touching() {
        // Diagonal axes: 353 mm apart, radii sum 300. The envelopes still share
        // 50 mm in x and z, which is exactly the false positive being removed.
        let bodies = [
            capsule(1, 0, 450, 0, 150, 300),
            capsule(2, 250, 450, 250, 150, 300),
        ];
        assert!(bodies[0].aabb().overlaps(&bodies[1].aabb()));
        let report = check(&bodies, None, &CheckConfig::default());
        assert_eq!(
            report.count(Kind::Interpenetration),
            0,
            "{}",
            report.summary()
        );
        assert!(report.is_clean(), "{}", report.summary());
    }

    #[test]
    fn two_capsules_report_the_segment_gap_they_close() {
        // Axes 250 mm apart, radii 150 each: 50 mm of real overlap.
        let bodies = [
            capsule(1, 0, 450, 0, 150, 300),
            capsule(2, 250, 450, 0, 150, 300),
        ];
        let report = check(&bodies, None, &CheckConfig::default());
        assert_eq!(
            report.count(Kind::Interpenetration),
            1,
            "{}",
            report.summary()
        );
        assert_eq!(report.findings()[0].amount_mm, 50);
    }

    #[test]
    fn touching_faces_are_not_interpenetration() {
        let bodies = [cube(1, 0, 1_000, 0, 500), cube(2, 1_001, 1_000, 0, 500)];
        let report = check(&bodies, None, &CheckConfig::default());
        assert!(report.is_clean(), "{}", report.summary());
    }

    #[test]
    fn a_tick_longer_than_the_body_is_tunneling() {
        let body = cube(4, 3_000, 500, 0, 500).moved_from(Point::new(0, 500, 0));
        let report = check(&[body], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::Tunneling), 1);
        assert_eq!(report.findings()[0].amount_mm, 3_000);
        assert_eq!(report.findings()[0].severity, Severity::Warning);
    }

    #[test]
    fn a_jump_beyond_gameplay_is_both_tunneling_and_a_teleport() {
        let body = cube(5, 9_000, 500, 0, 500).moved_from(Point::new(0, 500, 0));
        let report = check(&[body], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::Tunneling), 1);
        assert_eq!(report.count(Kind::Teleport), 1);
    }

    #[test]
    fn a_body_that_crosses_a_thin_wall_is_reported_as_pass_through() {
        // 20 mm body at z = -100 moving to z = +100, a 20 mm wall at z = 0..20:
        // the two ends of the tick are both clear, the path is not.
        let body =
            Body::new(1, 1, Point::new(0, 500, 100), 10).moved_from(Point::new(0, 500, -100));
        // A 20 mm slab at z = 0..20: only the slab matters to the sweep.
        let thin = Body::new(2, 1, Point::new(0, 500, 10), 10);

        let report = check(&[body, thin], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::PassThrough), 1, "{}", report.summary());
        let finding = report
            .findings()
            .iter()
            .find(|f| f.kind == Kind::PassThrough)
            .expect("finding");
        assert_eq!(finding.id, 1);
        assert_eq!(finding.other, Some(2));
        // Impact at t = 0.45 of 200 mm, a little over 90 mm of travel.
        assert!(
            (85..=95).contains(&finding.amount_mm),
            "{}",
            finding.amount_mm
        );
        assert_eq!(finding.severity, Severity::Error);

        // Fast but nothing in the way: tunneling (moved far) but no pass-through.
        let alone =
            Body::new(3, 1, Point::new(20_000, 500, 0), 10).moved_from(Point::new(0, 500, 0));
        let report = check(&[alone], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::PassThrough), 0);
        assert_eq!(report.count(Kind::Tunneling), 1);
    }

    #[test]
    fn a_capsule_sweep_past_a_rounded_corner_is_not_a_pass_through() {
        // The envelope sweep grazes the box: the diagonal path misses the
        // nearest corner by 170 mm while the envelope reaches 212 mm across.
        // The rounded capsule needs 150 mm, so there is no contact — the old
        // envelope sweep called this a crossing.
        let body = capsule(1, 500, 450, 900, 150, 300).moved_from(Point::new(-500, 450, -100));
        let wall = cube(2, 80, 80, 80, 80);
        let report = check(&[body, wall], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::PassThrough), 0, "{}", report.summary());
        assert_eq!(report.count(Kind::Interpenetration), 0);
    }

    #[test]
    fn a_capsule_that_crosses_a_thin_wall_still_reports_the_travel() {
        // The capsule axis starts 490 mm from the wall and ends 490 mm past it;
        // first contact is at 150 mm before the wall face, 340 mm of travel.
        let body = capsule(1, 500, 450, 0, 150, 300).moved_from(Point::new(-500, 450, 0));
        let wall = cube(2, 0, 450, 0, 10);
        let report = check(&[body, wall], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::PassThrough), 1, "{}", report.summary());
        let finding = report
            .findings()
            .iter()
            .find(|f| f.kind == Kind::PassThrough)
            .expect("pass-through");
        assert!(
            (335..=345).contains(&finding.amount_mm),
            "{}",
            finding.amount_mm
        );
    }

    #[test]
    fn two_capsules_can_sweep_past_each_other_without_touching() {
        // Axis distance at the closest point is 354 mm; two 150 mm capsules
        // need 300. Their 300 mm envelopes overlap along the diagonal, which
        // is exactly the corner the envelope sweep used to over-report.
        let mover = capsule(1, 500, 450, 1000, 150, 300).moved_from(Point::new(-500, 450, 0));
        let still = capsule(2, 300, 450, 300, 150, 300);
        let report = check(&[mover, still], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::PassThrough), 0, "{}", report.summary());
        assert_eq!(report.count(Kind::Interpenetration), 0);
    }

    #[test]
    fn a_capsule_that_crosses_static_geometry_reports_the_travel() {
        let geometry = StaticBody::new(9, 1, Aabb::cube([0, 450, 0], 10));
        let body = capsule(1, 500, 450, 0, 150, 300).moved_from(Point::new(-500, 450, 0));
        let report = check_with(&[body], &[geometry], None, &CheckConfig::default());
        assert_eq!(
            report.count(Kind::StaticPassThrough),
            1,
            "{}",
            report.summary()
        );
        let finding = report
            .findings()
            .iter()
            .find(|f| f.kind == Kind::StaticPassThrough)
            .expect("static pass-through");
        assert!(
            (335..=345).contains(&finding.amount_mm),
            "{}",
            finding.amount_mm
        );
    }

    #[test]
    fn a_capsule_grazing_static_geometry_at_its_corner_is_not_a_crossing() {
        // Same diagonal miss as the body pair; the static path must use the
        // rounded distance too, not `sweep_toi` on the envelope.
        let geometry = StaticBody::new(9, 1, Aabb::cube([80, 80, 80], 80));
        let body = capsule(1, 500, 450, 900, 150, 300).moved_from(Point::new(-500, 450, -100));
        let report = check_with(&[body], &[geometry], None, &CheckConfig::default());
        assert_eq!(
            report.count(Kind::StaticPassThrough),
            0,
            "{}",
            report.summary()
        );
    }

    #[test]
    fn two_boxes_closing_on_each_other_are_a_pass_through() {
        // Each box moves 200 mm in opposite directions. Sweeping only the first
        // against the second's *new* position sees 200 mm of empty space and
        // misses the crossing; the relative sweep closes 400 mm and meets after
        // 180 mm, when the 20 mm boxes first touch.
        let a = cube(1, 100, 500, 0, 10).moved_from(Point::new(-100, 500, 0));
        let b = cube(2, -100, 500, 0, 10).moved_from(Point::new(100, 500, 0));
        let report = check(&[a, b], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::PassThrough), 1, "{}", report.summary());
        let finding = report
            .findings()
            .iter()
            .find(|f| f.kind == Kind::PassThrough)
            .expect("pass-through");
        assert_eq!(finding.id, 1);
        assert_eq!(finding.other, Some(2));
        assert!(
            (175..=185).contains(&finding.amount_mm),
            "{}",
            finding.amount_mm
        );
    }

    #[test]
    fn two_capsules_closing_on_each_other_are_a_pass_through() {
        let a = capsule(1, 100, 20, 0, 10, 10).moved_from(Point::new(-100, 20, 0));
        let b = capsule(2, -100, 20, 0, 10, 10).moved_from(Point::new(100, 20, 0));
        let report = check(&[a, b], None, &CheckConfig::default());
        assert_eq!(report.count(Kind::PassThrough), 1, "{}", report.summary());
        let finding = report
            .findings()
            .iter()
            .find(|f| f.kind == Kind::PassThrough)
            .expect("pass-through");
        assert!(
            (175..=185).contains(&finding.amount_mm),
            "{}",
            finding.amount_mm
        );
    }

    #[test]
    fn the_grid_finds_the_same_findings_as_all_pairs() {
        // 60 bodies on a 10x6 lattice, 700 mm apart with 500 mm half extents, so
        // neighbours really do interpenetrate. Same answer, fewer pairs tested.
        let bodies: Vec<Body> = (0..60u64)
            .map(|i| {
                cube(
                    i + 1,
                    (i % 10) as i64 * 700,
                    500,
                    (i / 10) as i64 * 700,
                    500,
                )
            })
            .collect();

        // Force each broad phase: this test compares the two, it is not a test of
        // where the default threshold sits (that moved in M1.65, see §5.43).
        let mut config = CheckConfig {
            grid_min_bodies: 0,
            ..CheckConfig::default()
        };
        let grid = check(&bodies, None, &config);
        config.grid_min_bodies = usize::MAX;
        let naive = check(&bodies, None, &config);

        assert_eq!(grid.possible_pairs(), naive.possible_pairs());
        assert_eq!(naive.tested_pairs(), naive.possible_pairs());
        assert!(grid.tested_pairs() < naive.tested_pairs());
        assert_eq!(
            grid.count(Kind::Interpenetration),
            naive.count(Kind::Interpenetration)
        );

        let key = |report: &Report| {
            let mut found: Vec<(u64, Option<u64>, i64)> = report
                .findings()
                .iter()
                .map(|f| (f.id, f.other, f.amount_mm))
                .collect();
            found.sort_unstable();
            found
        };
        assert_eq!(key(&grid), key(&naive));
    }

    #[test]
    fn a_camera_below_its_clearance_is_an_error() {
        let report = check(&[], Some(&eye(200)), &CheckConfig::default());
        assert_eq!(report.count(Kind::CameraLow), 1);
        assert_eq!(
            report.findings()[0].amount_mm,
            100,
            "300 mm needed, 200 mm present"
        );
    }

    #[test]
    fn bodies_in_different_spaces_are_counted_not_compared() {
        let mut far = cube(2, 0, 500, 0, 500);
        far.space = 2;
        let report = check(
            &[cube(1, 0, 500, 0, 500), far],
            None,
            &CheckConfig::default(),
        );
        assert_eq!(report.tested_pairs(), 0);
        assert_eq!(report.cross_space_pairs(), 1);
        assert!(report.is_clean());
    }

    #[test]
    fn the_finding_cap_hides_rows_but_not_the_count_of_suppressed_ones() {
        let bodies: Vec<Body> = (0..10).map(|i| cube(i, 0, 0, 0, 500)).collect();
        let config = CheckConfig {
            max_findings: 3,
            ..CheckConfig::default()
        };
        let report = check(&bodies, None, &config);
        assert_eq!(report.findings().len(), 3);
        // 45 overlapping pairs, all sunk as well: 10 sunk + 45 pairs = 55.
        assert_eq!(report.suppressed(), 52);
    }

    #[test]
    fn health_folds_frames_and_keeps_the_worst_depth() {
        let mut health = Health::default();
        health.observe(&check(
            &[cube(1, 0, 400, 0, 500)],
            None,
            &CheckConfig::default(),
        ));
        health.observe(&check(
            &[cube(1, 0, 100, 0, 500)],
            None,
            &CheckConfig::default(),
        ));
        health.observe(&check(
            &[cube(1, 0, 500, 0, 500)],
            None,
            &CheckConfig::default(),
        ));
        assert_eq!(health.frames(), 3);
        assert_eq!(health.count(Kind::Sunk), 2);
        assert_eq!(health.worst(Kind::Sunk), 400);
        assert!(!health.is_clean());
    }
}
