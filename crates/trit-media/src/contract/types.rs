//! Editor-state schema constants and doc records (brush, layer, group, editor state).
//!
//! Split out of `contract.rs` in round 107; same code, own module.

use super::*;

/// Schema identifier written into every state JSON document.
pub const EDITOR_STATE_SCHEMA: &str = "trit-media-editor 1";

/// Brush tool settings stored in the editor state (used for new strokes).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrushDoc {
    /// Brush radius as a fraction of the canvas' smaller side (`0.005..=0.5`).
    pub radius: f32,
    /// Edge softness (`0` hard, `1` fully feathered across the radius).
    pub softness: f32,
    /// When true new strokes erase existing brush coverage.
    pub eraser: bool,
}

impl Default for BrushDoc {
    fn default() -> Self {
        Self {
            radius: 0.08,
            softness: 0.35,
            eraser: false,
        }
    }
}

impl BrushDoc {
    /// Returns brush settings with finite bounded values.
    pub fn clamped(self) -> Self {
        let fallback = Self::default();
        Self {
            radius: if self.radius.is_finite() {
                self.radius.clamp(0.005, 0.5)
            } else {
                fallback.radius
            },
            softness: if self.softness.is_finite() {
                self.softness.clamp(0.0, 1.0)
            } else {
                fallback.softness
            },
            eraser: self.eraser,
        }
    }
}

/// One layer inside [`EditorStateDoc`]; `asset` references an
/// [`ImageLibrary`] entry id (for example `textures/floor.png`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LayerDoc {
    /// Library asset id of the layer source image.
    pub asset: String,
    /// Display name (defaults to the asset stem when empty).
    #[serde(default)]
    pub name: String,
    /// Per-layer crop and effect stack.
    #[serde(default)]
    pub edits: ImageDocument,
    /// Layer visibility.
    #[serde(default = "default_true")]
    pub visible: bool,
    /// Layer opacity (`0..=1`).
    #[serde(default = "default_one")]
    pub opacity: f32,
    /// Layer blend mode.
    #[serde(default)]
    pub blend: BlendMode,
    /// Layer placement inside the canvas.
    #[serde(default)]
    pub placement: LayerPlacement,
    /// Layer mask.
    #[serde(default)]
    pub mask: LayerMask,
    /// Optional isolated group index.
    #[serde(default)]
    pub group: Option<usize>,
}

impl LayerDoc {
    /// Creates a visible, opaque `Normal` layer referencing `asset`.
    pub fn new(asset: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            asset: asset.into(),
            name: name.into(),
            edits: ImageDocument::new(),
            visible: true,
            opacity: 1.0,
            blend: BlendMode::Normal,
            placement: LayerPlacement::default(),
            mask: LayerMask::none(),
            group: None,
        }
    }
}

/// Isolated layer group inside [`EditorStateDoc`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupDoc {
    /// Display name.
    pub name: String,
    /// Whether the whole group is rendered.
    pub visible: bool,
    /// Group opacity (`0..=1`).
    pub opacity: f32,
    /// Group blend mode against the backdrop.
    pub blend: BlendMode,
    /// Group mask in canvas space.
    pub mask: LayerMask,
}

impl Default for GroupDoc {
    fn default() -> Self {
        Self {
            name: "Group".to_owned(),
            visible: true,
            opacity: 1.0,
            blend: BlendMode::Normal,
            mask: LayerMask::none(),
        }
    }
}

impl GroupDoc {
    /// Creates a visible, opaque `Normal` group with no mask.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
}

/// Complete versioned editor state JSON contract shared by the editor window,
/// CLI and AI tools. Source pixels are never embedded: layers reference
/// library asset ids.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditorStateDoc {
    /// Must equal [`EDITOR_STATE_SCHEMA`].
    #[serde(default = "default_schema")]
    pub schema: String,
    /// Base library asset selected in the library panel.
    #[serde(default)]
    pub selected_image: Option<String>,
    /// Layers bottom-to-top (`layers[0]` defines the canvas size).
    #[serde(default)]
    pub layers: Vec<LayerDoc>,
    /// Isolated layer groups referenced by `LayerDoc::group`.
    #[serde(default)]
    pub groups: Vec<GroupDoc>,
    /// Brush tool settings.
    #[serde(default)]
    pub brush: BrushDoc,
}

pub(super) fn default_schema() -> String {
    EDITOR_STATE_SCHEMA.to_owned()
}

pub(super) fn default_true() -> bool {
    true
}

pub(super) fn default_one() -> f32 {
    1.0
}

impl Default for EditorStateDoc {
    fn default() -> Self {
        Self {
            schema: default_schema(),
            selected_image: None,
            layers: Vec::new(),
            groups: Vec::new(),
            brush: BrushDoc::default(),
        }
    }
}
