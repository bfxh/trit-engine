//! Layer limits, blend modes, fit modes and placement.
//!
//! Split out of `layers.rs` in round 107; same code, own module.

use super::*;

/// Maximum number of layers in one composite document.
pub const MAX_LAYERS: usize = 8;

/// Maximum number of layer groups in one composite document.
pub const MAX_GROUPS: usize = 4;

/// Maximum number of brush strokes stored in one brush mask.
pub const MAX_BRUSH_STROKES: usize = 64;

/// Maximum number of points stored in one brush stroke or lasso polygon.
pub const MAX_MASK_POINTS: usize = 256;

pub(super) const MAX_EDITED_CACHE: usize = 16;

pub(super) const MAX_MASK_CACHE: usize = 16;

pub(super) const MAX_GROUP_CACHE: usize = 8;

/// Layer blend mode applied when compositing onto the layers below.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    /// Standard source-over blending.
    #[default]
    Normal,
    /// Multiply backdrop and source (`Cb * Cs`).
    Multiply,
    /// Screen blend (`Cb + Cs - Cb * Cs`).
    Screen,
    /// Overlay blend (contrast-preserving; backdrop decides).
    Overlay,
    /// Per-channel minimum (darken).
    Darken,
    /// Per-channel maximum (lighten).
    Lighten,
    /// Additive blend clamped to 1 (linear dodge).
    Add,
}

impl BlendMode {
    /// All blend modes in UI display order.
    pub const ALL: [BlendMode; 7] = [
        Self::Normal,
        Self::Multiply,
        Self::Screen,
        Self::Overlay,
        Self::Darken,
        Self::Lighten,
        Self::Add,
    ];

    /// Stable English label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Multiply => "Multiply",
            Self::Screen => "Screen",
            Self::Overlay => "Overlay",
            Self::Darken => "Darken",
            Self::Lighten => "Lighten",
            Self::Add => "Add",
        }
    }

    /// Blends one straight-RGB colour `source` over `backdrop` (both `0..=1`).
    pub fn blend(self, backdrop: [f32; 3], source: [f32; 3]) -> [f32; 3] {
        let mut out = [0.0f32; 3];
        for channel in 0..3 {
            let cb = backdrop[channel].clamp(0.0, 1.0);
            let cs = source[channel].clamp(0.0, 1.0);
            out[channel] = match self {
                Self::Normal => cs,
                Self::Multiply => cb * cs,
                Self::Screen => cb + cs - cb * cs,
                Self::Overlay => {
                    if cb < 0.5 {
                        2.0 * cb * cs
                    } else {
                        1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
                    }
                }
                Self::Darken => cb.min(cs),
                Self::Lighten => cb.max(cs),
                Self::Add => (cb + cs).min(1.0),
            }
            .clamp(0.0, 1.0);
        }
        out
    }
}

/// How a layer's edited image is fitted into the composite canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerFit {
    /// Preserve aspect ratio and fit inside the canvas (letterboxed).
    Contain,
    /// Stretch to the canvas aspect ratio.
    Stretch,
}

impl LayerFit {
    /// All fit modes in UI order.
    pub const ALL: [LayerFit; 2] = [Self::Contain, Self::Stretch];

    /// Stable English label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Contain => "Contain",
            Self::Stretch => "Stretch",
        }
    }
}

/// Layer placement inside the composite canvas.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayerPlacement {
    /// Additional scale multiplier applied after fitting (`0.1..=4.0`).
    pub scale: f32,
    /// Horizontal offset in canvas-width fractions (`-1..=1`).
    pub offset_x: f32,
    /// Vertical offset in canvas-height fractions (`-1..=1`).
    pub offset_y: f32,
    /// Fit mode before `scale`.
    pub fit: LayerFit,
}

impl Default for LayerPlacement {
    fn default() -> Self {
        Self {
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 0.0,
            fit: LayerFit::Contain,
        }
    }
}

impl LayerPlacement {
    /// Returns placement with finite, bounded values.
    pub fn clamped(self) -> Self {
        Self {
            scale: clamp_or(self.scale, 0.1, 4.0, 1.0),
            offset_x: clamp_or(self.offset_x, -1.0, 1.0, 0.0),
            offset_y: clamp_or(self.offset_y, -1.0, 1.0, 0.0),
            fit: self.fit,
        }
    }
}
