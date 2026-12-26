//! Built-in asset importers and the registry that holds them.
//!
//! [`builtin_registry`] returns a fresh [`ImporterRegistry`] containing five
//! deterministic importers, all at version `1`:
//!
//! | Name | Settings | Artifact label | Behaviour |
//! | --- | --- | --- | --- |
//! | `text` | none | `text` | Validates UTF-8 and normalizes `CRLF` and lone `CR` line endings to `LF`. Empty text is allowed. |
//! | `json` | none | `json` | Parses strict JSON with [`crate::json::parse_json`] and emits canonical compact JSON with sorted keys and preserved number tokens. |
//! | `level` | optional `format`: `auto` (default), `scene`, `world` | `level` | Normalizes a generic scene (`trit-scene 1`) or world level (`trit-world 11`, older versions 1-10 accepted) through the respective library parser and writer. |
//! | `anim-clip` | none | `clip` | Parses `trit-anim-clip 1` text with `trit_anim::AnimationClip::from_text` and emits canonical clip text. |
//! | `material-manifest` | none | `manifest` | Validates a material manifest JSON document and emits its canonical JSON. |
//!
//! Unknown setting keys are ignored by every importer; `level` rejects any
//! `format` value other than the three listed above.
//!
//! Every importer is a pure function of its [`ImportInput`], never panics and
//! reports failures as `CookError::Importer { asset, importer, message }`
//! naming the asset and importer. Successful output is always one artifact
//! whose label is a valid token.

mod anim_clip;
mod json_asset;
mod level;
mod material_manifest;
mod text;

use trit_cook::{
    Artifact, CookError, ImportInput, ImportOutput, Importer, ImporterId, ImporterRegistry,
};

use self::anim_clip::AnimClipImporter;
use self::json_asset::JsonImporter;
use self::level::LevelImporter;
use self::material_manifest::MaterialManifestImporter;
use self::text::TextImporter;

pub use self::material_manifest::{
    MAX_EMISSIVE_STRENGTH, MAX_IBL_SCALE, MAX_NORMAL_STRENGTH, MAX_UV_SCALE,
};

/// Registered name of the plain-text normalizing importer.
pub const TEXT_IMPORTER: &str = "text";
/// Registered name of the strict JSON canonicalizing importer.
pub const JSON_IMPORTER: &str = "json";
/// Registered name of the level-text normalizing importer.
pub const LEVEL_IMPORTER: &str = "level";
/// Registered name of the animation clip canonicalizing importer.
pub const ANIM_CLIP_IMPORTER: &str = "anim-clip";
/// Registered name of the material manifest validating importer.
pub const MATERIAL_MANIFEST_IMPORTER: &str = "material-manifest";

/// Creates an independent [`ImporterRegistry`] holding all five built-in
/// importers.
///
/// Each call builds new importer instances, so mutating one registry (for
/// example with [`ImporterRegistry::remove`]) never affects another. The
/// built-in names and versions are compile-time constants, so registration
/// always succeeds.
pub fn builtin_registry() -> ImporterRegistry {
    let mut registry = ImporterRegistry::new();
    register_builtin(&mut registry, TextImporter::new());
    register_builtin(&mut registry, JsonImporter::new());
    register_builtin(&mut registry, LevelImporter::new());
    register_builtin(&mut registry, AnimClipImporter::new());
    register_builtin(&mut registry, MaterialManifestImporter::new());
    registry
}

fn register_builtin<I: Importer + 'static>(
    registry: &mut ImporterRegistry,
    importer: Result<I, CookError>,
) {
    if let Ok(importer) = importer {
        let _ = registry.register(Box::new(importer));
    }
}

/// Builds the `CookError::Importer` error for one failed import.
pub(crate) fn importer_error(
    input: &ImportInput<'_>,
    importer: &ImporterId,
    message: impl Into<String>,
) -> CookError {
    CookError::Importer {
        asset: input.guid,
        importer: importer.clone(),
        message: message.into(),
    }
}

/// Decodes `input.source` as UTF-8 or builds a clear importer error.
pub(crate) fn import_text<'a>(
    input: &ImportInput<'a>,
    importer: &ImporterId,
) -> Result<&'a str, CookError> {
    std::str::from_utf8(input.source).map_err(|error| {
        importer_error(
            input,
            importer,
            format!(
                "source is not valid UTF-8 (invalid byte sequence at offset {})",
                error.valid_up_to()
            ),
        )
    })
}

/// Wraps one artifact in an [`ImportOutput`].
pub(crate) fn single_artifact(label: &str, bytes: Vec<u8>) -> ImportOutput {
    ImportOutput {
        artifacts: vec![Artifact {
            label: label.to_string(),
            bytes,
        }],
    }
}
