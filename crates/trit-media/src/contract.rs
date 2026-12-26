//! Versioned AI JSON contract for the multi-layer media editor: serializable
//! state document, typed operations, validation and deterministic execution
//! against an [`ImageLibrary`] (asset references by library id).

use serde::{Deserialize, Serialize};

use crate::effects::{effect_presets, CropRect, EffectKind, ImageDocument};
use crate::history::UndoStack;
use crate::image::MediaError;
use crate::layers::{
    BlendMode, CompositeDocument, CompositeLayer, LayerGroup, LayerMask, LayerPlacement,
    MAX_GROUPS, MAX_LAYERS,
};
use crate::library::ImageLibrary;

mod ops;
mod state_impl;
mod types;

use self::ops::*;
pub use self::ops::{apply_op, apply_ops_with_history, parse_ops_json, EditorOp};
use self::types::*;
pub use self::types::{BrushDoc, EditorStateDoc, GroupDoc, LayerDoc, EDITOR_STATE_SCHEMA};

#[cfg(test)]
mod tests;
