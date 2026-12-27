//! Explicit error types for replay commands, playback, binary data, digests and RNG bounds.

use std::fmt;
use std::io;

use trit_world::SceneError;

use crate::command::MAX_BOX_CELLS;
use crate::digest::WorldDigest;
use crate::replay::ReplayDivergence;

/// Why a replay command, a recording step, playback, binary decoding or a file operation failed.
///
/// Command failures leave the world untouched; a failed [`crate::ReplayRecorder::step`] restores
/// the world to the text it had before the step and does not record a frame.
#[derive(Debug)]
pub enum ReplayError {
    /// A command named zone `0`, or a zone that does not exist in the world.
    ///
    /// Replay commands never create zones implicitly: create the zone (for example with
    /// `World::zone_mut`) before recording or replaying commands that target it. Zone `0` is
    /// never valid.
    ZoneNotFound(u64),
    /// No body with this id exists in the named zone.
    BodyNotFound {
        /// Zone that was searched.
        zone: u64,
        /// Missing body id.
        body: u64,
    },
    /// No static with this id exists in the named zone.
    StaticNotFound {
        /// Zone that was searched.
        zone: u64,
        /// Missing static id.
        id: u64,
    },
    /// No force field with this id exists in the world.
    FieldNotFound {
        /// Missing field id.
        id: u64,
    },
    /// No joint with this id exists in the world.
    JointNotFound {
        /// Missing joint id.
        id: u64,
    },
    /// A joint command named the same body twice or carried parameters outside
    /// their documented domain (`JointKind::is_valid`).
    InvalidJoint,
    /// A binary joint spec carried a kind tag unknown to this crate.
    UnknownJointKind(u8),
    /// A binary joint-settings record carried a flag byte other than `0` or `1`.
    InvalidJointFlag(u8),
    /// A binary joint-settings record carried values outside their domain.
    InvalidJointSettings,
    /// A body friction command or record carried a value above 1000‰.
    InvalidBodyFriction(u16),
    /// A static friction command or record carried a value above 1000‰.
    InvalidStaticFriction(u16),
    /// A command needed a dynamic body but found an immovable (`mass == 0`) one.
    ImmobileBody {
        /// Zone containing the body.
        zone: u64,
        /// Immovable body id.
        body: u64,
    },
    /// A binary sleep command carried a flag byte other than `0` or `1`.
    InvalidSleepFlag(u8),
    /// A capsule had a non-positive radius, a negative half height, or an
    /// envelope that overflows `i64`.
    InvalidCapsuleShape,
    /// A static rolling-grip command or record carried a value above 1000‰.
    InvalidStaticGrip(u16),
    /// A platform friction command or record carried a value above 1000‰.
    InvalidPlatformFriction(u16),
    /// A platform rolling-grip command or record carried a value above 1000‰.
    InvalidPlatformGrip(u16),
    /// No platform (moving static) exists with this id.
    PlatformNotFound(u64),
    /// No trigger exists with this id.
    TriggerNotFound(u64),
    /// A capsule static may only be translated; resizing its envelope is refused.
    InvalidStaticResize,
    /// A binary bounds command carried a flag byte other than `0` or `1`.
    InvalidBoundsFlag(u8),
    /// A binary field spec carried an enabled byte other than `0` or `1`.
    InvalidFieldEnabled(u8),
    /// A binary field spec carried a field-kind tag unknown to this crate.
    UnknownFieldKind(u8),
    /// A binary full-wind spec carried a tornado byte other than `0` or `1`.
    InvalidFieldFlag(u8),
    /// `SpawnBox` needs every half extent strictly greater than zero.
    NonPositiveHalf([i64; 3]),
    /// A body resize carried a negative half extent.
    NegativeHalf([i64; 3]),
    /// A box had `min > max` on an axis.
    InvertedBounds {
        /// Offending axis: `0` = x, `1` = y, `2` = z.
        axis: usize,
    },
    /// Box arithmetic (`center ± half` or `max - min`) would leave `i64`.
    CoordinateOverflow {
        /// Offending axis: `0` = x, `1` = y, `2` = z.
        axis: usize,
    },
    /// The box would touch more broad-phase cells than [`MAX_BOX_CELLS`].
    ///
    /// The arithmetic is valid, but inserting such a box would exhaust memory in the
    /// world's grids, so it is refused before the world is touched.
    BoundsTooLarge {
        /// Broad-phase cells the box would touch (saturated at `u128::MAX`).
        cells: u128,
    },
    /// A size or count limit was exceeded while applying, recording, encoding or decoding.
    ///
    /// `what` names the limited quantity: `"dt_ns"`, `"initial world text bytes"`,
    /// `"frames"`, `"commands per frame"`, `"frame bytes"`, `"signal bytes"` or
    /// `"replay bytes"`.
    LimitExceeded {
        /// What was limited.
        what: &'static str,
        /// Value that was rejected.
        value: u64,
        /// Largest accepted value.
        max: u64,
    },
    /// `dt_ns` was zero; a fixed replay step must advance time.
    ZeroDt,
    /// World scene text could not be parsed back into a world.
    Scene(SceneError),
    /// A stored initial digest did not match the digest of its initial world text.
    InitialDigestMismatch {
        /// Digest recorded with (or stored beside) the replay.
        expected: WorldDigest,
        /// Digest recomputed from the initial world text.
        actual: WorldDigest,
    },
    /// Playback diverged from the recorded frame digests.
    ///
    /// Returned by [`crate::ReplayReport::into_result`]; [`crate::Replay::play`] itself returns
    /// the report and lets the caller inspect [`crate::ReplayReport::divergence`].
    Diverged(ReplayDivergence),
    /// Binary replay data did not start with the `TRITREPLAY` magic.
    BadMagic,
    /// Binary replay data carries a format version this crate does not understand.
    UnsupportedVersion(u32),
    /// Binary replay data ended before the declared structure was complete.
    Truncated,
    /// Binary replay data had bytes left after the last frame.
    TrailingBytes {
        /// Number of unread bytes left after decoding.
        extra: usize,
    },
    /// A frame command used an unknown tag byte.
    UnknownCommandTag(u8),
    /// A string field was not valid UTF-8.
    InvalidUtf8,
    /// The whole-file checksum did not match the data.
    ///
    /// The checksum is a non-cryptographic FNV-1a 64 change detector, not a signature.
    ChecksumMismatch {
        /// Checksum stored in the file.
        expected: u64,
        /// Checksum computed from the payload that followed the checksum field.
        actual: u64,
    },
    /// A frame repeated, or went back to, an already seen frame index.
    DuplicateFrame(u64),
    /// Frame indices did not continue consecutively from `0`.
    FrameGap {
        /// Index the decoder expected next.
        expected: u64,
        /// Index found in the data.
        found: u64,
    },
    /// A replay file could not be read or atomically written.
    Io(io::Error),
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZoneNotFound(0) => write!(f, "zone 0 is not a valid zone"),
            Self::ZoneNotFound(zone) => write!(f, "zone {zone} does not exist"),
            Self::BodyNotFound { zone, body } => {
                write!(f, "body {body} does not exist in zone {zone}")
            }
            Self::StaticNotFound { zone, id } => {
                write!(f, "static {id} does not exist in zone {zone}")
            }
            Self::FieldNotFound { id } => write!(f, "field {id} does not exist"),
            Self::JointNotFound { id } => write!(f, "joint {id} does not exist"),
            Self::InvalidJoint => write!(f, "joint command is invalid"),
            Self::UnknownJointKind(tag) => write!(f, "unknown joint kind tag {tag}"),
            Self::InvalidJointFlag(byte) => {
                write!(f, "joint settings flag must be 0 or 1, found {byte}")
            }
            Self::InvalidJointSettings => write!(f, "joint settings are out of domain"),
            Self::InvalidBodyFriction(value) => {
                write!(f, "body friction {value}‰ exceeds 1000")
            }
            Self::InvalidStaticFriction(value) => {
                write!(f, "static friction {value}‰ exceeds 1000")
            }
            Self::ImmobileBody { zone, body } => {
                write!(f, "body {body} in zone {zone} is immovable")
            }
            Self::InvalidSleepFlag(byte) => {
                write!(f, "sleep flag must be 0 or 1, found {byte}")
            }
            Self::InvalidCapsuleShape => {
                write!(
                    f,
                    "capsule needs radius > 0, half height >= 0 and a checked envelope"
                )
            }
            Self::InvalidStaticGrip(value) => {
                write!(f, "static rolling grip {value}‰ exceeds 1000")
            }
            Self::InvalidPlatformFriction(value) => {
                write!(f, "platform friction {value}‰ exceeds 1000")
            }
            Self::InvalidPlatformGrip(value) => {
                write!(f, "platform rolling grip {value}‰ exceeds 1000")
            }
            Self::PlatformNotFound(id) => write!(f, "platform {id} does not exist"),
            Self::TriggerNotFound(id) => write!(f, "trigger {id} does not exist"),
            Self::InvalidStaticResize => {
                write!(f, "a capsule static may only be translated, not resized")
            }
            Self::InvalidBoundsFlag(byte) => {
                write!(f, "bounds flag must be 0 or 1, found {byte}")
            }
            Self::InvalidFieldEnabled(byte) => {
                write!(f, "field enabled flag must be 0 or 1, found {byte}")
            }
            Self::UnknownFieldKind(tag) => write!(f, "unknown field kind tag {tag}"),
            Self::InvalidFieldFlag(byte) => {
                write!(f, "field flag must be 0 or 1, found {byte}")
            }
            Self::NonPositiveHalf(half) => {
                write!(f, "box half extents must all be > 0, got {half:?}")
            }
            Self::NegativeHalf(half) => {
                write!(f, "box half extents must all be >= 0, got {half:?}")
            }
            Self::InvertedBounds { axis } => {
                write!(
                    f,
                    "box min corner is greater than max corner on axis {axis}"
                )
            }
            Self::CoordinateOverflow { axis } => {
                write!(f, "box arithmetic overflows i64 on axis {axis}")
            }
            Self::BoundsTooLarge { cells } => {
                write!(
                    f,
                    "box would touch {cells} broad-phase cells (limit {MAX_BOX_CELLS})"
                )
            }
            Self::LimitExceeded { what, value, max } => {
                write!(f, "{what} {value} exceeds limit {max}")
            }
            Self::ZeroDt => write!(f, "dt_ns must be greater than zero"),
            Self::Scene(error) => write!(f, "scene text: {error}"),
            Self::InitialDigestMismatch { expected, actual } => {
                write!(
                    f,
                    "initial digest mismatch: expected {expected}, actual {actual}"
                )
            }
            Self::Diverged(divergence) => write!(
                f,
                "replay diverged at frame {}: expected {}, actual {}",
                divergence.frame, divergence.expected, divergence.actual
            ),
            Self::BadMagic => write!(f, "not a trit replay: bad magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported replay format version {version}")
            }
            Self::Truncated => write!(f, "replay data is truncated"),
            Self::TrailingBytes { extra } => {
                write!(
                    f,
                    "replay data has {extra} trailing bytes after the last frame"
                )
            }
            Self::UnknownCommandTag(tag) => write!(f, "unknown replay command tag {tag}"),
            Self::InvalidUtf8 => write!(f, "replay string is not valid UTF-8"),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "replay checksum mismatch: expected {expected:016x}, actual {actual:016x}"
            ),
            Self::DuplicateFrame(frame) => {
                write!(
                    f,
                    "replay frame index {frame} is duplicated or out of order"
                )
            }
            Self::FrameGap { expected, found } => {
                write!(
                    f,
                    "replay frame index {found} skips the expected index {expected}"
                )
            }
            Self::Io(error) => write!(f, "replay file: {error}"),
        }
    }
}

impl std::error::Error for ReplayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Scene(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<SceneError> for ReplayError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}

impl From<io::Error> for ReplayError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Why a bounded random draw was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RngError {
    /// `next_below(0)` has no values to choose from.
    ZeroUpper,
}

impl fmt::Display for RngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroUpper => f.write_str("upper bound must be greater than zero"),
        }
    }
}

impl std::error::Error for RngError {}

/// A digest string was not exactly 32 hexadecimal digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseDigestError;

impl fmt::Display for ParseDigestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected 32 hexadecimal digits")
    }
}

impl std::error::Error for ParseDigestError {}
