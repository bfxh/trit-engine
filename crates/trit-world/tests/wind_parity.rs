//! Parity between the integer `trit-world` full wind field and the f64
//! `trit-physics` `WindParams` model (`NsWind.lean`).

use trit_physics::WindParams;
use trit_world::WindField;

fn params(wind: &WindField) -> WindParams {
    WindParams {
        center_x: wind.center_x_mm as f64 / 1_000.0,
        center_z: wind.center_z_mm as f64 / 1_000.0,
        time: wind.time_us as f64 / 1_000_000.0,
        height: wind.height_mm as f64 / 1_000.0,
        core_radius: wind.core_radius_mm as f64 / 1_000.0,
        vortex_max: wind.vortex_max_mm_s as f64 / 1_000.0,
        updraft_max: wind.updraft_max_mm_s as f64 / 1_000.0,
        ambient: wind.ambient_mm_s as f64 / 1_000.0,
        wind_dir: [
            wind.wind_dir_micro[0] as f64 / 1_000_000.0,
            wind.wind_dir_micro[1] as f64 / 1_000_000.0,
        ],
        gust: wind.gust_mm_s as f64 / 1_000.0,
        suction: wind.suction_micro as f64 / 1_000_000.0,
        tornado: wind.tornado,
        drag: wind.drag_micro_s as f64 / 1_000_000.0,
    }
}

fn storm(tornado: bool, suction_micro: i64) -> WindField {
    WindField {
        center_x_mm: -3_000,
        center_z_mm: 4_500,
        time_us: 2_750_000,
        height_mm: 90_000,
        core_radius_mm: 12_000,
        vortex_max_mm_s: 38_000,
        updraft_max_mm_s: 14_000,
        ambient_mm_s: 7_500,
        wind_dir_micro: [600_000, 800_000],
        gust_mm_s: 3_000,
        suction_micro,
        tornado,
        drag_micro_s: 200_000,
    }
}

/// Compares one scenario on a grid and returns `(max_abs_error, max_rel_error)`
/// in metres per second.
fn compare(field: &WindField) -> (f64, f64) {
    assert!(field.is_valid());
    let reference = params(field);
    let mut max_abs = 0.0f64;
    let mut max_rel = 0.0f64;
    let mut worst = String::new();
    for &y in &[0i64, 8_000, 20_000, 40_000, 44_000, 60_000, 85_000] {
        for &x in &[
            -90_000i64, -30_000, -12_000, -4_000, 0, 4_000, 12_000, 30_000, 90_000,
        ] {
            for &z in &[-50_000i64, -11_000, -2_000, 0, 2_000, 11_000, 50_000] {
                let got = field.wind_at([x, y, z]);
                let want =
                    reference.wind_at([x as f64 / 1_000.0, y as f64 / 1_000.0, z as f64 / 1_000.0]);
                for axis in 0..3 {
                    let got_m = got[axis] as f64 / 1_000.0;
                    let err = (got_m - want[axis]).abs();
                    if err > max_abs {
                        max_abs = err;
                        worst = format!(
                            "at [{x},{y},{z}] axis {axis}: int {got_m} vs f64 {}",
                            want[axis]
                        );
                    }
                    let scale = want[axis].abs().max(1.0);
                    max_rel = max_rel.max(err / scale);
                }
            }
        }
    }
    println!("worst: {worst}");
    (max_abs, max_rel)
}

#[test]
fn boundary_layer_and_gust_agree_with_f64_model() {
    let mut field = storm(false, 0);
    field.tornado = false;
    let (abs, rel) = compare(&field);
    println!("boundary+gust: max_abs={abs} m/s max_rel={rel}");
    assert!(abs < 0.01, "abs {abs}, rel {rel}");
    assert!(rel < 0.002, "abs {abs}, rel {rel}");
}

#[test]
fn tornado_vortex_agrees_with_f64_model() {
    // The grid reaches beyond `6 * rc`, the region where the blend weight must
    // saturate at one (`smoothWeightWgsl` clamps the parameter, not the weight).
    let (abs, rel) = compare(&storm(true, 0));
    println!("tornado: max_abs={abs} m/s max_rel={rel}");
    assert!(abs < 0.01, "abs {abs}, rel {rel}");
    assert!(rel < 0.002, "abs {abs}, rel {rel}");
}

#[test]
fn tornado_with_suction_agrees_with_f64_model() {
    let with = storm(true, 450_000);
    let (abs, rel) = compare(&with);
    println!("tornado+suction: max_abs={abs} m/s max_rel={rel}");
    assert!(abs < 0.01, "abs {abs}, rel {rel}");
    assert!(rel < 0.002, "abs {abs}, rel {rel}");

    // Make sure the suction ring really contributes: inside the ring the
    // vertical component is strictly larger than without suction.
    let mut without = with;
    without.suction_micro = 0;
    // Probe right next to the first suction ring point (step 0 lands at
    // about (-4.6 m, -1.0 m) in the x/z plane at y = 20 m).
    let probe = [-4_600, 20_000, 1_800];
    assert!(
        with.wind_at(probe)[1] > without.wind_at(probe)[1] + 600,
        "suction must lift inside the ring: {:?} vs {:?}",
        with.wind_at(probe),
        without.wind_at(probe)
    );
}

#[test]
fn component_bounds_agree_with_f64_model() {
    for &(tornado, suction) in &[(false, 0), (true, 0), (true, 450_000), (true, 800_000)] {
        let field = storm(tornado, suction);
        let reference = params(&field);
        let bx_mm = field.wind_bound_x_mm_s();
        let by_mm = field.wind_bound_y_mm_s();
        let bx = reference.wind_bound_x() * 1_000.0;
        let by = reference.wind_bound_y() * 1_000.0;
        assert!(
            (bx_mm as f64 - bx).abs() <= 2.0 + bx * 1e-6,
            "bx {bx_mm} vs {bx}"
        );
        assert!(
            (by_mm as f64 - by).abs() <= 2.0 + by * 1e-6,
            "by {by_mm} vs {by}"
        );
        assert!(
            bx_mm as f64 >= bx - 1.0,
            "integer bound must not undershoot"
        );
        assert!(by_mm as f64 >= by - 1.0);
    }
}

#[test]
fn validity_and_inert_fields_agree() {
    let mut field = storm(true, 100_000);
    assert!(field.is_valid());
    assert!(params(&field).is_valid());
    for mutate in [
        (|f: &mut WindField| f.height_mm = 0) as fn(&mut WindField),
        |f| f.height_mm = -5_000,
        |f| f.vortex_max_mm_s = -1,
        |f| f.updraft_max_mm_s = -1,
        |f| f.ambient_mm_s = -1,
        |f| f.gust_mm_s = -1,
        |f| f.suction_micro = -1,
        |f| f.drag_micro_s = -1,
        |f| f.wind_dir_micro = [500_000, 500_000],
    ] {
        let mut bad = field;
        mutate(&mut bad);
        assert!(!bad.is_valid(), "{bad:?}");
        assert!(!params(&bad).is_valid(), "{bad:?}");
        assert_eq!(bad.wind_at([1_000, 30_000, 2_000]), [0, 0, 0]);
    }
    // Suction <= 0.01 disables the suction steps in both models.
    field.suction_micro = 10_000;
    assert_eq!(field.wind_at([5_000, 20_000, 4_000]), {
        let reference = params(&field);
        let want = reference.wind_at([5.0, 20.0, 4.0]);
        let got = field.wind_at([5_000, 20_000, 4_000]);
        for axis in 0..3 {
            assert!((got[axis] as f64 / 1_000.0 - want[axis]).abs() < 0.1);
        }
        got
    });
}
