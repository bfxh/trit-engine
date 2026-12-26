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

mod codec;
mod importer;
mod types;
mod wire;

pub use self::codec::{
    decode_import_request, decode_import_response, encode_import_request, encode_import_response,
};
use self::importer::*;
pub use self::importer::{register_external_importers, ExternalImporter};
use self::types::*;
pub use self::types::{
    ExternalImportRequest, ExternalImportResponse, ExternalImporterError, EXTERNAL_IMPORTER_MAGIC,
    EXTERNAL_IMPORTER_VERSION, MAX_EXTERNAL_ERROR_MESSAGE_BYTES, MAX_EXTERNAL_REQUEST_BYTES,
    MAX_EXTERNAL_RESPONSE_BYTES,
};
use self::wire::*;
