//! Versioned binary persistence for [`Replay`].
//!
//! # Format (version 10)
//!
//! All integer fields are little-endian. The file starts with a 22-byte header:
//!
//! | Offset | Size | Field |
//! |--------|------|-------|
//! | 0      | 10   | magic `TRITREPLAY` (ASCII) |
//! | 10     | 4    | format version (`u32`, currently `10`) |
//! | 14     | 8    | checksum: FNV-1a 64 of every byte after this field |
//! | 22     | ...  | payload |
//!
//! Version 2 keeps the version-1 payload layout and adds three field command
//! tags; a version-1 file (which cannot contain those tags) still decodes.
//! Version 3 adds three joint command tags; a version-1 or version-2 file
//! (which cannot contain them) still decodes. Version 4 adds two body
//! orientation command tags (`SetBodyOrientation`, `SetBodySpin`). Version 5
//! adds `SetJointSettings` (tag `17`); older files decode unchanged. Version 6
//! extends that command with optional hinge limits and a motor; version-5
//! files decode with those two fields absent. Version 7 adds
//! `SetJointAngle` (tag `18`); older files decode unchanged. Version 8 adds
//! `SetBodyFriction` (tag `19`); older files decode unchanged. Version 9 adds
//! `SetWorldSleeping` (tag `20`), `SetBodySleeping` (tag `21`) and
//! `SetStaticFriction` (tag `22`); older files decode unchanged. Version 10
//! adds the remaining authoritative physics commands (tags `23`–`44`) listed
//! below; older files decode unchanged.
//!
//! Payload, in order:
//!
//! - `dt_ns` (`u64`);
//! - initial world text: `u32` byte length followed by UTF-8 bytes;
//! - initial digest: 16 bytes ([`WorldDigest::as_bytes`]);
//! - frame count (`u32`);
//! - frames, each: frame index (`u64`, consecutive from `0`), 16-byte digest,
//!   command count (`u32`), then commands tagged as:
//!   - `1` `SpawnBox`: `zone u64`, `center [i64; 3]`, `half [i64; 3]`,
//!     `velocity [i64; 3]`, `mass u32`, `asset u64`;
//!   - `2` `Despawn`: `zone u64`, `body u64`;
//!   - `3` `Teleport`: `zone u64`, `body u64`, `center [i64; 3]`;
//!   - `4` `SetVelocity`: `zone u64`, `body u64`, `velocity [i64; 3]`;
//!   - `5` `SetBodyAsset`: `zone u64`, `body u64`, `asset u64`;
//!   - `6` `AddStatic`: `zone u64`, `min [i64; 3]`, `max [i64; 3]`, `asset u64`;
//!   - `7` `RemoveStatic`: `zone u64`, `id u64`;
//!   - `8` `Signal`: `u32` byte length followed by UTF-8 bytes (empty allowed);
//!   - `9` `AddField` (v2): `zone u64`, field spec;
//!   - `10` `SetField` (v2): `id u64`, field spec;
//!   - `11` `RemoveField` (v2): `id u64`;
//!   - `12` `AddJoint` (v3): `zone u64`, `a u64`, `b u64`, joint spec;
//!   - `13` `SetJoint` (v3): `id u64`, joint spec;
//!   - `14` `RemoveJoint` (v3): `id u64`;
//!   - `15` `SetBodyOrientation` (v4): `zone u64`, `body u64`,
//!     `orientation_q30 [i32; 4]`;
//!   - `16` `SetBodySpin` (v4): `zone u64`, `body u64`, `spin_mrad_s [i64; 3]`;
//!   - `17` `SetJointSettings` (v5): `id u64`, `has_break u8` (`0` or `1`),
//!     `break_impulse i64` (must be `0` when `has_break` is `0`),
//!     `collide_connected u8` (`0` or `1`). Version 6 appends `has_limits u8`,
//!     `limit_min i64`, `limit_max i64` (both `0` when absent), `has_motor u8`,
//!     `motor_target_mrad_s i64`, `motor_max_torque_mnm i64` (both `0` when
//!     absent);
//!   - `18` `SetJointAngle` (v7): `id u64`, `angle_urad i64` (cumulative
//!     relative hinge angle in microradians);
//!   - `19` `SetBodyFriction` (v8): `zone u64`, `body u64`,
//!     `friction_permille u16` (`0..=1000`);
//!   - `20` `SetWorldSleeping` (v9): `enabled u8` (`0` or `1`);
//!   - `21` `SetBodySleeping` (v9): `zone u64`, `body u64`, `sleeping u8`
//!     (`0` wakes, `1` sleeps);
//!   - `22` `SetStaticFriction` (v9): `zone u64`, `id u64`,
//!     `friction_permille u16` (`0..=1000`);
//!   - `23` `SpawnCapsule` (v10): `zone u64`, `center [i64; 3]`, `radius i64`,
//!     `half_height i64`, `velocity [i64; 3]`, `mass u32`, `layer u16`,
//!     `mask u16`, `asset u64`;
//!   - `24` `SetBodyFilter` (v10): `zone u64`, `body u64`, `layer u16`,
//!     `mask u16`;
//!   - `25` `ResizeBodyBox` (v10): `zone u64`, `body u64`, `half [i64; 3]`;
//!   - `26` `ResizeBodyCapsule` (v10): `zone u64`, `body u64`, `radius i64`,
//!     `half_height i64`;
//!   - `27` `ApplyBodyImpulse` (v10): `zone u64`, `body u64`,
//!     `impulse [i64; 3]`, `offset [i64; 3]`;
//!   - `28` `ApplyBodyAngularImpulse` (v10): `zone u64`, `body u64`,
//!     `torque [i64; 3]`;
//!   - `29` `WakeAllBodies` (v10): no payload;
//!   - `30` `AddStaticCapsule` (v10): `zone u64`, `center [i64; 3]`,
//!     `radius i64`, `half_height i64`, `layer u16`, `mask u16`, `asset u64`;
//!   - `31` `MoveStatic` (v10): `zone u64`, `id u64`, `min [i64; 3]`,
//!     `max [i64; 3]`;
//!   - `32` `SetStaticFilter` (v10): `zone u64`, `id u64`, `layer u16`,
//!     `mask u16`;
//!   - `33` `SetStaticAsset` (v10): `zone u64`, `id u64`, `asset u64`;
//!   - `34` `SetStaticRollingGrip` (v10): `zone u64`, `id u64`,
//!     `grip_permille u16` (`0..=1000`);
//!   - `35` `AddPlatform` (v10): `zone u64`, `min [i64; 3]`, `max [i64; 3]`,
//!     `velocity [i64; 3]`, `layer u16`, `mask u16`;
//!   - `36` `AddCapsulePlatform` (v10): `zone u64`, `center [i64; 3]`,
//!     `radius i64`, `half_height i64`, `velocity [i64; 3]`, `layer u16`,
//!     `mask u16`;
//!   - `37` `SetPlatformVelocity` (v10): `id u64`, `velocity [i64; 3]`;
//!   - `38` `SetPlatformFriction` (v10): `id u64`, `friction_permille u16`
//!     (`0..=1000`);
//!   - `39` `SetPlatformRollingGrip` (v10): `id u64`, `grip_permille u16`
//!     (`0..=1000`);
//!   - `40` `AddTrigger` (v10): `zone u64`, `min [i64; 3]`, `max [i64; 3]`;
//!   - `41` `RemoveTrigger` (v10): `id u64`;
//!   - `42` `SetBounds` (v10): `zone u64`, `has_bounds u8` (`0` or `1`),
//!     `min [i64; 3]`, `max [i64; 3]` (both zero when absent);
//!   - `43` `ClearFields` (v10): no payload;
//!   - `44` `ClearJoints` (v10): no payload.
//!
//! A joint spec is `kind u8`, then `i64` parameters:
//! - kind `1` distance: `anchor_a [i64; 3]`, `anchor_b [i64; 3]`, `rest_mm`;
//! - kind `2` hinge: `anchor_a [i64; 3]`, `anchor_b [i64; 3]`, `axis_a [i64; 3]`,
//!   `axis_b [i64; 3]`;
//! - kind `3` spring: `anchor_a [i64; 3]`, `anchor_b [i64; 3]`, `rest_mm`,
//!   `stiffness_n_m`, `damping_ns_m`.
//!
//! A field spec is `enabled u8` (`0` or `1`), `kind u8`, then `i64` parameters:
//! - kind `1` point gravity: `center [i64; 3]`, `gm`, `softening`, `max_accel`;
//! - kind `2` buoyancy: `reference_y`, `brunt_n2`, `max_accel`;
//! - kind `3` box acceleration: `min [i64; 3]`, `max [i64; 3]`, `accel [i64; 3]`;
//! - kind `4` wind drag: `velocity [i64; 3]`, `drag_micro_s`;
//! - kind `5` full wind (`storm`): `center_x`, `center_z`, `time_us`, `height`,
//!   `core_radius`, `vortex_max`, `updraft_max`, `ambient`, `wind_dir_x`,
//!   `wind_dir_z`, `gust`, `suction_micro`, `drag_micro_s` (all `i64`), then
//!   `tornado u8` (`0` or `1`).
//!
//! The checksum is a non-cryptographic change detector, not a signature. Decoding
//! is strict: every length and count is checked against its limit before memory is
//! allocated or bytes are copied, truncated or trailing data is rejected, unknown
//! tags, invalid UTF-8, non-consecutive (duplicate or skipped) frame indices and a
//! zero or too-large `dt_ns` are refused, and the decoded initial world text must
//! parse and digest to the stored initial digest.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_world::{
    FieldKind, FieldSpec, JointKind, WindField, World, WorldJointMotor, WorldJointSettings,
};

use crate::command::ReplayCommand;
use crate::digest::{digest_text, fnv1a_64, WorldDigest};
use crate::error::ReplayError;
use crate::replay::{validate_dt, Replay, ReplayFrame};
use crate::{
    MAX_COMMANDS_PER_FRAME, MAX_FRAMES, MAX_FRAME_COMMAND_BYTES, MAX_INITIAL_WORLD_BYTES,
    MAX_REPLAY_BYTES, MAX_SIGNAL_BYTES,
};

/// File magic: `TRITREPLAY`.
pub(crate) const MAGIC: &[u8; 10] = b"TRITREPLAY";
/// The format version this crate writes.
pub(crate) const FORMAT_VERSION: u32 = 10;
/// Oldest format version this crate still decodes (version 1 has no field or
/// joint commands, version 2 no joint commands, version 3 no orientation
/// commands, version 4 no joint settings, version 5 no hinge limits/motors,
/// version 6 no cumulative hinge angle command, version 7 no body friction
/// command).
pub(crate) const MIN_FORMAT_VERSION: u32 = 1;
/// Magic (10) + version (4) + checksum (8).
pub(crate) const HEADER_LEN: usize = 10 + 4 + 8;
/// Frame index (8) + digest (16) + command count (4).
pub(crate) const FRAME_OVERHEAD: usize = 8 + 16 + 4;
const DIGEST_LEN: usize = 16;

const TAG_SPAWN_BOX: u8 = 1;
const TAG_DESPAWN: u8 = 2;
const TAG_TELEPORT: u8 = 3;
const TAG_SET_VELOCITY: u8 = 4;
const TAG_SET_BODY_ASSET: u8 = 5;
const TAG_ADD_STATIC: u8 = 6;
const TAG_REMOVE_STATIC: u8 = 7;
const TAG_SIGNAL: u8 = 8;
const TAG_ADD_FIELD: u8 = 9;
const TAG_SET_FIELD: u8 = 10;
const TAG_REMOVE_FIELD: u8 = 11;
const TAG_ADD_JOINT: u8 = 12;
const TAG_SET_JOINT: u8 = 13;
const TAG_REMOVE_JOINT: u8 = 14;
const TAG_SET_BODY_ORIENTATION: u8 = 15;
const TAG_SET_BODY_SPIN: u8 = 16;
const TAG_SET_JOINT_SETTINGS: u8 = 17;
const TAG_SET_JOINT_ANGLE: u8 = 18;
const TAG_SET_BODY_FRICTION: u8 = 19;
const TAG_SET_WORLD_SLEEPING: u8 = 20;
const TAG_SET_BODY_SLEEPING: u8 = 21;
const TAG_SET_STATIC_FRICTION: u8 = 22;
const TAG_SPAWN_CAPSULE: u8 = 23;
const TAG_SET_BODY_FILTER: u8 = 24;
const TAG_RESIZE_BODY_BOX: u8 = 25;
const TAG_RESIZE_BODY_CAPSULE: u8 = 26;
const TAG_APPLY_BODY_IMPULSE: u8 = 27;
const TAG_APPLY_BODY_ANGULAR_IMPULSE: u8 = 28;
const TAG_WAKE_ALL_BODIES: u8 = 29;
const TAG_ADD_STATIC_CAPSULE: u8 = 30;
const TAG_MOVE_STATIC: u8 = 31;
const TAG_SET_STATIC_FILTER: u8 = 32;
const TAG_SET_STATIC_ASSET: u8 = 33;
const TAG_SET_STATIC_ROLLING_GRIP: u8 = 34;
const TAG_ADD_PLATFORM: u8 = 35;
const TAG_ADD_CAPSULE_PLATFORM: u8 = 36;
const TAG_SET_PLATFORM_VELOCITY: u8 = 37;
const TAG_SET_PLATFORM_FRICTION: u8 = 38;
const TAG_SET_PLATFORM_ROLLING_GRIP: u8 = 39;
const TAG_ADD_TRIGGER: u8 = 40;
const TAG_REMOVE_TRIGGER: u8 = 41;
const TAG_SET_BOUNDS: u8 = 42;
const TAG_CLEAR_FIELDS: u8 = 43;
const TAG_CLEAR_JOINTS: u8 = 44;

const JOINT_KIND_DISTANCE: u8 = 1;
const JOINT_KIND_HINGE: u8 = 2;
const JOINT_KIND_SPRING: u8 = 3;

const FIELD_KIND_POINT_GRAVITY: u8 = 1;
const FIELD_KIND_BUOYANCY: u8 = 2;
const FIELD_KIND_BOX_ACCEL: u8 = 3;
const FIELD_KIND_WIND_DRAG: u8 = 4;
const FIELD_KIND_WIND: u8 = 5;

/// Encoded byte length of one field spec (`enabled`, `kind` and parameters).
pub(crate) fn field_spec_encoded_len(spec: &FieldSpec) -> usize {
    2 + match spec.kind {
        FieldKind::PointGravity { .. } => 6 * 8,
        FieldKind::Buoyancy { .. } => 3 * 8,
        FieldKind::BoxAccel { .. } => 9 * 8,
        FieldKind::WindDrag { .. } => 4 * 8,
        FieldKind::Wind(_) => 13 * 8 + 1,
    }
}

/// Encoded byte length of one joint kind (`kind` byte and parameters).
pub(crate) fn joint_kind_encoded_len(kind: &JointKind) -> usize {
    1 + match kind {
        JointKind::Distance { .. } => 7 * 8,
        JointKind::Hinge { .. } => 12 * 8,
        JointKind::Spring { .. } => 9 * 8,
    }
}

/// Encoded byte length of the payload fields that precede the frames.
pub(crate) fn initial_payload_len(text_len: usize) -> usize {
    8 + 4 + text_len + DIGEST_LEN + 4
}

/// Exact encoded byte length of one command (tag included).
pub(crate) fn command_encoded_len(command: &ReplayCommand) -> usize {
    match command {
        ReplayCommand::SpawnBox { .. } => 1 + 8 + 24 + 24 + 24 + 4 + 8,
        ReplayCommand::Despawn { .. } => 1 + 8 + 8,
        ReplayCommand::Teleport { .. } => 1 + 8 + 8 + 24,
        ReplayCommand::SetVelocity { .. } => 1 + 8 + 8 + 24,
        ReplayCommand::SetBodyAsset { .. } => 1 + 8 + 8 + 8,
        ReplayCommand::SetBodyOrientation { .. } => 1 + 8 + 8 + 16,
        ReplayCommand::SetBodySpin { .. } => 1 + 8 + 8 + 24,
        ReplayCommand::SetBodyFriction { .. } => 1 + 8 + 8 + 2,
        ReplayCommand::SetWorldSleeping { .. } => 1 + 1,
        ReplayCommand::SetBodySleeping { .. } => 1 + 8 + 8 + 1,
        ReplayCommand::SetStaticFriction { .. } => 1 + 8 + 8 + 2,
        ReplayCommand::AddStatic { .. } => 1 + 8 + 24 + 24 + 8,
        ReplayCommand::RemoveStatic { .. } => 1 + 8 + 8,
        ReplayCommand::AddField { spec, .. } => 1 + 8 + field_spec_encoded_len(spec),
        ReplayCommand::SetField { spec, .. } => 1 + 8 + field_spec_encoded_len(spec),
        ReplayCommand::RemoveField { .. } => 1 + 8,
        ReplayCommand::AddJoint { kind, .. } => 1 + 8 + 8 + 8 + joint_kind_encoded_len(kind),
        ReplayCommand::SetJoint { kind, .. } => 1 + 8 + joint_kind_encoded_len(kind),
        ReplayCommand::SetJointSettings { .. } => 1 + 8 + 1 + 8 + 1 + 1 + 8 + 8 + 1 + 8 + 8,
        ReplayCommand::SetJointAngle { .. } => 1 + 8 + 8,
        ReplayCommand::RemoveJoint { .. } => 1 + 8,
        ReplayCommand::SpawnCapsule { .. } => 1 + 8 + 24 + 8 + 8 + 24 + 4 + 2 + 2 + 8,
        ReplayCommand::SetBodyFilter { .. } => 1 + 8 + 8 + 2 + 2,
        ReplayCommand::ResizeBodyBox { .. } => 1 + 8 + 8 + 24,
        ReplayCommand::ResizeBodyCapsule { .. } => 1 + 8 + 8 + 8 + 8,
        ReplayCommand::ApplyBodyImpulse { .. } => 1 + 8 + 8 + 24 + 24,
        ReplayCommand::ApplyBodyAngularImpulse { .. } => 1 + 8 + 8 + 24,
        ReplayCommand::WakeAllBodies => 1,
        ReplayCommand::AddStaticCapsule { .. } => 1 + 8 + 24 + 8 + 8 + 2 + 2 + 8,
        ReplayCommand::MoveStatic { .. } => 1 + 8 + 8 + 24 + 24,
        ReplayCommand::SetStaticFilter { .. } => 1 + 8 + 8 + 2 + 2,
        ReplayCommand::SetStaticAsset { .. } => 1 + 8 + 8 + 8,
        ReplayCommand::SetStaticRollingGrip { .. } => 1 + 8 + 8 + 2,
        ReplayCommand::AddPlatform { .. } => 1 + 8 + 24 + 24 + 24 + 2 + 2,
        ReplayCommand::AddCapsulePlatform { .. } => 1 + 8 + 24 + 8 + 8 + 24 + 2 + 2,
        ReplayCommand::SetPlatformVelocity { .. } => 1 + 8 + 24,
        ReplayCommand::SetPlatformFriction { .. } => 1 + 8 + 2,
        ReplayCommand::SetPlatformRollingGrip { .. } => 1 + 8 + 2,
        ReplayCommand::AddTrigger { .. } => 1 + 8 + 24 + 24,
        ReplayCommand::RemoveTrigger { .. } => 1 + 8,
        ReplayCommand::SetBounds { .. } => 1 + 8 + 1 + 24 + 24,
        ReplayCommand::ClearFields | ReplayCommand::ClearJoints => 1,
        ReplayCommand::Signal(text) => 1 + 4 + text.len(),
    }
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_i64(out: &mut Vec<u8>, value: i64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_point(out: &mut Vec<u8>, point: [i64; 3]) {
    for value in point {
        push_i64(out, value);
    }
}

fn encode_field_spec(out: &mut Vec<u8>, spec: &FieldSpec) {
    out.push(u8::from(spec.enabled));
    match spec.kind {
        FieldKind::PointGravity {
            center_mm,
            gm_mm3_s2,
            softening_mm,
            max_accel_mm_s2,
        } => {
            out.push(FIELD_KIND_POINT_GRAVITY);
            push_point(out, center_mm);
            push_i64(out, gm_mm3_s2);
            push_i64(out, softening_mm);
            push_i64(out, max_accel_mm_s2);
        }
        FieldKind::Buoyancy {
            reference_y_mm,
            brunt_n2_micro_s2,
            max_accel_mm_s2,
        } => {
            out.push(FIELD_KIND_BUOYANCY);
            push_i64(out, reference_y_mm);
            push_i64(out, brunt_n2_micro_s2);
            push_i64(out, max_accel_mm_s2);
        }
        FieldKind::BoxAccel {
            min_mm,
            max_mm,
            accel_mm_s2,
        } => {
            out.push(FIELD_KIND_BOX_ACCEL);
            push_point(out, min_mm);
            push_point(out, max_mm);
            push_point(out, accel_mm_s2);
        }
        FieldKind::WindDrag {
            velocity_mm_s,
            drag_micro_s,
        } => {
            out.push(FIELD_KIND_WIND_DRAG);
            push_point(out, velocity_mm_s);
            push_i64(out, drag_micro_s);
        }
        FieldKind::Wind(wind) => {
            out.push(FIELD_KIND_WIND);
            push_i64(out, wind.center_x_mm);
            push_i64(out, wind.center_z_mm);
            push_i64(out, wind.time_us);
            push_i64(out, wind.height_mm);
            push_i64(out, wind.core_radius_mm);
            push_i64(out, wind.vortex_max_mm_s);
            push_i64(out, wind.updraft_max_mm_s);
            push_i64(out, wind.ambient_mm_s);
            push_i64(out, wind.wind_dir_micro[0]);
            push_i64(out, wind.wind_dir_micro[1]);
            push_i64(out, wind.gust_mm_s);
            push_i64(out, wind.suction_micro);
            push_i64(out, wind.drag_micro_s);
            out.push(u8::from(wind.tornado));
        }
    }
}

fn encode_joint_kind(out: &mut Vec<u8>, kind: &JointKind) {
    match *kind {
        JointKind::Distance {
            anchor_a_mm,
            anchor_b_mm,
            rest_mm,
        } => {
            out.push(JOINT_KIND_DISTANCE);
            push_point(out, anchor_a_mm);
            push_point(out, anchor_b_mm);
            push_i64(out, rest_mm);
        }
        JointKind::Hinge {
            anchor_a_mm,
            anchor_b_mm,
            axis_a_micro,
            axis_b_micro,
        } => {
            out.push(JOINT_KIND_HINGE);
            push_point(out, anchor_a_mm);
            push_point(out, anchor_b_mm);
            push_point(out, axis_a_micro);
            push_point(out, axis_b_micro);
        }
        JointKind::Spring {
            anchor_a_mm,
            anchor_b_mm,
            rest_mm,
            stiffness_n_m,
            damping_ns_m,
        } => {
            out.push(JOINT_KIND_SPRING);
            push_point(out, anchor_a_mm);
            push_point(out, anchor_b_mm);
            push_i64(out, rest_mm);
            push_i64(out, stiffness_n_m);
            push_i64(out, damping_ns_m);
        }
    }
}

fn encode_command(out: &mut Vec<u8>, command: &ReplayCommand) {
    match command {
        ReplayCommand::SpawnBox {
            zone,
            center_mm,
            half_mm,
            velocity_mm_s,
            mass,
            asset,
        } => {
            out.push(TAG_SPAWN_BOX);
            push_u64(out, *zone);
            push_point(out, *center_mm);
            push_point(out, *half_mm);
            push_point(out, *velocity_mm_s);
            push_u32(out, *mass);
            push_u64(out, *asset);
        }
        ReplayCommand::Despawn { zone, body } => {
            out.push(TAG_DESPAWN);
            push_u64(out, *zone);
            push_u64(out, *body);
        }
        ReplayCommand::Teleport {
            zone,
            body,
            center_mm,
        } => {
            out.push(TAG_TELEPORT);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_point(out, *center_mm);
        }
        ReplayCommand::SetVelocity {
            zone,
            body,
            velocity_mm_s,
        } => {
            out.push(TAG_SET_VELOCITY);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_point(out, *velocity_mm_s);
        }
        ReplayCommand::SetBodyAsset { zone, body, asset } => {
            out.push(TAG_SET_BODY_ASSET);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_u64(out, *asset);
        }
        ReplayCommand::SetBodyOrientation {
            zone,
            body,
            orientation_q30,
        } => {
            out.push(TAG_SET_BODY_ORIENTATION);
            push_u64(out, *zone);
            push_u64(out, *body);
            for value in *orientation_q30 {
                push_i32(out, value);
            }
        }
        ReplayCommand::SetBodySpin {
            zone,
            body,
            spin_mrad_s,
        } => {
            out.push(TAG_SET_BODY_SPIN);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_point(out, *spin_mrad_s);
        }
        ReplayCommand::SetBodyFriction {
            zone,
            body,
            friction_permille,
        } => {
            out.push(TAG_SET_BODY_FRICTION);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_u16(out, *friction_permille);
        }
        ReplayCommand::SetWorldSleeping { enabled } => {
            out.push(TAG_SET_WORLD_SLEEPING);
            out.push(u8::from(*enabled));
        }
        ReplayCommand::SetBodySleeping {
            zone,
            body,
            sleeping,
        } => {
            out.push(TAG_SET_BODY_SLEEPING);
            push_u64(out, *zone);
            push_u64(out, *body);
            out.push(u8::from(*sleeping));
        }
        ReplayCommand::SetStaticFriction {
            zone,
            id,
            friction_permille,
        } => {
            out.push(TAG_SET_STATIC_FRICTION);
            push_u64(out, *zone);
            push_u64(out, *id);
            push_u16(out, *friction_permille);
        }
        ReplayCommand::AddStatic {
            zone,
            min_mm,
            max_mm,
            asset,
        } => {
            out.push(TAG_ADD_STATIC);
            push_u64(out, *zone);
            push_point(out, *min_mm);
            push_point(out, *max_mm);
            push_u64(out, *asset);
        }
        ReplayCommand::RemoveStatic { zone, id } => {
            out.push(TAG_REMOVE_STATIC);
            push_u64(out, *zone);
            push_u64(out, *id);
        }
        ReplayCommand::AddField { zone, spec } => {
            out.push(TAG_ADD_FIELD);
            push_u64(out, *zone);
            encode_field_spec(out, spec);
        }
        ReplayCommand::SetField { id, spec } => {
            out.push(TAG_SET_FIELD);
            push_u64(out, *id);
            encode_field_spec(out, spec);
        }
        ReplayCommand::RemoveField { id } => {
            out.push(TAG_REMOVE_FIELD);
            push_u64(out, *id);
        }
        ReplayCommand::AddJoint { zone, a, b, kind } => {
            out.push(TAG_ADD_JOINT);
            push_u64(out, *zone);
            push_u64(out, *a);
            push_u64(out, *b);
            encode_joint_kind(out, kind);
        }
        ReplayCommand::SetJoint { id, kind } => {
            out.push(TAG_SET_JOINT);
            push_u64(out, *id);
            encode_joint_kind(out, kind);
        }
        ReplayCommand::SetJointSettings { id, settings } => {
            out.push(TAG_SET_JOINT_SETTINGS);
            push_u64(out, *id);
            out.push(u8::from(settings.break_impulse.is_some()));
            push_i64(out, settings.break_impulse.unwrap_or(0));
            out.push(u8::from(settings.collide_connected));
            out.push(u8::from(settings.limits_urad.is_some()));
            let [limit_min, limit_max] = settings.limits_urad.unwrap_or([0, 0]);
            push_i64(out, limit_min);
            push_i64(out, limit_max);
            out.push(u8::from(settings.motor.is_some()));
            let motor = settings.motor.unwrap_or(WorldJointMotor {
                target_velocity_mrad_s: 0,
                max_torque_mnm: 0,
            });
            push_i64(out, motor.target_velocity_mrad_s);
            push_i64(out, motor.max_torque_mnm);
        }
        ReplayCommand::SetJointAngle { id, angle_urad } => {
            out.push(TAG_SET_JOINT_ANGLE);
            push_u64(out, *id);
            push_i64(out, *angle_urad);
        }
        ReplayCommand::RemoveJoint { id } => {
            out.push(TAG_REMOVE_JOINT);
            push_u64(out, *id);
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
            out.push(TAG_SPAWN_CAPSULE);
            push_u64(out, *zone);
            push_point(out, *center_mm);
            push_i64(out, *radius_mm);
            push_i64(out, *half_height_mm);
            push_point(out, *velocity_mm_s);
            push_u32(out, *mass);
            push_u16(out, *layer);
            push_u16(out, *mask);
            push_u64(out, *asset);
        }
        ReplayCommand::SetBodyFilter {
            zone,
            body,
            layer,
            mask,
        } => {
            out.push(TAG_SET_BODY_FILTER);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_u16(out, *layer);
            push_u16(out, *mask);
        }
        ReplayCommand::ResizeBodyBox {
            zone,
            body,
            half_mm,
        } => {
            out.push(TAG_RESIZE_BODY_BOX);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_point(out, *half_mm);
        }
        ReplayCommand::ResizeBodyCapsule {
            zone,
            body,
            radius_mm,
            half_height_mm,
        } => {
            out.push(TAG_RESIZE_BODY_CAPSULE);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_i64(out, *radius_mm);
            push_i64(out, *half_height_mm);
        }
        ReplayCommand::ApplyBodyImpulse {
            zone,
            body,
            impulse_mass_mm_s,
            offset_mm,
        } => {
            out.push(TAG_APPLY_BODY_IMPULSE);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_point(out, *impulse_mass_mm_s);
            push_point(out, *offset_mm);
        }
        ReplayCommand::ApplyBodyAngularImpulse {
            zone,
            body,
            torque_impulse,
        } => {
            out.push(TAG_APPLY_BODY_ANGULAR_IMPULSE);
            push_u64(out, *zone);
            push_u64(out, *body);
            push_point(out, *torque_impulse);
        }
        ReplayCommand::WakeAllBodies => {
            out.push(TAG_WAKE_ALL_BODIES);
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
            out.push(TAG_ADD_STATIC_CAPSULE);
            push_u64(out, *zone);
            push_point(out, *center_mm);
            push_i64(out, *radius_mm);
            push_i64(out, *half_height_mm);
            push_u16(out, *layer);
            push_u16(out, *mask);
            push_u64(out, *asset);
        }
        ReplayCommand::MoveStatic {
            zone,
            id,
            min_mm,
            max_mm,
        } => {
            out.push(TAG_MOVE_STATIC);
            push_u64(out, *zone);
            push_u64(out, *id);
            push_point(out, *min_mm);
            push_point(out, *max_mm);
        }
        ReplayCommand::SetStaticFilter {
            zone,
            id,
            layer,
            mask,
        } => {
            out.push(TAG_SET_STATIC_FILTER);
            push_u64(out, *zone);
            push_u64(out, *id);
            push_u16(out, *layer);
            push_u16(out, *mask);
        }
        ReplayCommand::SetStaticAsset { zone, id, asset } => {
            out.push(TAG_SET_STATIC_ASSET);
            push_u64(out, *zone);
            push_u64(out, *id);
            push_u64(out, *asset);
        }
        ReplayCommand::SetStaticRollingGrip {
            zone,
            id,
            grip_permille,
        } => {
            out.push(TAG_SET_STATIC_ROLLING_GRIP);
            push_u64(out, *zone);
            push_u64(out, *id);
            push_u16(out, *grip_permille);
        }
        ReplayCommand::AddPlatform {
            zone,
            min_mm,
            max_mm,
            velocity_mm_s,
            layer,
            mask,
        } => {
            out.push(TAG_ADD_PLATFORM);
            push_u64(out, *zone);
            push_point(out, *min_mm);
            push_point(out, *max_mm);
            push_point(out, *velocity_mm_s);
            push_u16(out, *layer);
            push_u16(out, *mask);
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
            out.push(TAG_ADD_CAPSULE_PLATFORM);
            push_u64(out, *zone);
            push_point(out, *center_mm);
            push_i64(out, *radius_mm);
            push_i64(out, *half_height_mm);
            push_point(out, *velocity_mm_s);
            push_u16(out, *layer);
            push_u16(out, *mask);
        }
        ReplayCommand::SetPlatformVelocity { id, velocity_mm_s } => {
            out.push(TAG_SET_PLATFORM_VELOCITY);
            push_u64(out, *id);
            push_point(out, *velocity_mm_s);
        }
        ReplayCommand::SetPlatformFriction {
            id,
            friction_permille,
        } => {
            out.push(TAG_SET_PLATFORM_FRICTION);
            push_u64(out, *id);
            push_u16(out, *friction_permille);
        }
        ReplayCommand::SetPlatformRollingGrip { id, grip_permille } => {
            out.push(TAG_SET_PLATFORM_ROLLING_GRIP);
            push_u64(out, *id);
            push_u16(out, *grip_permille);
        }
        ReplayCommand::AddTrigger {
            zone,
            min_mm,
            max_mm,
        } => {
            out.push(TAG_ADD_TRIGGER);
            push_u64(out, *zone);
            push_point(out, *min_mm);
            push_point(out, *max_mm);
        }
        ReplayCommand::RemoveTrigger { id } => {
            out.push(TAG_REMOVE_TRIGGER);
            push_u64(out, *id);
        }
        ReplayCommand::ClearFields => {
            out.push(TAG_CLEAR_FIELDS);
        }
        ReplayCommand::ClearJoints => {
            out.push(TAG_CLEAR_JOINTS);
        }
        ReplayCommand::SetBounds { zone, bounds } => {
            out.push(TAG_SET_BOUNDS);
            push_u64(out, *zone);
            out.push(u8::from(bounds.is_some()));
            let (min_mm, max_mm) = bounds.unwrap_or(([0; 3], [0; 3]));
            push_point(out, min_mm);
            push_point(out, max_mm);
        }
        ReplayCommand::Signal(text) => {
            out.push(TAG_SIGNAL);
            push_u32(out, text.len() as u32);
            out.extend_from_slice(text.as_bytes());
        }
    }
}

/// A bounds-checked reader over the payload; every read fails with `Truncated`
/// instead of panicking or reading past the end.
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ReplayError> {
        if self.remaining() < len {
            return Err(ReplayError::Truncated);
        }
        let start = self.pos;
        self.pos += len;
        Ok(&self.bytes[start..self.pos])
    }

    fn u8(&mut self) -> Result<u8, ReplayError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, ReplayError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, ReplayError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, ReplayError> {
        let mut raw = [0u8; 8];
        raw.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(raw))
    }

    fn i32(&mut self) -> Result<i32, ReplayError> {
        let bytes = self.take(4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn i64(&mut self) -> Result<i64, ReplayError> {
        Ok(self.u64()? as i64)
    }

    fn point(&mut self) -> Result<[i64; 3], ReplayError> {
        Ok([self.i64()?, self.i64()?, self.i64()?])
    }
}

fn digest_from_slice(bytes: &[u8]) -> WorldDigest {
    let mut raw = [0u8; DIGEST_LEN];
    raw.copy_from_slice(bytes);
    WorldDigest::from_bytes(raw)
}

fn decode_field_spec(cursor: &mut Cursor<'_>) -> Result<FieldSpec, ReplayError> {
    let enabled = match cursor.u8()? {
        0 => false,
        1 => true,
        other => return Err(ReplayError::InvalidFieldEnabled(other)),
    };
    let kind = match cursor.u8()? {
        FIELD_KIND_POINT_GRAVITY => FieldKind::PointGravity {
            center_mm: cursor.point()?,
            gm_mm3_s2: cursor.i64()?,
            softening_mm: cursor.i64()?,
            max_accel_mm_s2: cursor.i64()?,
        },
        FIELD_KIND_BUOYANCY => FieldKind::Buoyancy {
            reference_y_mm: cursor.i64()?,
            brunt_n2_micro_s2: cursor.i64()?,
            max_accel_mm_s2: cursor.i64()?,
        },
        FIELD_KIND_BOX_ACCEL => FieldKind::BoxAccel {
            min_mm: cursor.point()?,
            max_mm: cursor.point()?,
            accel_mm_s2: cursor.point()?,
        },
        FIELD_KIND_WIND_DRAG => FieldKind::WindDrag {
            velocity_mm_s: cursor.point()?,
            drag_micro_s: cursor.i64()?,
        },
        FIELD_KIND_WIND => {
            let center_x_mm = cursor.i64()?;
            let center_z_mm = cursor.i64()?;
            let time_us = cursor.i64()?;
            let height_mm = cursor.i64()?;
            let core_radius_mm = cursor.i64()?;
            let vortex_max_mm_s = cursor.i64()?;
            let updraft_max_mm_s = cursor.i64()?;
            let ambient_mm_s = cursor.i64()?;
            let wind_dir_x = cursor.i64()?;
            let wind_dir_z = cursor.i64()?;
            let gust_mm_s = cursor.i64()?;
            let suction_micro = cursor.i64()?;
            let drag_micro_s = cursor.i64()?;
            let tornado = match cursor.u8()? {
                0 => false,
                1 => true,
                other => return Err(ReplayError::InvalidFieldFlag(other)),
            };
            FieldKind::Wind(WindField {
                center_x_mm,
                center_z_mm,
                time_us,
                height_mm,
                core_radius_mm,
                vortex_max_mm_s,
                updraft_max_mm_s,
                ambient_mm_s,
                wind_dir_micro: [wind_dir_x, wind_dir_z],
                gust_mm_s,
                suction_micro,
                tornado,
                drag_micro_s,
            })
        }
        other => return Err(ReplayError::UnknownFieldKind(other)),
    };
    Ok(FieldSpec { enabled, kind })
}

fn decode_joint_kind(cursor: &mut Cursor<'_>) -> Result<JointKind, ReplayError> {
    Ok(match cursor.u8()? {
        JOINT_KIND_DISTANCE => JointKind::Distance {
            anchor_a_mm: cursor.point()?,
            anchor_b_mm: cursor.point()?,
            rest_mm: cursor.i64()?,
        },
        JOINT_KIND_HINGE => JointKind::Hinge {
            anchor_a_mm: cursor.point()?,
            anchor_b_mm: cursor.point()?,
            axis_a_micro: cursor.point()?,
            axis_b_micro: cursor.point()?,
        },
        JOINT_KIND_SPRING => JointKind::Spring {
            anchor_a_mm: cursor.point()?,
            anchor_b_mm: cursor.point()?,
            rest_mm: cursor.i64()?,
            stiffness_n_m: cursor.i64()?,
            damping_ns_m: cursor.i64()?,
        },
        other => return Err(ReplayError::UnknownJointKind(other)),
    })
}

fn decode_command(cursor: &mut Cursor<'_>, version: u32) -> Result<ReplayCommand, ReplayError> {
    let tag = cursor.u8()?;
    if version < 2 && tag >= TAG_ADD_FIELD {
        return Err(ReplayError::UnknownCommandTag(tag));
    }
    if version < 3 && tag >= TAG_ADD_JOINT {
        return Err(ReplayError::UnknownCommandTag(tag));
    }
    if version < 4 && tag >= TAG_SET_BODY_ORIENTATION {
        return Err(ReplayError::UnknownCommandTag(tag));
    }
    if version < 5 && tag >= TAG_SET_JOINT_SETTINGS {
        return Err(ReplayError::UnknownCommandTag(tag));
    }
    if version < 7 && tag >= TAG_SET_JOINT_ANGLE {
        return Err(ReplayError::UnknownCommandTag(tag));
    }
    if version < 8 && tag >= TAG_SET_BODY_FRICTION {
        return Err(ReplayError::UnknownCommandTag(tag));
    }
    if version < 9 && tag >= TAG_SET_WORLD_SLEEPING {
        return Err(ReplayError::UnknownCommandTag(tag));
    }
    if version < 10 && tag >= TAG_SPAWN_CAPSULE {
        return Err(ReplayError::UnknownCommandTag(tag));
    }
    match tag {
        TAG_SPAWN_BOX => Ok(ReplayCommand::SpawnBox {
            zone: cursor.u64()?,
            center_mm: cursor.point()?,
            half_mm: cursor.point()?,
            velocity_mm_s: cursor.point()?,
            mass: cursor.u32()?,
            asset: cursor.u64()?,
        }),
        TAG_DESPAWN => Ok(ReplayCommand::Despawn {
            zone: cursor.u64()?,
            body: cursor.u64()?,
        }),
        TAG_TELEPORT => Ok(ReplayCommand::Teleport {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            center_mm: cursor.point()?,
        }),
        TAG_SET_VELOCITY => Ok(ReplayCommand::SetVelocity {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            velocity_mm_s: cursor.point()?,
        }),
        TAG_SET_BODY_ASSET => Ok(ReplayCommand::SetBodyAsset {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            asset: cursor.u64()?,
        }),
        TAG_SET_BODY_ORIENTATION => Ok(ReplayCommand::SetBodyOrientation {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            orientation_q30: [cursor.i32()?, cursor.i32()?, cursor.i32()?, cursor.i32()?],
        }),
        TAG_SET_BODY_SPIN => Ok(ReplayCommand::SetBodySpin {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            spin_mrad_s: cursor.point()?,
        }),
        TAG_SET_BODY_FRICTION => {
            let zone = cursor.u64()?;
            let body = cursor.u64()?;
            let friction_permille = cursor.u16()?;
            if friction_permille > trit_world::MAX_BODY_FRICTION_PERMILLE {
                return Err(ReplayError::InvalidBodyFriction(friction_permille));
            }
            Ok(ReplayCommand::SetBodyFriction {
                zone,
                body,
                friction_permille,
            })
        }
        TAG_SET_WORLD_SLEEPING => Ok(ReplayCommand::SetWorldSleeping {
            enabled: match cursor.u8()? {
                0 => false,
                1 => true,
                other => return Err(ReplayError::InvalidSleepFlag(other)),
            },
        }),
        TAG_SET_BODY_SLEEPING => Ok(ReplayCommand::SetBodySleeping {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            sleeping: match cursor.u8()? {
                0 => false,
                1 => true,
                other => return Err(ReplayError::InvalidSleepFlag(other)),
            },
        }),
        TAG_SET_STATIC_FRICTION => {
            let zone = cursor.u64()?;
            let id = cursor.u64()?;
            let friction_permille = cursor.u16()?;
            if friction_permille > trit_world::MAX_BODY_FRICTION_PERMILLE {
                return Err(ReplayError::InvalidStaticFriction(friction_permille));
            }
            Ok(ReplayCommand::SetStaticFriction {
                zone,
                id,
                friction_permille,
            })
        }
        TAG_SPAWN_CAPSULE => Ok(ReplayCommand::SpawnCapsule {
            zone: cursor.u64()?,
            center_mm: cursor.point()?,
            radius_mm: cursor.i64()?,
            half_height_mm: cursor.i64()?,
            velocity_mm_s: cursor.point()?,
            mass: cursor.u32()?,
            layer: cursor.u16()?,
            mask: cursor.u16()?,
            asset: cursor.u64()?,
        }),
        TAG_SET_BODY_FILTER => Ok(ReplayCommand::SetBodyFilter {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            layer: cursor.u16()?,
            mask: cursor.u16()?,
        }),
        TAG_RESIZE_BODY_BOX => Ok(ReplayCommand::ResizeBodyBox {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            half_mm: cursor.point()?,
        }),
        TAG_RESIZE_BODY_CAPSULE => Ok(ReplayCommand::ResizeBodyCapsule {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            radius_mm: cursor.i64()?,
            half_height_mm: cursor.i64()?,
        }),
        TAG_APPLY_BODY_IMPULSE => Ok(ReplayCommand::ApplyBodyImpulse {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            impulse_mass_mm_s: cursor.point()?,
            offset_mm: cursor.point()?,
        }),
        TAG_APPLY_BODY_ANGULAR_IMPULSE => Ok(ReplayCommand::ApplyBodyAngularImpulse {
            zone: cursor.u64()?,
            body: cursor.u64()?,
            torque_impulse: cursor.point()?,
        }),
        TAG_WAKE_ALL_BODIES => Ok(ReplayCommand::WakeAllBodies),
        TAG_ADD_STATIC_CAPSULE => Ok(ReplayCommand::AddStaticCapsule {
            zone: cursor.u64()?,
            center_mm: cursor.point()?,
            radius_mm: cursor.i64()?,
            half_height_mm: cursor.i64()?,
            layer: cursor.u16()?,
            mask: cursor.u16()?,
            asset: cursor.u64()?,
        }),
        TAG_MOVE_STATIC => Ok(ReplayCommand::MoveStatic {
            zone: cursor.u64()?,
            id: cursor.u64()?,
            min_mm: cursor.point()?,
            max_mm: cursor.point()?,
        }),
        TAG_SET_STATIC_FILTER => Ok(ReplayCommand::SetStaticFilter {
            zone: cursor.u64()?,
            id: cursor.u64()?,
            layer: cursor.u16()?,
            mask: cursor.u16()?,
        }),
        TAG_SET_STATIC_ASSET => Ok(ReplayCommand::SetStaticAsset {
            zone: cursor.u64()?,
            id: cursor.u64()?,
            asset: cursor.u64()?,
        }),
        TAG_SET_STATIC_ROLLING_GRIP => {
            let zone = cursor.u64()?;
            let id = cursor.u64()?;
            let grip_permille = cursor.u16()?;
            if grip_permille > trit_world::MAX_BODY_FRICTION_PERMILLE {
                return Err(ReplayError::InvalidStaticGrip(grip_permille));
            }
            Ok(ReplayCommand::SetStaticRollingGrip {
                zone,
                id,
                grip_permille,
            })
        }
        TAG_ADD_PLATFORM => Ok(ReplayCommand::AddPlatform {
            zone: cursor.u64()?,
            min_mm: cursor.point()?,
            max_mm: cursor.point()?,
            velocity_mm_s: cursor.point()?,
            layer: cursor.u16()?,
            mask: cursor.u16()?,
        }),
        TAG_ADD_CAPSULE_PLATFORM => Ok(ReplayCommand::AddCapsulePlatform {
            zone: cursor.u64()?,
            center_mm: cursor.point()?,
            radius_mm: cursor.i64()?,
            half_height_mm: cursor.i64()?,
            velocity_mm_s: cursor.point()?,
            layer: cursor.u16()?,
            mask: cursor.u16()?,
        }),
        TAG_SET_PLATFORM_VELOCITY => Ok(ReplayCommand::SetPlatformVelocity {
            id: cursor.u64()?,
            velocity_mm_s: cursor.point()?,
        }),
        TAG_SET_PLATFORM_FRICTION => {
            let id = cursor.u64()?;
            let friction_permille = cursor.u16()?;
            if friction_permille > trit_world::MAX_BODY_FRICTION_PERMILLE {
                return Err(ReplayError::InvalidPlatformFriction(friction_permille));
            }
            Ok(ReplayCommand::SetPlatformFriction {
                id,
                friction_permille,
            })
        }
        TAG_SET_PLATFORM_ROLLING_GRIP => {
            let id = cursor.u64()?;
            let grip_permille = cursor.u16()?;
            if grip_permille > trit_world::MAX_BODY_FRICTION_PERMILLE {
                return Err(ReplayError::InvalidPlatformGrip(grip_permille));
            }
            Ok(ReplayCommand::SetPlatformRollingGrip { id, grip_permille })
        }
        TAG_ADD_TRIGGER => Ok(ReplayCommand::AddTrigger {
            zone: cursor.u64()?,
            min_mm: cursor.point()?,
            max_mm: cursor.point()?,
        }),
        TAG_REMOVE_TRIGGER => Ok(ReplayCommand::RemoveTrigger { id: cursor.u64()? }),
        TAG_CLEAR_FIELDS => Ok(ReplayCommand::ClearFields),
        TAG_CLEAR_JOINTS => Ok(ReplayCommand::ClearJoints),
        TAG_SET_BOUNDS => {
            let zone = cursor.u64()?;
            let has_bounds = match cursor.u8()? {
                0 => false,
                1 => true,
                other => return Err(ReplayError::InvalidBoundsFlag(other)),
            };
            let min_mm = cursor.point()?;
            let max_mm = cursor.point()?;
            Ok(ReplayCommand::SetBounds {
                zone,
                bounds: has_bounds.then_some((min_mm, max_mm)),
            })
        }
        TAG_ADD_STATIC => Ok(ReplayCommand::AddStatic {
            zone: cursor.u64()?,
            min_mm: cursor.point()?,
            max_mm: cursor.point()?,
            asset: cursor.u64()?,
        }),
        TAG_REMOVE_STATIC => Ok(ReplayCommand::RemoveStatic {
            zone: cursor.u64()?,
            id: cursor.u64()?,
        }),
        TAG_ADD_FIELD => Ok(ReplayCommand::AddField {
            zone: cursor.u64()?,
            spec: decode_field_spec(cursor)?,
        }),
        TAG_SET_FIELD => Ok(ReplayCommand::SetField {
            id: cursor.u64()?,
            spec: decode_field_spec(cursor)?,
        }),
        TAG_REMOVE_FIELD => Ok(ReplayCommand::RemoveField { id: cursor.u64()? }),
        TAG_ADD_JOINT => Ok(ReplayCommand::AddJoint {
            zone: cursor.u64()?,
            a: cursor.u64()?,
            b: cursor.u64()?,
            kind: decode_joint_kind(cursor)?,
        }),
        TAG_SET_JOINT => Ok(ReplayCommand::SetJoint {
            id: cursor.u64()?,
            kind: decode_joint_kind(cursor)?,
        }),
        TAG_SET_JOINT_SETTINGS => {
            let id = cursor.u64()?;
            let has_break = match cursor.u8()? {
                0 => false,
                1 => true,
                other => return Err(ReplayError::InvalidJointFlag(other)),
            };
            let break_impulse = cursor.i64()?;
            let collide_connected = match cursor.u8()? {
                0 => false,
                1 => true,
                other => return Err(ReplayError::InvalidJointFlag(other)),
            };
            if !has_break && break_impulse != 0 {
                return Err(ReplayError::InvalidJointSettings);
            }
            let mut settings = WorldJointSettings {
                limits_urad: None,
                motor: None,
                break_impulse: has_break.then_some(break_impulse),
                collide_connected,
            };
            if version >= 6 {
                let has_limits = match cursor.u8()? {
                    0 => false,
                    1 => true,
                    other => return Err(ReplayError::InvalidJointFlag(other)),
                };
                let limit_min = cursor.i64()?;
                let limit_max = cursor.i64()?;
                if !has_limits && (limit_min != 0 || limit_max != 0) {
                    return Err(ReplayError::InvalidJointSettings);
                }
                settings.limits_urad = has_limits.then_some([limit_min, limit_max]);
                let has_motor = match cursor.u8()? {
                    0 => false,
                    1 => true,
                    other => return Err(ReplayError::InvalidJointFlag(other)),
                };
                let target_velocity_mrad_s = cursor.i64()?;
                let max_torque_mnm = cursor.i64()?;
                if !has_motor && (target_velocity_mrad_s != 0 || max_torque_mnm != 0) {
                    return Err(ReplayError::InvalidJointSettings);
                }
                settings.motor = has_motor.then_some(WorldJointMotor {
                    target_velocity_mrad_s,
                    max_torque_mnm,
                });
            }
            if !settings.is_valid() {
                return Err(ReplayError::InvalidJointSettings);
            }
            Ok(ReplayCommand::SetJointSettings { id, settings })
        }
        TAG_SET_JOINT_ANGLE => Ok(ReplayCommand::SetJointAngle {
            id: cursor.u64()?,
            angle_urad: cursor.i64()?,
        }),
        TAG_REMOVE_JOINT => Ok(ReplayCommand::RemoveJoint { id: cursor.u64()? }),
        TAG_SIGNAL => {
            let len = cursor.u32()? as usize;
            if len > MAX_SIGNAL_BYTES {
                return Err(ReplayError::LimitExceeded {
                    what: "signal bytes",
                    value: len as u64,
                    max: MAX_SIGNAL_BYTES as u64,
                });
            }
            let bytes = cursor.take(len)?;
            let text = std::str::from_utf8(bytes)
                .map_err(|_| ReplayError::InvalidUtf8)?
                .to_owned();
            Ok(ReplayCommand::Signal(text))
        }
        other => Err(ReplayError::UnknownCommandTag(other)),
    }
}

impl Replay {
    /// Exact encoded payload length of this replay (everything after the 22-byte header).
    pub(crate) fn encoded_payload_len(&self) -> usize {
        let mut len = initial_payload_len(self.initial_text.len());
        for frame in &self.frames {
            len = len.saturating_add(FRAME_OVERHEAD);
            for command in &frame.commands {
                len = len.saturating_add(command_encoded_len(command));
            }
        }
        len
    }

    /// Encode this replay into the versioned binary format described in the module docs.
    ///
    /// Encoding cannot fail: every replay produced by [`crate::ReplayRecorder`] or
    /// decoded by [`Replay::from_bytes`] already satisfies the format limits
    /// (initial text, frame count, per-frame command count/bytes and total size).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN.saturating_add(self.encoded_payload_len()));
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        let checksum_at = out.len();
        out.extend_from_slice(&[0u8; 8]);
        push_u64(&mut out, self.dt_ns);
        push_u32(&mut out, self.initial_text.len() as u32);
        out.extend_from_slice(self.initial_text.as_bytes());
        out.extend_from_slice(&self.initial_digest.as_bytes());
        push_u32(&mut out, self.frames.len() as u32);
        for frame in &self.frames {
            push_u64(&mut out, frame.index);
            out.extend_from_slice(&frame.digest.as_bytes());
            push_u32(&mut out, frame.commands.len() as u32);
            for command in &frame.commands {
                encode_command(&mut out, command);
            }
        }
        let checksum = fnv1a_64(&out[HEADER_LEN..]);
        out[checksum_at..checksum_at + 8].copy_from_slice(&checksum.to_le_bytes());
        out
    }

    /// Decode a replay from the versioned binary format described in the module docs.
    ///
    /// Decoding is strict and bounded:
    ///
    /// - the input slice larger than [`MAX_REPLAY_BYTES`] is refused before any parse;
    /// - magic, version, header completeness and the whole-file FNV-1a 64 checksum are
    ///   checked first ([`ReplayError::BadMagic`], [`ReplayError::UnsupportedVersion`],
    ///   [`ReplayError::Truncated`], [`ReplayError::ChecksumMismatch`]);
    /// - every declared length and count is compared with its limit **before** memory
    ///   is allocated or bytes are copied ([`ReplayError::LimitExceeded`]);
    /// - truncated data, trailing bytes, unknown command tags, invalid UTF-8, zero or
    ///   too-large `dt_ns`, and duplicate, out-of-order or skipped frame indices are
    ///   rejected;
    /// - the initial world text is parsed with [`World::from_scene_text`]
    ///   ([`ReplayError::Scene`]) and its canonical digest must equal the stored
    ///   initial digest ([`ReplayError::InitialDigestMismatch`]).
    pub fn from_bytes(bytes: &[u8]) -> Result<Replay, ReplayError> {
        if bytes.len() > MAX_REPLAY_BYTES {
            return Err(ReplayError::LimitExceeded {
                what: "replay bytes",
                value: bytes.len() as u64,
                max: MAX_REPLAY_BYTES as u64,
            });
        }
        if bytes.len() < MAGIC.len() {
            return Err(ReplayError::Truncated);
        }
        if &bytes[..MAGIC.len()] != MAGIC {
            return Err(ReplayError::BadMagic);
        }
        if bytes.len() < HEADER_LEN {
            return Err(ReplayError::Truncated);
        }
        let version = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]);
        if !(MIN_FORMAT_VERSION..=FORMAT_VERSION).contains(&version) {
            return Err(ReplayError::UnsupportedVersion(version));
        }
        let mut checksum_raw = [0u8; 8];
        checksum_raw.copy_from_slice(&bytes[14..22]);
        let expected_checksum = u64::from_le_bytes(checksum_raw);
        let payload = &bytes[HEADER_LEN..];
        let actual_checksum = fnv1a_64(payload);
        if actual_checksum != expected_checksum {
            return Err(ReplayError::ChecksumMismatch {
                expected: expected_checksum,
                actual: actual_checksum,
            });
        }

        let mut cursor = Cursor::new(payload);
        let dt_ns = cursor.u64()?;
        validate_dt(dt_ns)?;

        let text_len = cursor.u32()? as usize;
        if text_len > MAX_INITIAL_WORLD_BYTES {
            return Err(ReplayError::LimitExceeded {
                what: "initial world text bytes",
                value: text_len as u64,
                max: MAX_INITIAL_WORLD_BYTES as u64,
            });
        }
        let text_bytes = cursor.take(text_len)?;
        let raw_text = std::str::from_utf8(text_bytes).map_err(|_| ReplayError::InvalidUtf8)?;
        let stored_digest = digest_from_slice(cursor.take(DIGEST_LEN)?);

        let frame_count = cursor.u32()? as usize;
        if frame_count > MAX_FRAMES {
            return Err(ReplayError::LimitExceeded {
                what: "frames",
                value: frame_count as u64,
                max: MAX_FRAMES as u64,
            });
        }
        // Every frame needs at least its fixed header; reject an impossible count
        // before reserving a frame vector.
        if (frame_count as u64).saturating_mul(FRAME_OVERHEAD as u64) > cursor.remaining() as u64 {
            return Err(ReplayError::Truncated);
        }
        let mut frames = Vec::with_capacity(frame_count);
        for expected_index in 0..frame_count {
            let frame_index = cursor.u64()?;
            let expected = expected_index as u64;
            if frame_index < expected {
                return Err(ReplayError::DuplicateFrame(frame_index));
            }
            if frame_index > expected {
                return Err(ReplayError::FrameGap {
                    expected,
                    found: frame_index,
                });
            }
            let digest = digest_from_slice(cursor.take(DIGEST_LEN)?);
            let command_count = cursor.u32()? as usize;
            if command_count > MAX_COMMANDS_PER_FRAME {
                return Err(ReplayError::LimitExceeded {
                    what: "commands per frame",
                    value: command_count as u64,
                    max: MAX_COMMANDS_PER_FRAME as u64,
                });
            }
            // Each command is at least one tag byte; check against remaining bytes
            // before reserving the command vector.
            if command_count > cursor.remaining() {
                return Err(ReplayError::Truncated);
            }
            let mut commands = Vec::with_capacity(command_count);
            let mut command_bytes = 0usize;
            for _ in 0..command_count {
                let before = cursor.remaining();
                let command = decode_command(&mut cursor, version)?;
                let consumed = before - cursor.remaining();
                command_bytes = command_bytes.saturating_add(consumed);
                if command_bytes > MAX_FRAME_COMMAND_BYTES {
                    return Err(ReplayError::LimitExceeded {
                        what: "frame bytes",
                        value: command_bytes as u64,
                        max: MAX_FRAME_COMMAND_BYTES as u64,
                    });
                }
                commands.push(command);
            }
            frames.push(ReplayFrame {
                index: frame_index,
                commands,
                digest,
            });
        }
        if cursor.remaining() != 0 {
            return Err(ReplayError::TrailingBytes {
                extra: cursor.remaining(),
            });
        }

        let world = World::from_scene_text(raw_text)?;
        let canonical = world.to_scene_text();
        if canonical.len() > MAX_INITIAL_WORLD_BYTES {
            return Err(ReplayError::LimitExceeded {
                what: "initial world text bytes",
                value: canonical.len() as u64,
                max: MAX_INITIAL_WORLD_BYTES as u64,
            });
        }
        let actual_digest = digest_text(&canonical);
        if actual_digest != stored_digest {
            return Err(ReplayError::InitialDigestMismatch {
                expected: stored_digest,
                actual: actual_digest,
            });
        }
        Ok(Replay {
            initial_text: canonical,
            initial_digest: stored_digest,
            dt_ns,
            frames,
        })
    }

    /// Atomically save this replay to `path` in the version-1 binary format.
    ///
    /// The bytes are written to a uniquely named temporary file in the destination's
    /// directory (`.` + destination name + `.replay-<pid>-<n>.tmp`), created with
    /// `create_new`, fsynced with `sync_all`, and then renamed over `path` (on Unix
    /// the parent directory is fsynced too, best effort).
    ///
    /// If writing or the rename fails — for example on Windows when the destination
    /// is open without sharing, or when `path` is a directory or its parent does
    /// not exist — the staged temporary file is removed, an existing file at `path`
    /// is left as it was (the old replay survives) and [`ReplayError::Io`] is
    /// returned. Only after the rename succeeds does `path` refer to the new bytes.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), ReplayError> {
        let bytes = self.to_bytes();
        replace_file_atomically(path.as_ref(), &bytes).map_err(ReplayError::Io)
    }

    /// Load a replay from `path`.
    ///
    /// The file size is checked against [`MAX_REPLAY_BYTES`] with `fs::metadata`
    /// before the file is read, then [`Replay::from_bytes`] applies the full strict
    /// validation. A missing or unreadable file is [`ReplayError::Io`].
    pub fn load(path: impl AsRef<Path>) -> Result<Replay, ReplayError> {
        let path = path.as_ref();
        let metadata = fs::metadata(path).map_err(ReplayError::Io)?;
        if metadata.len() > MAX_REPLAY_BYTES as u64 {
            return Err(ReplayError::LimitExceeded {
                what: "replay bytes",
                value: metadata.len(),
                max: MAX_REPLAY_BYTES as u64,
            });
        }
        let bytes = fs::read(path).map_err(ReplayError::Io)?;
        Self::from_bytes(&bytes)
    }
}

static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

/// Removes a staged temp file unless the rename consumed it.
struct StageFile(Option<PathBuf>);

impl StageFile {
    fn keep(&mut self) {
        self.0 = None;
    }
}

impl Drop for StageFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Stage in the destination's directory, fsync, then rename over `path`.
///
/// A failed write or rename removes the stage and never truncates `path`; on
/// Windows a destination that is locked fails the rename while the old file stays.
fn replace_file_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let Some(name) = path.file_name() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "save destination needs a file name",
        ));
    };
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for _ in 0..64 {
        let mut stage_name = OsString::from(".");
        stage_name.push(name);
        stage_name.push(format!(
            ".replay-{}-{}.tmp",
            std::process::id(),
            NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
        ));
        let stage_path = parent.join(stage_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage_path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let mut stage = StageFile(Some(stage_path.clone()));
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        drop(file);
        written.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "write of staged file {} failed (destination untouched): {error}",
                    stage_path.display()
                ),
            )
        })?;
        if let Err(error) = fs::rename(&stage_path, path) {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "atomic replace of {} failed (old destination kept): {error}",
                    path.display()
                ),
            ));
        }
        stage.keep();
        sync_parent_dir(parent);
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "temporary save names are exhausted",
    ))
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) {
    // Best effort: the file contents are already fsynced and renamed.
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::digest_world;

    fn initial_world() -> (String, WorldDigest) {
        let mut world = World::new(2_000);
        world.zone_mut(1);
        (world.to_scene_text(), digest_world(&world))
    }

    #[test]
    fn extreme_integer_and_string_values_roundtrip() {
        let (text, digest) = initial_world();
        let replay = Replay {
            initial_text: text,
            initial_digest: digest,
            dt_ns: crate::MAX_DT_NS,
            frames: vec![
                ReplayFrame {
                    index: 0,
                    commands: vec![
                        ReplayCommand::SpawnBox {
                            zone: u64::MAX,
                            center_mm: [i64::MIN, i64::MAX, 0],
                            half_mm: [i64::MAX, i64::MIN, 1],
                            velocity_mm_s: [i64::MIN, i64::MAX, -1],
                            mass: u32::MAX,
                            asset: u64::MAX,
                        },
                        ReplayCommand::Despawn {
                            zone: u64::MAX,
                            body: u64::MAX,
                        },
                        ReplayCommand::Teleport {
                            zone: 0,
                            body: u64::MAX,
                            center_mm: [i64::MAX, i64::MIN, i64::MIN + 1],
                        },
                        ReplayCommand::SetVelocity {
                            zone: u64::MAX,
                            body: 0,
                            velocity_mm_s: [i64::MIN, 0, i64::MAX],
                        },
                        ReplayCommand::SetBodyAsset {
                            zone: 1,
                            body: 2,
                            asset: u64::MAX,
                        },
                        ReplayCommand::SetBodyOrientation {
                            zone: u64::MAX,
                            body: u64::MAX,
                            orientation_q30: [i32::MIN, i32::MAX, 0, -1],
                        },
                        ReplayCommand::SetBodySpin {
                            zone: 0,
                            body: 1,
                            spin_mrad_s: [i64::MIN, i64::MAX, 42],
                        },
                        ReplayCommand::AddStatic {
                            zone: u64::MAX,
                            min_mm: [i64::MIN; 3],
                            max_mm: [i64::MAX; 3],
                            asset: u64::MAX,
                        },
                        ReplayCommand::RemoveStatic {
                            zone: u64::MAX,
                            id: u64::MAX,
                        },
                        ReplayCommand::Signal(String::new()),
                        ReplayCommand::Signal("信号\n\t\r\"\\✓🎉".to_owned()),
                        ReplayCommand::Signal("x".repeat(MAX_SIGNAL_BYTES)),
                    ],
                    digest: WorldDigest::from_bytes([0xab; 16]),
                },
                ReplayFrame {
                    index: 1,
                    commands: Vec::new(),
                    digest: WorldDigest::from_bytes([0xcd; 16]),
                },
            ],
        };
        let bytes = replay.to_bytes();
        assert_eq!(&bytes[..10], MAGIC);
        assert_eq!(&bytes[10..14], &FORMAT_VERSION.to_le_bytes());
        assert_eq!(bytes.len(), HEADER_LEN + replay.encoded_payload_len());
        let decoded = Replay::from_bytes(&bytes).expect("roundtrip");
        assert_eq!(decoded, replay);
        assert_eq!(decoded.to_bytes(), bytes, "encoding is byte-stable");
    }

    #[test]
    fn empty_replay_roundtrips() {
        let (text, digest) = initial_world();
        let replay = Replay {
            initial_text: text,
            initial_digest: digest,
            dt_ns: 1,
            frames: Vec::new(),
        };
        let bytes = replay.to_bytes();
        let decoded = Replay::from_bytes(&bytes).expect("roundtrip");
        assert_eq!(decoded, replay);
        assert!(decoded.is_empty());
    }

    /// Rewrite the header to an older format version and recompute the
    /// whole-file checksum, as an older writer would have produced.
    fn downgrade(mut bytes: Vec<u8>, version: u32) -> Vec<u8> {
        bytes[10..14].copy_from_slice(&version.to_le_bytes());
        let checksum = fnv1a_64(&bytes[22..]);
        bytes[14..22].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    #[test]
    fn version_3_rejects_orientation_tags_and_decodes_older_commands() {
        let (text, digest) = initial_world();
        let old_replay = Replay {
            initial_text: text.clone(),
            initial_digest: digest,
            dt_ns: 1,
            frames: vec![ReplayFrame {
                index: 0,
                commands: vec![ReplayCommand::SetVelocity {
                    zone: 1,
                    body: 1,
                    velocity_mm_s: [1, 2, 3],
                }],
                digest: WorldDigest::from_bytes([0x11; 16]),
            }],
        };
        let old_bytes = downgrade(old_replay.to_bytes(), 3);
        assert_eq!(
            Replay::from_bytes(&old_bytes).expect("v3 file with only v3 commands"),
            old_replay
        );

        let new_replay = Replay {
            initial_text: text,
            initial_digest: digest,
            dt_ns: 1,
            frames: vec![ReplayFrame {
                index: 0,
                commands: vec![ReplayCommand::SetBodyOrientation {
                    zone: 1,
                    body: 1,
                    orientation_q30: [0, 0, 0, trit_world::QUAT_ONE],
                }],
                digest: WorldDigest::from_bytes([0x22; 16]),
            }],
        };
        let new_bytes = downgrade(new_replay.to_bytes(), 3);
        match Replay::from_bytes(&new_bytes) {
            Err(ReplayError::UnknownCommandTag(15)) => {}
            other => panic!("expected v3 to reject tag 15, got {other:?}"),
        }
        // The same payload at v4 decodes.
        assert_eq!(
            Replay::from_bytes(&new_replay.to_bytes()).expect("v4 decode"),
            new_replay
        );
    }

    #[test]
    fn signal_over_limit_is_rejected_on_decode() {
        let (text, digest) = initial_world();
        let replay = Replay {
            initial_text: text,
            initial_digest: digest,
            dt_ns: 1,
            frames: vec![ReplayFrame {
                index: 0,
                commands: vec![ReplayCommand::Signal("x".repeat(MAX_SIGNAL_BYTES + 1))],
                digest: WorldDigest::from_bytes([0; 16]),
            }],
        };
        let bytes = replay.to_bytes();
        match Replay::from_bytes(&bytes) {
            Err(ReplayError::LimitExceeded {
                what: "signal bytes",
                value,
                max,
            }) => {
                assert_eq!(value, (MAX_SIGNAL_BYTES + 1) as u64);
                assert_eq!(max, MAX_SIGNAL_BYTES as u64);
            }
            other => panic!("expected signal limit, got {other:?}"),
        }
    }
}
