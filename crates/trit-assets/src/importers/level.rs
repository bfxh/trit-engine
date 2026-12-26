//! `level` v1: generic scene and world level text normalization.

use trit_cook::{CookError, ImportInput, ImportOutput, Importer, ImporterId};
use trit_scene::Scene;
use trit_world::World;

use super::{import_text, importer_error, single_artifact, LEVEL_IMPORTER};

/// Exact generic scene header recognized by `format = "auto"`.
const SCENE_HEADER: &str = trit_scene::SCENE_HEADER;
/// Prefix of a world level header recognized by `format = "auto"`; the number
/// after it is validated by the world library (versions 1 to 11 load).
const WORLD_HEADER_PREFIX: &str = "trit-world ";
/// Current world level header written by `World::to_scene_text`.
const WORLD_HEADER: &str = "trit-world 14";
/// Settings key selecting the level format.
pub(crate) const FORMAT_SETTING: &str = "format";

/// Normalizes level text through the scene or world codec.
///
/// The optional setting `format` accepts:
///
/// - `auto` (default, also used when the setting is absent): the first line
///   (ignoring a trailing CR) must be `trit-scene 1` (generic scene) or
///   `trit-world <n>` (world level, current is `trit-world 14`; older versions
///   1 to 10 are accepted); anything else is rejected.
/// - `scene`: parse with `trit_scene::Scene::from_text` and write with
///   `Scene::to_text`.
/// - `world`: parse with `trit_world::World::from_scene_text` (versions 1 to
///   11 are accepted by the world library) and write with
///   `World::to_scene_text` (always version 11).
///
/// Any other `format` value is rejected. The artifact is labelled `level`.
/// Unknown setting keys are ignored.
pub(crate) struct LevelImporter {
    id: ImporterId,
}

impl LevelImporter {
    pub(crate) fn new() -> Result<Self, CookError> {
        Ok(Self {
            id: ImporterId::new(LEVEL_IMPORTER)?,
        })
    }
}

enum LevelFormat {
    Scene,
    World,
}

impl Importer for LevelImporter {
    fn name(&self) -> &str {
        self.id.as_str()
    }

    fn version(&self) -> u32 {
        1
    }

    fn import(&self, input: &ImportInput<'_>) -> Result<ImportOutput, CookError> {
        let text = import_text(input, &self.id)?;
        let format = match input.settings.get(FORMAT_SETTING).map(String::as_str) {
            None | Some("auto") => {
                detect_format(text).map_err(|message| importer_error(input, &self.id, message))?
            }
            Some("scene") => LevelFormat::Scene,
            Some("world") => LevelFormat::World,
            Some(other) => {
                return Err(importer_error(
                    input,
                    &self.id,
                    format!(
                        "unknown level format {other:?}; expected \"auto\", \"scene\" or \"world\""
                    ),
                ))
            }
        };
        let canonical = match format {
            LevelFormat::Scene => {
                let scene = Scene::from_text(text).map_err(|error| {
                    importer_error(input, &self.id, format!("invalid scene level: {error}"))
                })?;
                scene.try_to_text().map_err(|error| {
                    importer_error(input, &self.id, format!("invalid scene level: {error}"))
                })?
            }
            LevelFormat::World => {
                let world = World::from_scene_text(text).map_err(|error| {
                    importer_error(input, &self.id, format!("invalid world level: {error}"))
                })?;
                world.to_scene_text()
            }
        };
        Ok(single_artifact("level", canonical.into_bytes()))
    }
}

fn detect_format(text: &str) -> Result<LevelFormat, String> {
    let first_line = text.split('\n').next().unwrap_or("");
    let first_line = first_line.strip_suffix('\r').unwrap_or(first_line);
    if first_line == SCENE_HEADER {
        Ok(LevelFormat::Scene)
    } else if first_line
        .strip_prefix(WORLD_HEADER_PREFIX)
        .is_some_and(|version| {
            !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        Ok(LevelFormat::World)
    } else {
        Err(format!(
            "unrecognized level header {first_line:?}; expected {SCENE_HEADER:?} or {WORLD_HEADER:?} (older trit-world versions are accepted too)"
        ))
    }
}
