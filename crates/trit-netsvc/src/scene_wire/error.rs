//! `SceneWireError` and its `Display` / `Error` impls.
//!
//! Split out of `scene_wire.rs` in round 107; same code, own module.

use super::*;

/// Error produced while encoding or decoding a scene protocol frame.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SceneWireError {
    /// Input ended before a full header or payload was available.
    Truncated,
    /// The first four bytes were not [`SCENE_MAGIC`].
    BadMagic {
        /// The bytes that were found instead.
        found: [u8; 4],
    },
    /// The header version is not [`SCENE_PROTOCOL_VERSION`].
    UnsupportedVersion {
        /// The version byte that was found.
        found: u8,
    },
    /// The header kind byte is not a defined scene message kind.
    UnknownKind(u8),
    /// A well-formed frame of the other direction was decoded (for example a
    /// `Welcome` passed to a client-to-server decoder).
    WrongDirection {
        /// The kind byte that was found.
        kind: u8,
    },
    /// The frame (or its declared size) exceeds [`MAX_SCENE_FRAME_BYTES`].
    FrameTooLarge {
        /// Total frame size in bytes (saturated when unrepresentable).
        len: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// Bytes remain after the declared frame length.
    TrailingBytes {
        /// Number of unexpected bytes.
        extra: usize,
    },
    /// The stored checksum does not match the FNV-1a checksum of the frame.
    BadChecksum {
        /// Checksum computed from the header fields and payload.
        expected: u32,
        /// Checksum stored in the header.
        found: u32,
    },
    /// A string field was not valid UTF-8.
    InvalidUtf8 {
        /// Name of the offending field.
        field: &'static str,
    },
    /// A string field is longer than its configured bound.
    StringTooLong {
        /// Name of the offending field.
        field: &'static str,
        /// Declared byte length.
        len: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// A byte field is longer than its configured bound.
    FieldTooLarge {
        /// Name of the offending field.
        field: &'static str,
        /// Declared byte length.
        len: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// A boolean field carried a value other than `0` or `1`.
    InvalidBool {
        /// Name of the offending field.
        field: &'static str,
        /// The raw byte that was found.
        value: u8,
    },
    /// The reject code byte is not a defined [`SceneRejectCode`].
    UnknownRejectCode(u8),
    /// A tagged component value carried an unknown type tag.
    UnknownValueTag(u8),
    /// A component value failed decoding or `ComponentValue::validate`.
    InvalidValue(String),
    /// Bytes remain inside the payload after every field was decoded.
    TrailingPayload {
        /// Number of unexpected payload bytes.
        extra: usize,
    },
    /// A fixed or semantic field carried an invalid value.
    InvalidField {
        /// Name of the offending field.
        field: &'static str,
        /// Human-readable detail.
        detail: String,
    },
}

impl fmt::Display for SceneWireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated scene frame"),
            Self::BadMagic { found } => write!(f, "bad scene frame magic {found:02x?}"),
            Self::UnsupportedVersion { found } => {
                write!(f, "unsupported scene protocol version {found}")
            }
            Self::UnknownKind(kind) => write!(f, "unknown scene message kind {kind}"),
            Self::WrongDirection { kind } => {
                write!(
                    f,
                    "scene message kind {kind} is not valid in this direction"
                )
            }
            Self::FrameTooLarge { len, limit } => {
                write!(f, "scene frame of {len} bytes exceeds limit {limit}")
            }
            Self::TrailingBytes { extra } => {
                write!(f, "{extra} trailing bytes after the scene frame")
            }
            Self::BadChecksum { expected, found } => write!(
                f,
                "scene frame checksum mismatch: expected {expected:#010x}, found {found:#010x}"
            ),
            Self::InvalidUtf8 { field } => {
                write!(f, "scene field {field} is not valid UTF-8")
            }
            Self::StringTooLong { field, len, limit } => {
                write!(f, "scene field {field} is {len} bytes, limit is {limit}")
            }
            Self::FieldTooLarge { field, len, limit } => {
                write!(f, "scene field {field} is {len} bytes, limit is {limit}")
            }
            Self::InvalidBool { field, value } => {
                write!(f, "scene field {field} has invalid boolean byte {value}")
            }
            Self::UnknownRejectCode(code) => write!(f, "unknown scene reject code {code}"),
            Self::UnknownValueTag(tag) => write!(f, "unknown component value tag {tag}"),
            Self::InvalidValue(detail) => write!(f, "invalid component value: {detail}"),
            Self::TrailingPayload { extra } => {
                write!(f, "{extra} trailing bytes inside the scene payload")
            }
            Self::InvalidField { field, detail } => {
                write!(f, "scene field {field} is invalid: {detail}")
            }
        }
    }
}

impl std::error::Error for SceneWireError {}
