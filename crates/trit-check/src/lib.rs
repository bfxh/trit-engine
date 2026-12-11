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
//! - **interpenetration** — two boxes share volume. Visually the worst of the set:
//!   z-fighting where they meet, and one of them is inside geometry the player
//!   cannot see, which usually means the spawn or the merge is wrong.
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
//! matching what the reference rasterizer draws. A rotated mesh needs OBB/SAT and
//! belongs with the asset that knows its orientation.
//!
//! Cost is O(n²) over bodies inside one reference space, with an early out on the
//! x axis. At the scene sizes this engine builds (tens of instances) it is a few
//! microseconds per frame; a real engine with thousands of props needs a broad
//! phase (grid, BVH) before this becomes usable, and §5.28 records the measured
//! numbers so that claim is not just a guess.

use std::fmt;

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
    /// Half extent, millimetres, assumed equal on all three axes.
    pub half_mm: i64,
}

impl Body {
    /// A body with no motion history.
    pub fn new(id: u64, space: u64, center_mm: Point, half_mm: i64) -> Self {
        Self {
            id,
            space,
            center_mm,
            prev_center_mm: None,
            half_mm,
        }
    }

    /// Attach the previous step's centre.
    pub fn moved_from(mut self, prev_center_mm: Point) -> Self {
        self.prev_center_mm = Some(prev_center_mm);
        self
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
    /// One tick moved further than the body's own width.
    Tunneling,
    /// One tick moved further than any gameplay should.
    Teleport,
    /// Eye closer to the ground than the near plane allows.
    CameraLow,
}

impl Kind {
    /// Every kind, in report order.
    pub const ALL: [Kind; 6] = [
        Kind::Interpenetration,
        Kind::Sunk,
        Kind::Tunneling,
        Kind::CameraLow,
        Kind::Teleport,
        Kind::Floating,
    ];

    /// Short name for tables and logs.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Sunk => "sunk",
            Kind::Floating => "floating",
            Kind::Interpenetration => "interpenetration",
            Kind::Tunneling => "tunneling",
            Kind::Teleport => "teleport",
            Kind::CameraLow => "camera-low",
        }
    }

    /// Severity this kind carries.
    pub fn severity(self) -> Severity {
        match self {
            Kind::Floating => Severity::Info,
            Kind::Tunneling | Kind::Teleport => Severity::Warning,
            Kind::Sunk | Kind::Interpenetration | Kind::CameraLow => Severity::Error,
        }
    }

    fn slot(self) -> usize {
        match self {
            Kind::Interpenetration => 0,
            Kind::Sunk => 1,
            Kind::Tunneling => 2,
            Kind::CameraLow => 3,
            Kind::Teleport => 4,
            Kind::Floating => 5,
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
    /// as tunneling (2 = one body width per tick is the limit).
    pub tunnel_widths: i64,
    /// Anything moving further than this in one tick is a teleport, whatever its
    /// size.
    pub teleport_mm: i64,
    /// Minimum eye height above the ground: near plane plus a margin.
    pub min_eye_mm: i64,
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
            max_findings: 64,
        }
    }
}

/// Findings for one frame, plus what was actually examined.
#[derive(Clone, Debug, Default)]
pub struct Report {
    bodies: u64,
    tested_pairs: u64,
    cross_space_pairs: u64,
    suppressed: u64,
    findings: Vec<Finding>,
}

impl Report {
    /// Bodies examined.
    pub fn bodies(&self) -> u64 {
        self.bodies
    }

    /// Pairs compared for overlap.
    pub fn tested_pairs(&self) -> u64 {
        self.tested_pairs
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

    /// One line, for assertions and logs.
    pub fn summary(&self) -> String {
        if self.findings.is_empty() {
            return format!(
                "clean: {} bodies, {} pairs, {} cross-space pairs skipped",
                self.bodies, self.tested_pairs, self.cross_space_pairs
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
    counts: [u64; 6],
    worst: [i64; 6],
    suppressed: u64,
    pairs: u64,
    cross_space: u64,
}

impl Health {
    /// Fold one frame's report in.
    pub fn observe(&mut self, report: &Report) {
        self.frames += 1;
        self.pairs += report.tested_pairs();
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

/// Run every check over one frame.
pub fn check(bodies: &[Body], camera: Option<&Camera>, config: &CheckConfig) -> Report {
    let mut report = Report {
        bodies: bodies.len() as u64,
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
        let bottom = body.center_mm.y - body.half_mm;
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
            let tunnel_limit = config.tunnel_widths.max(1) * body.half_mm.max(1) * 2;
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
    }

    for (index, a) in bodies.iter().enumerate() {
        for b in &bodies[index + 1..] {
            if a.space != b.space {
                report.cross_space_pairs += 1;
                continue;
            }
            report.tested_pairs += 1;
            let reach = a.half_mm + b.half_mm - config.overlap_eps_mm;
            let dx = (a.center_mm.x - b.center_mm.x).abs();
            if dx >= reach {
                continue;
            }
            let dy = (a.center_mm.y - b.center_mm.y).abs();
            let dz = (a.center_mm.z - b.center_mm.z).abs();
            if dy >= reach || dz >= reach {
                continue;
            }
            // All three axes overlap; the smallest overlap is how deep they
            // interpenetrate and which way they would have to move to separate.
            let depth = (reach - dx).min(reach - dy).min(reach - dz) + config.overlap_eps_mm;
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

    report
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
