//! `json` v1: strict JSON parsing and canonical encoding.

use trit_cook::{CookError, ImportInput, ImportOutput, Importer, ImporterId};

use super::{import_text, importer_error, single_artifact, JSON_IMPORTER};
use crate::json::{parse_json, to_canonical_text};

/// Parses strict JSON and emits canonical compact JSON.
///
/// The artifact is labelled `json`. Numbers keep their validated original
/// lexical token, object keys are sorted by UTF-8 byte order and strings use
/// deterministic escaping (see [`crate::json`]). Settings are ignored.
pub(crate) struct JsonImporter {
    id: ImporterId,
}

impl JsonImporter {
    pub(crate) fn new() -> Result<Self, CookError> {
        Ok(Self {
            id: ImporterId::new(JSON_IMPORTER)?,
        })
    }
}

impl Importer for JsonImporter {
    fn name(&self) -> &str {
        self.id.as_str()
    }

    fn version(&self) -> u32 {
        1
    }

    fn import(&self, input: &ImportInput<'_>) -> Result<ImportOutput, CookError> {
        let text = import_text(input, &self.id)?;
        let value =
            parse_json(text).map_err(|error| importer_error(input, &self.id, error.to_string()))?;
        let canonical = to_canonical_text(&value)
            .map_err(|error| importer_error(input, &self.id, error.to_string()))?;
        Ok(single_artifact("json", canonical.into_bytes()))
    }
}
