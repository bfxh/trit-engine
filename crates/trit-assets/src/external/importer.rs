//! `ExternalImporter`, its `Importer` impl, registration and validation helpers.
//!
//! Split out of `external.rs` in round 107; same code, own module.

use super::*;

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
    pub(super) id: ImporterId,
    pub(super) program: PathBuf,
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

pub(super) fn describe_exit(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "termination by signal".to_string(),
    }
}

pub(super) fn validate_setting(key: &str, value: &str) -> Result<(), ExternalImporterError> {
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
