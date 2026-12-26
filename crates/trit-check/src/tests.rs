//! `tests` for `lib.rs`, split out in round 106: same tests,
//! same module path, the production file stays readable.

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
    Body::new(id, 1, Point::new(x, y, z), radius).with_capsule(Capsule::new(radius, half_height))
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
    let body = Body::new(1, 1, Point::new(0, 500, 100), 10).moved_from(Point::new(0, 500, -100));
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
    let alone = Body::new(3, 1, Point::new(20_000, 500, 0), 10).moved_from(Point::new(0, 500, 0));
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
