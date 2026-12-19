//! Image asset library and non-destructive image/effect clip editing for
//! TRIT editor tools.
//!
//! This crate is UI- and GPU-free so the same model can drive the standalone
//! editor (`trit-studio`), command-line export, tests or future AI tools:
//!
//! - [`RgbaImage`] (`image` module): strict PNG decode/encode with dimension
//!   and byte limits, RGBA8 pixel access, bilinear resize and thumbnails.
//! - [`ImageDocument`] (`effects` module): non-destructive crop plus an
//!   ordered, toggleable stack of deterministic image effects (brightness,
//!   contrast, saturation, hue shift, separable box-approximated Gaussian blur,
//!   tint, vignette and grain). [`ImageDocument::bake`] renders the edited
//!   result without touching the source pixels. Built-in effect presets are
//!   available through [`effect_presets`].
//! - [`CompositeDocument`] (`layers` module): multi-layer compositing with
//!   per-layer crop/effects, placement (contain/stretch, scale, offset),
//!   opacity, blend modes, linear/radial masks with inversion, and a
//!   deterministic composite bake. [`UndoStack`] (`history` module) provides
//!   bounded snapshot undo/redo for editor documents.
//! - [`ImageLibrary`] (`library` module): scans PNG assets under an asset root
//!   (`textures/`, `icons/`, `images/`, `generated/`), loads them on demand,
//!   and exports baked images into `generated/` for reuse anywhere the engine
//!   asset pipeline reads PNGs.
//!
//! Video is intentionally out of scope for this crate.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod contract;
mod effects;
mod history;
mod image;
mod layers;
mod library;

pub use contract::{
    apply_op, apply_ops_with_history, parse_ops_json, BrushDoc, EditorOp, EditorStateDoc, GroupDoc,
    LayerDoc, EDITOR_STATE_SCHEMA,
};
pub use effects::{
    effect_presets, CropRect, EffectClip, EffectKind, EffectParamSpec, EffectPreset, ImageDocument,
    ParamUnit, MAX_EFFECTS,
};
pub use history::UndoStack;
pub use image::{MediaError, RgbaImage, MAX_IMAGE_BYTES, MAX_IMAGE_DIMENSION};
pub use layers::{
    BlendMode, CacheStats, CompositeCache, CompositeDocument, CompositeLayer, LayerFit, LayerGroup,
    LayerMask, LayerPlacement, MaskKind, MaskStroke, MAX_BRUSH_STROKES, MAX_GROUPS, MAX_LAYERS,
    MAX_MASK_POINTS,
};
pub use library::{
    sanitize_stem, ImageLibrary, LibraryEntry, GENERATED_DIR, LIBRARY_DIRS, MAX_LIBRARY_ENTRIES,
};

/// FNV-1a 64-bit hash helper shared by image and library digests.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut state: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        state ^= u64::from(*byte);
        state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
    state
}
