//! **L3 · gameplay** — player intent in, velocity out; the world owns the rest.
//!
//! The engine below this crate already answers "where is everything after a
//! tick" and "what is in the way". What it deliberately does not answer is
//! *why* a body should move: that is a game rule. This crate is the smallest
//! useful game rule — a player capsule with walk, run, crouch, gravity, jump and
//! a step-up — and it is still a value-level citizen of the layer below:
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
//! `frame_owned_dt_with(before_tick, after_tick)`.
//!
//! The player is a normal body on [`PLAYER_LAYER`], reacting only to
//! [`WORLD_LAYER`]. Its own body is excluded from the ground probe by that mask,
//! so "standing on the floor" is a query result, not a flag the solver wrote.
//!
//! The player is a vertical capsule, and its ground, stand-up and step-up probes
//! ask `World::overlaps_capsule_filtered` instead of the capsule's envelope. A
//! box corner outside the round foot is not ground, and a ceiling corner outside
//! the round top does not block standing. Slopes are level geometry's job: build
//! them as shallow stair boxes, and the same step-up walks them.
//!
//! No renderer, no frame loop, no checker: this crate only knows `trit-world` and
//! `trit-spatial`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use trit_spatial::{Aabb, Capsule, Shape};
use trit_world::{Body, World};

/// The layer a player body lives on.
pub const PLAYER_LAYER: u16 = 0x0002;
/// The layer level geometry and ordinary props live on.
pub const WORLD_LAYER: u16 = 0x0001;

/// Default envelope half extents of a standing player capsule: 300 × 900 × 300 mm.
pub const DEFAULT_HALF_MM: [i64; 3] = [150, 450, 150];
/// Half the envelope while crouching: 300 × 500 × 300 mm.
pub const CROUCH_HALF_MM: [i64; 3] = [150, 250, 150];
/// Default walking speed, millimetres per second.
pub const DEFAULT_SPEED_MM_S: i64 = 2_400;
/// Default running speed, millimetres per second.
pub const DEFAULT_RUN_SPEED_MM_S: i64 = 3_600;
/// Default crouching speed, millimetres per second.
pub const DEFAULT_CROUCH_SPEED_MM_S: i64 = 1_200;
/// Default jump speed, millimetres per second.
pub const DEFAULT_JUMP_MM_S: i64 = 4_500;
/// Default gravity, millimetres per second squared.
pub const DEFAULT_GRAVITY_MM_S2: i64 = 9_800;
/// Default eye height above the feet, millimetres.
pub const DEFAULT_EYE_MM: i64 = 1_600;
/// How far below the feet the ground probe reaches, millimetres.
pub const GROUND_PROBE_MM: i64 = 2;
/// Default highest lip the controller steps over, millimetres.
pub const DEFAULT_STEP_HEIGHT_MM: i64 = 300;
/// Resolution of the step-up search, millimetres.
pub const STEP_PROBE_MM: i64 = 10;

/// Build an axis-aligned stair ramp out of static boxes.
///
/// `from` is the foot of the ramp and `to` the top; only one of X/Z may change,
/// so the boxes stay axis-aligned. Each step rises by at most `rise_mm`, which
/// keeps every lip inside [`PlayerController::with_step_height`]'s reach. The
/// boxes extend 1 m below `from.y`, so the ramp is solid even when it stands on
/// a floor. Returns the number of boxes added.
///
/// A smooth slope is not a shape the axis-aligned solver has; a stair ramp is the same
/// slope expressed in shapes it does have, and the player's step-up walks it.
pub fn add_stair_ramp(
    world: &mut World,
    zone: u64,
    from: [i64; 3],
    to: [i64; 3],
    width_mm: i64,
    rise_mm: i64,
) -> usize {
    assert!(width_mm > 0, "ramp width must be positive");
    assert!(rise_mm > 0, "ramp rise must be positive");
    let dx = to[0] - from[0];
    let dz = to[2] - from[2];
    assert!(
        dx == 0 || dz == 0,
        "a stair ramp must run along exactly one axis"
    );
    assert!(dx != 0 || dz != 0, "a stair ramp needs horizontal length");
    let rise = to[1] - from[1];
    assert!(rise > 0, "a stair ramp must go up");
    let steps = ((rise + rise_mm - 1) / rise_mm) as usize;
    let half_w = width_mm / 2;
    let base = from[1] - 1_000;
    for i in 0..steps {
        let lo = i as i64;
        let hi = (i + 1) as i64;
        let n = steps as i64;
        let top = from[1] + rise * hi / n;
        let aabb = if dx != 0 {
            let x0 = from[0] + dx * lo / n;
            let x1 = from[0] + dx * hi / n;
            Aabb::new(
                [x0.min(x1), base, from[2] - half_w],
                [x0.max(x1), top, from[2] + half_w],
            )
        } else {
            let z0 = from[2] + dz * lo / n;
            let z1 = from[2] + dz * hi / n;
            Aabb::new(
                [from[0] - half_w, base, z0.min(z1)],
                [from[0] + half_w, top, z0.max(z1)],
            )
        };
        world.add_static_filtered(zone, aabb, WORLD_LAYER, u16::MAX);
    }
    steps
}

/// One frame of player intent.
///
/// Axes are milli-units in `-1000..=1000`, not pixels: the caller owns the
/// dead zone, key repeat and pointer-to-look mapping. `jump` is edge-triggered
/// by the controller, so holding it does not bunny-hop; `run` and `crouch` are
/// held states and are read every step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerInput {
    /// World +X intent, `-1000..=1000`.
    pub move_x: i32,
    /// World +Z intent, `-1000..=1000`.
    pub move_z: i32,
    /// Jump this step; only the rising edge is consumed.
    pub jump: bool,
    /// Hold to run.
    pub run: bool,
    /// Hold to crouch.
    pub crouch: bool,
}

impl PlayerInput {
    /// Walk along `x` / `z` at full stick, no jump.
    pub fn walk(x: i32, z: i32) -> Self {
        Self {
            move_x: x,
            move_z: z,
            ..Self::default()
        }
    }

    /// A jump request and no walk.
    pub fn jump() -> Self {
        Self {
            jump: true,
            ..Self::default()
        }
    }

    /// Ask this input to run.
    pub fn with_run(mut self) -> Self {
        self.run = true;
        self
    }

    /// Ask this input to crouch.
    pub fn with_crouch(mut self) -> Self {
        self.crouch = true;
        self
    }

    /// Build intent from the keys currently held.
    ///
    /// `held` is the engine's `InputFrame::held` / `Step::held` set: sorted key
    /// codes, not events. The map is the caller's because a key code is a host
    /// detail; [`PlayerKeyMap::wasd`] is a conventional starting point.
    pub fn from_held(held: &[u32], map: &PlayerKeyMap) -> Self {
        let down = |key: u32| held.binary_search(&key).is_ok();
        let mut x = 0i32;
        let mut z = 0i32;
        if down(map.right) {
            x += 1_000;
        }
        if down(map.left) {
            x -= 1_000;
        }
        if down(map.forward) {
            z += 1_000;
        }
        if down(map.back) {
            z -= 1_000;
        }
        Self {
            move_x: x,
            move_z: z,
            jump: down(map.jump),
            run: down(map.run),
            crouch: down(map.crouch),
        }
    }
}

/// Key codes for the conventional W/A/S/D + Space + Shift + Ctrl controls.
///
/// The numbers are the PC virtual-key codes used by the examples (W=87, A=65,
/// S=83, D=68, Space=32, Shift=16, Ctrl=17). A platform layer is free to map its
/// own codes; the gameplay crate never sees a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayerKeyMap {
    /// Forward (+Z).
    pub forward: u32,
    /// Back (-Z).
    pub back: u32,
    /// Left (-X).
    pub left: u32,
    /// Right (+X).
    pub right: u32,
    /// Jump edge.
    pub jump: u32,
    /// Hold to run.
    pub run: u32,
    /// Hold to crouch.
    pub crouch: u32,
}

impl PlayerKeyMap {
    /// W/A/S/D + Space + Shift + Ctrl.
    pub fn wasd() -> Self {
        Self {
            forward: 87,
            back: 83,
            left: 65,
            right: 68,
            jump: 32,
            run: 16,
            crouch: 17,
        }
    }
}

/// The movement state the controller is presenting.
///
/// This is the state a character animation graph would consume; the engine stops
/// at the state and does not own clips. `Crouch` wins over `Walk` / `Run` because
/// the body is actually shorter, not just slower. `Air` wins over everything
/// while the ground probe is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayerMotion {
    /// Standing still on the ground.
    Idle,
    /// Walking on the ground.
    Walk,
    /// Running on the ground.
    Run,
    /// Crouching on the ground, moving or not.
    Crouch,
    /// Not touching the ground (jumping or falling).
    Air,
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
    /// Current half extents (the y extent changes when crouching).
    pub half_mm: [i64; 3],
    /// Collision shape; a player is a vertical capsule.
    pub shape: Shape,
    /// Movement state for animation / HUD.
    pub motion: PlayerMotion,
}

/// A player capsule and the rules that turn [`PlayerInput`] into velocity.
#[derive(Clone, Debug)]
pub struct PlayerController {
    zone: u64,
    body: u64,
    half_mm: [i64; 3],
    stand_half_mm: [i64; 3],
    crouch_half_mm: [i64; 3],
    speed_mm_s: i64,
    run_speed_mm_s: i64,
    crouch_speed_mm_s: i64,
    jump_speed_mm_s: i64,
    gravity_mm_s2: i64,
    eye_mm: i64,
    step_height_mm: i64,
    jump_held: bool,
    grounded: bool,
    crouched: bool,
    motion: PlayerMotion,
}

impl PlayerController {
    /// Spawn a player whose feet are at `feet_mm`.
    ///
    /// The body is created on [`PLAYER_LAYER`] with a mask of [`WORLD_LAYER`],
    /// so it collides with ordinary level geometry but not with itself.
    pub fn spawn(world: &mut World, zone: u64, feet_mm: [i64; 3]) -> Self {
        let half_mm = DEFAULT_HALF_MM;
        let capsule = capsule_for_half(half_mm);
        let center = [
            feet_mm[0] + half_mm[0],
            feet_mm[1] + half_mm[1],
            feet_mm[2] + half_mm[2],
        ];
        let body = world.spawn_capsule_filtered(
            zone,
            center,
            capsule,
            [0, 0, 0],
            1,
            PLAYER_LAYER,
            WORLD_LAYER,
        );
        Self {
            zone,
            body,
            half_mm,
            stand_half_mm: half_mm,
            crouch_half_mm: CROUCH_HALF_MM,
            speed_mm_s: DEFAULT_SPEED_MM_S,
            run_speed_mm_s: DEFAULT_RUN_SPEED_MM_S,
            crouch_speed_mm_s: DEFAULT_CROUCH_SPEED_MM_S,
            jump_speed_mm_s: DEFAULT_JUMP_MM_S,
            gravity_mm_s2: DEFAULT_GRAVITY_MM_S2,
            eye_mm: DEFAULT_EYE_MM,
            step_height_mm: DEFAULT_STEP_HEIGHT_MM,
            jump_held: false,
            grounded: false,
            crouched: false,
            motion: PlayerMotion::Air,
        }
    }

    /// Walking speed in mm/s.
    pub fn with_speed(mut self, speed_mm_s: i64) -> Self {
        self.speed_mm_s = speed_mm_s.max(0);
        self
    }

    /// Running speed in mm/s.
    pub fn with_run_speed(mut self, run_speed_mm_s: i64) -> Self {
        self.run_speed_mm_s = run_speed_mm_s.max(0);
        self
    }

    /// Crouching speed in mm/s.
    pub fn with_crouch_speed(mut self, crouch_speed_mm_s: i64) -> Self {
        self.crouch_speed_mm_s = crouch_speed_mm_s.max(0);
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

    /// Highest lip the controller steps over, in mm. `0` disables step-up.
    pub fn with_step_height(mut self, step_height_mm: i64) -> Self {
        self.step_height_mm = step_height_mm.max(0);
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

    /// Current half extents (changes while crouching).
    pub fn half_mm(&self) -> [i64; 3] {
        self.half_mm
    }

    /// Half extents used while standing.
    pub fn stand_half_mm(&self) -> [i64; 3] {
        self.stand_half_mm
    }

    /// Half extents used while crouching.
    pub fn crouch_half_mm(&self) -> [i64; 3] {
        self.crouch_half_mm
    }

    /// Eye height above the feet.
    pub fn eye_height_mm(&self) -> i64 {
        self.eye_mm
    }

    /// Whether the body is currently crouched.
    pub fn crouched(&self) -> bool {
        self.crouched
    }

    /// The last movement state this controller presented.
    pub fn motion(&self) -> PlayerMotion {
        self.motion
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
            half_mm: body.half_mm,
            shape: body.shape,
            motion: self.motion,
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
            body.center_mm[1] + (self.eye_mm - body.half_mm[1]),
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
        let Some(mut body) = self.body(world) else {
            return false;
        };
        let jump_pressed = input.jump && !self.jump_held;
        self.jump_held = input.jump;

        // Crouch / stand before the ground probe: both keep the feet planted, so
        // the same floor answers. Standing is refused when the taller capsule
        // would enter a ceiling; the controller stays crouched instead of clipping.
        if input.crouch && !self.crouched {
            if world.set_body_capsule_keep_feet(
                self.zone,
                self.body,
                capsule_for_half(self.crouch_half_mm),
            ) {
                self.crouched = true;
                self.half_mm = self.crouch_half_mm;
                body = self.body(world).expect("body survived resize");
            }
        } else if !input.crouch && self.crouched {
            let feet = body.center_mm[1] - body.half_mm[1];
            // The player is a capsule. Asking the envelope would refuse a stand
            // under a ceiling corner that the round top would clear; ask the
            // shape that will actually occupy the space.
            if !self.capsule_hits_at(
                world,
                body.center_mm[0],
                feet,
                body.center_mm[2],
                self.stand_half_mm,
            ) && world.set_body_capsule_keep_feet(
                self.zone,
                self.body,
                capsule_for_half(self.stand_half_mm),
            ) {
                self.crouched = false;
                self.half_mm = self.stand_half_mm;
                body = self.body(world).expect("body survived resize");
            }
        }

        let mut grounded = self.probe_grounded(world, &body);
        let moving = input.move_x != 0 || input.move_z != 0;
        if grounded
            && !jump_pressed
            && moving
            && self.step_height_mm > 0
            && self.try_step_up(world, &body, &input)
        {
            body = self.body(world).expect("body survived step-up");
            grounded = self.probe_grounded(world, &body);
        }

        let airborne = !grounded || jump_pressed;
        self.motion = if airborne {
            PlayerMotion::Air
        } else if self.crouched {
            PlayerMotion::Crouch
        } else if !moving {
            PlayerMotion::Idle
        } else if input.run {
            PlayerMotion::Run
        } else {
            PlayerMotion::Walk
        };

        let speed_mm_s = match self.motion {
            PlayerMotion::Run => self.run_speed_mm_s,
            PlayerMotion::Crouch => self.crouch_speed_mm_s,
            _ => self.speed_mm_s,
        };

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

        let mut x = axis_speed(input.move_x, speed_mm_s);
        let mut z = axis_speed(input.move_z, speed_mm_s);
        if x != 0 && z != 0 {
            // Keep diagonal walking at the same top speed without floats.
            x = x * 707 / 1_000;
            z = z * 707 / 1_000;
        }
        velocity[0] = x;
        velocity[2] = z;

        self.grounded = grounded && !jump_pressed;
        if grounded {
            // Walking a capsule over the floor gives it roll spin through the
            // surface grip; a character stands rather than rolls, so clear the
            // spin while grounded or it creeps on after the keys are released.
            world.set_body_spin(self.zone, self.body, [0; 3]);
        }
        world.set_velocity(self.zone, self.body, velocity)
    }

    /// Whether the last [`PlayerController::step`] found ground.
    pub fn grounded(&self) -> bool {
        self.grounded
    }

    fn body(&self, world: &World) -> Option<Body> {
        world
            .zone(self.zone)
            .and_then(|zone| zone.body(self.body))
            .copied()
    }

    /// Whether the player capsule at this foot position overlaps anything the
    /// player reacts to.
    fn capsule_hits_at(
        &self,
        world: &World,
        x: i64,
        feet_y: i64,
        z: i64,
        half_mm: [i64; 3],
    ) -> bool {
        let capsule = capsule_for_half(half_mm);
        let center = [x, feet_y.saturating_add(half_mm[1]), z];
        // The player's own layer is excluded by the mask, so this is only
        // level geometry and props.
        !world
            .overlaps_capsule_filtered(self.zone, center, capsule, PLAYER_LAYER, WORLD_LAYER)
            .is_empty()
    }

    fn try_step_up(&self, world: &mut World, body: &Body, input: &PlayerInput) -> bool {
        let feet = body.center_mm[1] - body.half_mm[1];
        // Only a lip that is actually against the body is a step. Extending the
        // probe by a whole tick would lift the player off the floor a frame
        // before it reaches the wall, then drop it, and repeat. Two millimetres
        // matter because the capsule query treats surface contact as overlap: a
        // body resting flush at `face - 1` with a one-millimetre probe lands
        // exactly on the face and sees nothing.
        let dx = input.move_x.signum() as i64;
        let dz = input.move_z.signum() as i64;
        const REACH_MM: i64 = 2;

        let reach_x = body.center_mm[0].saturating_add(dx * REACH_MM);
        let reach_z = body.center_mm[2].saturating_add(dz * REACH_MM);

        // Start above the feet: the solver may rest a millimetre inside the
        // floor, and that overlap is not a step to climb. The probe is the
        // player's actual capsule, not its envelope, so a lip that only touches
        // the envelope corner is not a step.
        if !self.capsule_hits_at(
            world,
            reach_x,
            feet.saturating_add(1),
            reach_z,
            body.half_mm,
        ) {
            return false;
        }

        // The lowest clear lift is the step height. Searching in 10 mm units
        // keeps a 150 mm stair from making the body hop 300 mm and fall back.
        for lift in (STEP_PROBE_MM..=self.step_height_mm).step_by(STEP_PROBE_MM as usize) {
            // Look one millimetre *into* the lip at the raised height. Checking
            // only the current capsule would accept a 900 mm wall whose face
            // merely touches the raised capsule, then drop the player back down.
            if !self.capsule_hits_at(
                world,
                reach_x,
                feet.saturating_add(lift),
                reach_z,
                body.half_mm,
            ) {
                let center = [
                    reach_x,
                    body.center_mm[1].saturating_add(lift).saturating_add(1),
                    reach_z,
                ];
                return world.teleport_body(self.zone, self.body, center);
            }
        }
        false
    }

    fn probe_grounded(&self, world: &World, body: &Body) -> bool {
        let Some(capsule) = body.shape.capsule() else {
            let aabb = body.aabb();
            let probe = Aabb {
                min: [aabb.min[0], aabb.min[1] - GROUND_PROBE_MM, aabb.min[2]],
                max: [aabb.max[0], aabb.min[1], aabb.max[2]],
            };
            let hits = world.overlaps_filtered(self.zone, probe, PLAYER_LAYER, WORLD_LAYER);
            return !hits.bodies.is_empty() || !hits.statics.is_empty();
        };

        // A capsule's bottom is a hemisphere, not a flat slab. Probe with a
        // slightly inset sphere whose bottom is `GROUND_PROBE_MM` below the
        // feet: a box under the envelope corner but outside the round foot is
        // not ground, and a wall flush against the side does not count either.
        let feet = body.center_mm[1] - body.half_mm[1];
        let foot_radius = (capsule.radius_mm - 1).max(1);
        let foot_center = [
            body.center_mm[0],
            feet.saturating_add(foot_radius - GROUND_PROBE_MM),
            body.center_mm[2],
        ];
        // The query's mask is WORLD_LAYER, so the player's own PLAYER_LAYER body
        // never participates. Statics and ordinary props do.
        !world
            .overlaps_capsule_filtered(
                self.zone,
                foot_center,
                Capsule::new(foot_radius, 0),
                PLAYER_LAYER,
                WORLD_LAYER,
            )
            .is_empty()
    }
}

/// The capsule that has exactly this bounding box.
///
/// A vertical capsule's half extents are `[r, half_height + r, r]`, so the
/// radius is the x extent and the segment half-height is the difference. Player
/// authoring stays in half extents; only the solver sees the round shape.
fn capsule_for_half(half: [i64; 3]) -> Capsule {
    debug_assert_eq!(half[0], half[2], "a player capsule is round in plan");
    Capsule::new(half[0], half[1] - half[0])
}

fn axis_speed(axis: i32, speed_mm_s: i64) -> i64 {
    let axis = axis.clamp(-1_000, 1_000) as i64;
    axis * speed_mm_s / 1_000
}
