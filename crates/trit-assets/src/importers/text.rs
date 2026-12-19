//! `text` v1: UTF-8 validation and line-ending normalization.

use trit_cook::{CookError, ImportInput, ImportOutput, Importer, ImporterId};

use super::{import_text, importer_error, single_artifact, TEXT_IMPORTER};

/// Normalizes text sources: validates UTF-8, converts CRLF and lone CR to LF.
///
/// The artifact is labelled `text` and contains the normalized UTF-8 bytes.
/// Empty input is valid and produces an empty artifact. Settings are ignored.
pub(crate) struct TextImporter {
    id: ImporterId,
}

impl TextImporter {
    pub(crate) fn new() -> Result<Self, CookError> {
        Ok(Self {
            id: ImporterId::new(TEXT_IMPORTER)?,
        })
    }
}

impl Importer for TextImporter {
    fn name(&self) -> &str {
        self.id.as_str()
    }

    fn version(&self) -> u32 {
        1
    }

    fn import(&self, input: &ImportInput<'_>) -> Result<ImportOutput, CookError> {
        // Validate UTF-8 first; the byte-level normalization below preserves it.
        let _ = import_text(input, &self.id)?;
        let bytes = normalize_newlines(input.source);
        if bytes.len() > trit_cook::MAX_ARTIFACT_BYTES {
            return Err(importer_error(
                input,
                &self.id,
                format!(
                    "normalized text is {} bytes (limit {} bytes)",
                    bytes.len(),
                    trit_cook::MAX_ARTIFACT_BYTES
                ),
            ));
        }
        Ok(single_artifact("text", bytes))
    }
}

/// Replaces `CRLF` and lone `CR` with `LF`; every other byte is copied.
fn normalize_newlines(source: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(source.len());
    let mut index = 0usize;
    while let Some(&byte) = source.get(index) {
        if byte == b'\r' {
            out.push(b'\n');
            if source.get(index + 1) == Some(&b'\n') {
                index += 2;
            } else {
                index += 1;
            }
        } else {
            out.push(byte);
            index += 1;
        }
    }
    out
}
