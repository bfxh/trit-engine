//! External importer constants, error type, request and response records.
//!
//! Split out of `external.rs` in round 107; same code, own module.

use super::*;

/// Magic prefix of every external importer request and response.
pub const EXTERNAL_IMPORTER_MAGIC: &[u8; 9] = b"TRITIMP1\0";

/// Protocol version carried as a little-endian `u32` after the magic.
pub const EXTERNAL_IMPORTER_VERSION: u32 = 1;

/// Maximum accepted size in bytes of an encoded import request.
///
/// This is [`MAX_SOURCE_BYTES`] plus a 1 MiB allowance for metadata, which is
/// far above the worst case allowed by the field limits.
pub const MAX_EXTERNAL_REQUEST_BYTES: usize = MAX_SOURCE_BYTES + 1024 * 1024;

/// Maximum accepted size in bytes of a helper's stdout response.
pub const MAX_EXTERNAL_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// Maximum accepted byte length of an error response message.
pub const MAX_EXTERNAL_ERROR_MESSAGE_BYTES: usize = 64 * 1024;

/// Size of the fixed request header: magic + version + GUID.
pub(super) const REQUEST_FIXED_BYTES: usize = EXTERNAL_IMPORTER_MAGIC.len() + 4 + 16;

/// Size of the fixed response header: magic + version + status.
pub(super) const RESPONSE_FIXED_BYTES: usize = EXTERNAL_IMPORTER_MAGIC.len() + 4 + 1;

/// Errors produced by the external importer protocol codecs and helpers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalImporterError {
    /// A field, message or whole request/response exceeds its documented
    /// limit.
    TooLarge {
        /// Name of the oversized item.
        what: &'static str,
        /// Observed length in bytes (or count for count limits).
        length: u64,
        /// Maximum accepted length or count.
        limit: usize,
    },
    /// The input ended before a field could be read completely.
    Truncated {
        /// Name of the field that was being read.
        what: &'static str,
    },
    /// Bytes remain after a complete protocol message.
    TrailingBytes {
        /// Number of unexpected bytes.
        remaining: usize,
    },
    /// The leading magic bytes are not [`EXTERNAL_IMPORTER_MAGIC`].
    BadMagic,
    /// The protocol version is not [`EXTERNAL_IMPORTER_VERSION`].
    UnsupportedVersion(u32),
    /// A string field is not valid UTF-8.
    InvalidUtf8 {
        /// Name of the offending field.
        what: &'static str,
    },
    /// A response status byte is neither `0` (ok) nor `1` (error).
    InvalidStatus(u8),
    /// An importer name is not a valid `ImporterId`.
    InvalidImporterName(String),
    /// A request or response field failed validation.
    InvalidField {
        /// Name of the offending field.
        what: &'static str,
        /// Description of the problem.
        message: String,
    },
}

impl fmt::Display for ExternalImporterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge {
                what,
                length,
                limit,
            } => write!(f, "{what} is {length} (limit {limit})"),
            Self::Truncated { what } => write!(f, "truncated external importer message: {what}"),
            Self::TrailingBytes { remaining } => write!(
                f,
                "trailing bytes after external importer message: {remaining} unexpected bytes"
            ),
            Self::BadMagic => f.write_str("bad external importer magic: expected \"TRITIMP1\\0\""),
            Self::UnsupportedVersion(version) => write!(
                f,
                "unsupported external importer protocol version {version} (expected {EXTERNAL_IMPORTER_VERSION})"
            ),
            Self::InvalidUtf8 { what } => {
                write!(f, "external importer field {what} is not valid UTF-8")
            }
            Self::InvalidStatus(status) => write!(
                f,
                "invalid external importer response status {status} (expected 0 or 1)"
            ),
            Self::InvalidImporterName(name) => write!(
                f,
                "invalid external importer name {name:?}: expected 1..={MAX_IMPORTER_ID_BYTES} bytes of [a-z0-9_.-]"
            ),
            Self::InvalidField { what, message } => {
                write!(f, "invalid external importer field {what}: {message}")
            }
        }
    }
}

impl std::error::Error for ExternalImporterError {}

/// A decoded request sent to an external importer helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalImportRequest {
    /// Asset being cooked.
    pub guid: AssetGuid,
    /// Importer name; also passed as the helper's single command-line
    /// argument and validated as an `ImporterId`.
    pub importer: String,
    /// Validated relative source path.
    pub path: String,
    /// Importer settings (ascending key order on encode).
    pub settings: BTreeMap<String, String>,
    /// Raw source file bytes.
    pub source: Vec<u8>,
}

/// A decoded response from an external importer helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExternalImportResponse {
    /// `status == 0`: the helper produced these artifacts (possibly none).
    Ok {
        /// Artifacts returned by the helper; the cook pipeline validates
        /// labels, uniqueness, count and sizes.
        artifacts: Vec<Artifact>,
    },
    /// `status == 1`: the helper reported an error with this message.
    Error {
        /// Human-readable error message.
        message: String,
    },
}
