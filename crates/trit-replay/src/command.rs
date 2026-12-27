//! Replayable world commands, their validation and their effects.
//!
//! Validation is complete before the world is touched: zone existence, target
//! existence, half extents, checked box arithmetic and the broad-phase cell budget
//! are all decided first. Each successful command then performs at most one world
//! mutation through the public [`World`] API.
//!
//! # Zone rule
//!
//! [`World::spawn`] creates a zone on first use, but `despawn`, `teleport_body`,
//! `set_velocity` and `set_body_asset` only touch a zone that already exists. Replay
//! commands resolve that asymmetry in the strict direction: **no command creates a
//! zone implicitly**. Every zone-bearing command requires the zone to exist (create
//! it with `World::zone_mut` before recording), and zone `0` is always rejected.
//! Empty zones survive `World::to_scene_text`, so a replay rebuilt from the initial
//! text has the same zones as the recorded world.

use trit_world::{
    Aabb, Body, Capsule, FieldSpec, JointKind, World, WorldJointSettings, LAYER_DEFAULT,
};

use crate::error::ReplayError;
use crate::MAX_SIGNAL_BYTES;

/// Largest number of broad-phase cells one spawned or added box may touch.
///
/// The world grids store one hash bucket per cell a box overlaps, so an
/// arithmetically valid but enormous box (for example `max_mm = [i64::MAX; 3]`)
/// would abort the process on allocation during grid insertion. `SpawnBox` and
/// `AddStatic` reject such a box with [`ReplayError::BoundsTooLarge`] before
/// touching the world. The limit is the same generous bound the editor uses: at
/// 2000 mm cells it still allows a 200 m cube or a 2 km x 2 km one-cell-thick floor.
pub const MAX_BOX_CELLS: u64 = 1_048_576;

/// One world command that can be recorded and replayed.
///
/// Every zone-bearing variant requires `zone != 0` and an existing zone; zones are
/// never created implicitly. Commands are plain data (`Clone + Eq`) so they can be
/// stored in frames, compared and serialized.
///
/// Not every command is available from the mod scripting language: `SetBodyAsset`,
/// `AddStatic`, `RemoveStatic`, `AddField`, `SetField`, `RemoveField`, the
/// joint commands `AddJoint`, `SetJoint`, `SetJointSettings`, `RemoveJoint`, and the material
/// and orientation commands `SetBodyFriction`, `SetWorldSleeping`,
/// `SetBodySleeping`, `SetStaticFriction`, `SetBodyOrientation`,
/// `SetBodySpin` have no script opcode, but
/// scripts can emit the other variants, which
/// [`From<trit_mod::Command>`] converts (with `asset = 0` for `SpawnBox` and
/// `EmitSignal` mapped to [`ReplayCommand::Signal`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayCommand {
    /// Spawn an axis-aligned box body in an existing zone.
    SpawnBox {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// Centre in millimetres.
        center_mm: [i64; 3],
        /// Half extents in millimetres; each must be strictly greater than zero.
        half_mm: [i64; 3],
        /// Initial velocity in millimetres per second.
        velocity_mm_s: [i64; 3],
        /// Mass; `0` means immovable.
        mass: u32,
        /// Package asset id; `0` selects the frame default.
        asset: u64,
    },
    /// Remove an existing body. The id counter is not decremented.
    Despawn {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
    },
    /// Move an existing body to a new centre, forgetting its previous centre.
    Teleport {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
        /// New centre in millimetres; `center ± half` must fit in `i64`.
        center_mm: [i64; 3],
    },
    /// Replace an existing body's velocity.
    SetVelocity {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
        /// New velocity in millimetres per second.
        velocity_mm_s: [i64; 3],
    },
    /// Point an existing body at another package asset.
    SetBodyAsset {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
        /// Package asset id; `0` selects the frame default.
        asset: u64,
    },
    /// Replace an existing body's orientation, a Q30 unit quaternion
    /// `[x, y, z, w]`.
    ///
    /// The world normalises the quaternion (zero falls back to identity) and
    /// writes it to both the current and previous orientation, so view
    /// interpolation does not smear across the jump.
    SetBodyOrientation {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
        /// New orientation as Q30 `[x, y, z, w]`.
        orientation_q30: [i32; 4],
    },
    /// Replace an existing body's angular velocity, milliradians per second,
    /// world axes.
    ///
    /// Components are clamped to [`trit_world::MAX_BODY_SPIN_MRAD_S`] by the
    /// world setter.
    SetBodySpin {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
        /// New angular velocity `[x, y, z]` in milliradians per second.
        spin_mrad_s: [i64; 3],
    },
    /// Replace an existing body's Coulomb friction in per mille (`0..=1000`).
    ///
    /// Values above 1000 are rejected before the world is touched. The world
    /// resolves OBB contacts against the other surface with
    /// `isqrt(fa · fb)` (a static wall participates as 500‰) and wakes the
    /// body so a resting stack re-solves its contacts.
    SetBodyFriction {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
        /// New friction coefficient per mille (`0..=1000`).
        friction_permille: u16,
    },
    /// Enable or disable automatic sleeping islands for the whole world.
    SetWorldSleeping {
        /// Whether low-speed islands may fall asleep after `SLEEP_TICKS`.
        enabled: bool,
    },
    /// Put one dynamic body to sleep or wake its joint island.
    SetBodySleeping {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
        /// `true` puts the body to sleep; `false` wakes its joint island.
        sleeping: bool,
    },
    /// Change a static surface's Coulomb friction in per mille (`0..=1000`).
    ///
    /// Values above 1000 are rejected before the world is touched. The zone is
    /// woken so rotated OBB contacts resolve against the new coefficient.
    SetStaticFriction {
        /// Zone holding the static; must exist and be non-zero.
        zone: u64,
        /// Static id.
        id: u64,
        /// New friction coefficient per mille (`0..=1000`).
        friction_permille: u16,
    },
    /// Spawn a vertical capsule body in an existing zone.
    ///
    /// Mirrors `spawn_capsule_filtered_asset`: `center_mm` is the capsule
    /// centre, `radius_mm > 0`, `half_height_mm >= 0` is the cylindrical half
    /// length, and the envelope `center ± (r, r + h, r)` must be checked and
    /// within the broad-phase cell budget.
    SpawnCapsule {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// Capsule centre in millimetres.
        center_mm: [i64; 3],
        /// Hemisphere radius in millimetres; must be positive.
        radius_mm: i64,
        /// Cylindrical half height in millimetres; must be non-negative.
        half_height_mm: i64,
        /// Initial velocity in millimetres per second.
        velocity_mm_s: [i64; 3],
        /// Mass; `0` means immovable.
        mass: u32,
        /// Collision category bits.
        layer: u16,
        /// Collision mask bits.
        mask: u16,
        /// Package asset id; `0` selects the frame default.
        asset: u64,
    },
    /// Replace an existing body's collision layer and mask.
    SetBodyFilter {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
        /// Collision category bits.
        layer: u16,
        /// Collision mask bits.
        mask: u16,
    },
    /// Resize a body to a box while keeping the sole of its feet at the same
    /// height (`set_body_half_keep_feet`). Non-negative extents only.
    ResizeBodyBox {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
        /// New box half extents in millimetres; each must be `>= 0`.
        half_mm: [i64; 3],
    },
    /// Reshape a body into a vertical capsule while keeping its feet at the
    /// same height (`set_body_capsule_keep_feet`).
    ResizeBodyCapsule {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id.
        body: u64,
        /// Hemisphere radius in millimetres; must be positive.
        radius_mm: i64,
        /// Cylindrical half height in millimetres; must be non-negative.
        half_height_mm: i64,
    },
    /// Apply a world-space linear impulse at an offset from the centre of mass
    /// (`apply_body_impulse_at_point`); an off-centre kick also spins the body.
    ApplyBodyImpulse {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id; must be dynamic (`mass > 0`).
        body: u64,
        /// Impulse `mass · mm / s`.
        impulse_mass_mm_s: [i64; 3],
        /// Offset from the body centre in millimetres.
        offset_mm: [i64; 3],
    },
    /// Apply a pure world-space torque impulse (`apply_body_angular_impulse`).
    ApplyBodyAngularImpulse {
        /// Zone holding the body; must exist and be non-zero.
        zone: u64,
        /// Body id; must be dynamic (`mass > 0`).
        body: u64,
        /// Torque impulse `mass · mm² / s`.
        torque_impulse: [i64; 3],
    },
    /// Wake every sleeping body and clear all sleep idle counters
    /// (`World::wake_all`).
    WakeAllBodies,
    /// Add a vertical capsule static with a filter and asset id.
    AddStaticCapsule {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// Capsule centre in millimetres.
        center_mm: [i64; 3],
        /// Hemisphere radius in millimetres; must be positive.
        radius_mm: i64,
        /// Cylindrical half height in millimetres; must be non-negative.
        half_height_mm: i64,
        /// Collision category bits.
        layer: u16,
        /// Collision mask bits.
        mask: u16,
        /// Package asset id; `0` selects the frame default.
        asset: u64,
    },
    /// Move or resize an existing static (`World::move_static`); a capsule
    /// static may only be translated.
    MoveStatic {
        /// Zone holding the static; must exist and be non-zero.
        zone: u64,
        /// Static id.
        id: u64,
        /// New lower corner in millimetres.
        min_mm: [i64; 3],
        /// New upper corner in millimetres.
        max_mm: [i64; 3],
    },
    /// Replace an existing static's collision layer and mask.
    SetStaticFilter {
        /// Zone holding the static; must exist and be non-zero.
        zone: u64,
        /// Static id.
        id: u64,
        /// Collision category bits.
        layer: u16,
        /// Collision mask bits.
        mask: u16,
    },
    /// Replace an existing static's package asset id (`0` clears it).
    SetStaticAsset {
        /// Zone holding the static; must exist and be non-zero.
        zone: u64,
        /// Static id.
        id: u64,
        /// Package asset id; `0` clears it.
        asset: u64,
    },
    /// Replace a static's rolling grip in per mille (`0..=1000`).
    SetStaticRollingGrip {
        /// Zone holding the static; must exist and be non-zero.
        zone: u64,
        /// Static id.
        id: u64,
        /// Rolling grip coefficient per mille.
        grip_permille: u16,
    },
    /// Add a moving box platform (`World::add_platform`). The returned id is
    /// the static id, usable by `SetPlatform*` and `RemoveStatic`.
    AddPlatform {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// Lower corner in millimetres.
        min_mm: [i64; 3],
        /// Upper corner in millimetres.
        max_mm: [i64; 3],
        /// Platform velocity in millimetres per second.
        velocity_mm_s: [i64; 3],
        /// Collision category bits.
        layer: u16,
        /// Collision mask bits.
        mask: u16,
    },
    /// Add a moving vertical capsule platform (`World::add_capsule_platform`).
    AddCapsulePlatform {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// Capsule centre in millimetres.
        center_mm: [i64; 3],
        /// Hemisphere radius in millimetres; must be positive.
        radius_mm: i64,
        /// Cylindrical half height in millimetres; must be non-negative.
        half_height_mm: i64,
        /// Platform velocity in millimetres per second.
        velocity_mm_s: [i64; 3],
        /// Collision category bits.
        layer: u16,
        /// Collision mask bits.
        mask: u16,
    },
    /// Replace a platform's velocity.
    SetPlatformVelocity {
        /// Platform (static) id; must be a platform.
        id: u64,
        /// New velocity in millimetres per second.
        velocity_mm_s: [i64; 3],
    },
    /// Replace a platform's sideways friction in per mille (`0..=1000`).
    SetPlatformFriction {
        /// Platform (static) id; must be a platform.
        id: u64,
        /// Sideways friction coefficient per mille.
        friction_permille: u16,
    },
    /// Replace a platform's rolling grip in per mille (`0..=1000`).
    SetPlatformRollingGrip {
        /// Platform (static) id; must be a platform.
        id: u64,
        /// Rolling grip coefficient per mille.
        grip_permille: u16,
    },
    /// Add an axis-aligned trigger volume to an existing zone.
    AddTrigger {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// Lower corner in millimetres.
        min_mm: [i64; 3],
        /// Upper corner in millimetres.
        max_mm: [i64; 3],
    },
    /// Remove an existing trigger by id.
    RemoveTrigger {
        /// Trigger id; must exist.
        id: u64,
    },
    /// Remove every force field from every zone (`World::clear_fields`).
    ClearFields,
    /// Remove every joint from every zone (`World::clear_joints`).
    ClearJoints,
    /// Set or clear a zone's out-of-bounds volume (`World::set_bounds`).
    SetBounds {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// `Some((min, max))` sets the volume; `None` clears it.
        bounds: Option<([i64; 3], [i64; 3])>,
    },
    /// Add an axis-aligned static box to an existing zone.
    AddStatic {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// Lower corner in millimetres; each axis must be `<= max_mm`.
        min_mm: [i64; 3],
        /// Upper corner in millimetres; `max - min` must fit in `i64`.
        max_mm: [i64; 3],
        /// Package asset id; `0` selects the frame default.
        asset: u64,
    },
    /// Remove an existing static box.
    RemoveStatic {
        /// Zone holding the static; must exist and be non-zero.
        zone: u64,
        /// Static id.
        id: u64,
    },
    /// Add a force field to an existing zone and return its new id.
    ///
    /// The spec uses the world layer's integer millimetre units. A disabled or
    /// out-of-domain spec is accepted and stays inert, matching [`World::add_field`].
    AddField {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// Enabled flag and parameters.
        spec: FieldSpec,
    },
    /// Replace an existing force field's parameters, including its enabled flag.
    SetField {
        /// Field id; must exist.
        id: u64,
        /// New enabled flag and parameters.
        spec: FieldSpec,
    },
    /// Remove an existing force field. The id counter is not decremented.
    RemoveField {
        /// Field id; must exist.
        id: u64,
    },
    /// Add an integer joint between two existing bodies of a zone and return
    /// its new id.
    ///
    /// The zone and both bodies must exist, `a != b`, and `kind` must be in
    /// its documented domain (`JointKind::is_valid`).
    AddJoint {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// First body; must exist in `zone`.
        a: u64,
        /// Second body; must exist in `zone` and differ from `a`.
        b: u64,
        /// Constraint parameters.
        kind: JointKind,
    },
    /// Replace an existing joint's parameters.
    SetJoint {
        /// Joint id; must exist.
        id: u64,
        /// New constraint parameters.
        kind: JointKind,
    },
    /// Replace an existing joint's break threshold and connected-body collision
    /// filter.
    SetJointSettings {
        /// Joint id; must exist.
        id: u64,
        /// New break threshold and collision filter.
        settings: WorldJointSettings,
    },
    /// Replace an existing hinge joint's cumulative angle in microradians,
    /// selecting the turn for the next tick (`wrapped + k·2π`). Rejects
    /// missing and non-hinge joints.
    SetJointAngle {
        /// Hinge joint id; must exist and be a hinge.
        id: u64,
        /// Cumulative relative hinge angle in microradians.
        angle_urad: i64,
    },
    /// Remove an existing joint. The id counter is not decremented.
    RemoveJoint {
        /// Joint id; must exist.
        id: u64,
    },
    /// Emit a gameplay signal with a text payload. Does not change the world.
    ///
    /// The payload must be at most [`MAX_SIGNAL_BYTES`] UTF-8 bytes.
    Signal(String),
}

impl From<trit_mod::Command> for ReplayCommand {
    fn from(command: trit_mod::Command) -> Self {
        match command {
            trit_mod::Command::SpawnBox {
                zone,
                center_mm,
                half_mm,
                velocity_mm_s,
                mass,
            } => Self::SpawnBox {
                zone,
                center_mm,
                half_mm,
                velocity_mm_s,
                mass,
                asset: 0,
            },
            trit_mod::Command::Despawn { zone, body } => Self::Despawn { zone, body },
            trit_mod::Command::Teleport {
                zone,
                body,
                center_mm,
            } => Self::Teleport {
                zone,
                body,
                center_mm,
            },
            trit_mod::Command::SetVelocity {
                zone,
                body,
                velocity_mm_s,
            } => Self::SetVelocity {
                zone,
                body,
                velocity_mm_s,
            },
            trit_mod::Command::EmitSignal(text) => Self::Signal(text),
        }
    }
}

/// What a successful [`apply_command`] produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayEffect {
    /// A new body was spawned with this id.
    Body(u64),
    /// A new static was added with this id.
    Static(u64),
    /// A new force field was added with this id.
    Field(u64),
    /// A new joint was added with this id.
    Joint(u64),
    /// A new trigger was added with this id.
    Trigger(u64),
    /// An existing body, static, field, joint, platform or trigger was changed or removed.
    Changed,
    /// A signal was emitted; the world was not changed.
    Signal(String),
}

/// Validate `command` against `world`, then apply it through the public world API.
///
/// On `Err` the world is left unchanged: every check (zone, geometry, cell budget,
/// target existence, signal length) runs before the single world mutation. On `Ok`
/// the world has exactly one command applied (or none for `Signal`) and the
/// returned [`ReplayEffect`] names what was created, changed or emitted.
///
/// Zone `0` and unknown zones are rejected with [`ReplayError::ZoneNotFound`] for
/// every zone-bearing variant; commands never create zones implicitly.
pub fn apply_command(
    world: &mut World,
    command: &ReplayCommand,
) -> Result<ReplayEffect, ReplayError> {
    match command {
        ReplayCommand::SpawnBox {
            zone,
            center_mm,
            half_mm,
            velocity_mm_s,
            mass,
            asset,
        } => {
            require_zone(world, *zone)?;
            if half_mm.iter().any(|extent| *extent <= 0) {
                return Err(ReplayError::NonPositiveHalf(*half_mm));
            }
            let aabb = checked_box(*center_mm, *half_mm)?;
            check_box_cells(&aabb, zone_cell_mm(world, *zone))?;
            let id = world.spawn_filtered_asset(
                *zone,
                aabb,
                *velocity_mm_s,
                *mass,
                LAYER_DEFAULT,
                u16::MAX,
                *asset,
            );
            Ok(ReplayEffect::Body(id))
        }
        ReplayCommand::Despawn { zone, body } => {
            body_in_zone(world, *zone, *body)?;
            if world.despawn(*zone, *body) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::Teleport {
            zone,
            body,
            center_mm,
        } => {
            let existing = body_in_zone(world, *zone, *body)?;
            // The world computes the new box unchecked; reject overflow first.
            checked_box(*center_mm, existing.half_mm)?;
            if world.teleport_body(*zone, *body, *center_mm) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::SetVelocity {
            zone,
            body,
            velocity_mm_s,
        } => {
            body_in_zone(world, *zone, *body)?;
            if world.set_velocity(*zone, *body, *velocity_mm_s) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::SetBodyAsset { zone, body, asset } => {
            body_in_zone(world, *zone, *body)?;
            if world.set_body_asset(*zone, *body, *asset) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::SetBodyOrientation {
            zone,
            body,
            orientation_q30,
        } => {
            body_in_zone(world, *zone, *body)?;
            if world.set_body_orientation_q30(*zone, *body, *orientation_q30) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::SetBodySpin {
            zone,
            body,
            spin_mrad_s,
        } => {
            body_in_zone(world, *zone, *body)?;
            if world.set_body_spin(*zone, *body, *spin_mrad_s) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::SetBodyFriction {
            zone,
            body,
            friction_permille,
        } => {
            body_in_zone(world, *zone, *body)?;
            if *friction_permille > trit_world::MAX_BODY_FRICTION_PERMILLE {
                return Err(ReplayError::InvalidBodyFriction(*friction_permille));
            }
            if world.set_body_friction(*zone, *body, *friction_permille) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::SetWorldSleeping { enabled } => {
            world.set_sleeping_enabled(*enabled);
            Ok(ReplayEffect::Changed)
        }
        ReplayCommand::SetBodySleeping {
            zone,
            body,
            sleeping,
        } => {
            let existing = body_in_zone(world, *zone, *body)?;
            if *sleeping {
                if existing.mass == 0 {
                    return Err(ReplayError::ImmobileBody {
                        zone: *zone,
                        body: *body,
                    });
                }
                if world.sleep_body(*zone, *body) {
                    Ok(ReplayEffect::Changed)
                } else {
                    Err(ReplayError::BodyNotFound {
                        zone: *zone,
                        body: *body,
                    })
                }
            } else if world.wake_body(*zone, *body) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::SetStaticFriction {
            zone,
            id,
            friction_permille,
        } => {
            require_zone(world, *zone)?;
            let exists = world
                .zone(*zone)
                .is_some_and(|zone_ref| zone_ref.statics().iter().any(|wall| wall.id() == *id));
            if !exists {
                return Err(ReplayError::StaticNotFound {
                    zone: *zone,
                    id: *id,
                });
            }
            if *friction_permille > trit_world::MAX_BODY_FRICTION_PERMILLE {
                return Err(ReplayError::InvalidStaticFriction(*friction_permille));
            }
            if world.set_static_friction(*zone, *id, *friction_permille) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::StaticNotFound {
                    zone: *zone,
                    id: *id,
                })
            }
        }
        ReplayCommand::SpawnCapsule {
            zone,
            center_mm,
            radius_mm,
            half_height_mm,
            velocity_mm_s,
            mass,
            layer,
            mask,
            asset,
        } => {
            require_zone(world, *zone)?;
            let (capsule, aabb) = checked_capsule(*center_mm, *radius_mm, *half_height_mm)?;
            check_box_cells(&aabb, zone_cell_mm(world, *zone))?;
            let id = world.spawn_capsule_filtered_asset(
                *zone,
                *center_mm,
                capsule,
                *velocity_mm_s,
                *mass,
                *layer,
                *mask,
                *asset,
            );
            Ok(ReplayEffect::Body(id))
        }
        ReplayCommand::SetBodyFilter {
            zone,
            body,
            layer,
            mask,
        } => {
            body_in_zone(world, *zone, *body)?;
            if world.set_body_filter(*zone, *body, *layer, *mask) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::ResizeBodyBox {
            zone,
            body,
            half_mm,
        } => {
            let existing = body_in_zone(world, *zone, *body)?;
            if half_mm.iter().any(|extent| *extent < 0) {
                return Err(ReplayError::NegativeHalf(*half_mm));
            }
            let feet = existing.center_mm[1]
                .checked_sub(existing.half_mm[1])
                .ok_or(ReplayError::CoordinateOverflow { axis: 1 })?;
            let center_y = feet
                .checked_add(half_mm[1])
                .ok_or(ReplayError::CoordinateOverflow { axis: 1 })?;
            let center = [existing.center_mm[0], center_y, existing.center_mm[2]];
            let aabb = checked_box(center, *half_mm)?;
            check_box_cells(&aabb, zone_cell_mm(world, *zone))?;
            if world.set_body_half_keep_feet(*zone, *body, *half_mm) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::ResizeBodyCapsule {
            zone,
            body,
            radius_mm,
            half_height_mm,
        } => {
            let existing = body_in_zone(world, *zone, *body)?;
            let (capsule, extents) = capsule_shape(*radius_mm, *half_height_mm)?;
            let feet = existing.center_mm[1]
                .checked_sub(existing.half_mm[1])
                .ok_or(ReplayError::CoordinateOverflow { axis: 1 })?;
            let center_y = feet
                .checked_add(extents[1])
                .ok_or(ReplayError::CoordinateOverflow { axis: 1 })?;
            let center = [existing.center_mm[0], center_y, existing.center_mm[2]];
            let aabb = checked_box(center, extents)?;
            check_box_cells(&aabb, zone_cell_mm(world, *zone))?;
            if world.set_body_capsule_keep_feet(*zone, *body, capsule) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::ApplyBodyImpulse {
            zone,
            body,
            impulse_mass_mm_s,
            offset_mm,
        } => {
            let existing = body_in_zone(world, *zone, *body)?;
            if existing.mass == 0 {
                return Err(ReplayError::ImmobileBody {
                    zone: *zone,
                    body: *body,
                });
            }
            if world.apply_body_impulse_at_point(*zone, *body, *impulse_mass_mm_s, *offset_mm) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::ApplyBodyAngularImpulse {
            zone,
            body,
            torque_impulse,
        } => {
            let existing = body_in_zone(world, *zone, *body)?;
            if existing.mass == 0 {
                return Err(ReplayError::ImmobileBody {
                    zone: *zone,
                    body: *body,
                });
            }
            if world.apply_body_angular_impulse(*zone, *body, *torque_impulse) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::BodyNotFound {
                    zone: *zone,
                    body: *body,
                })
            }
        }
        ReplayCommand::WakeAllBodies => {
            world.wake_all();
            Ok(ReplayEffect::Changed)
        }
        ReplayCommand::AddStaticCapsule {
            zone,
            center_mm,
            radius_mm,
            half_height_mm,
            layer,
            mask,
            asset,
        } => {
            require_zone(world, *zone)?;
            let (capsule, aabb) = checked_capsule(*center_mm, *radius_mm, *half_height_mm)?;
            check_box_cells(&aabb, zone_cell_mm(world, *zone))?;
            let id = world.add_static_capsule_filtered_asset(
                *zone, *center_mm, capsule, *layer, *mask, *asset,
            );
            Ok(ReplayEffect::Static(id))
        }
        ReplayCommand::MoveStatic {
            zone,
            id,
            min_mm,
            max_mm,
        } => {
            require_zone(world, *zone)?;
            let existing = world
                .zone(*zone)
                .and_then(|zone_ref| zone_ref.statics().iter().find(|wall| wall.id() == *id))
                .copied()
                .ok_or(ReplayError::StaticNotFound {
                    zone: *zone,
                    id: *id,
                })?;
            let aabb = checked_static_bounds(*min_mm, *max_mm)?;
            check_box_cells(&aabb, zone_cell_mm(world, *zone))?;
            let old = existing.aabb();
            if existing.shape().is_capsule() && (0..3).any(|axis| old.half(axis) != aabb.half(axis))
            {
                return Err(ReplayError::InvalidStaticResize);
            }
            if world.move_static(*zone, *id, aabb) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::StaticNotFound {
                    zone: *zone,
                    id: *id,
                })
            }
        }
        ReplayCommand::SetStaticFilter {
            zone,
            id,
            layer,
            mask,
        } => {
            static_exists(world, *zone, *id)?;
            if world.set_static_filter(*zone, *id, *layer, *mask) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::StaticNotFound {
                    zone: *zone,
                    id: *id,
                })
            }
        }
        ReplayCommand::SetStaticAsset { zone, id, asset } => {
            static_exists(world, *zone, *id)?;
            if world.set_static_asset(*zone, *id, *asset) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::StaticNotFound {
                    zone: *zone,
                    id: *id,
                })
            }
        }
        ReplayCommand::SetStaticRollingGrip {
            zone,
            id,
            grip_permille,
        } => {
            static_exists(world, *zone, *id)?;
            if *grip_permille > trit_world::MAX_BODY_FRICTION_PERMILLE {
                return Err(ReplayError::InvalidStaticGrip(*grip_permille));
            }
            if world.set_static_rolling_grip(*zone, *id, *grip_permille) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::StaticNotFound {
                    zone: *zone,
                    id: *id,
                })
            }
        }
        ReplayCommand::AddPlatform {
            zone,
            min_mm,
            max_mm,
            velocity_mm_s,
            layer,
            mask,
        } => {
            require_zone(world, *zone)?;
            let aabb = checked_static_bounds(*min_mm, *max_mm)?;
            check_box_cells(&aabb, zone_cell_mm(world, *zone))?;
            let id = world.add_platform(*zone, aabb, *velocity_mm_s, *layer, *mask);
            Ok(ReplayEffect::Static(id))
        }
        ReplayCommand::AddCapsulePlatform {
            zone,
            center_mm,
            radius_mm,
            half_height_mm,
            velocity_mm_s,
            layer,
            mask,
        } => {
            require_zone(world, *zone)?;
            let (capsule, aabb) = checked_capsule(*center_mm, *radius_mm, *half_height_mm)?;
            check_box_cells(&aabb, zone_cell_mm(world, *zone))?;
            let id = world.add_capsule_platform(
                *zone,
                *center_mm,
                capsule,
                *velocity_mm_s,
                *layer,
                *mask,
            );
            Ok(ReplayEffect::Static(id))
        }
        ReplayCommand::SetPlatformVelocity { id, velocity_mm_s } => {
            platform_exists(world, *id)?;
            if world.set_platform_velocity(*id, *velocity_mm_s) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::PlatformNotFound(*id))
            }
        }
        ReplayCommand::SetPlatformFriction {
            id,
            friction_permille,
        } => {
            platform_exists(world, *id)?;
            if *friction_permille > trit_world::MAX_BODY_FRICTION_PERMILLE {
                return Err(ReplayError::InvalidPlatformFriction(*friction_permille));
            }
            if world.set_platform_friction(*id, *friction_permille) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::PlatformNotFound(*id))
            }
        }
        ReplayCommand::SetPlatformRollingGrip { id, grip_permille } => {
            platform_exists(world, *id)?;
            if *grip_permille > trit_world::MAX_BODY_FRICTION_PERMILLE {
                return Err(ReplayError::InvalidPlatformGrip(*grip_permille));
            }
            if world.set_platform_rolling_grip(*id, *grip_permille) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::PlatformNotFound(*id))
            }
        }
        ReplayCommand::AddTrigger {
            zone,
            min_mm,
            max_mm,
        } => {
            require_zone(world, *zone)?;
            let aabb = checked_static_bounds(*min_mm, *max_mm)?;
            let id = world.add_trigger(*zone, aabb);
            Ok(ReplayEffect::Trigger(id))
        }
        ReplayCommand::RemoveTrigger { id } => {
            if world.trigger(*id).is_none() {
                return Err(ReplayError::TriggerNotFound(*id));
            }
            if world.remove_trigger(*id) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::TriggerNotFound(*id))
            }
        }
        ReplayCommand::ClearFields => {
            world.clear_fields();
            Ok(ReplayEffect::Changed)
        }
        ReplayCommand::ClearJoints => {
            world.clear_joints();
            Ok(ReplayEffect::Changed)
        }
        ReplayCommand::SetBounds { zone, bounds } => {
            require_zone(world, *zone)?;
            match bounds {
                Some((min_mm, max_mm)) => {
                    let aabb = checked_static_bounds(*min_mm, *max_mm)?;
                    world.set_bounds(*zone, Some(aabb));
                }
                None => world.set_bounds(*zone, None),
            }
            Ok(ReplayEffect::Changed)
        }
        ReplayCommand::AddStatic {
            zone,
            min_mm,
            max_mm,
            asset,
        } => {
            require_zone(world, *zone)?;
            let aabb = checked_static_bounds(*min_mm, *max_mm)?;
            check_box_cells(&aabb, zone_cell_mm(world, *zone))?;
            let id = world.add_static_asset(*zone, aabb, *asset);
            Ok(ReplayEffect::Static(id))
        }
        ReplayCommand::RemoveStatic { zone, id } => {
            require_zone(world, *zone)?;
            let exists = world
                .zone(*zone)
                .is_some_and(|zone_ref| zone_ref.statics().iter().any(|wall| wall.id() == *id));
            if !exists {
                return Err(ReplayError::StaticNotFound {
                    zone: *zone,
                    id: *id,
                });
            }
            if world.remove_static(*zone, *id) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::StaticNotFound {
                    zone: *zone,
                    id: *id,
                })
            }
        }
        ReplayCommand::AddField { zone, spec } => {
            require_zone(world, *zone)?;
            let id = world.add_field(*zone, *spec);
            Ok(ReplayEffect::Field(id))
        }
        ReplayCommand::SetField { id, spec } => {
            field_exists(world, *id)?;
            if world.set_field(*id, *spec) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::FieldNotFound { id: *id })
            }
        }
        ReplayCommand::RemoveField { id } => {
            field_exists(world, *id)?;
            if world.remove_field(*id) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::FieldNotFound { id: *id })
            }
        }
        ReplayCommand::AddJoint { zone, a, b, kind } => {
            require_zone(world, *zone)?;
            body_in_zone(world, *zone, *a)?;
            body_in_zone(world, *zone, *b)?;
            if *a == *b || !kind.is_valid() {
                return Err(ReplayError::InvalidJoint);
            }
            match world.add_joint(*zone, *a, *b, *kind) {
                Some(id) => Ok(ReplayEffect::Joint(id)),
                None => Err(ReplayError::InvalidJoint),
            }
        }
        ReplayCommand::SetJoint { id, kind } => {
            joint_exists(world, *id)?;
            if !kind.is_valid() {
                return Err(ReplayError::InvalidJoint);
            }
            if world.set_joint(*id, *kind) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::JointNotFound { id: *id })
            }
        }
        ReplayCommand::SetJointSettings { id, settings } => {
            joint_exists(world, *id)?;
            if !settings.is_valid() {
                return Err(ReplayError::InvalidJoint);
            }
            if world.set_joint_settings(*id, *settings) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::JointNotFound { id: *id })
            }
        }
        ReplayCommand::SetJointAngle { id, angle_urad } => {
            joint_exists(world, *id)?;
            if world.set_joint_angle(*id, *angle_urad) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::InvalidJoint)
            }
        }
        ReplayCommand::RemoveJoint { id } => {
            joint_exists(world, *id)?;
            if world.remove_joint(*id) {
                Ok(ReplayEffect::Changed)
            } else {
                Err(ReplayError::JointNotFound { id: *id })
            }
        }
        ReplayCommand::Signal(text) => {
            if text.len() > MAX_SIGNAL_BYTES {
                return Err(ReplayError::LimitExceeded {
                    what: "signal bytes",
                    value: text.len() as u64,
                    max: MAX_SIGNAL_BYTES as u64,
                });
            }
            Ok(ReplayEffect::Signal(text.clone()))
        }
    }
}

/// Reject zone `0` and zones that do not exist in `world`.
fn require_zone(world: &World, zone: u64) -> Result<(), ReplayError> {
    if zone == 0 || world.zone(zone).is_none() {
        return Err(ReplayError::ZoneNotFound(zone));
    }
    Ok(())
}

/// The body `body` in `zone`, or the explicit error naming what is missing.
fn body_in_zone(world: &World, zone: u64, body: u64) -> Result<Body, ReplayError> {
    require_zone(world, zone)?;
    world
        .zone(zone)
        .and_then(|zone_ref| zone_ref.body(body))
        .copied()
        .ok_or(ReplayError::BodyNotFound { zone, body })
}

/// The field `id` must exist; otherwise the explicit error naming it.
fn field_exists(world: &World, id: u64) -> Result<(), ReplayError> {
    if world.field(id).is_some() {
        Ok(())
    } else {
        Err(ReplayError::FieldNotFound { id })
    }
}

/// The joint `id` must exist; otherwise the explicit error naming it.
fn joint_exists(world: &World, id: u64) -> Result<(), ReplayError> {
    if world.joint(id).is_some() {
        Ok(())
    } else {
        Err(ReplayError::JointNotFound { id })
    }
}

/// A capsule from raw parts: positive radius, non-negative half height and a
/// checked vertical envelope half-extent `[r, r + h, r]`.
fn capsule_shape(radius_mm: i64, half_height_mm: i64) -> Result<(Capsule, [i64; 3]), ReplayError> {
    if radius_mm <= 0 || half_height_mm < 0 {
        return Err(ReplayError::InvalidCapsuleShape);
    }
    let vertical = radius_mm
        .checked_add(half_height_mm)
        .ok_or(ReplayError::CoordinateOverflow { axis: 1 })?;
    Ok((
        Capsule {
            radius_mm,
            half_height_mm,
        },
        [radius_mm, vertical, radius_mm],
    ))
}

/// A capsule and its checked `center ± envelope` box.
fn checked_capsule(
    center_mm: [i64; 3],
    radius_mm: i64,
    half_height_mm: i64,
) -> Result<(Capsule, Aabb), ReplayError> {
    let (capsule, extents) = capsule_shape(radius_mm, half_height_mm)?;
    let aabb = checked_box(center_mm, extents)?;
    Ok((capsule, aabb))
}

/// Reject a static that does not exist in `zone`.
fn static_exists(world: &World, zone: u64, id: u64) -> Result<(), ReplayError> {
    require_zone(world, zone)?;
    let exists = world
        .zone(zone)
        .is_some_and(|zone_ref| zone_ref.statics().iter().any(|wall| wall.id() == id));
    if exists {
        Ok(())
    } else {
        Err(ReplayError::StaticNotFound { zone, id })
    }
}

/// Reject an id that is not a moving platform.
fn platform_exists(world: &World, id: u64) -> Result<(), ReplayError> {
    if world.platform(id).is_some() {
        Ok(())
    } else {
        Err(ReplayError::PlatformNotFound(id))
    }
}

/// `center ± half` with checked arithmetic; `half` entries must be non-negative.
fn checked_box(center: [i64; 3], half: [i64; 3]) -> Result<Aabb, ReplayError> {
    let mut min = [0i64; 3];
    let mut max = [0i64; 3];
    for axis in 0..3 {
        let lo = center[axis]
            .checked_sub(half[axis])
            .ok_or(ReplayError::CoordinateOverflow { axis })?;
        let hi = center[axis]
            .checked_add(half[axis])
            .ok_or(ReplayError::CoordinateOverflow { axis })?;
        if lo > hi {
            return Err(ReplayError::InvertedBounds { axis });
        }
        min[axis] = lo;
        max[axis] = hi;
    }
    Ok(Aabb { min, max })
}

/// Raw static corners: `min <= max` and `max - min` must fit in `i64`.
///
/// The width check matters because the scene format stores `(max - min) / 2`
/// when it reads a static back; a wider box would produce text that cannot be
/// reloaded into a world, which would break replay.
fn checked_static_bounds(min: [i64; 3], max: [i64; 3]) -> Result<Aabb, ReplayError> {
    for axis in 0..3 {
        if min[axis] > max[axis] {
            return Err(ReplayError::InvertedBounds { axis });
        }
        max[axis]
            .checked_sub(min[axis])
            .ok_or(ReplayError::CoordinateOverflow { axis })?;
    }
    Ok(Aabb { min, max })
}

/// Broad-phase cells `aabb` overlaps on a grid with `cell_mm` cells.
///
/// Mirrors the world grid's `div_euclid` cell range in `i128`, so the product
/// cannot overflow before it saturates at `u128::MAX`.
fn touched_cells(aabb: &Aabb, cell_mm: i64) -> u128 {
    let cell = i128::from(cell_mm.max(1));
    let mut cells: u128 = 1;
    for axis in 0..3 {
        let lo = i128::from(aabb.min[axis]).div_euclid(cell);
        let hi = i128::from(aabb.max[axis]).div_euclid(cell);
        let span = (hi - lo + 1) as u128;
        cells = cells.saturating_mul(span);
    }
    cells
}

/// Reject boxes whose grid insertion would exhaust memory.
fn check_box_cells(aabb: &Aabb, cell_mm: i64) -> Result<(), ReplayError> {
    let cells = touched_cells(aabb, cell_mm);
    if cells > u128::from(MAX_BOX_CELLS) {
        return Err(ReplayError::BoundsTooLarge { cells });
    }
    Ok(())
}

/// The cell size of `zone`'s grids; the zone was just checked to exist.
fn zone_cell_mm(world: &World, zone: u64) -> i64 {
    world
        .zone(zone)
        .map(|zone_ref| zone_ref.grid().cell_mm())
        .unwrap_or(1)
}
