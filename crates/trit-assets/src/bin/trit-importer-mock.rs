//! Test and example helper implementing the `TRITIMP1` external importer
//! protocol (`trit_assets::external`).
//!
//! It is built with the `trit-assets` package so integration tests and CLI
//! tests can exercise [`trit_assets::external::ExternalImporter`] and
//! `trit-cook --external-importer` end to end without shipping a real asset
//! decoder. Other crates (for example the LSSMJ asset adapter) implement the
//! same wire protocol for production importers.
//!
//! # Usage
//!
//! `trit-importer-mock <importer-name>`
//!
//! One request is read from standard input; one response is written to
//! standard output; the process exits with code `0`. A missing or extra
//! argument, an unreadable stdin or an unencodable response exits with code
//! `2` and prints a diagnostic to standard error.
//!
//! # Supported importer
//!
//! `mock.echo` (the invoked name must match the request's importer name):
//!
//! | Setting | Effect |
//! | --- | --- |
//! | `crash=1` | Writes invalid bytes to stdout and exits with code `7` (tests non-zero exits / malformed responses). |
//! | `error=1` | Returns an error response with message `mock.echo: requested failure for <path>`. |
//! | `empty=1` | Returns an ok response with zero artifacts. |
//! | `asset_id=<value>` | Additionally emits an `asset_id` artifact containing `<value>` (useful for numeric id mapping tests). |
//!
//! Otherwise the ok response contains:
//!
//! - `data`: the request source bytes unchanged;
//! - `meta`: UTF-8 text
//!   `guid=<32 hex> path=<path> bytes=<source len> settings=<count>;` followed
//!   by `key=value;` for each setting in ascending key order.
//!
//! Unknown importer names, importer-name mismatches and malformed requests
//! are answered with a protocol error response (exit code `0`).

use std::io::{Read, Write};
use std::process::ExitCode;

use trit_assets::external::{
    decode_import_request, encode_import_response, ExternalImportRequest, ExternalImportResponse,
};
use trit_cook::Artifact;

enum MockAction {
    Respond(ExternalImportResponse),
    InvalidResponse { bytes: Vec<u8>, code: u8 },
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 1 {
        eprintln!("usage: trit-importer-mock <importer-name>");
        return ExitCode::from(2);
    }
    let invoked_name = &args[0];
    let mut input = Vec::new();
    if let Err(error) = std::io::stdin().lock().read_to_end(&mut input) {
        eprintln!("trit-importer-mock: failed to read stdin: {error}");
        return ExitCode::from(2);
    }
    let action = match decode_import_request(&input) {
        Ok(request) => handle(invoked_name, &request),
        Err(error) => MockAction::Respond(ExternalImportResponse::Error {
            message: format!("invalid request: {error}"),
        }),
    };
    match action {
        MockAction::Respond(response) => {
            let bytes = match encode_import_response(&response) {
                Ok(bytes) => bytes,
                Err(error) => {
                    eprintln!("trit-importer-mock: failed to encode response: {error}");
                    return ExitCode::from(2);
                }
            };
            write_stdout(&bytes)
        }
        MockAction::InvalidResponse { bytes, code } => {
            let _ = write_stdout(&bytes);
            ExitCode::from(code)
        }
    }
}

fn write_stdout(bytes: &[u8]) -> ExitCode {
    let mut stdout = std::io::stdout().lock();
    match stdout.write_all(bytes).and_then(|()| stdout.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(2),
    }
}

fn handle(invoked_name: &str, request: &ExternalImportRequest) -> MockAction {
    if request.importer != invoked_name {
        return MockAction::Respond(ExternalImportResponse::Error {
            message: format!(
                "mock importer name mismatch: invoked as {invoked_name:?} but request names {:?}",
                request.importer
            ),
        });
    }
    if invoked_name != "mock.echo" {
        return MockAction::Respond(ExternalImportResponse::Error {
            message: format!("unknown mock importer {invoked_name:?} (supported: \"mock.echo\")"),
        });
    }
    let setting = |key: &str| request.settings.get(key).map(String::as_str);
    if setting("crash") == Some("1") {
        return MockAction::InvalidResponse {
            bytes: b"trit-importer-mock: crash requested (this is not a TRITIMP1 response)"
                .to_vec(),
            code: 7,
        };
    }
    if setting("error") == Some("1") {
        return MockAction::Respond(ExternalImportResponse::Error {
            message: format!("mock.echo: requested failure for {}", request.path),
        });
    }
    if setting("empty") == Some("1") {
        return MockAction::Respond(ExternalImportResponse::Ok {
            artifacts: Vec::new(),
        });
    }
    let mut meta = format!(
        "guid={} path={} bytes={} settings={};",
        request.guid.to_hex(),
        request.path,
        request.source.len(),
        request.settings.len()
    );
    for (key, value) in &request.settings {
        meta.push_str(key);
        meta.push('=');
        meta.push_str(value);
        meta.push(';');
    }
    let mut artifacts = vec![
        Artifact {
            label: "data".to_string(),
            bytes: request.source.clone(),
        },
        Artifact {
            label: "meta".to_string(),
            bytes: meta.into_bytes(),
        },
    ];
    if let Some(asset_id) = setting("asset_id") {
        artifacts.push(Artifact {
            label: "asset_id".to_string(),
            bytes: asset_id.as_bytes().to_vec(),
        });
    }
    MockAction::Respond(ExternalImportResponse::Ok { artifacts })
}
