//! Non-destructive image crop and effect clip stack.

use serde::{Deserialize, Serialize};

use crate::image::{MediaError, RgbaImage};

mod doc;
mod kinds;
mod pixel;

pub use self::doc::{effect_presets, CropRect, EffectClip, EffectPreset, ImageDocument};
pub use self::kinds::{EffectKind, EffectParamSpec, ParamUnit, MAX_EFFECTS};
use self::pixel::*;

#[cfg(test)]
mod tests;
