//! Request / response encode and decode.
//!
//! Split out of `external.rs` in round 107; same code, own module.

use super::*;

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
