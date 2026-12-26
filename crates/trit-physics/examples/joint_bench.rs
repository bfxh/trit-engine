//! Joint stability and "joints + force fields" benchmark for trit-physics.
//!
//! Run with `cargo run -p trit-physics --example joint_bench --release --offline`.
//!
//! Three scenarios, interleaved across rounds (the best round per scenario is
//! reported so host scheduling drift does not land on one scenario only):
//!
//! 1. **chain** — a fixed anchor with 12 sphere links hanging from distance
//!    joints under Earth gravity: per-step cost and rod-length drift.
//! 2. **stack** — 8 stacked cubes on a fixed floor: per-step cost and how
//!    far the stack slides or jitters after settling. Warm starting from the
//!    persistent contact cache plus the nonlinear split-impulse position pass
//!    (defaults: 16 velocity iterations) hold the 8-cube column standing; the
//!    sequential-impulse solver still topples columns taller than about ten
//!    0.5 m cubes, which is reported honestly rather than hidden.
//! 3. **chain + fields** — the same chain inside a `BoxAccel` field plus a
//!    tornado `Wind` field: the cost of sampling fields together with joints,
//!    and whether the rods hold while the fields push the links around.

use std::time::Instant;

use trit_physics::{
    BodyDesc, BodyId, FieldKind, ForceField, JointKind, PhysicsWorld, Shape, WindParams,
};

const DT: f64 = 1.0 / 60.0;
const WARMUP_STEPS: usize = 120;
const MEASURED_STEPS: usize = 600;
const ROUNDS: usize = 15;
const LINK_COUNT: usize = 12;
const LINK_RADIUS: f64 = 0.15;
const LINK_SPACING: f64 = 0.35;
const STACK_HEIGHT: usize = 8;

fn wind() -> ForceField {
    ForceField::new(FieldKind::Wind(WindParams {
        center_x: 0.0,
        center_z: 0.0,
        time: 0.0,
        height: 40.0,
        core_radius: 6.0,
        vortex_max: 12.0,
        updraft_max: 6.0,
        ambient: 4.0,
        wind_dir: [1.0, 0.0],
        gust: 1.5,
        suction: 0.2,
        tornado: true,
        drag: 0.5,
    }))
}

fn box_accel() -> ForceField {
    ForceField::new(FieldKind::BoxAccel {
        min: [-8.0, -2.0, -8.0],
        max: [8.0, 14.0, 8.0],
        accel: [3.0, 0.0, 1.5],
    })
}

/// A vertical chain hanging from a fixed anchor: returns the world and the
/// ordered body ids (anchor first, then the links).
fn chain_world() -> (PhysicsWorld, Vec<BodyId>) {
    let mut world = PhysicsWorld::earth();
    let anchor_y = 2.0 + LINK_SPACING * LINK_COUNT as f64;
    let anchor = world.add_fixed(Shape::sphere(0.08), [0.0, anchor_y, 0.0]);
    let mut ids = vec![anchor];
    let mut prev = anchor;
    for i in 0..LINK_COUNT {
        let y = anchor_y - LINK_SPACING * (i + 1) as f64;
        let link = world.add_dynamic(Shape::sphere(LINK_RADIUS), [0.0, y, 0.0]);
        world
            .add_joint(
                prev,
                link,
                JointKind::distance([0.0; 3], [0.0; 3], LINK_SPACING),
            )
            .expect("distance joint");
        ids.push(link);
        prev = link;
    }
    (world, ids)
}

fn stack_world() -> (PhysicsWorld, Vec<BodyId>) {
    let mut world = PhysicsWorld::earth();
    world.add_fixed(Shape::cube(20.0), [0.0, -20.0, 0.0]);
    let mut ids = Vec::with_capacity(STACK_HEIGHT);
    for i in 0..STACK_HEIGHT {
        let half = 0.25;
        let y = half + (2.0 * half) * i as f64;
        let id = world.add_body(
            BodyDesc::dynamic(Shape::cuboid([half, half, half]))
                .at([0.0, y, 0.0])
                .with_friction(0.8)
                .with_restitution(0.0),
        );
        ids.push(id);
    }
    (world, ids)
}

fn chain_with_fields() -> (PhysicsWorld, Vec<BodyId>) {
    let (mut world, ids) = chain_world();
    world.add_field(wind());
    world.add_field(box_accel());
    (world, ids)
}

fn max_rod_drift(world: &PhysicsWorld, ids: &[BodyId]) -> f64 {
    let mut worst = 0.0_f64;
    for pair in ids.windows(2) {
        let a = world.body(pair[0]).position();
        let b = world.body(pair[1]).position();
        let len = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        worst = worst.max((len - LINK_SPACING).abs());
    }
    worst
}

fn max_side_drift(world: &PhysicsWorld, ids: &[BodyId]) -> f64 {
    ids.iter()
        .map(|id| {
            let p = world.body(*id).position();
            (p[0] * p[0] + p[2] * p[2]).sqrt()
        })
        .fold(0.0_f64, f64::max)
}

struct Result {
    ns_per_step: f64,
    metric: f64,
    energy: f64,
}

fn measure(
    build: &dyn Fn() -> (PhysicsWorld, Vec<BodyId>),
    metric: fn(&PhysicsWorld, &[BodyId]) -> f64,
) -> Result {
    let (mut world, ids) = build();
    for _ in 0..WARMUP_STEPS {
        world.step(DT);
    }
    let start = Instant::now();
    for _ in 0..MEASURED_STEPS {
        world.step(DT);
    }
    let elapsed = start.elapsed();
    Result {
        ns_per_step: elapsed.as_nanos() as f64 / MEASURED_STEPS as f64,
        metric: metric(&world, &ids),
        energy: world.kinetic_energy(),
    }
}

fn main() {
    let mut best_chain = f64::INFINITY;
    let mut best_stack = f64::INFINITY;
    let mut best_fields = f64::INFINITY;
    let mut last_chain = None;
    let mut last_stack = None;
    let mut last_fields = None;

    for _ in 0..ROUNDS {
        let chain = measure(&chain_world, max_rod_drift);
        let stack = measure(&stack_world, max_side_drift);
        let fields = measure(&chain_with_fields, max_rod_drift);
        if chain.ns_per_step < best_chain {
            best_chain = chain.ns_per_step;
            last_chain = Some(chain);
        }
        if stack.ns_per_step < best_stack {
            best_stack = stack.ns_per_step;
            last_stack = Some(stack);
        }
        if fields.ns_per_step < best_fields {
            best_fields = fields.ns_per_step;
            last_fields = Some(fields);
        }
    }

    let chain = last_chain.unwrap();
    let stack = last_stack.unwrap();
    let fields = last_fields.unwrap();
    println!("trit-physics joint_bench (best of {ROUNDS} rounds, {MEASURED_STEPS} steps each)");
    println!(
        "  chain ({LINK_COUNT} distance joints)      {:9.0} ns/step  max rod drift {:.3e} m  energy {:.3e} J",
        best_chain, chain.metric, chain.energy
    );
    println!(
        "  stack ({STACK_HEIGHT} cubes)               {:9.0} ns/step  max side drift {:.3e} m  energy {:.3e} J",
        best_stack, stack.metric, stack.energy
    );
    println!(
        "  chain + fields (wind + box accel)  {:9.0} ns/step  max rod drift {:.3e} m  energy {:.3e} J",
        best_fields, fields.metric, fields.energy
    );
    println!(
        "  field overhead vs chain: {:+.0} ns/step",
        best_fields - best_chain
    );
}
