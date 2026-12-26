//! Force-field overhead benchmark for the integer authority layer.
//!
//! Run with `cargo run -p trit-world --example field_bench --release`.
//!
//! Two views of the cost:
//!
//! 1. **Sampling only** — `FieldSpec::velocity_delta` called once per body per
//!    field for 64 probe positions and dt = 16.67 ms, no world around it.
//! 2. **Whole tick** — one zone of `trit-world` with 64 bodies, ticked at
//!    60 Hz. Every field samples and writes velocities for all of them
//!    (`apply_fields` visits every body in the zone). The zone uses one huge
//!    broad-phase cell and a nonzero initial velocity on every body, so the
//!    solver and broad phase see the same shape of work no matter where a
//!    field carries the bodies; the difference from "no fields" is the field
//!    cost. Bodies have mass 0 so collisions cannot change their velocities.
//!
//! Both views interleave their scenarios inside each round: round `r` measures
//! scenario 0, then 1, ... and the reported number is the best round for that
//! scenario. Interleaving keeps host frequency / scheduling drift from landing
//! on one scenario only.

use std::time::Instant;

use trit_world::{Aabb, FieldKind, FieldSpec, WindField, World};

const DT_NS: u64 = 16_666_667;
const WARMUP_TICKS: usize = 200;
const MEASURED_TICKS: usize = 300;
const TICK_MEASURED_TICKS: usize = 3_000;
const ROUNDS: usize = 15;
/// One cell larger than any distance a body can cover in 50 s of field
/// motion, so every body stays in the same single cell from start to finish.
const CELL_MM: i64 = 1_000_000_000;
const BODIES: usize = 64;
/// 10 km between bodies.
const SPACING_MM: i64 = 10_000_000;
/// Every body starts moving so "no fields" runs the same solver path as a
/// field-driven one.
const INITIAL_VELOCITY_MM_S: [i64; 3] = [100, 0, 60];

fn grid_centers(count: usize) -> Vec<[i64; 3]> {
    let side = (count as f64).cbrt().ceil() as i64;
    let mut out = Vec::with_capacity(count);
    'outer: for ix in 0..side {
        for iy in 0..side {
            for iz in 0..side {
                if out.len() >= count {
                    break 'outer;
                }
                out.push([
                    (ix - side / 2) * SPACING_MM,
                    iy * SPACING_MM + SPACING_MM / 2,
                    (iz - side / 2) * SPACING_MM,
                ]);
            }
        }
    }
    out
}

fn build_world(fields: &[FieldSpec]) -> World {
    let mut world = World::new(CELL_MM);
    for center in grid_centers(BODIES) {
        let aabb = Aabb::new(
            [center[0] - 100, center[1] - 100, center[2] - 100],
            [center[0] + 100, center[1] + 100, center[2] + 100],
        );
        world.spawn(1, aabb, INITIAL_VELOCITY_MM_S, 0);
    }
    for spec in fields {
        world.add_field(1, *spec);
    }
    world
}

fn wind(tornado: bool) -> WindField {
    WindField {
        center_x_mm: 0,
        center_z_mm: 0,
        time_us: 1_250_000,
        height_mm: 100_000,
        core_radius_mm: 8_000,
        vortex_max_mm_s: 40_000,
        updraft_max_mm_s: 15_000,
        ambient_mm_s: 6_000,
        wind_dir_micro: [1_000_000, 0],
        gust_mm_s: 2_500,
        suction_micro: 400_000,
        tornado,
        drag_micro_s: 250_000,
    }
}

fn named_kinds() -> Vec<(&'static str, FieldKind)> {
    vec![
        (
            "point_gravity",
            FieldKind::PointGravity {
                center_mm: [0, 0, 0],
                gm_mm3_s2: 5_000_000_000_000,
                softening_mm: 1_000,
                max_accel_mm_s2: 20_000,
            },
        ),
        (
            "buoyancy",
            FieldKind::Buoyancy {
                reference_y_mm: 4_000,
                brunt_n2_micro_s2: 250_000,
                max_accel_mm_s2: 10_000,
            },
        ),
        (
            "box_accel",
            FieldKind::BoxAccel {
                min_mm: [-2_000, 0, -2_000],
                max_mm: [2_000, 3_000, 2_000],
                accel_mm_s2: [500, 200, 0],
            },
        ),
        (
            "wind_drag",
            FieldKind::WindDrag {
                velocity_mm_s: [5_000, 0, 1_000],
                drag_micro_s: 500_000,
            },
        ),
        ("wind_layer", FieldKind::Wind(wind(false))),
        ("wind_tornado", FieldKind::Wind(wind(true))),
    ]
}

/// Sampling-only timings (ns per 64-body tick), interleaved across specs.
fn time_sampling_all(specs: &[(String, FieldSpec)]) -> Vec<f64> {
    let centers = grid_centers(BODIES);
    let mut best = vec![f64::MAX; specs.len()];
    for _ in 0..ROUNDS {
        for (index, (_, spec)) in specs.iter().enumerate() {
            let start = Instant::now();
            for _ in 0..MEASURED_TICKS {
                for center in &centers {
                    std::hint::black_box(spec.velocity_delta(*center, [0; 3], DT_NS));
                }
            }
            let per_tick = start.elapsed().as_nanos() as f64 / MEASURED_TICKS as f64;
            best[index] = best[index].min(per_tick);
        }
    }
    best
}

/// Whole-tick timings (ns per `World::tick`), interleaved across scenarios.
fn time_ticks_all(scenarios: &[(String, Vec<FieldSpec>)]) -> Vec<f64> {
    let mut worlds: Vec<World> = scenarios
        .iter()
        .map(|(_, fields)| build_world(fields))
        .collect();
    for world in &mut worlds {
        for _ in 0..WARMUP_TICKS {
            world.tick(DT_NS);
        }
    }
    let mut best = vec![f64::MAX; scenarios.len()];
    for round in 0..ROUNDS {
        let order: Vec<usize> = if round % 2 == 0 {
            (0..worlds.len()).collect()
        } else {
            (0..worlds.len()).rev().collect()
        };
        for index in order {
            let world = &mut worlds[index];
            let start = Instant::now();
            for _ in 0..TICK_MEASURED_TICKS {
                world.tick(DT_NS);
            }
            let per_tick = start.elapsed().as_nanos() as f64 / TICK_MEASURED_TICKS as f64;
            best[index] = best[index].min(per_tick);
        }
    }
    best
}

fn main() {
    println!(
        "trit-world field benchmark: best of {ROUNDS} interleaved rounds x {MEASURED_TICKS} ticks at 60 Hz, {BODIES} bodies (whole tick: {TICK_MEASURED_TICKS} ticks/round)\n"
    );

    let mut sampling: Vec<(String, FieldSpec)> = named_kinds()
        .into_iter()
        .map(|(name, kind)| (format!("1x {name}"), FieldSpec::new(kind)))
        .collect();
    sampling.push((
        "1x wind_tornado (disabled)".to_owned(),
        FieldSpec::new(FieldKind::Wind(wind(true))).with_enabled(false),
    ));
    println!("-- sampling only (FieldSpec::velocity_delta, 64 probe positions) --");
    let sampling_ns = time_sampling_all(&sampling);
    for ((label, _), ns) in sampling.iter().zip(sampling_ns) {
        println!(
            "{label:<34} {:>9.0} ns/tick for {BODIES} bodies  ({:>6.1} ns/body)",
            ns,
            ns / BODIES as f64
        );
    }

    println!("\n-- whole tick (trit-world World::tick, 64 bodies, no contacts) --");
    let kinds = named_kinds();
    let mut scenarios: Vec<(String, Vec<FieldSpec>)> =
        vec![("no fields (early exit)".to_owned(), Vec::new())];
    for (name, kind) in &kinds {
        scenarios.push((format!("1x {name}"), vec![FieldSpec::new(*kind)]));
    }
    scenarios.push((
        "1x wind_tornado (disabled)".to_owned(),
        vec![FieldSpec::new(FieldKind::Wind(wind(true))).with_enabled(false)],
    ));
    let four_wind = vec![FieldSpec::new(FieldKind::Wind(wind(true))); 4];
    scenarios.push(("4x wind_tornado".to_owned(), four_wind));
    let mut mixed: Vec<FieldSpec> = kinds
        .iter()
        .map(|(_, kind)| FieldSpec::new(*kind))
        .collect();
    mixed.push(FieldSpec::new(FieldKind::Wind(wind(true))));
    mixed.push(FieldSpec::new(FieldKind::Wind(wind(true))));
    scenarios.push(("8x mixed (3 wind_tornado + 5)".to_owned(), mixed));
    let tick_ns = time_ticks_all(&scenarios);
    for ((label, _), ns) in scenarios.iter().zip(tick_ns) {
        println!(
            "{label:<34} {:>9.0} ns/tick  ({:>6.2} µs/tick)",
            ns,
            ns / 1_000.0
        );
    }
}
