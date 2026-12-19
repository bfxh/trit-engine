//! External importer process protocol (`TRITIMP1`).
//!
//! External importers let the cook pipeline delegate asset conversion to a
//! separate executable (for example a PNG or GLB importer shipped by another
//! crate). This module defines the deterministic binary protocol shared by
//! [`ExternalImporter`] (the parent side) and external helper programs, and
//! the public [`encode_import_request`] / [`decode_import_request`] /
//! [`encode_import_response`] / [`decode_import_response`] codecs so other
//! crates can implement the same wire format without depending on this crate's
//! internals.
//!
//! # Invocation
//!
//! The parent runs `<program> <importer-name>`: the program path is passed to
//! `std::process::Command::new(program)` and the importer name is the single
//! command-line argument. The parent writes the encoded request to the child's
//! standard input, closes it (EOF), reads the child's standard output up to
//! [`MAX_EXTERNAL_RESPONSE_BYTES`] bytes and waits for the process to exit.
//! Standard error is redirected to the null device so a chatty helper cannot
//! fill a pipe; diagnostics belong in the response error message.
//!
//! # Wire format
//!
//! Every integer is unsigned little-endian. Strings are UTF-8 byte sequences;
//! a string field is a length prefix followed by exactly that many bytes.
//!
//! ## Request
//!
//! | Field | Encoding |
//! | --- | --- |
//! | magic | 9 raw bytes [`EXTERNAL_IMPORTER_MAGIC`] (`TRITIMP1\0`) |
//! | version | `u32`, must be [`EXTERNAL_IMPORTER_VERSION`] (`1`) |
//! | asset GUID | 16 raw bytes (`AssetGuid::as_bytes`) |
//! | importer name | `u16` byte length + UTF-8 (`ImporterId` rules) |
//! | source path | `u32` byte length + UTF-8 (asset path rules) |
//! | settings count | `u32` |
//! | settings entry (repeated) | key: `u16` length + UTF-8; value: `u32` length + UTF-8 |
//! | source length | `u64` |
//! | source bytes | `source length` raw bytes |
//!
//! The encoder writes settings in ascending key order; the decoder accepts
//! any entry order but rejects duplicate keys and enforces the same limits as
//! the cook database (at most [`MAX_SETTINGS`] entries, keys
//! `[A-Za-z0-9_.-]{1,128}`, values at most [`MAX_SETTING_VALUE_BYTES`] bytes
//! without control characters, importer name and asset path valid, source at
//! most [`MAX_SOURCE_BYTES`]). The total request is limited to
//! [`MAX_EXTERNAL_REQUEST_BYTES`]. Decoding is strict: every length is checked
//! against the remaining bytes, invalid UTF-8 and trailing bytes are rejected,
//! and no path panics.
//!
//! ## Response
//!
//! | Field | Encoding |
//! | --- | --- |
//! | magic | 9 raw bytes [`EXTERNAL_IMPORTER_MAGIC`] |
//! | version | `u32`, must be `1` |
//! | status | `u8`: `0` = ok, `1` = error |
//!
//! - `status == 0` (ok): `u32` artifact count, then for each artifact:
//!   label `u16` length + UTF-8, bytes length `u64`, then that many raw bytes.
//!   Zero artifacts is valid; artifact label/size/count validation is performed
//!   by the cook pipeline (`validate_import_output`), not by the codec.
//! - `status == 1` (error): message `u32` length + UTF-8, at most
//!   [`MAX_EXTERNAL_ERROR_MESSAGE_BYTES`] bytes.
//!
//! Any other status byte is rejected. The whole response read from the child's
//! stdout is limited to [`MAX_EXTERNAL_RESPONSE_BYTES`]; malformed responses
//! (bad magic, unsupported version, truncated fields, lengths larger than the
//! remaining input, invalid UTF-8, trailing bytes) are rejected with
//! [`ExternalImporterError`].
//!
//! # Success and exit status
//!
//! The response decides the outcome, and the exit status is checked as well:
//!
//! - A valid error response (`status == 1`) always fails the import with the
//!   response message, whatever the exit code.
//! - A valid ok response (`status == 0`) succeeds only when the process also
//!   exited with code `0`; a non-zero exit after an ok response is an error.
//! - Missing, empty or malformed stdout is an error, and the message includes
//!   the process exit status (a non-zero exit with no valid response is
//!   therefore always a failure).
//! - Failing to spawn the program, stdin/stdout I/O errors and wait failures
//!   are errors. A broken pipe while writing stdin is tolerated only when the
//!   child still produced a valid response and exited with code `0`.
//!
//! Every failure is returned from [`Importer::import`] as
//! `CookError::Importer { asset, importer, message }`; importer failures never
//! panic and never modify the manifest.
//!
//! # Registration
//!
//! [`register_external_importers`] validates every `(name, program)` pair
//! (valid `ImporterId`, non-empty program path, no duplicate names and no
//! name already present in the registry) before registering anything, so a
//! rejected batch leaves the registry unchanged.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use trit_cook::{
    validate_asset_path, Artifact, AssetGuid, CookError, ImportInput, ImportOutput, Importer,
    ImporterId, ImporterRegistry, MAX_ARTIFACTS_PER_ASSET, MAX_ASSET_PATH_BYTES,
    MAX_IMPORTER_ID_BYTES, MAX_SETTINGS, MAX_SETTINGS_KEY_BYTES, MAX_SETTING_VALUE_BYTES,
    MAX_SOURCE_BYTES,
};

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
const REQUEST_FIXED_BYTES: usize = EXTERNAL_IMPORTER_MAGIC.len() + 4 + 16;

/// Size of the fixed response header: magic + version + status.
const RESPONSE_FIXED_BYTES: usize = EXTERNAL_IMPORTER_MAGIC.len() + 4 + 1;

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

/// Encodes an external importer request.
///
/// Validates the importer name, source path and settings with the same rules
/// as the cook database and enforces [`MAX_EXTERNAL_REQUEST_BYTES`] and
/// [`MAX_SOURCE_BYTES`]. Settings are written in ascending key order (the
/// iteration order of the map), so the encoding is deterministic.
///
/// # Errors
///
/// Returns [`ExternalImporterError::InvalidImporterName`],
/// [`ExternalImporterError::InvalidField`] or
/// [`ExternalImporterError::TooLarge`] when validation fails.
pub fn encode_import_request(
    request: &ExternalImportRequest,
) -> Result<Vec<u8>, ExternalImporterError> {
    ImporterId::new(&request.importer)
        .map_err(|_| ExternalImporterError::InvalidImporterName(request.importer.clone()))?;
    validate_asset_path(&request.path).map_err(|error| ExternalImporterError::InvalidField {
        what: "path",
        message: error.to_string(),
    })?;
    if request.settings.len() > MAX_SETTINGS {
        return Err(ExternalImporterError::TooLarge {
            what: "settings count",
            length: request.settings.len() as u64,
            limit: MAX_SETTINGS,
        });
    }
    for (key, value) in &request.settings {
        validate_setting(key, value)?;
    }
    if request.source.len() > MAX_SOURCE_BYTES {
        return Err(ExternalImporterError::TooLarge {
            what: "source",
            length: request.source.len() as u64,
            limit: MAX_SOURCE_BYTES,
        });
    }
    let total = request_encoded_len(request)?;
    if total > MAX_EXTERNAL_REQUEST_BYTES {
        return Err(ExternalImporterError::TooLarge {
            what: "request",
            length: total as u64,
            limit: MAX_EXTERNAL_REQUEST_BYTES,
        });
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(EXTERNAL_IMPORTER_MAGIC);
    out.extend_from_slice(&EXTERNAL_IMPORTER_VERSION.to_le_bytes());
    out.extend_from_slice(request.guid.as_bytes());
    push_u16(&mut out, request.importer.len() as u16);
    out.extend_from_slice(request.importer.as_bytes());
    push_u32(&mut out, request.path.len() as u32);
    out.extend_from_slice(request.path.as_bytes());
    push_u32(&mut out, request.settings.len() as u32);
    for (key, value) in &request.settings {
        push_u16(&mut out, key.len() as u16);
        out.extend_from_slice(key.as_bytes());
        push_u32(&mut out, value.len() as u32);
        out.extend_from_slice(value.as_bytes());
    }
    push_u64(&mut out, request.source.len() as u64);
    out.extend_from_slice(&request.source);
    Ok(out)
}

/// Decodes an external importer request produced by [`encode_import_request`]
/// or by any implementation of the `TRITIMP1` protocol.
///
/// Decoding is strict and bounded by [`MAX_EXTERNAL_REQUEST_BYTES`]: bad
/// magic, unsupported versions, truncated fields, lengths larger than the
/// remaining input, invalid UTF-8, invalid importer names/paths/settings,
/// duplicate settings keys and trailing bytes are all rejected.
pub fn decode_import_request(bytes: &[u8]) -> Result<ExternalImportRequest, ExternalImporterError> {
    if bytes.len() > MAX_EXTERNAL_REQUEST_BYTES {
        return Err(ExternalImporterError::TooLarge {
            what: "request",
            length: bytes.len() as u64,
            limit: MAX_EXTERNAL_REQUEST_BYTES,
        });
    }
    let mut reader = Reader::new(bytes);
    reader.read_magic()?;
    let version = reader.read_u32("version")?;
    if version != EXTERNAL_IMPORTER_VERSION {
        return Err(ExternalImporterError::UnsupportedVersion(version));
    }
    let guid_bytes = reader.take(16, "guid")?;
    let mut guid_array = [0u8; 16];
    guid_array.copy_from_slice(guid_bytes);
    let guid = AssetGuid::from_bytes(guid_array);

    let importer_len = usize::from(reader.read_u16("importer name length")?);
    let importer_text = reader.read_str(importer_len, "importer name")?;
    let importer = ImporterId::new(importer_text)
        .map_err(|_| ExternalImporterError::InvalidImporterName(importer_text.to_string()))?;

    let path_len = reader.read_u32("path length")?;
    if path_len > MAX_ASSET_PATH_BYTES as u32 {
        return Err(ExternalImporterError::TooLarge {
            what: "path",
            length: u64::from(path_len),
            limit: MAX_ASSET_PATH_BYTES,
        });
    }
    let path = reader.read_str(path_len as usize, "path")?;
    validate_asset_path(path).map_err(|error| ExternalImporterError::InvalidField {
        what: "path",
        message: error.to_string(),
    })?;

    let settings_count = reader.read_u32("settings count")?;
    if settings_count > MAX_SETTINGS as u32 {
        return Err(ExternalImporterError::TooLarge {
            what: "settings count",
            length: u64::from(settings_count),
            limit: MAX_SETTINGS,
        });
    }
    let mut settings = BTreeMap::new();
    for _ in 0..settings_count {
        let key_len = usize::from(reader.read_u16("settings key length")?);
        if key_len > MAX_SETTINGS_KEY_BYTES {
            return Err(ExternalImporterError::TooLarge {
                what: "settings key",
                length: key_len as u64,
                limit: MAX_SETTINGS_KEY_BYTES,
            });
        }
        let key = reader.read_str(key_len, "settings key")?;
        let value_len = reader.read_u32("settings value length")?;
        if value_len > MAX_SETTING_VALUE_BYTES as u32 {
            return Err(ExternalImporterError::TooLarge {
                what: "settings value",
                length: u64::from(value_len),
                limit: MAX_SETTING_VALUE_BYTES,
            });
        }
        let value = reader.read_str(value_len as usize, "settings value")?;
        validate_setting(key, value)?;
        if settings
            .insert(key.to_string(), value.to_string())
            .is_some()
        {
            return Err(ExternalImporterError::InvalidField {
                what: "settings",
                message: format!("duplicate settings key {key:?}"),
            });
        }
    }

    let source_len = reader.read_u64("source length")?;
    if source_len > MAX_SOURCE_BYTES as u64 {
        return Err(ExternalImporterError::TooLarge {
            what: "source",
            length: source_len,
            limit: MAX_SOURCE_BYTES,
        });
    }
    let Ok(source_len) = usize::try_from(source_len) else {
        return Err(ExternalImporterError::TooLarge {
            what: "source",
            length: source_len,
            limit: MAX_SOURCE_BYTES,
        });
    };
    let source = reader.take(source_len, "source")?.to_vec();
    reader.finish()?;
    Ok(ExternalImportRequest {
        guid,
        importer: importer.as_str().to_string(),
        path: path.to_string(),
        settings,
        source,
    })
}

/// Encodes an external importer response.
///
/// Enforces [`MAX_EXTERNAL_RESPONSE_BYTES`] and, for error responses,
/// [`MAX_EXTERNAL_ERROR_MESSAGE_BYTES`]. Artifact labels must fit their `u16`
/// length prefix; artifact semantics (label syntax, uniqueness, sizes) are
/// validated by the cook pipeline when the response is consumed, not here.
pub fn encode_import_response(
    response: &ExternalImportResponse,
) -> Result<Vec<u8>, ExternalImporterError> {
    match response {
        ExternalImportResponse::Ok { artifacts } => {
            let count =
                u32::try_from(artifacts.len()).map_err(|_| ExternalImporterError::TooLarge {
                    what: "artifact count",
                    length: artifacts.len() as u64,
                    limit: u32::MAX as usize,
                })?;
            let mut total = RESPONSE_FIXED_BYTES + 4;
            for artifact in artifacts {
                if artifact.label.len() > usize::from(u16::MAX) {
                    return Err(ExternalImporterError::TooLarge {
                        what: "artifact label",
                        length: artifact.label.len() as u64,
                        limit: usize::from(u16::MAX),
                    });
                }
                total = total
                    .checked_add(2 + artifact.label.len() + 8 + artifact.bytes.len())
                    .ok_or(ExternalImporterError::TooLarge {
                        what: "response",
                        length: u64::MAX,
                        limit: MAX_EXTERNAL_RESPONSE_BYTES,
                    })?;
            }
            if total > MAX_EXTERNAL_RESPONSE_BYTES {
                return Err(ExternalImporterError::TooLarge {
                    what: "response",
                    length: total as u64,
                    limit: MAX_EXTERNAL_RESPONSE_BYTES,
                });
            }
            let mut out = Vec::with_capacity(total);
            out.extend_from_slice(EXTERNAL_IMPORTER_MAGIC);
            out.extend_from_slice(&EXTERNAL_IMPORTER_VERSION.to_le_bytes());
            out.push(0);
            push_u32(&mut out, count);
            for artifact in artifacts {
                push_u16(&mut out, artifact.label.len() as u16);
                out.extend_from_slice(artifact.label.as_bytes());
                push_u64(&mut out, artifact.bytes.len() as u64);
                out.extend_from_slice(&artifact.bytes);
            }
            Ok(out)
        }
        ExternalImportResponse::Error { message } => {
            if message.len() > MAX_EXTERNAL_ERROR_MESSAGE_BYTES {
                return Err(ExternalImporterError::TooLarge {
                    what: "error message",
                    length: message.len() as u64,
                    limit: MAX_EXTERNAL_ERROR_MESSAGE_BYTES,
                });
            }
            let total = RESPONSE_FIXED_BYTES + 4 + message.len();
            if total > MAX_EXTERNAL_RESPONSE_BYTES {
                return Err(ExternalImporterError::TooLarge {
                    what: "response",
                    length: total as u64,
                    limit: MAX_EXTERNAL_RESPONSE_BYTES,
                });
            }
            let mut out = Vec::with_capacity(total);
            out.extend_from_slice(EXTERNAL_IMPORTER_MAGIC);
            out.extend_from_slice(&EXTERNAL_IMPORTER_VERSION.to_le_bytes());
            out.push(1);
            push_u32(&mut out, message.len() as u32);
            out.extend_from_slice(message.as_bytes());
            Ok(out)
        }
    }
}

/// Decodes an external importer response produced by
/// [`encode_import_response`] or by any implementation of the `TRITIMP1`
/// protocol.
///
/// Decoding is strict and bounded by [`MAX_EXTERNAL_RESPONSE_BYTES`]: bad
/// magic, unsupported versions, unknown status bytes, truncated fields,
/// lengths larger than the remaining input, message or string fields that are
/// not valid UTF-8 and trailing bytes are rejected. Artifact contract rules
/// (labels, duplicates, count and size limits) are left to the cook pipeline.
pub fn decode_import_response(
    bytes: &[u8],
) -> Result<ExternalImportResponse, ExternalImporterError> {
    if bytes.len() > MAX_EXTERNAL_RESPONSE_BYTES {
        return Err(ExternalImporterError::TooLarge {
            what: "response",
            length: bytes.len() as u64,
            limit: MAX_EXTERNAL_RESPONSE_BYTES,
        });
    }
    let mut reader = Reader::new(bytes);
    reader.read_magic()?;
    let version = reader.read_u32("version")?;
    if version != EXTERNAL_IMPORTER_VERSION {
        return Err(ExternalImporterError::UnsupportedVersion(version));
    }
    let status = reader.read_u8("status")?;
    let response = match status {
        0 => {
            let count = reader.read_u32("artifact count")?;
            // Every artifact needs at least a 2-byte label length and an
            // 8-byte byte length, so this rejects absurd counts immediately.
            let minimum = u64::from(count).saturating_mul(10);
            if minimum > reader.remaining() as u64 {
                return Err(ExternalImporterError::Truncated { what: "artifact" });
            }
            let count = usize::try_from(count).map_err(|_| ExternalImporterError::TooLarge {
                what: "artifact count",
                length: u64::from(count),
                limit: MAX_ARTIFACTS_PER_ASSET,
            })?;
            let mut artifacts = Vec::new();
            for _ in 0..count {
                let label_len = usize::from(reader.read_u16("artifact label length")?);
                let label = reader.read_str(label_len, "artifact label")?;
                let bytes_len = reader.read_u64("artifact bytes length")?;
                let bytes_len =
                    usize::try_from(bytes_len).map_err(|_| ExternalImporterError::Truncated {
                        what: "artifact bytes",
                    })?;
                let artifact_bytes = reader.take(bytes_len, "artifact bytes")?.to_vec();
                artifacts.push(Artifact {
                    label: label.to_string(),
                    bytes: artifact_bytes,
                });
            }
            ExternalImportResponse::Ok { artifacts }
        }
        1 => {
            let message_len = reader.read_u32("error message length")?;
            if message_len > MAX_EXTERNAL_ERROR_MESSAGE_BYTES as u32 {
                return Err(ExternalImporterError::TooLarge {
                    what: "error message",
                    length: u64::from(message_len),
                    limit: MAX_EXTERNAL_ERROR_MESSAGE_BYTES,
                });
            }
            let message = reader.read_str(message_len as usize, "error message")?;
            ExternalImportResponse::Error {
                message: message.to_string(),
            }
        }
        other => return Err(ExternalImporterError::InvalidStatus(other)),
    };
    reader.finish()?;
    Ok(response)
}

/// An [`Importer`] that delegates conversion to an external helper program
/// over the `TRITIMP1` protocol.
///
/// Construction validates the importer name as an [`ImporterId`] and requires
/// a non-empty program path; the program is not checked for existence until
/// [`Importer::import`] runs. [`Importer::version`] is always
/// [`EXTERNAL_IMPORTER_VERSION`] (`1`), so bumping the helper's output
/// behavior requires bumping the protocol version or the importer name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalImporter {
    id: ImporterId,
    program: PathBuf,
}

impl ExternalImporter {
    /// Creates an external importer for `importer_name` backed by `program`.
    ///
    /// # Errors
    ///
    /// - [`CookError::InvalidImporterId`] when `importer_name` is not a valid
    ///   `ImporterId` (`[a-z0-9_.-]{1,64}`).
    /// - [`CookError::InvalidOption`] (`name: "program"`) when `program` is
    ///   empty.
    pub fn new(
        importer_name: impl Into<String>,
        program: impl Into<PathBuf>,
    ) -> Result<Self, CookError> {
        let importer_name = importer_name.into();
        let id = ImporterId::new(&importer_name)?;
        let program = program.into();
        if program.as_os_str().is_empty() {
            return Err(CookError::InvalidOption {
                name: "program",
                message: format!(
                    "external importer {importer_name:?} program path must not be empty"
                ),
            });
        }
        Ok(Self { id, program })
    }

    /// The importer name (also passed as the helper's single argument).
    pub fn importer_name(&self) -> &str {
        self.id.as_str()
    }

    /// The helper program path.
    pub fn program(&self) -> &Path {
        &self.program
    }
}

impl Importer for ExternalImporter {
    fn name(&self) -> &str {
        self.id.as_str()
    }

    fn version(&self) -> u32 {
        EXTERNAL_IMPORTER_VERSION
    }

    fn import(&self, input: &ImportInput<'_>) -> Result<ImportOutput, CookError> {
        let fail = |message: String| CookError::Importer {
            asset: input.guid,
            importer: self.id.clone(),
            message,
        };
        let request = ExternalImportRequest {
            guid: input.guid,
            importer: self.id.as_str().to_string(),
            path: input.path.to_string(),
            settings: input.settings.clone(),
            source: input.source.to_vec(),
        };
        let request_bytes = encode_import_request(&request)
            .map_err(|error| fail(format!("failed to encode request: {error}")))?;
        let mut child = Command::new(&self.program)
            .arg(self.id.as_str())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| {
                fail(format!(
                    "failed to spawn external importer program {}: {error}",
                    self.program.display()
                ))
            })?;
        let Some(mut stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(fail(
                "external importer stdin pipe was not available".to_string(),
            ));
        };
        let Some(mut stdout) = child.stdout.take() else {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            return Err(fail(
                "external importer stdout pipe was not available".to_string(),
            ));
        };
        let writer = thread::spawn(move || -> std::io::Result<()> {
            stdin.write_all(&request_bytes)?;
            stdin.flush()?;
            // Returning from the closure drops `stdin`, closing the pipe.
            Ok(())
        });
        let mut response_bytes: Vec<u8> = Vec::new();
        let read_result = stdout
            .by_ref()
            .take((MAX_EXTERNAL_RESPONSE_BYTES as u64) + 1)
            .read_to_end(&mut response_bytes);
        let read_error = match read_result {
            Ok(_) if response_bytes.len() > MAX_EXTERNAL_RESPONSE_BYTES => Some(format!(
                "external importer response exceeds {MAX_EXTERNAL_RESPONSE_BYTES} bytes"
            )),
            Ok(_) => None,
            Err(error) => Some(format!(
                "failed to read external importer response: {error}"
            )),
        };
        if read_error.is_some() {
            // Unblock a child that may still be writing to stdout.
            let _ = child.kill();
        }
        let write_result = writer.join();
        drop(stdout);
        let wait_result = child.wait();
        if let Some(message) = read_error {
            return Err(fail(message));
        }
        let status = match wait_result {
            Ok(status) => status,
            Err(error) => {
                return Err(fail(format!(
                    "failed to wait for external importer program: {error}"
                )))
            }
        };
        let write_error = match write_result {
            Ok(Ok(())) => None,
            Ok(Err(error)) if error.kind() == ErrorKind::BrokenPipe => None,
            Ok(Err(error)) => Some(format!(
                "failed to write request to external importer stdin: {error}"
            )),
            Err(_) => Some("external importer stdin writer thread panicked".to_string()),
        };
        if let Some(message) = write_error {
            return Err(fail(message));
        }
        if response_bytes.is_empty() {
            return Err(fail(format!(
                "external importer produced no response ({})",
                describe_exit(&status)
            )));
        }
        match decode_import_response(&response_bytes) {
            Ok(ExternalImportResponse::Ok { artifacts }) => {
                if !status.success() {
                    return Err(fail(format!(
                        "external importer exited with {} after reporting success",
                        describe_exit(&status)
                    )));
                }
                Ok(ImportOutput { artifacts })
            }
            Ok(ExternalImportResponse::Error { message }) => Err(fail(format!(
                "external importer reported an error: {message}"
            ))),
            Err(decode_error) => Err(fail(format!(
                "invalid external importer response ({}, {} bytes): {decode_error}",
                describe_exit(&status),
                response_bytes.len()
            ))),
        }
    }
}

/// Registers several external importers atomically.
///
/// `specs` is a list of `(importer_name, program)` pairs, typically collected
/// from CLI `--external-importer <name>=<program>` options. Every pair is
/// validated first:
///
/// - the name must be a valid [`ImporterId`] (otherwise
///   [`CookError::InvalidImporterId`]);
/// - the program path must not be empty (otherwise
///   [`CookError::InvalidOption`] with `name == "program"`);
/// - a name that already exists in `registry` or repeats earlier in `specs`
///   yields [`CookError::DuplicateImporter`].
///
/// Only when every pair passed validation are the importers registered, in
/// order; on any error the registry is left unchanged.
pub fn register_external_importers(
    registry: &mut ImporterRegistry,
    specs: &[(String, PathBuf)],
) -> Result<(), CookError> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut prepared: Vec<ExternalImporter> = Vec::with_capacity(specs.len());
    for (name, program) in specs {
        let importer = ExternalImporter::new(name.clone(), program.clone())?;
        let canonical = importer.importer_name().to_string();
        if registry.get(&canonical).is_some() || !seen.insert(canonical.clone()) {
            return Err(CookError::DuplicateImporter { name: canonical });
        }
        prepared.push(importer);
    }
    for importer in prepared {
        registry.register(Box::new(importer))?;
    }
    Ok(())
}

fn describe_exit(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "termination by signal".to_string(),
    }
}

fn validate_setting(key: &str, value: &str) -> Result<(), ExternalImporterError> {
    let valid_key = !key.is_empty()
        && key.len() <= MAX_SETTINGS_KEY_BYTES
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'));
    if !valid_key {
        return Err(ExternalImporterError::InvalidField {
            what: "settings key",
            message: format!(
                "{key:?} must be 1..={MAX_SETTINGS_KEY_BYTES} bytes of [A-Za-z0-9_.-]"
            ),
        });
    }
    if value.len() > MAX_SETTING_VALUE_BYTES || value.chars().any(char::is_control) {
        return Err(ExternalImporterError::InvalidField {
            what: "settings value",
            message: format!(
                "value for key {key:?} must be at most {MAX_SETTING_VALUE_BYTES} bytes without control characters"
            ),
        });
    }
    Ok(())
}

fn request_encoded_len(request: &ExternalImportRequest) -> Result<usize, ExternalImporterError> {
    let too_large =
        |what: &'static str, length: usize, limit: usize| ExternalImporterError::TooLarge {
            what,
            length: length as u64,
            limit,
        };
    if request.importer.len() > usize::from(u16::MAX) {
        return Err(too_large(
            "importer name",
            request.importer.len(),
            usize::from(u16::MAX),
        ));
    }
    if request.path.len() > u32::MAX as usize {
        return Err(too_large("path", request.path.len(), u32::MAX as usize));
    }
    let mut total = REQUEST_FIXED_BYTES;
    total =
        total
            .checked_add(2 + request.importer.len())
            .ok_or(ExternalImporterError::TooLarge {
                what: "request",
                length: u64::MAX,
                limit: MAX_EXTERNAL_REQUEST_BYTES,
            })?;
    total = total
        .checked_add(4 + request.path.len())
        .ok_or(ExternalImporterError::TooLarge {
            what: "request",
            length: u64::MAX,
            limit: MAX_EXTERNAL_REQUEST_BYTES,
        })?;
    total = total
        .checked_add(4)
        .ok_or(ExternalImporterError::TooLarge {
            what: "request",
            length: u64::MAX,
            limit: MAX_EXTERNAL_REQUEST_BYTES,
        })?;
    for (key, value) in &request.settings {
        if key.len() > usize::from(u16::MAX) {
            return Err(too_large("settings key", key.len(), usize::from(u16::MAX)));
        }
        if value.len() > u32::MAX as usize {
            return Err(too_large("settings value", value.len(), u32::MAX as usize));
        }
        total = total.checked_add(2 + key.len() + 4 + value.len()).ok_or(
            ExternalImporterError::TooLarge {
                what: "request",
                length: u64::MAX,
                limit: MAX_EXTERNAL_REQUEST_BYTES,
            },
        )?;
    }
    total = total
        .checked_add(8 + request.source.len())
        .ok_or(ExternalImporterError::TooLarge {
            what: "request",
            length: u64::MAX,
            limit: MAX_EXTERNAL_REQUEST_BYTES,
        })?;
    Ok(total)
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Bounds-checked little-endian reader over a byte slice.
struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    fn take(&mut self, len: usize, what: &'static str) -> Result<&'a [u8], ExternalImporterError> {
        let Some(end) = self.position.checked_add(len) else {
            return Err(ExternalImporterError::Truncated { what });
        };
        if end > self.bytes.len() {
            return Err(ExternalImporterError::Truncated { what });
        }
        let slice = self
            .bytes
            .get(self.position..end)
            .ok_or(ExternalImporterError::Truncated { what })?;
        self.position = end;
        Ok(slice)
    }

    fn read_magic(&mut self) -> Result<(), ExternalImporterError> {
        let magic = self.take(EXTERNAL_IMPORTER_MAGIC.len(), "magic")?;
        if magic != EXTERNAL_IMPORTER_MAGIC.as_slice() {
            return Err(ExternalImporterError::BadMagic);
        }
        Ok(())
    }

    fn read_u8(&mut self, what: &'static str) -> Result<u8, ExternalImporterError> {
        let slice = self.take(1, what)?;
        slice
            .first()
            .copied()
            .ok_or(ExternalImporterError::Truncated { what })
    }

    fn read_u16(&mut self, what: &'static str) -> Result<u16, ExternalImporterError> {
        let slice = self.take(2, what)?;
        let mut array = [0u8; 2];
        array.copy_from_slice(slice);
        Ok(u16::from_le_bytes(array))
    }

    fn read_u32(&mut self, what: &'static str) -> Result<u32, ExternalImporterError> {
        let slice = self.take(4, what)?;
        let mut array = [0u8; 4];
        array.copy_from_slice(slice);
        Ok(u32::from_le_bytes(array))
    }

    fn read_u64(&mut self, what: &'static str) -> Result<u64, ExternalImporterError> {
        let slice = self.take(8, what)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(slice);
        Ok(u64::from_le_bytes(array))
    }

    fn read_str(
        &mut self,
        len: usize,
        what: &'static str,
    ) -> Result<&'a str, ExternalImporterError> {
        let bytes = self.take(len, what)?;
        std::str::from_utf8(bytes).map_err(|_| ExternalImporterError::InvalidUtf8 { what })
    }

    fn finish(&self) -> Result<(), ExternalImporterError> {
        let remaining = self.remaining();
        if remaining != 0 {
            return Err(ExternalImporterError::TrailingBytes { remaining });
        }
        Ok(())
    }
}
