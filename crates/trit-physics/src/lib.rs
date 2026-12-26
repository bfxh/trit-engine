//! Deterministic 3D rigid-body physics for TRIT.
//!
//! The crate is a self-contained, dependency-free (`std` only) solver in
//! metres/kilograms/seconds. It complements the engine's existing integer-mm
//! world solver with full 3D rigid bodies:
//!
//! - **Shapes**: [`Shape::Sphere`], oriented [`Shape::Box`] and oriented
//!   [`Shape::Capsule`] (segment along local Y), in any combination.
//! - **Bodies**: fixed or dynamic, with mass, principal inertia tensor,
//!   restitution, friction, damping, gravity scale, linear/angular velocity and
//!   force/torque/impulse accumulation.
//! - **Collision detection**: sphere-sphere, sphere-box, sphere-capsule,
//!   capsule-capsule, box-capsule and box-box (SAT over 15 axes with
//!   reference-face clipping for up to 4 contact points, or closest-point
//!   edge-edge contacts).
//! - **Solver**: semi-implicit Euler integration with sequential impulses,
//!   accumulated normal impulses, Coulomb friction on two tangents, restitution
//!   above a threshold, warm starting from a persistent contact cache (local
//!   anchors + last step's impulses, applied before the iteration loop), and a
//!   split-impulse position pass (nonlinear Gauss-Seidel over the contact
//!   anchors with the full linear + angular effective mass, leaving velocities
//!   untouched). Defaults: 32 velocity iterations, 2 position iterations,
//!   0.4 correction, 0.005 m slop; a resting column of up to fourteen 0.5 m
//!   cubes stays standing. Optional CCD sub-stepping and sleeping islands are
//!   described under [`SolverConfig`].
//! - **Force fields**: optional [`ForceField`]s (softened point gravity,
//!   stratified buoyancy, a boundary-layer/tornado wind field with implicit
//!   drag, and box-shaped intervention volumes) are sampled once per dynamic
//!   body per step; with no fields the step is unchanged.
//! - **Joints**: optional [`Joint`]s between bodies — rigid [`JointKind::Distance`]
//!   rods, [`JointKind::Hinge`] revolute joints and soft [`JointKind::Spring`]
//!   dampers — solved in insertion order after the contact solver each velocity
//!   iteration, with a split-impulse position pass; with no joints the step is
//!   unchanged. Per-joint [`JointSettings`] add hinge angle limits, a hinge
//!   [`JointMotor`], a break threshold (`break_impulse`) and contact filtering
//!   between the connected pair (jointed bodies do not collide with each
//!   other unless `collide_connected` is set). Springs carry independent
//!   stiffness and damping coefficients.
//! - **Determinism**: contacts are generated in ascending body-index order and
//!   every iteration runs in a fixed order, so identical inputs produce
//!   bit-identical state on every platform.
//!
//! ```
//! use trit_physics::{BodyDesc, PhysicsWorld, Shape};
//!
//! let mut world = PhysicsWorld::earth();
//! let ground = world.add_fixed(Shape::cube(5.0), [0.0, -5.0, 0.0]);
//! let ball = world.add_body(
//!     BodyDesc::dynamic(Shape::sphere(0.5))
//!         .at([0.0, 2.0, 0.0])
//!         .with_restitution(0.0),
//! );
//! for _ in 0..240 {
//!     world.step(1.0 / 60.0);
//! }
//! let y = world.body(ball).position()[1];
//! assert!((y - 0.5).abs() < 0.05, "ball rests on the ground: y={y}");
//! assert!(ground.index() == 0);
//! ```
//!
//! Non-goals: soft bodies, cloth, fluid simulation, fracture, multithreaded
//! solving, and block/soft contact solvers (with plain sequential impulses a
//! 20-cube stack still topples even at 96 iterations; 16-18 layers need
//! non-default iteration counts). Large time steps should be split by the
//! caller (`step` clamps `dt` to 0.1 s).

#![forbid(unsafe_code)]

mod body;
mod cast;
mod collide;
mod field;
mod joint;
mod math;
mod shape;
mod world;

pub use body::{BodyDesc, BodyKind, RigidBody};
pub use cast::CastHit;
pub use field::{FieldId, FieldKind, ForceField, WindParams};
pub use joint::{Joint, JointId, JointKind, JointMotor, JointSettings};
pub use math::{Quat, Vec3};
pub use shape::Shape;
pub use world::{
    meters_to_mm, mm_to_meters, BodyId, ContactManifold, ContactPoint, PhysicsWorld, SolverConfig,
    StepStats,
};
