//! More than one scene at a time: streamed levels, interiors, a menu behind the
//! game, several zones loaded around the player.
//!
//! A single-scene checker lies in three specific ways once there are several of
//! them loaded, and each way is a real bug a streamed world will hit:
//!
//! - **Across a seam.** Two scenes have their own origins; each is internally
//!   clean, and a prop from level A still pokes through a wall of level B. The
//!   single-scene pass cannot see it because it never compares across spaces.
//! - **The same id twice.** Two streamed levels that both name their first chair
//!   `1`. Merged into one instance list, one of them silently wins.
//! - **A hop.** A body leaves scene A and appears in scene B carrying A's
//!   previous position. Motion checks then measure a displacement between two
//!   coordinate systems: an invented 80 m teleport, or a `pass-through` through
//!   nothing.
//!
//! So `World` keeps the scenes apart, checks each one in its own space, and adds
//! the three checks that only exist between scenes. Per-scene results are cached
//! and only recomputed when the scene is marked dirty, which is what a streamed
//! world actually does: eight levels loaded, one of them moving.
//!
//! ```text
//! let mut world = World::new(CheckConfig::default());
//! world.add(Scene::new(1, Point::ZERO).with_bodies(bodies_a));
//! world.add(Scene::new(2, Point::new(60_000, 0, 0)).with_bodies(bodies_b));
//! world.scene_mut(1).expect("scene").mark_dirty();
//! let report = world.check();
//! debug_assert!(report.is_clean(), "{}", report.summary());
//! ```

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use trit_spatial::{Aabb, Grid};

use crate::{check_with, Body, Camera, CheckConfig, Point, Report, Severity, StaticBody};

/// One loaded scene: its own reference space, its own origin in world millimetres.
#[derive(Clone, Debug)]
pub struct Scene {
    /// Reference space the bodies are expressed in; also the scene's key.
    pub space: u64,
    /// Where this scene's origin sits in the world, millimetres. Scene-local
    /// positions plus this offset are what cross-scene checks compare.
    pub origin_mm: Point,
    /// Bodies, in scene-local millimetres.
    pub bodies: Vec<Body>,
    /// Level geometry, in scene-local millimetres. Rooms and walls belong to the
    /// level that streamed them in, so they live in the scene rather than in one
    /// global list.
    pub statics: Vec<StaticBody>,
    /// Camera, in scene-local millimetres, when this scene owns one.
    pub camera: Option<Camera>,
    /// Disabled scenes are skipped entirely: not checked, not compared.
    pub enabled: bool,
    /// Whether the cached report is stale. Set by whoever moves the scene.
    pub dirty: bool,
    cached: Report,
    bounds: Option<Aabb>,
}

impl Scene {
    /// An empty scene at `origin_mm`.
    pub fn new(space: u64, origin_mm: Point) -> Self {
        Self {
            space,
            origin_mm,
            bodies: Vec::new(),
            statics: Vec::new(),
            camera: None,
            enabled: true,
            dirty: true,
            cached: Report::default(),
            bounds: None,
        }
    }

    /// Attach bodies.
    pub fn with_bodies(mut self, bodies: Vec<Body>) -> Self {
        self.bodies = bodies;
        self
    }

    /// Attach the level geometry this scene streamed in.
    pub fn with_statics(mut self, statics: Vec<StaticBody>) -> Self {
        self.statics = statics;
        self
    }

    /// Replace the geometry and mark the scene dirty in one step.
    pub fn set_statics(&mut self, statics: Vec<StaticBody>) {
        self.statics = statics;
        self.mark_dirty();
    }

    /// Attach the scene's camera (in scene-local millimetres).
    pub fn with_camera(mut self, camera: Camera) -> Self {
        self.camera = Some(camera);
        self
    }

    /// Replace the body list and mark the scene dirty in one step.
    ///
    /// Two calls that must not be forgotten separately: assigning `bodies` and
    /// forgetting `mark_dirty` leaves a stale report that still says "clean".
    /// Use this from a frame loop; `mark_dirty` stays public for camera-only
    /// changes.
    pub fn set_bodies(&mut self, bodies: Vec<Body>) {
        self.bodies = bodies;
        self.mark_dirty();
    }

    /// Mark the cached per-scene report stale. Call it whenever bodies or the
    /// camera moved.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
        self.bounds = None;
    }

    /// World-space bounds of every body in the scene, cached until the next
    /// `mark_dirty`. An empty scene has a degenerate box at its origin, which
    /// only overlaps another scene that contains that exact point.
    fn bounds_or_compute(&self) -> Aabb {
        if let Some(bounds) = self.bounds {
            return bounds;
        }
        let mut bounds: Option<Aabb> = None;
        for body in &self.bodies {
            let boxed = self.world_box(body);
            bounds = Some(match bounds {
                Some(known) => known.union(&boxed),
                None => boxed,
            });
        }
        bounds.unwrap_or_else(|| {
            Aabb::new(
                [self.origin_mm.x, self.origin_mm.y, self.origin_mm.z],
                [self.origin_mm.x, self.origin_mm.y, self.origin_mm.z],
            )
        })
    }

    /// The last report computed for this scene (empty until `World::check`).
    pub fn report(&self) -> &Report {
        &self.cached
    }

    /// World-space box of one body.
    fn world_box(&self, body: &Body) -> Aabb {
        Aabb::cube(
            [
                body.center_mm.x + self.origin_mm.x,
                body.center_mm.y + self.origin_mm.y,
                body.center_mm.z + self.origin_mm.z,
            ],
            body.half_mm.max(0),
        )
    }
}

/// A problem that only exists because there is more than one scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldKind {
    /// Two bodies from different scenes share world volume.
    GhostOverlap,
    /// The same body id is used by two enabled scenes.
    DuplicateId,
    /// A body changed scene between frames; its previous position belongs to the
    /// other scene's coordinates and is ignored for motion checks.
    SceneHop,
}

impl WorldKind {
    /// Every kind, in report order.
    pub const ALL: [WorldKind; 3] = [
        WorldKind::GhostOverlap,
        WorldKind::DuplicateId,
        WorldKind::SceneHop,
    ];

    /// Short name for tables and logs.
    pub fn name(self) -> &'static str {
        match self {
            WorldKind::GhostOverlap => "ghost-overlap",
            WorldKind::DuplicateId => "duplicate-id",
            WorldKind::SceneHop => "scene-hop",
        }
    }

    /// Severity this kind carries. A hop is normal streaming, so it is `Info`;
    /// what would be wrong is using the old position, and that is what the hop
    /// suppresses.
    pub fn severity(self) -> Severity {
        match self {
            WorldKind::GhostOverlap | WorldKind::DuplicateId => Severity::Error,
            WorldKind::SceneHop => Severity::Info,
        }
    }
}

/// One cross-scene finding.
#[derive(Clone, Copy, Debug)]
pub struct WorldFinding {
    /// What was detected.
    pub kind: WorldKind,
    /// How bad it is.
    pub severity: Severity,
    /// Scene the body belongs to.
    pub scene: u64,
    /// Body id.
    pub id: u64,
    /// The other scene, for `GhostOverlap` and `DuplicateId`.
    pub other_scene: Option<u64>,
    /// The other body, for `GhostOverlap`.
    pub other: Option<u64>,
    /// Overlap depth in millimetres for `GhostOverlap`; 0 otherwise.
    pub amount_mm: i64,
}

/// What one `World::check` found.
#[derive(Clone, Debug, Default)]
pub struct WorldReport {
    per_scene: Vec<(u64, Report)>,
    findings: Vec<WorldFinding>,
    dirty: usize,
    active: usize,
    hops: u64,
    cross_pairs: u64,
}

impl WorldReport {
    /// Report for one scene, if it was enabled.
    pub fn scene(&self, space: u64) -> Option<&Report> {
        self.per_scene
            .iter()
            .find(|(id, _)| *id == space)
            .map(|(_, report)| report)
    }

    /// Every enabled scene's report, in insertion order.
    pub fn scenes(&self) -> &[(u64, Report)] {
        &self.per_scene
    }

    /// Cross-scene findings.
    pub fn findings(&self) -> &[WorldFinding] {
        &self.findings
    }

    /// Count of one cross-scene kind.
    pub fn count(&self, kind: WorldKind) -> usize {
        self.findings.iter().filter(|f| f.kind == kind).count()
    }

    /// Scenes re-checked this call.
    pub fn dirty_scenes(&self) -> usize {
        self.dirty
    }

    /// Scenes enabled this call.
    pub fn active_scenes(&self) -> usize {
        self.active
    }

    /// Scene changes seen this call.
    pub fn hops(&self) -> u64 {
        self.hops
    }

    /// Cross-scene body pairs handed to the narrow phase.
    pub fn cross_pairs(&self) -> u64 {
        self.cross_pairs
    }

    /// True when no enabled scene has a warning and no cross-scene finding is a
    /// warning or worse.
    pub fn is_clean(&self) -> bool {
        let scenes_clean = self.per_scene.iter().all(|(_, report)| report.is_clean());
        let cross_clean = !self
            .findings
            .iter()
            .any(|f| f.severity >= Severity::Warning);
        scenes_clean && cross_clean
    }

    /// One line: scene count, dirty count, and the cross-scene kinds that fired.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "{} scenes active, {} re-checked, {} cross pairs, {} hops",
            self.active, self.dirty, self.cross_pairs, self.hops
        );
        if self.findings.is_empty() {
            text.push_str(": clean");
            return text;
        }
        for kind in WorldKind::ALL {
            let count = self.count(kind);
            if count > 0 {
                let _ = write!(text, ", {} x{count}", kind.name());
            }
        }
        text
    }
}

/// Several loaded scenes, each in its own space, plus the checks that span them.
#[derive(Clone, Debug)]
pub struct World {
    scenes: Vec<Scene>,
    config: CheckConfig,
    grid: Grid,
    last_space: HashMap<u64, u64>,
}

/// Overlaps between two scenes that already share world volume, as
/// `(id_a, id_b, depth)`.
///
/// Small scenes are compared directly; large ones go through a reused grid so the
/// cost tracks the boxes in the overlap region, not the whole level.
fn compare_pair(
    grid: &mut Grid,
    config: &CheckConfig,
    a: &Scene,
    b: &Scene,
    report: &mut WorldReport,
) -> Vec<(u64, u64, i64)> {
    let mut found = Vec::new();
    const DIRECT: usize = 4_096;
    if a.bodies.len() * b.bodies.len() <= DIRECT {
        for body_a in &a.bodies {
            let box_a = a.world_box(body_a);
            for body_b in &b.bodies {
                report.cross_pairs += 1;
                let depth = box_a.penetration(&b.world_box(body_b));
                if depth > config.overlap_eps_mm {
                    found.push((body_a.id, body_b.id, depth));
                }
            }
        }
        return found;
    }

    grid.clear();
    for body in &a.bodies {
        grid.insert(a.world_box(body));
    }
    let a_count = a.bodies.len();
    for body in &b.bodies {
        grid.insert(b.world_box(body));
    }
    for (index_a, index_b) in grid.pairs() {
        let (index_a, index_b) = (index_a as usize, index_b as usize);
        // A first, then B: a cross pair has one index on each side.
        if index_a >= a_count || index_b < a_count {
            continue;
        }
        report.cross_pairs += 1;
        let depth = grid
            .get(index_a as u32)
            .expect("id")
            .penetration(&grid.get(index_b as u32).expect("id"));
        if depth > config.overlap_eps_mm {
            found.push((a.bodies[index_a].id, b.bodies[index_b - a_count].id, depth));
        }
    }
    found
}

impl World {
    /// An empty world. The config is shared by every scene.
    pub fn new(config: CheckConfig) -> Self {
        Self {
            scenes: Vec::new(),
            config,
            // One cell size for the cross-scene broad phase; it is rebuilt every
            // call and resized on insert, so this is only the initial guess.
            grid: Grid::new(2_000),
            last_space: HashMap::new(),
        }
    }

    /// Load a scene. A world holds at most one scene per space, so loading the
    /// same space twice swaps the scene in place instead of stacking a duplicate.
    pub fn add(&mut self, scene: Scene) {
        if let Some(slot) = self
            .scenes
            .iter_mut()
            .find(|slot| slot.space == scene.space)
        {
            *slot = scene;
            return;
        }
        self.scenes.push(scene);
    }

    /// Unload a scene, as streaming does when a level leaves the bubble.
    ///
    /// The id→space memory is kept, so re-entering the level later is a hop
    /// rather than a teleport.
    pub fn remove(&mut self, space: u64) -> Option<Scene> {
        let index = self.scenes.iter().position(|scene| scene.space == space)?;
        Some(self.scenes.remove(index))
    }

    /// A scene by space id.
    pub fn scene(&self, space: u64) -> Option<&Scene> {
        self.scenes.iter().find(|scene| scene.space == space)
    }

    /// A scene by space id.
    pub fn scene_mut(&mut self, space: u64) -> Option<&mut Scene> {
        self.scenes.iter_mut().find(|scene| scene.space == space)
    }

    /// Every scene.
    pub fn scenes(&self) -> &[Scene] {
        &self.scenes
    }

    /// The shared config.
    pub fn config(&self) -> &CheckConfig {
        &self.config
    }

    /// Replace the config; every scene is re-checked next call.
    pub fn set_config(&mut self, config: CheckConfig) {
        self.config = config;
        for scene in &mut self.scenes {
            scene.dirty = true;
        }
    }

    /// Check every enabled scene and everything that spans scenes.
    ///
    /// Cached per-scene reports are reused unless the scene is dirty. The
    /// cross-scene pass is rebuilt from the current positions every call: it
    /// depends on all scenes at once, so there is nothing to reuse.
    pub fn check(&mut self) -> WorldReport {
        let mut report = WorldReport::default();

        // Which scene each id is in now, and which ids moved between scenes.
        let mut now_space: BTreeMap<u64, u64> = BTreeMap::new();
        let mut duplicated: HashSet<u64> = HashSet::new();
        let mut live_bodies = 0usize;
        for scene in self.scenes.iter().filter(|scene| scene.enabled) {
            live_bodies += scene.bodies.len();
            for body in &scene.bodies {
                if now_space.insert(body.id, scene.space).is_some() {
                    duplicated.insert(body.id);
                }
            }
        }
        let mut hopped: HashSet<u64> = HashSet::new();
        for (&id, &space) in &now_space {
            if duplicated.contains(&id) {
                continue;
            }
            if let Some(&before) = self.last_space.get(&id) {
                if before != space {
                    hopped.insert(id);
                }
            }
        }
        for scene in self.scenes.iter().filter(|scene| scene.enabled) {
            for body in &scene.bodies {
                if hopped.contains(&body.id) {
                    report.findings.push(WorldFinding {
                        kind: WorldKind::SceneHop,
                        severity: WorldKind::SceneHop.severity(),
                        scene: scene.space,
                        id: body.id,
                        other_scene: self.last_space.get(&body.id).copied(),
                        other: None,
                        amount_mm: 0,
                    });
                }
            }
        }
        report.hops = hopped.len() as u64;

        // Same id in two scenes: one finding per extra scene, so a three-way
        // clash reports twice rather than disappearing behind the first pair.
        for &id in now_space.keys() {
            if !duplicated.contains(&id) {
                continue;
            }
            let mut spaces: Vec<u64> = self
                .scenes
                .iter()
                .filter(|scene| scene.enabled && scene.bodies.iter().any(|b| b.id == id))
                .map(|scene| scene.space)
                .collect();
            spaces.sort_unstable();
            for pair in spaces.windows(2) {
                report.findings.push(WorldFinding {
                    kind: WorldKind::DuplicateId,
                    severity: WorldKind::DuplicateId.severity(),
                    scene: pair[0],
                    id,
                    other_scene: Some(pair[1]),
                    other: None,
                    amount_mm: 0,
                });
            }
        }

        // Per-scene checks. A hopped body's previous position is in another
        // scene's coordinates; drop it rather than reporting a fake displacement.
        for scene in self.scenes.iter_mut().filter(|scene| scene.enabled) {
            report.active += 1;
            if !scene.dirty {
                report.per_scene.push((scene.space, scene.cached.clone()));
                continue;
            }
            let bodies: Cow<'_, [Body]> = if scene.bodies.iter().any(|b| hopped.contains(&b.id)) {
                Cow::Owned(
                    scene
                        .bodies
                        .iter()
                        .map(|body| {
                            let mut body = *body;
                            if hopped.contains(&body.id) {
                                body.prev_center_mm = None;
                            }
                            body
                        })
                        .collect::<Vec<_>>(),
                )
            } else {
                Cow::Borrowed(&scene.bodies)
            };
            let fresh = check_with(&bodies, &scene.statics, scene.camera.as_ref(), &self.config);
            scene.cached = fresh.clone();
            scene.dirty = false;
            report.dirty += 1;
            report.per_scene.push((scene.space, fresh));
        }

        // Cross-scene broad phase, two levels: scene bounds first, then bodies
        // only inside the pairs of scenes that actually overlap in the world.
        //
        // The first level is what makes streamed levels affordable: eight 50 m
        // zones 60 m apart have 28 disjoint bound pairs, so a frame that moves
        // one zone pays 28 box tests instead of 4 000 hash inserts. The second
        // level only runs where two scenes really are on top of each other (a
        // menu behind the game, a level being swapped in).
        let mut ghost: Vec<((u64, u64, u64, u64), i64)> = Vec::new();
        // The grid is taken out of `self` for the duration of the loop so the
        // scene list can stay borrowed immutably.
        let mut grid = std::mem::replace(&mut self.grid, Grid::new(2_000));
        let config = self.config;
        for (i, a) in self.scenes.iter().enumerate() {
            if !a.enabled {
                continue;
            }
            let a_bounds = a.bounds_or_compute();
            for b in &self.scenes[i + 1..] {
                if !b.enabled {
                    continue;
                }
                let b_bounds = b.bounds_or_compute();
                if !a_bounds.overlaps(&b_bounds) {
                    continue;
                }
                let depth = compare_pair(&mut grid, &config, a, b, &mut report);
                for (id_a, id_b, depth) in depth {
                    ghost.push(((a.space, id_a, b.space, id_b), depth));
                }
            }
        }
        self.grid = grid;
        ghost.sort_unstable();
        for ((scene_a, id_a, scene_b, id_b), depth) in ghost {
            report.findings.push(WorldFinding {
                kind: WorldKind::GhostOverlap,
                severity: WorldKind::GhostOverlap.severity(),
                scene: scene_a,
                id: id_a,
                other_scene: Some(scene_b),
                other: Some(id_b),
                amount_mm: depth,
            });
        }
        // Remember where every id lives, including ids whose scene was unloaded
        // this frame: coming back to a level must read as a hop, not as a 60 m
        // teleport from a stale position. The map is pruned when it outgrows the
        // live world, so streaming many levels does not leak.
        self.last_space
            .extend(now_space.iter().map(|(&id, &space)| (id, space)));
        let live_cap = 4 * live_bodies.max(1_024);
        if self.last_space.len() > live_cap {
            self.last_space.retain(|id, _| now_space.contains_key(id));
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Body, Camera, CheckConfig, Kind, Point};

    fn body(id: u64, space: u64, x: i64, half: i64) -> Body {
        Body::new(id, space, Point::new(x, half, 0), half)
    }

    fn camera(space: u64) -> Camera {
        Camera {
            space,
            eye_mm: Point::new(0, 4_000, 0),
        }
    }

    /// One scene with `count` bodies in a row, all resting on the ground. Ids are
    /// unique per scene, so eight of these are eight independent levels.
    fn scene(space: u64, origin_x: i64, count: u64) -> Scene {
        let bodies = (0..count)
            .map(|i| body(space * 1_000 + i + 1, space, i as i64 * 2_000, 500))
            .collect();
        Scene::new(space, Point::new(origin_x, 0, 0))
            .with_bodies(bodies)
            .with_camera(camera(space))
    }

    #[test]
    fn static_scenes_are_not_rechecked_and_a_dirty_one_is() {
        let mut world = World::new(CheckConfig::default());
        for index in 0..8u64 {
            world.add(scene(index + 1, index as i64 * 60_000, 20));
        }

        let first = world.check();
        assert_eq!(first.active_scenes(), 8);
        assert_eq!(first.dirty_scenes(), 8);
        assert!(first.is_clean(), "{}", first.summary());

        let second = world.check();
        assert_eq!(second.dirty_scenes(), 0, "nothing moved, nothing to redo");
        assert!(second.is_clean());

        world.scene_mut(3).expect("scene").mark_dirty();
        let third = world.check();
        assert_eq!(third.dirty_scenes(), 1);
        assert_eq!(third.active_scenes(), 8);
    }

    #[test]
    fn loading_the_same_space_twice_replaces_it_and_unload_drops_it() {
        let mut world = World::new(CheckConfig::default());
        world.add(scene(1, 0, 4));
        world.add(scene(2, 60_000, 4));
        // Streaming reloads level 1: still two scenes, not three.
        world.add(scene(1, 0, 6));
        assert_eq!(world.scenes().len(), 2);
        assert_eq!(world.scene(1).expect("scene").bodies.len(), 6);

        let report = world.check();
        assert_eq!(report.active_scenes(), 2);
        assert!(report.is_clean(), "{}", report.summary());

        let unloaded = world.remove(1).expect("scene");
        assert_eq!(unloaded.space, 1);
        assert!(world.scene(1).is_none());
        assert!(world.remove(1).is_none());
        assert_eq!(world.check().active_scenes(), 1);
    }

    #[test]
    fn coming_back_to_an_unloaded_level_is_a_hop_not_a_teleport() {
        let mut world = World::new(CheckConfig::default());
        world.add(Scene::new(1, Point::ZERO).with_bodies(vec![body(1, 1, 0, 500)]));
        assert!(world.check().is_clean());

        world.remove(1).expect("scene");
        assert_eq!(world.check().active_scenes(), 0);

        // The same id shows up in another level: a hop, and no stale position left
        // behind to be read as a 60 m teleport.
        world.add(Scene::new(2, Point::new(60_000, 0, 0)).with_bodies(vec![body(1, 2, 0, 500)]));
        let report = world.check();
        assert_eq!(report.hops(), 1, "{}", report.summary());
        assert_eq!(report.scenes()[0].1.count(Kind::Teleport), 0);
    }

    #[test]
    fn a_body_poking_into_the_next_scene_is_a_ghost_overlap() {
        // Scene 2 starts 900 mm to the right of scene 1's origin, and both have a
        // 1 m cube at their own origin: 100 mm of world volume is shared.
        let mut world = World::new(CheckConfig::default());
        world.add(Scene::new(1, Point::ZERO).with_bodies(vec![body(1, 1, 0, 500)]));
        world.add(Scene::new(2, Point::new(900, 0, 0)).with_bodies(vec![body(2, 2, 0, 500)]));

        let report = world.check();
        assert_eq!(
            report.count(WorldKind::GhostOverlap),
            1,
            "{}",
            report.summary()
        );
        let finding = report
            .findings()
            .iter()
            .find(|f| f.kind == WorldKind::GhostOverlap)
            .expect("finding");
        assert_eq!(finding.amount_mm, 100);
        assert_eq!(finding.scene, 1);
        assert_eq!(finding.other_scene, Some(2));
        assert!(!report.is_clean());

        // Pull scene 2 100 mm further out and the same two scenes are clean.
        world.scene_mut(2).expect("scene").origin_mm = Point::new(1_000, 0, 0);
        world.scene_mut(2).expect("scene").mark_dirty();
        assert!(world.check().is_clean());
    }

    #[test]
    fn a_disabled_scene_is_neither_checked_nor_compared() {
        let mut world = World::new(CheckConfig::default());
        world.add(Scene::new(1, Point::ZERO).with_bodies(vec![body(1, 1, 0, 500)]));
        let mut hidden = Scene::new(2, Point::new(400, 0, 0)).with_bodies(vec![body(2, 2, 0, 500)]);
        hidden.enabled = false;
        world.add(hidden);

        let report = world.check();
        assert_eq!(report.active_scenes(), 1);
        assert_eq!(report.count(WorldKind::GhostOverlap), 0);
        assert!(report.scene(2).is_none());
    }

    #[test]
    fn the_same_id_in_two_scenes_is_a_duplicate() {
        let shared =
            |space: u64| Scene::new(space, Point::ZERO).with_bodies(vec![body(7, space, 0, 500)]);
        let mut world = World::new(CheckConfig::default());
        world.add(shared(1));
        world.add(shared(2));

        let report = world.check();
        assert_eq!(
            report.count(WorldKind::DuplicateId),
            1,
            "{}",
            report.summary()
        );
        assert!(!report.is_clean());
    }

    #[test]
    fn a_hop_drops_the_previous_position_instead_of_inventing_a_teleport() {
        let mut world = World::new(CheckConfig::default());
        world.add(Scene::new(1, Point::ZERO).with_bodies(vec![body(9, 1, 0, 500)]));
        world.add(Scene::new(2, Point::new(60_000, 0, 0)));
        assert!(world.check().is_clean());

        // The body leaves scene 1 and lands in scene 2 carrying scene 1's
        // previous position, 80 m away in the old coordinates.
        let leaving =
            Body::new(9, 2, Point::new(0, 500, 0), 500).moved_from(Point::new(-80_000, 500, 0));
        world.scene_mut(1).expect("scene").bodies.clear();
        world.scene_mut(1).expect("scene").mark_dirty();
        {
            let target = world.scene_mut(2).expect("scene");
            target.bodies = vec![leaving];
            target.mark_dirty();
        }

        let report = world.check();
        assert_eq!(report.count(WorldKind::SceneHop), 1, "{}", report.summary());
        assert_eq!(report.hops(), 1);
        let scene_two = report.scene(2).expect("scene 2");
        assert_eq!(
            scene_two.count(Kind::Teleport),
            0,
            "cross-space delta must not be a teleport"
        );
        assert_eq!(scene_two.count(Kind::Tunneling), 0);
        assert!(report.is_clean(), "a hop is information, not a defect");

        // Without the hop the same numbers are a teleport, which is the bug the
        // suppression exists to avoid.
        let mut naive = World::new(CheckConfig::default());
        naive.add(Scene::new(2, Point::new(60_000, 0, 0)).with_bodies(vec![leaving]));
        let naive_report = naive.check();
        assert_eq!(
            naive_report.scene(2).expect("scene").count(Kind::Teleport),
            1
        );
    }
}
