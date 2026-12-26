//! Rigid body description and state.

use crate::math::{add, cross, is_finite3, scale, sub, Quat, Vec3};
use crate::shape::Shape;

/// Whether a body is immovable or driven by the solver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyKind {
    /// Infinite mass, never moves; dynamic bodies collide against it.
    Fixed,
    /// Mass-bearing body integrated by [`crate::PhysicsWorld::step`].
    Dynamic,
}

/// Builder-style description passed to [`crate::PhysicsWorld::add_body`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyDesc {
    /// Collider geometry.
    pub shape: Shape,
    /// World-space centre of mass in metres.
    pub position: Vec3,
    /// World-space orientation.
    pub rotation: Quat,
    /// Initial linear velocity in m/s.
    pub linear_velocity: Vec3,
    /// Initial angular velocity in rad/s (world axes).
    pub angular_velocity: Vec3,
    /// Fixed or dynamic.
    pub kind: BodyKind,
    /// Explicit mass in kg for dynamic bodies (`None` = `1.0`).
    pub mass: Option<f64>,
    /// Coefficient of restitution `0..=1` (bounciness).
    pub restitution: f64,
    /// Coulomb friction coefficient (`>= 0`).
    pub friction: f64,
    /// Linear velocity damping per second (`>= 0`).
    pub linear_damping: f64,
    /// Angular velocity damping per second (`>= 0`).
    pub angular_damping: f64,
    /// Multiplier on world gravity (`0` = weightless).
    pub gravity_scale: f64,
}

impl BodyDesc {
    /// Dynamic body with default material (`restitution 0`, `friction 0.5`,
    /// no damping, full gravity).
    pub fn dynamic(shape: Shape) -> Self {
        Self {
            shape,
            position: [0.0; 3],
            rotation: Quat::IDENTITY,
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            kind: BodyKind::Dynamic,
            mass: None,
            restitution: 0.0,
            friction: 0.5,
            linear_damping: 0.0,
            angular_damping: 0.0,
            gravity_scale: 1.0,
        }
    }

    /// Immovable body (same material defaults as [`BodyDesc::dynamic`]).
    pub fn fixed(shape: Shape) -> Self {
        Self {
            kind: BodyKind::Fixed,
            ..Self::dynamic(shape)
        }
    }

    /// Sets the centre of mass.
    pub fn at(mut self, position: Vec3) -> Self {
        self.position = position;
        self
    }

    /// Sets the orientation.
    pub fn with_rotation(mut self, rotation: Quat) -> Self {
        self.rotation = rotation;
        self
    }

    /// Sets the initial linear velocity (m/s).
    pub fn with_linear_velocity(mut self, velocity: Vec3) -> Self {
        self.linear_velocity = velocity;
        self
    }

    /// Sets the initial angular velocity (rad/s, world axes).
    pub fn with_angular_velocity(mut self, angular_velocity: Vec3) -> Self {
        self.angular_velocity = angular_velocity;
        self
    }

    /// Sets the dynamic mass in kg (`<= 0` falls back to `1.0`).
    pub fn with_mass(mut self, mass: f64) -> Self {
        self.mass = Some(mass);
        self
    }

    /// Sets restitution (`0..=1`).
    pub fn with_restitution(mut self, restitution: f64) -> Self {
        self.restitution = restitution;
        self
    }

    /// Sets the friction coefficient.
    pub fn with_friction(mut self, friction: f64) -> Self {
        self.friction = friction;
        self
    }

    /// Sets linear and angular damping (per second).
    pub fn with_damping(mut self, linear: f64, angular: f64) -> Self {
        self.linear_damping = linear;
        self.angular_damping = angular;
        self
    }

    /// Sets the gravity multiplier.
    pub fn with_gravity_scale(mut self, gravity_scale: f64) -> Self {
        self.gravity_scale = gravity_scale;
        self
    }
}

/// State of one rigid body inside a [`crate::PhysicsWorld`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RigidBody {
    pub(crate) kind: BodyKind,
    pub(crate) shape: Shape,
    pub(crate) mass: f64,
    pub(crate) inv_mass: f64,
    pub(crate) inertia: Vec3,
    pub(crate) inv_inertia: Vec3,
    pub(crate) position: Vec3,
    pub(crate) rotation: Quat,
    pub(crate) linear_velocity: Vec3,
    pub(crate) angular_velocity: Vec3,
    pub(crate) force: Vec3,
    pub(crate) torque: Vec3,
    pub(crate) restitution: f64,
    pub(crate) friction: f64,
    pub(crate) linear_damping: f64,
    pub(crate) angular_damping: f64,
    pub(crate) gravity_scale: f64,
    /// Asleep bodies are skipped by integration and act as immovable in the
    /// solver until woken; see [`PhysicsWorld::wake_body`](crate::PhysicsWorld::wake_body).
    pub(crate) sleeping: bool,
    /// Seconds this body has stayed below the sleep thresholds.
    pub(crate) sleep_timer: f64,
}

fn finite_or_zero(value: Vec3) -> Vec3 {
    [
        if value[0].is_finite() { value[0] } else { 0.0 },
        if value[1].is_finite() { value[1] } else { 0.0 },
        if value[2].is_finite() { value[2] } else { 0.0 },
    ]
}

fn sanitize_shape(shape: Shape) -> Shape {
    match shape {
        Shape::Sphere { radius } => Shape::Sphere {
            radius: if radius.is_finite() {
                radius.max(1.0e-4)
            } else {
                1.0e-4
            },
        },
        Shape::Box { half_extents } => Shape::Box {
            half_extents: [
                if half_extents[0].is_finite() {
                    half_extents[0].max(1.0e-4)
                } else {
                    1.0e-4
                },
                if half_extents[1].is_finite() {
                    half_extents[1].max(1.0e-4)
                } else {
                    1.0e-4
                },
                if half_extents[2].is_finite() {
                    half_extents[2].max(1.0e-4)
                } else {
                    1.0e-4
                },
            ],
        },
        Shape::Capsule {
            radius,
            half_height,
        } => Shape::Capsule {
            radius: if radius.is_finite() {
                radius.max(1.0e-4)
            } else {
                1.0e-4
            },
            half_height: if half_height.is_finite() {
                half_height.max(0.0)
            } else {
                0.0
            },
        },
    }
}

impl RigidBody {
    pub(crate) fn from_desc(desc: &BodyDesc) -> Self {
        let shape = sanitize_shape(desc.shape);
        let position = finite_or_zero(desc.position);
        let rotation = desc.rotation.normalized();
        let linear_velocity = finite_or_zero(desc.linear_velocity);
        let angular_velocity = finite_or_zero(desc.angular_velocity);
        let restitution = if desc.restitution.is_finite() {
            desc.restitution.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let friction = if desc.friction.is_finite() {
            desc.friction.max(0.0)
        } else {
            0.5
        };
        let linear_damping = if desc.linear_damping.is_finite() {
            desc.linear_damping.max(0.0)
        } else {
            0.0
        };
        let angular_damping = if desc.angular_damping.is_finite() {
            desc.angular_damping.max(0.0)
        } else {
            0.0
        };
        let gravity_scale = if desc.gravity_scale.is_finite() {
            desc.gravity_scale
        } else {
            1.0
        };
        let (mass, inv_mass, inertia, inv_inertia) = match desc.kind {
            BodyKind::Fixed => (0.0, 0.0, [0.0; 3], [0.0; 3]),
            BodyKind::Dynamic => {
                let mass = desc
                    .mass
                    .filter(|m| m.is_finite() && *m > 0.0)
                    .unwrap_or(1.0);
                let inertia = shape.inertia_diagonal(mass);
                let inv_inertia = [
                    1.0 / inertia[0].max(1.0e-12),
                    1.0 / inertia[1].max(1.0e-12),
                    1.0 / inertia[2].max(1.0e-12),
                ];
                (mass, 1.0 / mass, inertia, inv_inertia)
            }
        };
        Self {
            kind: desc.kind,
            shape,
            mass,
            inv_mass,
            inertia,
            inv_inertia,
            position,
            rotation,
            linear_velocity,
            angular_velocity,
            force: [0.0; 3],
            torque: [0.0; 3],
            restitution,
            friction,
            linear_damping,
            angular_damping,
            gravity_scale,
            sleeping: false,
            sleep_timer: 0.0,
        }
    }

    /// Fixed or dynamic.
    pub fn kind(&self) -> BodyKind {
        self.kind
    }

    /// Whether this body is integrated by the solver (fixed bodies are not;
    /// a sleeping dynamic body still reports `true` here, check
    /// [`RigidBody::is_sleeping`] or [`RigidBody::is_active`]).
    pub fn is_dynamic(&self) -> bool {
        self.kind == BodyKind::Dynamic
    }

    /// Whether this dynamic body is asleep: its velocities are zero, gravity
    /// and forces are skipped and the solver treats it as immovable until it
    /// is woken.
    pub fn is_sleeping(&self) -> bool {
        self.sleeping
    }

    /// Whether this body is dynamic and awake (integrated and solved).
    pub fn is_active(&self) -> bool {
        self.is_dynamic() && !self.sleeping
    }

    /// Puts the body to sleep: zero velocities and accumulated forces, and
    /// clear its inverse mass/inertia so the solver holds it still.
    pub(crate) fn fall_asleep(&mut self) {
        if !self.is_dynamic() {
            return;
        }
        self.sleeping = true;
        self.linear_velocity = [0.0; 3];
        self.angular_velocity = [0.0; 3];
        self.force = [0.0; 3];
        self.torque = [0.0; 3];
        self.inv_mass = 0.0;
        self.inv_inertia = [0.0; 3];
    }

    /// Wakes a sleeping body, restoring its inverse mass/inertia and resetting
    /// the sleep timer. Waking an awake body resets its timer too.
    pub(crate) fn wake(&mut self) {
        if !self.is_dynamic() {
            return;
        }
        self.sleep_timer = 0.0;
        if !self.sleeping {
            return;
        }
        self.sleeping = false;
        self.inv_mass = 1.0 / self.mass.max(1.0e-12);
        self.inv_inertia = [
            1.0 / self.inertia[0].max(1.0e-12),
            1.0 / self.inertia[1].max(1.0e-12),
            1.0 / self.inertia[2].max(1.0e-12),
        ];
    }

    /// Collider geometry (sanitised at insertion).
    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// Mass in kg (`0` for fixed bodies).
    pub fn mass(&self) -> f64 {
        self.mass
    }

    /// Principal inertia `[Ix, Iy, Iz]` in the body frame.
    pub fn inertia(&self) -> Vec3 {
        self.inertia
    }

    /// World-space centre of mass in metres.
    pub fn position(&self) -> Vec3 {
        self.position
    }

    /// World-space orientation.
    pub fn rotation(&self) -> Quat {
        self.rotation
    }

    /// Linear velocity in m/s.
    pub fn linear_velocity(&self) -> Vec3 {
        self.linear_velocity
    }

    /// Angular velocity in rad/s (world axes).
    pub fn angular_velocity(&self) -> Vec3 {
        self.angular_velocity
    }

    /// Restitution `0..=1`.
    pub fn restitution(&self) -> f64 {
        self.restitution
    }

    /// Friction coefficient.
    pub fn friction(&self) -> f64 {
        self.friction
    }

    /// Teleports the body (also clears accumulated forces for this step).
    pub fn set_position(&mut self, position: Vec3) {
        if is_finite3(position) {
            self.wake();
            self.position = position;
        }
    }

    /// Sets the orientation (non-finite quaternions are ignored).
    pub fn set_rotation(&mut self, rotation: Quat) {
        if rotation.x.is_finite()
            && rotation.y.is_finite()
            && rotation.z.is_finite()
            && rotation.w.is_finite()
        {
            self.wake();
            self.rotation = rotation.normalized();
        }
    }

    /// Sets the linear velocity (non-finite values are zeroed).
    pub fn set_linear_velocity(&mut self, velocity: Vec3) {
        if self.is_dynamic() {
            self.wake();
            self.linear_velocity = finite_or_zero(velocity);
        }
    }

    /// Sets the angular velocity (non-finite values are zeroed).
    pub fn set_angular_velocity(&mut self, angular_velocity: Vec3) {
        if self.is_dynamic() {
            self.wake();
            self.angular_velocity = finite_or_zero(angular_velocity);
        }
    }

    /// Sets restitution (`0..=1`).
    pub fn set_restitution(&mut self, restitution: f64) {
        if restitution.is_finite() {
            self.restitution = restitution.clamp(0.0, 1.0);
        }
    }

    /// Sets the friction coefficient (`>= 0`).
    pub fn set_friction(&mut self, friction: f64) {
        if friction.is_finite() {
            self.friction = friction.max(0.0);
        }
    }

    /// Sets the gravity multiplier.
    pub fn set_gravity_scale(&mut self, gravity_scale: f64) {
        if gravity_scale.is_finite() {
            self.gravity_scale = gravity_scale;
        }
    }

    /// Clears accumulated forces and torques (called automatically after each
    /// [`crate::PhysicsWorld::step`]).
    pub fn clear_forces(&mut self) {
        self.force = [0.0; 3];
        self.torque = [0.0; 3];
    }

    /// World-space velocity of the material point currently at `world_point`.
    pub fn velocity_at(&self, world_point: Vec3) -> Vec3 {
        let r = sub(world_point, self.position);
        add(self.linear_velocity, cross(self.angular_velocity, r))
    }

    /// Applies an impulse (kg·m/s) at `world_point`, changing linear and
    /// angular velocity immediately. Fixed bodies ignore impulses.
    pub fn apply_impulse(&mut self, impulse: Vec3, world_point: Vec3) {
        if !self.is_dynamic() || !is_finite3(impulse) || !is_finite3(world_point) {
            return;
        }
        self.wake();
        self.linear_velocity = add(self.linear_velocity, scale(impulse, self.inv_mass));
        let r = sub(world_point, self.position);
        let torque_impulse = cross(r, impulse);
        self.angular_velocity = add(
            self.angular_velocity,
            self.inv_inertia_world(torque_impulse),
        );
    }

    /// Applies an impulse through the centre of mass (no torque).
    pub fn apply_central_impulse(&mut self, impulse: Vec3) {
        self.apply_impulse(impulse, self.position);
    }

    /// Accumulates a force (N) applied at `world_point` for the next step.
    pub fn apply_force(&mut self, force: Vec3, world_point: Vec3) {
        if !self.is_dynamic() || !is_finite3(force) || !is_finite3(world_point) {
            return;
        }
        self.wake();
        self.force = add(self.force, force);
        let r = sub(world_point, self.position);
        self.torque = add(self.torque, cross(r, force));
    }

    /// Accumulates a force through the centre of mass.
    pub fn apply_central_force(&mut self, force: Vec3) {
        self.apply_force(force, self.position);
    }

    /// Accumulates a pure torque (N·m) for the next step.
    pub fn apply_torque(&mut self, torque: Vec3) {
        if self.is_dynamic() && is_finite3(torque) {
            self.wake();
            self.torque = add(self.torque, torque);
        }
    }

    pub(crate) fn inv_inertia_world(&self, v: Vec3) -> Vec3 {
        let local = self.rotation.conjugate().rotate(v);
        let scaled = [
            local[0] * self.inv_inertia[0],
            local[1] * self.inv_inertia[1],
            local[2] * self.inv_inertia[2],
        ];
        self.rotation.rotate(scaled)
    }

    pub(crate) fn integrate_velocities(&mut self, gravity: Vec3, dt: f64) {
        if !self.is_dynamic() || self.sleeping {
            self.force = [0.0; 3];
            self.torque = [0.0; 3];
            return;
        }
        let accel = add(
            scale(gravity, self.gravity_scale),
            scale(self.force, self.inv_mass),
        );
        self.linear_velocity = add(self.linear_velocity, scale(accel, dt));
        let angular_accel = self.inv_inertia_world(self.torque);
        self.angular_velocity = add(self.angular_velocity, scale(angular_accel, dt));
        if self.linear_damping > 0.0 {
            let factor = 1.0 / (1.0 + self.linear_damping * dt);
            self.linear_velocity = scale(self.linear_velocity, factor);
        }
        if self.angular_damping > 0.0 {
            let factor = 1.0 / (1.0 + self.angular_damping * dt);
            self.angular_velocity = scale(self.angular_velocity, factor);
        }
        self.force = [0.0; 3];
        self.torque = [0.0; 3];
    }

    pub(crate) fn integrate_position(&mut self, dt: f64) {
        if !self.is_dynamic() || self.sleeping {
            return;
        }
        self.position = add(self.position, scale(self.linear_velocity, dt));
        self.rotation = self.rotation.integrate(self.angular_velocity, dt);
        // Guard against runaway states from invalid caller inputs.
        if !is_finite3(self.position) {
            self.position = [0.0; 3];
            self.linear_velocity = [0.0; 3];
        }
        if !self.linear_velocity.iter().all(|v| v.is_finite()) {
            self.linear_velocity = [0.0; 3];
        }
        if !self.angular_velocity.iter().all(|v| v.is_finite()) {
            self.angular_velocity = [0.0; 3];
        }
    }
}
