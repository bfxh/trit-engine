//! `WireError` and its trait impls.
//!
//! Split out of `wire.rs` in round 107; same code, own module.

use super::*;

/// Error produced while encoding, decoding or framing a message.
#[derive(Debug)]
pub enum WireError {
    /// Input ended before a full header or payload was available.
    Truncated,
    /// The first four bytes were not [`MAGIC`].
    BadMagic {
        /// The bytes that were found instead.
        found: [u8; 4],
    },
    /// The header version is not [`PROTOCOL_VERSION`].
    UnsupportedVersion {
        /// The version byte that was found.
        found: u8,
    },
    /// The header type byte is not a known message type.
    UnknownType(u8),
    /// The frame (or its declared size) exceeds [`Limits::max_frame_bytes`].
    FrameTooLarge {
        /// Total frame size in bytes (saturated if it cannot be represented).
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
    /// An enum or boolean field carried an unknown value.
    InvalidEnum {
        /// Name of the offending field.
        field: &'static str,
        /// The raw value that was found.
        value: u64,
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
    /// A snapshot declared more player records than [`Limits::max_players`].
    TooManyPlayers {
        /// Declared player count.
        count: usize,
        /// Configured limit.
        limit: usize,
    },
    /// Bytes remain inside the payload after every field was decoded.
    TrailingPayload {
        /// Number of unexpected payload bytes.
        extra: usize,
    },
    /// The underlying reader or writer failed.
    Io(io::Error),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("truncated frame"),
            Self::BadMagic { found } => write!(f, "bad magic {found:02x?}"),
            Self::UnsupportedVersion { found } => {
                write!(f, "unsupported protocol version {found}")
            }
            Self::UnknownType(kind) => write!(f, "unknown message type {kind}"),
            Self::FrameTooLarge { len, limit } => {
                write!(f, "frame of {len} bytes exceeds limit {limit}")
            }
            Self::TrailingBytes { extra } => write!(f, "{extra} trailing frame bytes"),
            Self::BadChecksum { expected, found } => {
                write!(
                    f,
                    "checksum mismatch: expected {expected:#010x}, found {found:#010x}"
                )
            }
            Self::InvalidUtf8 { field } => write!(f, "field {field} is not valid UTF-8"),
            Self::InvalidEnum { field, value } => {
                write!(f, "field {field} has unknown value {value}")
            }
            Self::StringTooLong { field, len, limit } => {
                write!(f, "field {field} is {len} bytes, limit is {limit}")
            }
            Self::TooManyPlayers { count, limit } => {
                write!(f, "snapshot has {count} players, limit is {limit}")
            }
            Self::TrailingPayload { extra } => write!(f, "{extra} trailing payload bytes"),
            Self::Io(error) => write!(f, "io error: {error}"),
        }
    }
}

impl std::error::Error for WireError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}
