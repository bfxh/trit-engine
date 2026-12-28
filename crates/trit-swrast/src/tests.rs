//! `tests` for `lib.rs`, split into its own file: same tests,
//! same module path, the production file stays readable.

use super::*;
use trit_kernel::prelude::*;
use trit_view_adapter::{CameraPose, InstanceSpec, ShapeSpec, ViewAdapter};

const W: u32 = 64;
const H: u32 = 48;

/// Adapter over a two-frame hierarchy, plus the landing frame's id.
fn setup() -> (ViewAdapter, FrameId) {
    let mut frames = FrameGraph::new();
    let universe = frames
        .add_root("Universe", FrameKind::Universe)
        .expect("root");
    let terra = frames
        .add_child(
            universe,
            "Terra",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("terra");
    let landing = frames
        .add_child(
            terra,
            "Terra.Landing",
            FrameKind::LandingZone,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("landing");
    (ViewAdapter::new(frames), landing)
}

fn spec(
    frame: FrameId,
    id: u64,
    asset: u64,
    at_mm: [i64; 3],
    prev_mm: Option<[i64; 3]>,
) -> InstanceSpec {
    InstanceSpec {
        id,
        asset,
        position: WorldPos::new(frame, Vec3Mm::new(at_mm[0], at_mm[1], at_mm[2])),
        prev_position: prev_mm.map(|p| WorldPos::new(frame, Vec3Mm::new(p[0], p[1], p[2]))),
        rotation_q30: None,
        prev_rotation_q30: None,
        shape: None,
        flags: 0,
    }
}

fn submit(
    adapter: &mut ViewAdapter,
    backend: &mut Swrast,
    camera: WorldPos,
    yaw_deg: f32,
    instances: &[InstanceSpec],
    alpha: f32,
) -> u64 {
    let snapshot = adapter
        .build_snapshot(Tick(0), camera, CameraPose::new(yaw_deg, 0.0), instances)
        .expect("snapshot");
    let frame = adapter
        .build_frame(snapshot, alpha, [0.1, 0.12, 0.16, 1.0], Vec::new())
        .expect("frame");
    backend.submit(&frame).expect("submit").pixels_hash
}

fn pixel(backend: &Swrast, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * backend.size().0 + x) * 4) as usize;
    let p = &backend.pixels()[idx..idx + 4];
    [p[0], p[1], p[2], p[3]]
}

fn centroid_x(backend: &Swrast, reference: &[u8]) -> f32 {
    let (w, h) = backend.size();
    let mut sum = 0f64;
    let mut count = 0u64;
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            if backend.pixels()[idx..idx + 3] != reference[idx..idx + 3] {
                sum += x as f64;
                count += 1;
            }
        }
    }
    if count == 0 {
        return f32::NAN;
    }
    (sum / count as f64) as f32
}

#[test]
fn empty_scene_is_sky_over_ground_and_stable() {
    let (mut adapter, frame_id) = setup();
    let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
    let mut backend = Swrast::new(W, H);
    let first = submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
    assert_eq!(backend.stats().triangles, 0);
    assert_eq!(backend.stats().covered_px, 0);

    let top = pixel(&backend, W / 2, 2);
    let bottom = pixel(&backend, W / 2, H - 2);
    assert!(top[2] > top[0], "sky is blue: {top:?}");
    assert!(bottom[1] > bottom[2], "ground is green-grey: {bottom:?}");

    let second = submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
    assert_eq!(first, second, "same frame must hash the same");
    assert_eq!(backend.frames(), 2);
}

#[test]
fn culling_drops_instances_behind_the_camera_and_keeps_the_image() {
    let (mut adapter, landing) = setup();
    let camera = WorldPos::new(landing, Vec3Mm::ZERO);
    // One cube ahead, two behind: those two must be rejected before
    // projection, and rejecting them must not change a single pixel.
    let instances = [
        spec(landing, 1, 0, [0, 0, 6_000], None),
        spec(landing, 2, 1, [0, 0, -8_000], None),
        spec(landing, 3, 2, [0, 0, -20_000], None),
    ];
    let mut on = Swrast::new(W, H);
    let hash_on = submit(&mut adapter, &mut on, camera, 0.0, &instances, 0.0);
    assert_eq!(on.stats().culled, 2);

    let mut off = Swrast::new(W, H).with_culling(false);
    let hash_off = submit(&mut adapter, &mut off, camera, 0.0, &instances, 0.0);
    assert_eq!(off.stats().culled, 0);
    assert_eq!(on.pixels(), off.pixels());
    assert_eq!(hash_on, hash_off);
}

#[test]
fn a_cube_in_front_covers_pixels() {
    let (mut adapter, frame_id) = setup();
    let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
    let mut backend = Swrast::new(W, H);
    submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
    let empty = pixel(&backend, W / 2, H / 2);

    let cube = spec(frame_id, 1, 100, [0, 0, 4_000], None);
    submit(&mut adapter, &mut backend, camera, 0.0, &[cube], 0.0);
    assert!(
        backend.stats().triangles >= 6,
        "{}",
        backend.stats().triangles
    );
    assert!(backend.stats().covered_px > 0);
    assert_ne!(
        pixel(&backend, W / 2, H / 2),
        empty,
        "the cube covers the centre"
    );
}

#[test]
fn a_capsule_hint_draws_a_rounded_silhouette() {
    let (mut adapter, landing) = setup();
    let camera = WorldPos::new(landing, Vec3Mm::ZERO);
    let mut backend = Swrast::new(W, H);
    submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
    let empty = backend.pixels().to_vec();

    let mesh = capsule_triangles([0.0, 0.0, 0.0], 1.0, 2.0);
    assert_eq!(mesh.len(), 480, "6 cap rings + 20 segments");
    for triangle in &mesh {
        let area = cross(
            sub3(triangle[1], triangle[0]),
            sub3(triangle[2], triangle[0]),
        );
        assert!(
            dot3(area, area) > 1e-12,
            "pole fans must not leave degenerate tip triangles"
        );
    }

    let mut capsule = spec(landing, 1, 100, [0, 0, 6_000], None);
    capsule.flags = shape_hint::with_capsule(0, 1_000, 2_000);
    submit(&mut adapter, &mut backend, camera, 0.0, &[capsule], 0.0);

    assert!(backend.stats().triangles > 100, "capsule mesh must be used");
    assert!(backend.stats().covered_px > 0);
    let row_diff = |y: u32| {
        (0..W)
            .filter(|&x| {
                let idx = ((y * W + x) * 4) as usize;
                backend.pixels()[idx..idx + 3] != empty[idx..idx + 3]
            })
            .count()
    };
    let centre = row_diff(H / 2);
    let near_cap = row_diff(6);
    assert!(
        centre > 10,
        "the cylinder should cover the middle: {centre}"
    );
    assert!(
        near_cap < centre,
        "the top cap must narrow: {near_cap} vs {centre}"
    );
}

#[test]
fn a_rotated_sphere_shows_its_bands() {
    let (mut adapter, landing) = setup();
    let camera = WorldPos::new(landing, Vec3Mm::ZERO);
    let mut backend = Swrast::new(W, H);
    let mut sphere = spec(landing, 1, 100, [0, 0, 6_000], None);
    sphere.shape = Some(ShapeSpec::Capsule {
        radius_mm: 2_000,
        half_height_mm: 0,
    });
    sphere.flags = shape_hint::with_capsule(0, 2_000, 0);
    sphere.rotation_q30 = Some([0, 0, 0, 1_073_741_824]);
    sphere.prev_rotation_q30 = sphere.rotation_q30;
    submit(&mut adapter, &mut backend, camera, 0.0, &[sphere], 0.0);
    let flat = backend.pixels().to_vec();
    assert!(backend.stats().covered_px > 0);
    let flat = flat.as_chunks::<4>().0;

    let angle = std::f32::consts::FRAC_PI_4 * 0.5;
    let q30 = [
        0,
        0,
        (angle.sin() * 1_073_741_824.0).round() as i32,
        (angle.cos() * 1_073_741_824.0).round() as i32,
    ];
    let mut rotated = spec(landing, 1, 100, [0, 0, 6_000], None);
    rotated.shape = Some(ShapeSpec::Capsule {
        radius_mm: 2_000,
        half_height_mm: 0,
    });
    rotated.flags = shape_hint::with_capsule(0, 2_000, 0);
    rotated.rotation_q30 = Some(q30);
    rotated.prev_rotation_q30 = Some(q30);
    submit(&mut adapter, &mut backend, camera, 0.0, &[rotated], 0.0);

    let changed = flat
        .iter()
        .zip(backend.pixels().as_chunks::<4>().0)
        .filter(|(before, after)| before != after)
        .count();
    assert!(
        changed > 10,
        "the rotation bands must move: {changed} pixels"
    );
}

#[test]
fn a_box_hint_uses_three_half_extents() {
    let (mut adapter, landing) = setup();
    let camera = WorldPos::new(landing, Vec3Mm::ZERO);

    let mut thin = spec(landing, 1, 100, [0, 0, 6_000], None);
    thin.flags = shape_hint::with_box(0, [500, 100, 100]);
    let mut thick = spec(landing, 2, 100, [0, 0, 6_000], None);
    thick.flags = shape_hint::with_box(0, [500, 500, 500]);

    let mut thin_backend = Swrast::new(W, H);
    submit(&mut adapter, &mut thin_backend, camera, 0.0, &[thin], 0.0);
    let mut thick_backend = Swrast::new(W, H);
    submit(&mut adapter, &mut thick_backend, camera, 0.0, &[thick], 0.0);

    let thin_px = thin_backend.stats().covered_px;
    let thick_px = thick_backend.stats().covered_px;
    assert!(thin_px > 0, "the thin box is visible");
    assert!(
        thick_px > thin_px * 2,
        "a 500 mm tall face must cover much more than a 100 mm one: {thick_px} vs {thin_px}"
    );
}

#[test]
fn shape_slot_draws_a_box_past_the_hint_ceiling() {
    let (mut adapter, landing) = setup();
    let camera = WorldPos::new(landing, Vec3Mm::ZERO);
    let mut backend = Swrast::new(W, H);
    submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);

    let mut wall = spec(landing, 1, 100, [0, 0, 30_000], None);
    // The legacy hint cannot represent a 20 m half extent; the exact slot
    // still has to draw the whole wall.
    wall.flags = shape_hint::with_box(0, [20_000, 10_000, 500]);
    wall.shape = Some(ShapeSpec::Box {
        half_mm: [20_000, 10_000, 500],
    });
    submit(&mut adapter, &mut backend, camera, 0.0, &[wall], 0.0);

    assert_eq!(backend.stats().triangles, 12);
    assert!(
        backend.stats().covered_px > (W * H) / 2,
        "a 40 m wide wall at 30 m must fill most of the frame: {}",
        backend.stats().covered_px
    );
}

#[test]
fn shape_slot_draws_a_capsule_past_the_hint_ceiling() {
    let (mut adapter, landing) = setup();
    let camera = WorldPos::new(landing, Vec3Mm::ZERO);
    let mut backend = Swrast::new(W, H);
    submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);

    let mut capsule = spec(landing, 1, 100, [0, 0, 30_000], None);
    // Radius 4 m / half-height 12 m is far beyond the 11-bit hint ceiling;
    // with no hint the old path would fall back to a 1 m asset cube.
    capsule.shape = Some(ShapeSpec::Capsule {
        radius_mm: 4_000,
        half_height_mm: 12_000,
    });
    submit(&mut adapter, &mut backend, camera, 0.0, &[capsule], 0.0);

    assert!(backend.stats().triangles > 100, "capsule mesh must be used");
    assert!(backend.stats().covered_px > 0);
}

#[test]
fn shape_slot_wins_over_a_conflicting_legacy_hint() {
    let (mut adapter, landing) = setup();
    let camera = WorldPos::new(landing, Vec3Mm::ZERO);
    let mut backend = Swrast::new(W, H);

    let mut instance = spec(landing, 1, 100, [0, 0, 6_000], None);
    instance.flags = shape_hint::with_capsule(0, 1_000, 2_000);
    instance.shape = Some(ShapeSpec::Box {
        half_mm: [500, 500, 500],
    });
    submit(&mut adapter, &mut backend, camera, 0.0, &[instance], 0.0);

    assert_eq!(
        backend.stats().triangles,
        12,
        "the exact box must win over the capsule hint"
    );
}

#[test]
fn depth_test_keeps_the_near_cube() {
    let (mut adapter, frame_id) = setup();
    let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
    let near = spec(frame_id, 1, 100, [0, 0, 3_000], None);
    let far = spec(frame_id, 2, 101, [0, 0, 6_000], None);

    let mut backend = Swrast::new(W, H);
    submit(
        &mut adapter,
        &mut backend,
        camera,
        0.0,
        std::slice::from_ref(&near),
        0.0,
    );
    let near_only = pixel(&backend, W / 2, H / 2);
    submit(
        &mut adapter,
        &mut backend,
        camera,
        0.0,
        std::slice::from_ref(&far),
        0.0,
    );
    let far_only = pixel(&backend, W / 2, H / 2);
    assert_ne!(near_only, far_only, "the two assets must differ in colour");

    // Far submitted first, so only the depth test can keep the near cube.
    submit(&mut adapter, &mut backend, camera, 0.0, &[far, near], 0.0);
    assert_eq!(
        pixel(&backend, W / 2, H / 2),
        near_only,
        "the near cube wins regardless of submission order"
    );
}

#[test]
fn alpha_places_the_cube_between_the_last_two_steps() {
    let (mut adapter, frame_id) = setup();
    let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
    let moved = spec(
        frame_id,
        1,
        100,
        [2_000, 0, 5_000],
        Some([-2_000, 0, 5_000]),
    );
    let mut backend = Swrast::new(W, H);
    submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
    let empty = backend.pixels().to_vec();

    submit(
        &mut adapter,
        &mut backend,
        camera,
        0.0,
        std::slice::from_ref(&moved),
        0.0,
    );
    let at_prev = centroid_x(&backend, &empty);
    submit(
        &mut adapter,
        &mut backend,
        camera,
        0.0,
        std::slice::from_ref(&moved),
        1.0,
    );
    let at_now = centroid_x(&backend, &empty);
    submit(
        &mut adapter,
        &mut backend,
        camera,
        0.0,
        std::slice::from_ref(&moved),
        0.5,
    );
    let at_half = centroid_x(&backend, &empty);

    assert!(
        at_prev < at_half && at_half < at_now,
        "{at_prev} {at_half} {at_now}"
    );
    let centre = W as f32 / 2.0;
    assert!(
        (at_half - centre).abs() < 1.0,
        "half alpha sits near the centre: {at_half}"
    );
}

#[test]
fn yaw_puts_the_side_cube_in_the_middle() {
    let (mut adapter, frame_id) = setup();
    let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
    let cube = spec(frame_id, 1, 100, [2_000, 0, 4_000], None);
    let mut backend = Swrast::new(W, H);
    submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
    let empty = pixel(&backend, W / 2, H / 2);

    submit(
        &mut adapter,
        &mut backend,
        camera,
        0.0,
        std::slice::from_ref(&cube),
        0.0,
    );
    assert_eq!(
        pixel(&backend, W / 2, H / 2),
        empty,
        "26.6 deg to the right is off centre at yaw 0"
    );

    submit(
        &mut adapter,
        &mut backend,
        camera,
        26.565,
        std::slice::from_ref(&cube),
        0.0,
    );
    assert_ne!(pixel(&backend, W / 2, H / 2), empty, "yawed onto the cube");
}

#[test]
fn world_anchor_moves_the_ground_but_not_the_sky() {
    let (mut adapter, frame_id) = setup();
    let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
    let mut backend = Swrast::new(W, H);
    backend.set_world_anchor([0.0, 0.0, 0.0]);
    submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
    let first = backend.pixels().to_vec();

    backend.set_world_anchor([0.5, 0.0, 0.0]);
    submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
    let second = backend.pixels().to_vec();

    let row = |img: &[u8], y: u32| -> Vec<u8> {
        let start = (y * W * 4) as usize;
        img[start..start + (W * 4) as usize].to_vec()
    };
    assert_eq!(
        row(&first, 2),
        row(&second, 2),
        "sky does not depend on the anchor"
    );
    assert_ne!(row(&first, H - 2), row(&second, H - 2), "the checker does");
}

#[test]
fn write_ppm_has_a_header_and_rgb_payload() {
    let (mut adapter, frame_id) = setup();
    let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
    let mut backend = Swrast::new(32, 24);
    submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
    let mut out = Vec::new();
    backend.write_ppm(&mut out).expect("write");
    let header = b"P6\n32 24\n255\n";
    assert!(out.starts_with(header));
    assert_eq!(out.len(), header.len() + 32 * 24 * 3);
}

#[test]
fn an_oriented_box_uses_its_rotation_in_projection() {
    let (mut adapter, landing) = setup();
    let camera = WorldPos::new(landing, Vec3Mm::ZERO);
    let mut upright_backend = Swrast::new(W, H);
    let mut upright = spec(landing, 1, 100, [0, 0, 6_000], None);
    upright.shape = Some(ShapeSpec::Box {
        half_mm: [300, 2_000, 300],
    });
    upright.flags = shape_hint::with_box(0, [300, 2_000, 300]);
    submit(
        &mut adapter,
        &mut upright_backend,
        camera,
        0.0,
        &[upright],
        0.0,
    );

    // 90 degrees about Z: the tall Y axis becomes a wide X axis.
    let angle = std::f32::consts::FRAC_PI_2 * 0.5;
    let q30 = [
        0,
        0,
        (angle.sin() * 1_073_741_824.0).round() as i32,
        (angle.cos() * 1_073_741_824.0).round() as i32,
    ];
    let mut laid = spec(landing, 1, 100, [0, 0, 6_000], None);
    laid.shape = upright.shape;
    laid.flags = upright.flags;
    laid.rotation_q30 = Some(q30);
    laid.prev_rotation_q30 = Some(q30);
    let mut laid_backend = Swrast::new(W, H);
    submit(&mut adapter, &mut laid_backend, camera, 0.0, &[laid], 0.0);

    let changed = upright_backend
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(laid_backend.pixels().as_chunks::<4>().0)
        .filter(|(before, after)| before != after)
        .count();
    assert!(
        changed > 60,
        "the oriented box silhouette must change with rotation: {changed} pixels, {} vs {} covered",
        laid_backend.stats().covered_px,
        upright_backend.stats().covered_px
    );
}
