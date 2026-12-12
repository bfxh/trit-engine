//! The checker reads a static capsule as a rounded shape, not just its envelope.

use trit_check::{check_with, Body, CheckConfig, Kind, Point, StaticBody};
use trit_spatial::{Aabb, Capsule};

fn capsule_wall() -> StaticBody {
    StaticBody::new_capsule(9, 1, Point::new(0, 0, 0), Capsule::new(100, 100))
}

#[test]
fn a_box_in_the_envelope_corner_is_not_a_static_overlap() {
    // x spans 70..90, y spans 195..215: inside [-100, 100] x [-200, 200],
    // outside the sphere by sqrt(70^2 + 95^2) = 118 mm.
    let body = Body::new_box(1, 1, Point::new(80, 205, 0), [10, 10, 10]);
    let report = check_with(&[body], &[capsule_wall()], None, &CheckConfig::default());
    assert_eq!(report.count(Kind::StaticOverlap), 0, "{}", report.summary());
    assert_eq!(report.static_pairs(), 1, "the pair was tested");
}

#[test]
fn a_box_that_reaches_the_cylinder_is_a_static_overlap() {
    let body = Body::new_box(1, 1, Point::new(80, 100, 0), [10, 10, 10]);
    let report = check_with(&[body], &[capsule_wall()], None, &CheckConfig::default());
    assert_eq!(report.count(Kind::StaticOverlap), 1, "{}", report.summary());
    let finding = report
        .findings()
        .iter()
        .find(|finding| finding.kind == Kind::StaticOverlap)
        .expect("static overlap");
    assert_eq!(finding.other, Some(9));
    assert_eq!(finding.amount_mm, 30, "radius 100 minus the 70 mm gap");
}

#[test]
fn a_box_that_crossed_a_static_capsule_is_reported() {
    let body =
        Body::new_box(1, 1, Point::new(500, 0, 0), [10, 10, 10]).moved_from(Point::new(-500, 0, 0));
    let report = check_with(&[body], &[capsule_wall()], None, &CheckConfig::default());
    assert_eq!(
        report.count(Kind::StaticPassThrough),
        1,
        "{}",
        report.summary()
    );
    assert_eq!(report.count(Kind::StaticOverlap), 0, "{}", report.summary());
}

#[test]
fn a_capsule_body_inside_a_static_capsule_reports_the_round_depth() {
    let body = Body::new(1, 1, Point::new(80, 0, 0), 10).with_capsule(Capsule::new(10, 50));
    let report = check_with(&[body], &[capsule_wall()], None, &CheckConfig::default());
    assert_eq!(report.count(Kind::StaticOverlap), 1, "{}", report.summary());
    let finding = report
        .findings()
        .iter()
        .find(|finding| finding.kind == Kind::StaticOverlap)
        .expect("static overlap");
    assert_eq!(finding.amount_mm, 30, "radii 100 + 10 against 80 mm");
}

#[test]
fn a_thin_capsule_crossing_a_thin_static_capsule_is_reported() {
    // The old 80-sample static sweep stepped 12.5 mm per sample; a 2 mm
    // capsule pair at x = 6 could sit entirely between samples. The rounded
    // distance root must still find the crossing.
    let wall = StaticBody::new_capsule(9, 1, Point::new(6, 0, 0), Capsule::new(1, 1));
    let body = Body::new(1, 1, Point::new(500, 0, 0), 1)
        .with_capsule(Capsule::new(1, 1))
        .moved_from(Point::new(-500, 0, 0));
    let report = check_with(&[body], &[wall], None, &CheckConfig::default());
    assert_eq!(
        report.count(Kind::StaticPassThrough),
        1,
        "{}",
        report.summary()
    );
    assert_eq!(report.count(Kind::StaticOverlap), 0, "{}", report.summary());
}

#[test]
fn a_static_capsule_aabb_is_its_envelope() {
    let wall = capsule_wall();
    assert_eq!(wall.aabb, Aabb::new([-100, -200, -100], [100, 200, 100]));
}
