//! `anim-clip` v1: animation clip text normalization.

use trit_anim::AnimationClip;
use trit_cook::{CookError, ImportInput, ImportOutput, Importer, ImporterId};

use super::{import_text, importer_error, single_artifact, ANIM_CLIP_IMPORTER};

/// Parses `trit-anim-clip 1` text and emits canonical clip text.
///
/// The artifact is labelled `clip`. Empty, corrupt or non-canonical clip text
/// is rejected with an importer error carrying the library parse message.
/// Settings are ignored.
pub(crate) struct AnimClipImporter {
    id: ImporterId,
}

impl AnimClipImporter {
    pub(crate) fn new() -> Result<Self, CookError> {
        Ok(Self {
            id: ImporterId::new(ANIM_CLIP_IMPORTER)?,
        })
    }
}

impl Importer for AnimClipImporter {
    fn name(&self) -> &str {
        self.id.as_str()
    }

    fn version(&self) -> u32 {
        1
    }

    fn import(&self, input: &ImportInput<'_>) -> Result<ImportOutput, CookError> {
        let text = import_text(input, &self.id)?;
        let clip = AnimationClip::from_text(text).map_err(|error| {
            importer_error(input, &self.id, format!("invalid animation clip: {error}"))
        })?;
        let canonical = clip.try_to_text().map_err(|error| {
            importer_error(input, &self.id, format!("invalid animation clip: {error}"))
        })?;
        Ok(single_artifact("clip", canonical.into_bytes()))
    }
}
