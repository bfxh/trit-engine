//! Errors shared by the snapshot, delta, codec and history APIs.

use std::fmt;

use trit_scene::EntityId;

/// Why a snapshot, delta, codec or history operation was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetcodeError {
    /// A component name breaks the lowercase `[a-z0-9_.-]`, 1..=64 byte rule.
    InvalidComponentName(String),
    /// An entity identifier is zero, which is never a valid entity.
    InvalidEntityId(u64),
    /// A component value failed validation (for example a non-finite float).
    InvalidComponentValue {
        /// Component the value belongs to.
        component: String,
        /// Description of the validation failure.
        message: String,
    },
    /// A snapshot would hold more entities than allowed.
    TooManyEntities {
        /// Number of entities.
        count: usize,
        /// Maximum allowed.
        limit: usize,
    },
    /// An entity would hold more components than allowed.
    TooManyComponents {
        /// Entity the components belong to.
        entity: EntityId,
        /// Number of components.
        count: usize,
        /// Maximum allowed.
        limit: usize,
    },
    /// An encoded or decoded message exceeds the snapshot byte limit.
    SnapshotTooLarge {
        /// Actual byte length.
        bytes: usize,
        /// Maximum allowed.
        limit: usize,
    },
    /// A delta was applied to a snapshot whose tick differs from its base.
    BaseMismatch {
        /// Base tick the delta was computed against.
        expected: u64,
        /// Tick of the supplied base snapshot.
        got: u64,
    },
    /// A delta is structurally inconsistent or cannot be applied to its base.
    InvalidDelta(String),
    /// Input does not start with the codec magic bytes.
    InvalidMagic,
    /// The codec format version tag is not supported.
    UnsupportedVersion(u8),
    /// The snapshot kind tag is not recognised.
    UnknownKind(u8),
    /// A component value tag is not recognised.
    UnknownValueTag(u8),
    /// A boolean payload byte was neither `0` nor `1`.
    InvalidBool(u8),
    /// Input ended before the structure was complete.
    Truncated,
    /// Input had bytes left over after the structure was decoded.
    TrailingBytes(usize),
    /// A length prefix or encoded value budget exceeded a hard limit.
    LengthLimit {
        /// What was limited.
        what: &'static str,
        /// Hard limit.
        limit: usize,
    },
    /// A varint was overlong, non-canonical, or overflowed `u64`.
    InvalidVarint,
    /// A string or component name was not valid UTF-8.
    InvalidUtf8,
    /// A float was NaN or infinite.
    NonFiniteFloat,
    /// An entity identifier of zero appeared in encoded input or a delta.
    ZeroEntityId,
    /// A sorted sequence contained the same key twice.
    DuplicateEntry(&'static str),
    /// A sequence required to be sorted was out of order.
    UnsortedEntries(&'static str),
    /// A typed decoder was given the other snapshot kind.
    UnexpectedKind {
        /// Kind the decoder expected.
        expected: crate::SnapshotKind,
        /// Kind found in the bytes.
        got: crate::SnapshotKind,
    },
    /// [`crate::EncodedSnapshot`] metadata disagreed with its encoded payload.
    MetadataMismatch(&'static str),
    /// A [`crate::SnapshotHistory`] capacity was zero or too large.
    InvalidHistoryCapacity {
        /// Requested capacity.
        capacity: usize,
        /// Maximum allowed.
        limit: usize,
    },
}

impl fmt::Display for NetcodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidComponentName(name) => write!(f, "invalid component name {name:?}"),
            Self::InvalidEntityId(raw) => write!(f, "invalid entity id {raw}"),
            Self::InvalidComponentValue { component, message } => {
                write!(f, "invalid value for component {component:?}: {message}")
            }
            Self::TooManyEntities { count, limit } => {
                write!(f, "snapshot has {count} entities (limit {limit})")
            }
            Self::TooManyComponents {
                entity,
                count,
                limit,
            } => write!(f, "entity {entity} has {count} components (limit {limit})"),
            Self::SnapshotTooLarge { bytes, limit } => {
                write!(f, "encoded snapshot is {bytes} bytes (limit {limit})")
            }
            Self::BaseMismatch { expected, got } => {
                write!(f, "delta expects base tick {expected}, got {got}")
            }
            Self::InvalidDelta(message) => write!(f, "invalid delta: {message}"),
            Self::InvalidMagic => f.write_str("invalid snapshot magic"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported snapshot format version {version}")
            }
            Self::UnknownKind(tag) => write!(f, "unknown snapshot kind tag {tag}"),
            Self::UnknownValueTag(tag) => write!(f, "unknown component value tag {tag}"),
            Self::InvalidBool(byte) => write!(f, "invalid boolean payload byte {byte}"),
            Self::Truncated => f.write_str("truncated snapshot input"),
            Self::TrailingBytes(remaining) => {
                write!(f, "{remaining} trailing bytes after snapshot payload")
            }
            Self::LengthLimit { what, limit } => {
                write!(f, "{what} exceeds hard limit {limit}")
            }
            Self::InvalidVarint => f.write_str("invalid or non-canonical varint"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 in snapshot input"),
            Self::NonFiniteFloat => f.write_str("non-finite float in snapshot input"),
            Self::ZeroEntityId => f.write_str("entity id zero is not allowed"),
            Self::DuplicateEntry(what) => write!(f, "duplicate {what} entry"),
            Self::UnsortedEntries(what) => write!(f, "{what} entries are not sorted"),
            Self::UnexpectedKind { expected, got } => {
                write!(f, "expected a {expected:?} snapshot, got {got:?}")
            }
            Self::MetadataMismatch(field) => {
                write!(f, "encoded snapshot metadata mismatches payload ({field})")
            }
            Self::InvalidHistoryCapacity { capacity, limit } => {
                write!(f, "invalid history capacity {capacity} (maximum {limit})")
            }
        }
    }
}

impl std::error::Error for NetcodeError {}
