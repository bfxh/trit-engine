//! `tests` for `lib.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;

/// Deterministic LCG, same generator the demo uses.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 11
    }

    fn below(&mut self, span: i64) -> i64 {
        (self.next() % span as u64) as i64
    }
}

#[test]
fn touching_boxes_do_not_overlap_but_intersecting_ones_do() {
    let a = Aabb::cube([0, 0, 0], 500);
    assert!(!a.overlaps(&Aabb::cube([1_000, 0, 0], 500)), "faces touch");
    assert!(a.overlaps(&Aabb::cube([999, 0, 0], 500)));
}

#[test]
fn the_grid_finds_every_overlapping_pair_and_no_duplicates() {
    let boxes = [
        Aabb::cube([0, 0, 0], 500),
        Aabb::cube([900, 0, 0], 500),
        Aabb::cube([10_000, 0, 0], 500),
        Aabb::cube([10_400, 0, 0], 500),
        Aabb::cube([0, 900, 0], 500),
    ];
    let mut grid = Grid::new(2_000);
    for b in boxes {
        grid.insert(b);
    }
    let pairs = grid.overlapping_pairs();
    assert_eq!(pairs, vec![(0, 1), (0, 4), (1, 4), (2, 3)]);
    // Candidate list has no duplicates either.
    let candidates = grid.pairs();
    let mut deduped = candidates.clone();
    deduped.dedup();
    assert_eq!(candidates, deduped);
}

#[test]
fn the_grid_never_misses_a_pair_that_the_naive_loop_finds() {
    // Deterministic scatter: a corner of the LCG is a fine stand-in for a
    // scene, and the point is the two answers must agree exactly.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        (state >> 33) as i64 % 40_000
    };
    let boxes: Vec<Aabb> = (0..200)
        .map(|_| Aabb::cube([next(), next(), next()], 600))
        .collect();
    let mut grid = Grid::new(3_000);
    for b in &boxes {
        grid.insert(*b);
    }
    let mut naive = Vec::new();
    for (i, a) in boxes.iter().enumerate() {
        for (j, b) in boxes.iter().enumerate().skip(i + 1) {
            if a.overlaps(b) {
                naive.push((i as u32, j as u32));
            }
        }
    }
    assert_eq!(grid.overlapping_pairs(), naive);
}

#[test]
fn a_query_returns_only_boxes_it_touches() {
    let mut grid = Grid::new(1_000);
    let far = grid.insert(Aabb::cube([50_000, 0, 0], 500));
    let near = grid.insert(Aabb::cube([0, 0, 0], 500));
    let hits = grid.query(Aabb::cube([100, 0, 0], 100));
    assert_eq!(hits, vec![near]);
    assert!(!hits.contains(&far));
}

#[test]
fn a_box_in_front_is_visible_and_one_behind_is_not() {
    let frustum = Frustum::at_origin(0.0, 0.0, 60.0, 16.0 / 9.0, 0.15, 200.0);
    assert!(frustum.visible(&AabbM::cube([0.0, 0.0, 10.0], 1.0)));
    assert!(!frustum.visible(&AabbM::cube([0.0, 0.0, -10.0], 1.0)));
    assert!(!frustum.visible(&AabbM::cube([0.0, 0.0, 400.0], 1.0)));
}

#[test]
fn a_box_just_outside_the_side_is_culled() {
    let frustum = Frustum::at_origin(0.0, 0.0, 60.0, 1.0, 0.15, 200.0);
    // At 10 m the half width is 10 * tan(30°) ≈ 5.77 m; put it at 30 m.
    assert!(frustum.visible(&AabbM::cube([5.0, 0.0, 10.0], 0.2)));
    assert!(!frustum.visible(&AabbM::cube([30.0, 0.0, 10.0], 0.2)));
}

#[test]
fn a_box_straddling_two_planes_is_kept_not_culled() {
    // Diagonally off the corner: outside left *and* bottom, but no single
    // plane has all eight corners outside it. Conservative means keep.
    let frustum = Frustum::at_origin(0.0, 0.0, 60.0, 1.0, 0.15, 200.0);
    assert!(frustum.visible(&AabbM::cube([10.0, -10.0, 10.0], 8.0)));
}

#[test]
fn a_ray_hits_the_near_face() {
    let box_ahead = Aabb::cube([0, 0, 1_000], 100);
    let ray = Ray::new([0, 0, 0], [0.0, 0.0, 1.0]);
    assert_eq!(ray.hit(&box_ahead), Some(900.0));

    let behind = Ray::new([0, 0, 0], [0.0, 0.0, -1.0]);
    assert_eq!(behind.hit(&box_ahead), None);
}

#[test]
fn a_ray_that_misses_returns_none_and_an_inside_origin_returns_zero() {
    let box_ahead = Aabb::cube([0, 0, 1_000], 100);
    let beside = Ray::new([500, 0, 0], [0.0, 0.0, 1.0]);
    assert_eq!(beside.hit(&box_ahead), None);

    let inside = Ray::new([0, 0, 1_000], [0.0, 0.0, 1.0]);
    assert_eq!(inside.hit(&box_ahead), Some(0.0));
}

#[test]
fn a_fast_body_crosses_a_thin_wall_between_two_ticks() {
    // 20 mm body, 200 mm of travel, 20 mm wall: at both ends of the tick the
    // body is clear of the wall, and only the swept volume sees the crossing.
    let body = Aabb::cube([0, 0, -100], 10);
    let wall = Aabb::new([-1_000, -1_000, 0], [1_000, 1_000, 20]);
    assert!(!body.overlaps(&wall));
    let moved = Aabb::cube([0, 0, 100], 10);
    assert!(!moved.overlaps(&wall));

    let toi = sweep_toi(&body, [0, 0, 200], &wall).expect("must hit the wall");
    assert!((toi - 0.45).abs() < 1e-4, "toi {toi}");

    let beside = sweep_toi(&Aabb::cube([5_000, 0, -100], 10), [0, 0, 200], &wall);
    assert_eq!(beside, None);
}

#[test]
fn penetration_is_the_cheapest_axis_and_clear_resets_ids() {
    let a = Aabb::cube([0, 0, 0], 500);
    assert_eq!(a.penetration(&Aabb::cube([120, 0, 0], 500)), 880);
    assert_eq!(a.penetration(&Aabb::cube([1_000, 0, 0], 500)), 0);
    assert!(a.penetration(&Aabb::cube([2_000, 0, 0], 500)) < 0);

    let mut grid = Grid::new(2_000);
    grid.insert(Aabb::cube([0, 0, 0], 500));
    grid.insert(Aabb::cube([600, 0, 0], 500));
    let before = grid.overlapping_pairs();
    grid.clear();
    assert!(grid.is_empty());
    assert_eq!(grid.occupied_cells(), 0);
    assert_eq!(grid.bounds(), None);
    // Same scene rebuilt after a clear must give the same ids and pairs.
    let id = grid.insert(Aabb::cube([0, 0, 0], 500));
    assert_eq!(id, 0);
    grid.insert(Aabb::cube([600, 0, 0], 500));
    assert_eq!(grid.overlapping_pairs(), before);
}

#[test]
fn the_grid_raycast_finds_the_same_nearest_box_as_testing_everything() {
    let mut rng = Lcg(0x1a2b_3c4d);
    let boxes: Vec<Aabb> = (0..500)
        .map(|_| {
            Aabb::cube(
                [
                    rng.below(40_000) - 20_000,
                    rng.below(40_000) - 20_000,
                    rng.below(40_000) - 20_000,
                ],
                200 + rng.below(800),
            )
        })
        .collect();
    let mut grid = Grid::new(2_000);
    for &b in &boxes {
        grid.insert(b);
    }

    for _ in 0..40 {
        let origin = [
            rng.below(40_000) - 20_000,
            rng.below(40_000) - 20_000,
            rng.below(40_000) - 20_000,
        ];
        let target = [
            rng.below(40_000) - 20_000,
            rng.below(40_000) - 20_000,
            rng.below(40_000) - 20_000,
        ];
        let ray = Ray::through(origin, target);

        let brute = boxes
            .iter()
            .enumerate()
            .filter_map(|(id, b)| ray.hit(b).map(|t| (id as u32, t)))
            .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        let walked = grid.raycast(&ray, 1e9);
        match (brute, walked) {
            (None, None) => {}
            (Some((id, t)), Some((hit_id, hit_t))) => {
                assert!((hit_t - t).abs() < 1e-2, "t {hit_t} vs {t}");
                assert_eq!(hit_id, id);
            }
            (brute, walked) => panic!("brute {brute:?} vs grid {walked:?}"),
        }
    }
}

#[test]
fn a_ray_from_outside_the_grid_still_enters_it() {
    let mut grid = Grid::new(1_000);
    let id = grid.insert(Aabb::cube([0, 0, 0], 500));

    let from_left = Ray::new([-5_000, 0, 0], [1.0, 0.0, 0.0]);
    let (hit, t) = grid.raycast(&from_left, 10_000.0).expect("enters the grid");
    assert_eq!(hit, id);
    assert!((t - 4_500.0).abs() < 1e-3, "t = {t}");

    // The same ray, but stopping before the box, must not hit.
    assert!(grid.raycast(&from_left, 4_000.0).is_none());
    // A ray that misses the grid entirely.
    let away = Ray::new([-5_000, 0, 0], [0.0, 1.0, 0.0]);
    assert!(grid.raycast(&away, 10_000.0).is_none());
}

#[test]
fn yaw_rotates_what_is_visible() {
    // 45° off the forward axis: outside a 60° cone (half angle 30°), inside
    // once the camera turns to face it.
    let diagonal = AabbM::cube([30.0, 0.0, 30.0], 0.5);
    assert!(!Frustum::at_origin(0.0, 0.0, 60.0, 1.0, 0.15, 200.0).visible(&diagonal));
    assert!(Frustum::at_origin(45.0, 0.0, 60.0, 1.0, 0.15, 200.0).visible(&diagonal));
}

#[test]
fn grid_update_matches_a_fresh_rebuild_and_keeps_bounds_tight() {
    let mut grid = Grid::new(500);
    let mut boxes = vec![
        Aabb::cube([0, 0, 0], 100),
        Aabb::cube([900, 0, 0], 100),
        Aabb::cube([4_000, 0, 0], 100),
        Aabb::cube([0, 0, 0], 300),
    ];
    for &b in &boxes {
        grid.insert(b);
    }
    // Move the far box right onto the first two: old cells must be vacated
    // and the new cells must return it for queries.
    boxes[2] = Aabb::cube([400, 0, 0], 100);
    assert!(grid.update(2, boxes[2]));
    assert!(!grid.update(2, boxes[2]), "identical box is a no-op");
    assert!(!grid.update(99, boxes[2]), "unknown id is rejected");
    assert_eq!(grid.query(Aabb::cube([400, 0, 0], 10)), vec![2]);
    assert!(grid.query(Aabb::cube([4_000, 0, 0], 10)).is_empty());
    let mut rebuilt = Grid::new(500);
    for &b in &boxes {
        rebuilt.insert(b);
    }
    assert_eq!(grid.pairs(), rebuilt.pairs());
    assert_eq!(grid.overlapping_pairs(), rebuilt.overlapping_pairs());
    assert_eq!(grid.bounds(), rebuilt.bounds());
    // Shrinking the extreme box pulls the bounds back in.
    boxes[2] = Aabb::cube([0, 0, 0], 50);
    assert!(grid.update(2, boxes[2]));
    let expected = boxes.iter().copied().reduce(|a, b| a.union(&b));
    assert_eq!(grid.bounds(), expected);
    // A raycast still works after the patch: box 3 is the widest at the origin.
    let ray = Ray::new([-1_000, 0, 0], [1.0, 0.0, 0.0]);
    assert_eq!(grid.raycast(&ray, 20_000.0).map(|(id, _)| id), Some(3));
}
