//! The eye inside a wall: camera 穿模.
//!
//! `camera-low` only knew about the floor. A camera can be at a perfectly fine
//! height and still be inside a wall, and then the frame is the inside of a box
//! (or, with backface culling, the whole wall disappears). Three claims:
//!
//! 1. an eye inside geometry is reported, with the geometry's id and the distance
//!    to the nearest face;
//! 2. an eye outside (or exactly on a face) is not;
//! 3. geometry in another space does not judge this camera.

use trit_check::{check_bounded, Camera, CheckConfig, Kind, Point};
use trit_spatial::{Aabb, Capsule};

fn cube(center: [i64; 3], half: i64) -> Aabb {
    Aabb::new(
        [center[0] - half, center[1] - half, center[2] - half],
        [center[0] + half, center[1] + half, center[2] + half],
    )
}

fn eye(space: u64, x: i64, y: i64, z: i64) -> Camera {
    Camera {
        space,
        eye_mm: Point::new(x, y, z),
    }
}

#[test]
fn an_eye_inside_a_wall_is_reported_with_the_nearest_face() {
    let wall = trit_check::StaticBody::new(9, 7, cube([0, 1_500, 0], 500));
    let camera = eye(7, 100, 1_500, 0);
    let report = check_bounded(&[], &[wall], &[], Some(&camera), &CheckConfig::default());
    assert_eq!(report.count(Kind::CameraInside), 1, "{}", report.summary());
    let finding = report
        .findings()
        .iter()
        .find(|f| f.kind == Kind::CameraInside)
        .expect("finding");
    assert_eq!(finding.other, Some(9));
    assert_eq!(finding.amount_mm, 400, "nearest face is +x at 500");
}

#[test]
fn an_eye_outside_or_flush_is_not_inside() {
    let wall = trit_check::StaticBody::new(9, 7, cube([0, 1_500, 0], 500));
    for x in [-600, 500] {
        let camera = eye(7, x, 1_500, 0);
        let report = check_bounded(&[], &[wall], &[], Some(&camera), &CheckConfig::default());
        assert_eq!(report.count(Kind::CameraInside), 0, "x = {x}");
    }
}

#[test]
fn geometry_in_another_space_does_not_judge_the_camera() {
    let wall = trit_check::StaticBody::new(9, 8, cube([0, 1_500, 0], 500));
    let camera = eye(7, 0, 1_500, 0);
    let report = check_bounded(&[], &[wall], &[], Some(&camera), &CheckConfig::default());
    assert_eq!(report.count(Kind::CameraInside), 0);
}

#[test]
fn a_camera_in_a_static_capsule_corner_is_not_inside() {
    let wall =
        trit_check::StaticBody::new_capsule(9, 7, Point::new(0, 0, 0), Capsule::new(100, 300));
    // Inside the envelope (x/z 90 < 100, y 380 < 400), 155 mm from the top
    // hemisphere: the eye sees air, not the capsule.
    let camera = eye(7, 90, 380, 90);
    let report = check_bounded(&[], &[wall], &[], Some(&camera), &CheckConfig::default());
    assert_eq!(report.count(Kind::CameraInside), 0, "{}", report.summary());
}

#[test]
fn a_camera_inside_a_static_capsule_is_reported() {
    let wall =
        trit_check::StaticBody::new_capsule(9, 7, Point::new(0, 0, 0), Capsule::new(100, 300));
    let camera = eye(7, 0, 0, 0);
    let report = check_bounded(&[], &[wall], &[], Some(&camera), &CheckConfig::default());
    assert_eq!(report.count(Kind::CameraInside), 1, "{}", report.summary());
    let finding = report
        .findings()
        .iter()
        .find(|f| f.kind == Kind::CameraInside)
        .expect("finding");
    assert_eq!(finding.other, Some(9));
    assert_eq!(finding.amount_mm, 100, "nearest envelope face is the side");
}
