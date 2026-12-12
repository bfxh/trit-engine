//! **L3 · gameplay** — player intent in, velocity out; the world owns the rest.
//!
//! The engine below this crate already answers "where is everything after a
//! tick" and "what is in the way". What it deliberately does not answer is
//! *why* a body should move: that is a game rule. This crate is the smallest
//! useful game rule — a player box with walk, gravity and jump — and it is
//! still a value-level citizen of the layer below:
//!
//! ```text
//! input (PlayerInput) -> PlayerController::step -> World::set_velocity
//!                                             -> World::tick (collision)
//! ```
//!
//! `step` runs **before** `World::tick`, never after: a controller that writes
//! velocity after the solver has already moved the body is one tick late and
//! cannot stop at a wall. The [`Runtime`](https://docs.rs/trit-runtime) hook
//! that gives it that position is
//! `frame_owned_dt_with(before_tick, after_tick)`; the camera follow belongs in
//! `after_tick`, because only then is the body at the position the frame draws.
//!
//! The player is a normal body on [`PLAYER_LAYER`], reacting only to
//! [`WORLD_LAYER`]. Its own body is excluded from the ground probe by that mask,
//! so "standing on the floor" is a query result, not a flag the solver wrote.
//!
//! No renderer, no frame loop, no checker: this crate only knows
//! `trit-world` and `trit-spatial`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use trit_spatial::Aabb;
use trit_world::{Body, World};

/// The layer a player body lives on.
pub const PLAYER_LAYER: u16 = 0x0002;
/// The layer level geometry and ordinary props live on.
pub const WORLD_LAYER: u16 = 0x0001;

/// Default half extents of a player box: 300 × 900 × 300 mm.
pub const DEFAULT_HALF_MM: [i64; 3] = [150, 450, 150];
/// Default walking speed, millimetres per second.
pub const DEFAULT_SPEED_MM_S: i64 = 2_400;
/// Default jump speed, millimetres per second.
pub const DEFAULT_JUMP_MM_S: i64 = 4_500;
/// Default gravity, millimetres per second squared.
pub const DEFAULT_GRAVITY_MM_S2: i64 = 9_800;
/// Default eye height above the feet, millimetres.
pub const DEFAULT_EYE_MM: i64 = 1_600;
/// How far below the feet the ground probe reaches, millimetres.
pub const GROUND_PROBE_MM: i64 = 2;

/// One frame of player intent.
///
/// Axes are milli-units in `-1000..=1000`, not pixels: the caller owns the
/// dead zone, key repeat and pointer-to-look mapping. `jump` is edge-triggered
/// by the controller, so holding it does not bunny-hop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerInput {
    /// World +X intent, `-1000..=1000`.
    pub move_x: i32,
    /// World +Z intent, `-1000..=1000`.
    pub move_z: i32,
    /// Jump this step; only the rising edge is consumed.
    pub jump: bool,
}

impl PlayerInput {
    /// Walk along `x` / `z` at full stick, no jump.
    pub fn walk(x: i32, z: i32) -> Self {
        Self {
            move_x: x,
            move_z: z,
            jump: false,
        }
    }

    /// A jump request and no walk.
    pub fn jump() -> Self {
        Self {
            jump: true,
            ..Self::default()
        }
    }
}

/// What the controller can see about its body after a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayerState {
    /// Body id in the world.
    pub body: u64,
    /// Zone the body lives in.
    pub zone: u64,
    /// Body centre, millimetres.
    pub center_mm: [i64; 3],
    /// Current velocity, millimetres per second.
    pub velocity_mm_s: [i64; 3],
    /// Whether the ground probe found level geometry under the feet.
    pub grounded: bool,
}

/// A player box and the rules that turn [`PlayerInput`] into velocity.
#[derive(Clone, Debug)]
pub struct PlayerController {
    zone: u64,
    body: u64,
    half_mm: [i64; 3],
    speed_mm_s: i64,
    jump_speed_mm_s: i64,
    gravity_mm_s2: i64,
    eye_mm: i64,
    jump_held: bool,
    grounded: bool,
}

impl PlayerController {
    /// Spawn a player whose feet are at `feet_mm`.
    ///
    /// The body is created on [`PLAYER_LAYER`] with a mask of [`WORLD_LAYER`],
    /// so it collides with ordinary level geometry but not with itself.
    pub fn spawn(world: &mut World, zone: u64, feet_mm: [i64; 3]) -> Self {
        let half_mm = DEFAULT_HALF_MM;
        let aabb = Aabb::new(
            feet_mm,
            [
                feet_mm[0] + 2 * half_mm[0],
                feet_mm[1] + 2 * half_mm[1],
                feet_mm[2] + 2 * half_mm[2],
            ],
        );
        let body = world.spawn_filtered(zone, aabb, [0, 0, 0], 1, PLAYER_LAYER, WORLD_LAYER);
        Self {
            zone,
            body,
            half_mm,
            speed_mm_s: DEFAULT_SPEED_MM_S,
            jump_speed_mm_s: DEFAULT_JUMP_MM_S,
            gravity_mm_s2: DEFAULT_GRAVITY_MM_S2,
            eye_mm: DEFAULT_EYE_MM,
            jump_held: false,
            grounded: false,
        }
    }

    /// Walking speed in mm/s.
    pub fn with_speed(mut self, speed_mm_s: i64) -> Self {
        self.speed_mm_s = speed_mm_s.max(0);
        self
    }

    /// Jump speed in mm/s.
    pub fn with_jump_speed(mut self, jump_speed_mm_s: i64) -> Self {
        self.jump_speed_mm_s = jump_speed_mm_s.max(0);
        self
    }

    /// Gravity in mm/s².
    pub fn with_gravity(mut self, gravity_mm_s2: i64) -> Self {
        self.gravity_mm_s2 = gravity_mm_s2.max(0);
        self
    }

    /// Eye height above the feet in mm.
    pub fn with_eye_height(mut self, eye_mm: i64) -> Self {
        self.eye_mm = eye_mm.max(0);
        self
    }

    /// Body id this controller drives.
    pub fn body_id(&self) -> u64 {
        self.body
    }

    /// Zone this controller drives.
    pub fn zone(&self) -> u64 {
        self.zone
    }

    /// Half extents used at spawn.
    pub fn half_mm(&self) -> [i64; 3] {
        self.half_mm
    }

    /// Eye height above the feet.
    pub fn eye_height_mm(&self) -> i64 {
        self.eye_mm
    }

    /// The body's current state, or `None` if it was despawned.
    pub fn state(&self, world: &World) -> Option<PlayerState> {
        let body = world.zone(self.zone)?.body(self.body)?;
        Some(PlayerState {
            body: self.body,
            zone: self.zone,
            center_mm: body.center_mm,
            velocity_mm_s: body.velocity_mm_s,
            grounded: self.probe_grounded(world, body),
        })
    }

    /// Eye position for a camera built from this player, or `None` if despawned.
    pub fn eye_mm(&self, world: &World) -> Option<[i64; 3]> {
        let body = world.zone(self.zone)?.body(self.body)?;
        Some(self.eye_from_body(body))
    }

    /// Eye position for a body this controller owns.
    pub fn eye_from_body(&self, body: &Body) -> [i64; 3] {
        [
            body.center_mm[0],
            body.center_mm[1] + (self.eye_mm - self.half_mm[1]),
            body.center_mm[2],
        ]
    }

    /// Write this step's velocity. Call before [`World::tick`].
    ///
    /// Returns `false` if the body no longer exists. The controller does not
    /// remember a grounded flag from a previous frame for the jump decision:
    /// it probes the world it is about to tick, so a body that was teleported
    /// or had its floor removed does not jump off nothing.
    pub fn step(&mut self, world: &mut World, input: PlayerInput, dt_ns: u64) -> bool {
        let Some(body) = world
            .zone(self.zone)
            .and_then(|zone| zone.body(self.body))
            .copied()
        else {
            return false;
        };
        let grounded = self.probe_grounded(world, &body);
        let jump_pressed = input.jump && !self.jump_held;
        self.jump_held = input.jump;

        let mut velocity = body.velocity_mm_s;
        if grounded && velocity[1] <= 0 {
            velocity[1] = 0;
        }
        if jump_pressed && grounded {
            velocity[1] = self.jump_speed_mm_s;
        } else if !grounded {
            let drop = (self.gravity_mm_s2 as i128 * dt_ns as i128 / 1_000_000_000) as i64;
            velocity[1] = velocity[1].saturating_sub(drop);
        }

        let mut x = axis_speed(input.move_x, self.speed_mm_s);
        let mut z = axis_speed(input.move_z, self.speed_mm_s);
        if x != 0 && z != 0 {
            // Keep diagonal walking at the same top speed without floats.
            x = x * 707 / 1_000;
            z = z * 707 / 1_000;
        }
        velocity[0] = x;
        velocity[2] = z;

        self.grounded = grounded && !jump_pressed;
        world.set_velocity(self.zone, self.body, velocity)
    }

    /// Whether the last [`PlayerController::step`] found ground.
    pub fn grounded(&self) -> bool {
        self.grounded
    }

    fn probe_grounded(&self, world: &World, body: &Body) -> bool {
        let aabb = body.aabb();
        let probe = Aabb {
            min: [aabb.min[0], aabb.min[1] - GROUND_PROBE_MM, aabb.min[2]],
            max: [aabb.max[0], aabb.min[1], aabb.max[2]],
        };
        // The query's mask is WORLD_LAYER, so the player's own PLAYER_LAYER body
        // never participates. Statics and ordinary props do.
        let hits = world.overlaps_filtered(self.zone, probe, PLAYER_LAYER, WORLD_LAYER);
        !hits.bodies.is_empty() || !hits.statics.is_empty()
    }
}

fn axis_speed(axis: i32, speed_mm_s: i64) -> i64 {
    let axis = axis.clamp(-1_000, 1_000) as i64;
    axis * speed_mm_s / 1_000
}
