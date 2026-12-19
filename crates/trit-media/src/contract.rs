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

fn default_schema() -> String {
    EDITOR_STATE_SCHEMA.to_owned()
}
fn default_true() -> bool {
    true
}
fn default_one() -> f32 {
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

impl EditorStateDoc {
    /// Builds the initial state for a library: a single base layer from
    /// `selected_asset` or the first library entry.
    pub fn initial(
        library: &ImageLibrary,
        selected_asset: Option<&str>,
    ) -> Result<Self, MediaError> {
        let entry = match selected_asset {
            Some(id) => library
                .entry(id)
                .cloned()
                .ok_or_else(|| MediaError::AssetNotFound(id.to_owned()))?,
            None => library
                .entries()
                .first()
                .cloned()
                .ok_or_else(|| MediaError::InvalidEdit("asset library is empty".to_owned()))?,
        };
        Ok(Self {
            schema: default_schema(),
            selected_image: Some(entry.id.clone()),
            layers: vec![LayerDoc::new(entry.id, entry.name)],
            groups: Vec::new(),
            brush: BrushDoc::default(),
        })
    }

    /// Captures a runtime composite document into the JSON contract (requires
    /// each layer to carry an [`CompositeLayer::asset`] id; falls back to the
    /// layer name).
    pub fn from_workspace(
        selected_image: Option<&str>,
        composite: &CompositeDocument,
        brush: BrushDoc,
    ) -> Self {
        let layers = composite
            .layers
            .iter()
            .map(|layer| LayerDoc {
                asset: layer.asset.clone().unwrap_or_else(|| layer.name.clone()),
                name: layer.name.clone(),
                edits: layer.edits.clone(),
                visible: layer.visible,
                opacity: layer.opacity,
                blend: layer.blend,
                placement: layer.placement,
                mask: layer.mask.clone(),
                group: layer.group,
            })
            .collect();
        let groups = composite
            .groups
            .iter()
            .map(|group| GroupDoc {
                name: group.name.clone(),
                visible: group.visible,
                opacity: group.opacity,
                blend: group.blend,
                mask: group.mask.clone(),
            })
            .collect();
        Self {
            schema: default_schema(),
            selected_image: selected_image.map(str::to_owned),
            layers,
            groups,
            brush: brush.clamped(),
        }
    }

    /// Validates the contract and clamps every value into its documented
    /// range (helper for `to_composite`).
    pub fn clamped(&self) -> Self {
        Self {
            schema: self.schema.clone(),
            selected_image: self.selected_image.clone(),
            layers: self
                .layers
                .iter()
                .map(|layer| LayerDoc {
                    asset: layer.asset.clone(),
                    name: layer.name.clone(),
                    edits: layer.edits.clamped(),
                    visible: layer.visible,
                    opacity: clamp_or(layer.opacity, 0.0, 1.0, 1.0),
                    blend: layer.blend,
                    placement: layer.placement.clamped(),
                    mask: layer.mask.clamped(),
                    group: layer.group,
                })
                .collect(),
            groups: self
                .groups
                .iter()
                .map(|group| GroupDoc {
                    name: group.name.clone(),
                    visible: group.visible,
                    opacity: clamp_or(group.opacity, 0.0, 1.0, 1.0),
                    blend: group.blend,
                    mask: group.mask.clamped(),
                })
                .collect(),
            brush: self.brush.clamped(),
        }
    }

    /// Strict validation: schema, layer/group limits, group references,
    /// library asset existence (when `library` is provided) and all parameter
    /// ranges (no silent clamping here; use [`EditorStateDoc::clamped`] for
    /// lenient input).
    pub fn validate(&self, library: Option<&ImageLibrary>) -> Result<(), MediaError> {
        if self.schema != EDITOR_STATE_SCHEMA {
            return Err(edit_error(format!(
                "unsupported schema '{}', expected '{EDITOR_STATE_SCHEMA}'",
                self.schema
            )));
        }
        if self.layers.len() > MAX_LAYERS {
            return Err(edit_error(format!(
                "layer count {} exceeds limit {MAX_LAYERS}",
                self.layers.len()
            )));
        }
        if self.groups.len() > MAX_GROUPS {
            return Err(edit_error(format!(
                "group count {} exceeds limit {MAX_GROUPS}",
                self.groups.len()
            )));
        }
        if let Some(selected) = self.selected_image.as_deref() {
            if selected.trim().is_empty() {
                return Err(edit_error("selected_image must not be empty".to_owned()));
            }
            if let Some(library) = library {
                if library.entry(selected).is_none() {
                    return Err(MediaError::AssetNotFound(selected.to_owned()));
                }
            }
        }
        if self.brush != self.brush.clamped() {
            return Err(edit_error("brush parameters out of range".to_owned()));
        }
        for (index, layer) in self.layers.iter().enumerate() {
            if layer.asset.trim().is_empty() {
                return Err(edit_error(format!("layer {index} has an empty asset id")));
            }
            if let Some(library) = library {
                if library.entry(&layer.asset).is_none() {
                    return Err(MediaError::AssetNotFound(layer.asset.clone()));
                }
            }
            if let Some(group) = layer.group {
                if group >= self.groups.len() {
                    return Err(edit_error(format!(
                        "layer {index} references missing group {group}"
                    )));
                }
            }
            if !layer.opacity.is_finite() || !(0.0..=1.0).contains(&layer.opacity) {
                return Err(edit_error(format!(
                    "layer {index} opacity {} out of range 0..=1",
                    layer.opacity
                )));
            }
            if layer.placement != layer.placement.clamped() {
                return Err(edit_error(format!(
                    "layer {index} placement parameters out of range"
                )));
            }
            if layer.mask != layer.mask.clamped() {
                return Err(edit_error(format!(
                    "layer {index} mask parameters out of range"
                )));
            }
            if layer.edits != layer.edits.clamped() {
                return Err(edit_error(format!(
                    "layer {index} crop/effect parameters out of range"
                )));
            }
        }
        for (index, group) in self.groups.iter().enumerate() {
            if !group.opacity.is_finite() || !(0.0..=1.0).contains(&group.opacity) {
                return Err(edit_error(format!(
                    "group {index} opacity {} out of range 0..=1",
                    group.opacity
                )));
            }
            if group.mask != group.mask.clamped() {
                return Err(edit_error(format!(
                    "group {index} mask parameters out of range"
                )));
            }
        }
        Ok(())
    }

    /// Resolves library assets and builds a runtime composite document plus
    /// brush settings. Validates the contract first.
    pub fn to_composite(
        &self,
        library: &ImageLibrary,
    ) -> Result<(Option<String>, CompositeDocument, BrushDoc), MediaError> {
        self.validate(Some(library))?;
        let mut layers = Vec::with_capacity(self.layers.len());
        for layer_doc in &self.layers {
            let source = library.load_image(&layer_doc.asset)?;
            let name = if layer_doc.name.trim().is_empty() {
                library
                    .entry(&layer_doc.asset)
                    .map(|entry| entry.name.clone())
                    .unwrap_or_else(|| layer_doc.asset.clone())
            } else {
                layer_doc.name.clone()
            };
            let mut layer = CompositeLayer::new(name, source);
            layer.asset = Some(layer_doc.asset.clone());
            layer.edits = layer_doc.edits.clamped();
            layer.visible = layer_doc.visible;
            layer.opacity = layer_doc.opacity.clamp(0.0, 1.0);
            layer.blend = layer_doc.blend;
            layer.placement = layer_doc.placement.clamped();
            layer.mask = layer_doc.mask.clamped();
            layer.group = layer_doc.group;
            layers.push(layer);
        }
        let groups = self
            .groups
            .iter()
            .map(|group| LayerGroup {
                name: group.name.clone(),
                visible: group.visible,
                opacity: group.opacity.clamp(0.0, 1.0),
                blend: group.blend,
                mask: group.mask.clamped(),
            })
            .collect();
        Ok((
            self.selected_image.clone(),
            CompositeDocument { layers, groups },
            self.brush.clamped(),
        ))
    }

    /// Serializes the state as pretty JSON.
    pub fn to_json(&self) -> Result<String, MediaError> {
        serde_json::to_string_pretty(self).map_err(|error| MediaError::Json(error.to_string()))
    }

    /// Parses a state JSON document (does not validate; call
    /// [`EditorStateDoc::validate`] or use with library).
    pub fn from_json(input: &str) -> Result<Self, MediaError> {
        serde_json::from_str(input).map_err(|error| MediaError::Json(error.to_string()))
    }
}

/// Typed operation for the AI JSON contract. Serialized as a JSON object with
/// a `"op"` tag, for example `{"op":"set_layer_opacity","index":1,"opacity":0.5}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EditorOp {
    /// Loads `asset` as a new single-layer document (resets groups).
    SelectImage {
        /// Library asset id.
        asset: String,
    },
    /// Adds a top layer from `asset`.
    AddLayer {
        /// Library asset id.
        asset: String,
        /// Optional display name (defaults to asset stem).
        #[serde(default)]
        name: Option<String>,
    },
    /// Removes layer `index` (the last layer cannot be removed).
    RemoveLayer {
        /// Layer index (bottom = 0).
        index: usize,
    },
    /// Moves layer `from` to `to` (bottom-to-top indices).
    MoveLayer {
        /// Source index.
        from: usize,
        /// Destination index.
        to: usize,
    },
    /// Sets a layer's visibility.
    SetLayerVisible {
        /// Layer index.
        index: usize,
        /// New visibility.
        visible: bool,
    },
    /// Sets a layer's opacity (`0..=1`).
    SetLayerOpacity {
        /// Layer index.
        index: usize,
        /// New opacity.
        opacity: f32,
    },
    /// Sets a layer's blend mode.
    SetLayerBlend {
        /// Layer index.
        index: usize,
        /// New blend mode.
        blend: BlendMode,
    },
    /// Sets a layer's placement.
    SetLayerPlacement {
        /// Layer index.
        index: usize,
        /// New placement.
        placement: LayerPlacement,
    },
    /// Replaces a layer's mask.
    SetLayerMask {
        /// Layer index.
        index: usize,
        /// New mask.
        mask: LayerMask,
    },
    /// Adds an empty isolated group.
    AddGroup {
        /// Optional group name.
        #[serde(default)]
        name: Option<String>,
    },
    /// Removes group `index` (member layers become ungrouped).
    RemoveGroup {
        /// Group index.
        index: usize,
    },
    /// Sets a group's visibility.
    SetGroupVisible {
        /// Group index.
        index: usize,
        /// New visibility.
        visible: bool,
    },
    /// Sets a group's opacity (`0..=1`).
    SetGroupOpacity {
        /// Group index.
        index: usize,
        /// New opacity.
        opacity: f32,
    },
    /// Sets a group's blend mode.
    SetGroupBlend {
        /// Group index.
        index: usize,
        /// New blend mode.
        blend: BlendMode,
    },
    /// Replaces a group's mask.
    SetGroupMask {
        /// Group index.
        index: usize,
        /// New mask.
        mask: LayerMask,
    },
    /// Assigns layer `layer` to `group` (or `null` to ungroup).
    AssignLayerToGroup {
        /// Layer index.
        layer: usize,
        /// Group index or none.
        #[serde(default)]
        group: Option<usize>,
    },
    /// Replaces a layer's crop.
    SetCrop {
        /// Layer index.
        layer: usize,
        /// New crop rectangle.
        crop: CropRect,
    },
    /// Appends an effect clip to a layer.
    AddEffect {
        /// Layer index.
        layer: usize,
        /// Effect kind and parameters.
        effect: EffectKind,
    },
    /// Removes effect `effect` from layer `layer`.
    RemoveEffect {
        /// Layer index.
        layer: usize,
        /// Effect index.
        effect: usize,
    },
    /// Enables or disables an effect clip.
    ToggleEffect {
        /// Layer index.
        layer: usize,
        /// Effect index.
        effect: usize,
        /// New enabled state.
        enabled: bool,
    },
    /// Moves an effect clip within a layer's stack.
    MoveEffect {
        /// Layer index.
        layer: usize,
        /// Source effect index.
        from: usize,
        /// Destination effect index.
        to: usize,
    },
    /// Sets one effect parameter (clamped to its range).
    SetEffectParam {
        /// Layer index.
        layer: usize,
        /// Effect index.
        effect: usize,
        /// Parameter index (0 or 1).
        param: usize,
        /// New value.
        value: f32,
    },
    /// Replaces a layer's effect stack with a built-in preset.
    ApplyPreset {
        /// Layer index.
        layer: usize,
        /// Preset id (`original`, `warm`, `cool`, `mono`, `soft`, `film`, `neon`, `sunset`).
        preset: String,
    },
    /// Updates brush tool settings (omitted fields stay unchanged).
    SetBrush {
        /// Brush radius (`0.005..=0.5`).
        #[serde(default)]
        radius: Option<f32>,
        /// Brush softness (`0..=1`).
        #[serde(default)]
        softness: Option<f32>,
        /// Eraser flag.
        #[serde(default)]
        eraser: Option<bool>,
    },
    /// Undoes the previous operation in the op history.
    Undo,
    /// Re-applies the last undone operation.
    Redo,
}

/// Applies one non-history operation, validating the input state and the
/// result. `Undo`/`Redo` return an error here; use
/// [`apply_ops_with_history`] for history-aware execution.
pub fn apply_op(
    doc: &EditorStateDoc,
    op: &EditorOp,
    library: &ImageLibrary,
) -> Result<EditorStateDoc, MediaError> {
    doc.validate(Some(library))?;
    match op {
        EditorOp::Undo | EditorOp::Redo => {
            return Err(edit_error(
                "undo/redo require apply_ops_with_history".to_owned(),
            ));
        }
        EditorOp::SelectImage { asset } => {
            return EditorStateDoc::initial(library, Some(asset));
        }
        _ => {}
    }
    let mut next = doc.clone();
    match op {
        EditorOp::SelectImage { .. } | EditorOp::Undo | EditorOp::Redo => unreachable!(),
        EditorOp::AddLayer { asset, name } => {
            let entry = library
                .entry(asset)
                .ok_or_else(|| MediaError::AssetNotFound(asset.clone()))?;
            if next.layers.len() >= MAX_LAYERS {
                return Err(edit_error(format!("layer limit reached ({MAX_LAYERS})")));
            }
            let display = name.clone().unwrap_or_else(|| entry.name.clone());
            next.layers.push(LayerDoc::new(asset.clone(), display));
        }
        EditorOp::RemoveLayer { index } => {
            if *index >= next.layers.len() {
                return Err(edit_error(format!(
                    "layer index {index} out of range ({})",
                    next.layers.len()
                )));
            }
            if next.layers.len() <= 1 {
                return Err(edit_error("cannot remove the last layer".to_owned()));
            }
            next.layers.remove(*index);
        }
        EditorOp::MoveLayer { from, to } => {
            let len = next.layers.len();
            if *from >= len || *to >= len {
                return Err(edit_error(format!(
                    "layer move {from}->{to} out of range ({len})"
                )));
            }
            let layer = next.layers.remove(*from);
            next.layers.insert(*to, layer);
        }
        EditorOp::SetLayerVisible { index, visible } => {
            layer_mut(&mut next, *index)?.visible = *visible;
        }
        EditorOp::SetLayerOpacity { index, opacity } => {
            if !opacity.is_finite() {
                return Err(edit_error("opacity must be finite".to_owned()));
            }
            layer_mut(&mut next, *index)?.opacity = opacity.clamp(0.0, 1.0);
        }
        EditorOp::SetLayerBlend { index, blend } => {
            layer_mut(&mut next, *index)?.blend = *blend;
        }
        EditorOp::SetLayerPlacement { index, placement } => {
            layer_mut(&mut next, *index)?.placement = placement.clamped();
        }
        EditorOp::SetLayerMask { index, mask } => {
            layer_mut(&mut next, *index)?.mask = mask.clamped();
        }
        EditorOp::AddGroup { name } => {
            if next.groups.len() >= MAX_GROUPS {
                return Err(edit_error(format!("group limit reached ({MAX_GROUPS})")));
            }
            let display = name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| format!("Group {}", next.groups.len() + 1));
            next.groups.push(GroupDoc::new(display));
        }
        EditorOp::RemoveGroup { index } => {
            if *index >= next.groups.len() {
                return Err(edit_error(format!(
                    "group index {index} out of range ({})",
                    next.groups.len()
                )));
            }
            next.groups.remove(*index);
            for layer in &mut next.layers {
                layer.group = match layer.group {
                    Some(group) if group == *index => None,
                    Some(group) if group > *index => Some(group - 1),
                    other => other,
                };
            }
        }
        EditorOp::SetGroupVisible { index, visible } => {
            group_mut(&mut next, *index)?.visible = *visible;
        }
        EditorOp::SetGroupOpacity { index, opacity } => {
            if !opacity.is_finite() {
                return Err(edit_error("opacity must be finite".to_owned()));
            }
            group_mut(&mut next, *index)?.opacity = opacity.clamp(0.0, 1.0);
        }
        EditorOp::SetGroupBlend { index, blend } => {
            group_mut(&mut next, *index)?.blend = *blend;
        }
        EditorOp::SetGroupMask { index, mask } => {
            group_mut(&mut next, *index)?.mask = mask.clamped();
        }
        EditorOp::AssignLayerToGroup { layer, group } => {
            if let Some(group) = group {
                if *group >= next.groups.len() {
                    return Err(edit_error(format!(
                        "group index {group} out of range ({})",
                        next.groups.len()
                    )));
                }
            }
            layer_mut(&mut next, *layer)?.group = *group;
        }
        EditorOp::SetCrop { layer, crop } => {
            layer_mut(&mut next, *layer)?.edits.crop = crop.clamped();
        }
        EditorOp::AddEffect { layer, effect } => {
            let target = layer_mut(&mut next, *layer)?;
            if target.edits.effects.len() >= ImageDocument::MAX_EFFECTS {
                return Err(edit_error(format!(
                    "effect stack limit reached ({})",
                    ImageDocument::MAX_EFFECTS
                )));
            }
            target.edits.add_effect(effect.clamped())?;
        }
        EditorOp::RemoveEffect { layer, effect } => {
            layer_mut(&mut next, *layer)?.edits.remove_effect(*effect)?;
        }
        EditorOp::ToggleEffect {
            layer,
            effect,
            enabled,
        } => {
            let target = layer_mut(&mut next, *layer)?;
            let effect_count = target.edits.effects.len();
            let clip = target
                .edits
                .effects
                .get_mut(*effect)
                .ok_or_else(|| effect_range_error(*effect, effect_count))?;
            clip.enabled = *enabled;
        }
        EditorOp::MoveEffect { layer, from, to } => {
            layer_mut(&mut next, *layer)?
                .edits
                .move_effect(*from, *to)?;
        }
        EditorOp::SetEffectParam {
            layer,
            effect,
            param,
            value,
        } => {
            if !value.is_finite() {
                return Err(edit_error("effect parameter must be finite".to_owned()));
            }
            let target = layer_mut(&mut next, *layer)?;
            let effect_count = target.edits.effects.len();
            let clip = target
                .edits
                .effects
                .get_mut(*effect)
                .ok_or_else(|| effect_range_error(*effect, effect_count))?;
            if *param >= clip.kind.param_count() {
                return Err(edit_error(format!(
                    "effect {} param index {param} out of range ({})",
                    clip.kind.label(),
                    clip.kind.param_count()
                )));
            }
            clip.kind = clip.kind.set_param(*param, *value).clamped();
        }
        EditorOp::ApplyPreset { layer, preset } => {
            let found = effect_presets()
                .into_iter()
                .find(|candidate| candidate.id == preset.as_str())
                .ok_or_else(|| edit_error(format!("unknown effect preset '{preset}'")))?;
            layer_mut(&mut next, *layer)?.edits.apply_preset(&found);
        }
        EditorOp::SetBrush {
            radius,
            softness,
            eraser,
        } => {
            let mut brush = next.brush.clamped();
            if let Some(radius) = radius {
                brush.radius = *radius;
            }
            if let Some(softness) = softness {
                brush.softness = *softness;
            }
            if let Some(eraser) = eraser {
                brush.eraser = *eraser;
            }
            next.brush = brush.clamped();
        }
    }
    next.validate(Some(library))?;
    Ok(next)
}

/// Applies a sequence of operations (including `Undo`/`Redo`) on top of
/// `initial`, maintaining a bounded snapshot history (64 steps).
pub fn apply_ops_with_history(
    initial: EditorStateDoc,
    ops: &[EditorOp],
    library: &ImageLibrary,
) -> Result<EditorStateDoc, MediaError> {
    initial.validate(Some(library))?;
    let mut current = initial;
    let mut history: UndoStack<EditorStateDoc> = UndoStack::new(64);
    for op in ops {
        match op {
            EditorOp::Undo => {
                if !history.undo(&mut current) {
                    return Err(edit_error("nothing to undo".to_owned()));
                }
            }
            EditorOp::Redo => {
                if !history.redo(&mut current) {
                    return Err(edit_error("nothing to redo".to_owned()));
                }
            }
            _ => {
                let next = apply_op(&current, op, library)?;
                history.record(current);
                current = next;
            }
        }
    }
    current.validate(Some(library))?;
    Ok(current)
}

/// Parses one op object or a JSON array of op objects.
pub fn parse_ops_json(input: &str) -> Result<Vec<EditorOp>, MediaError> {
    let value: serde_json::Value =
        serde_json::from_str(input).map_err(|error| MediaError::Json(error.to_string()))?;
    if value.is_array() {
        serde_json::from_value::<Vec<EditorOp>>(value)
            .map_err(|error| MediaError::Json(error.to_string()))
    } else {
        serde_json::from_value::<EditorOp>(value)
            .map(|op| vec![op])
            .map_err(|error| MediaError::Json(error.to_string()))
    }
}

fn layer_mut(doc: &mut EditorStateDoc, index: usize) -> Result<&mut LayerDoc, MediaError> {
    let len = doc.layers.len();
    doc.layers
        .get_mut(index)
        .ok_or_else(|| edit_error(format!("layer index {index} out of range ({len})")))
}

fn group_mut(doc: &mut EditorStateDoc, index: usize) -> Result<&mut GroupDoc, MediaError> {
    let len = doc.groups.len();
    doc.groups
        .get_mut(index)
        .ok_or_else(|| edit_error(format!("group index {index} out of range ({len})")))
}

fn effect_range_error(index: usize, len: usize) -> MediaError {
    edit_error(format!("effect index {index} out of range ({len})"))
}

fn edit_error(message: String) -> MediaError {
    MediaError::InvalidEdit(message)
}

fn clamp_or(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::{CropRect, EffectKind};
    use crate::layers::{LayerFit, MaskKind, MaskStroke};
    use crate::library::ImageLibrary;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_library() -> (ImageLibrary, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "trit-media-contract-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("textures")).unwrap();
        crate::RgbaImage::filled(16, 16, [200, 80, 40, 255])
            .unwrap()
            .save_png(root.join("textures/base.png"))
            .unwrap();
        crate::RgbaImage::filled(8, 8, [30, 160, 220, 255])
            .unwrap()
            .save_png(root.join("textures/top.png"))
            .unwrap();
        let library = ImageLibrary::scan(&root).unwrap();
        (library, root)
    }

    #[test]
    fn state_json_roundtrip_and_initial_document() {
        let (library, root) = temp_library();
        let doc = EditorStateDoc::initial(&library, Some("textures/base.png")).unwrap();
        assert_eq!(doc.schema, EDITOR_STATE_SCHEMA);
        assert_eq!(doc.layers.len(), 1);
        assert_eq!(doc.selected_image.as_deref(), Some("textures/base.png"));
        let json = doc.to_json().unwrap();
        assert!(json.contains("\"schema\": \"trit-media-editor 1\""));
        let parsed = EditorStateDoc::from_json(&json).unwrap();
        assert_eq!(parsed, doc);
        parsed.validate(Some(&library)).unwrap();
        // Default construction uses the current schema.
        let default = EditorStateDoc::default();
        assert_eq!(default.schema, EDITOR_STATE_SCHEMA);
        // Roundtrip through runtime composite.
        let (selected, composite, brush) = parsed.to_composite(&library).unwrap();
        assert_eq!(selected.as_deref(), Some("textures/base.png"));
        assert_eq!(composite.layers.len(), 1);
        assert_eq!(
            composite.layers[0].asset.as_deref(),
            Some("textures/base.png")
        );
        assert_eq!(brush, BrushDoc::default());
        let captured = EditorStateDoc::from_workspace(selected.as_deref(), &composite, brush);
        assert_eq!(captured, parsed);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn validation_rejects_bad_schema_assets_groups_and_ranges() {
        let (library, root) = temp_library();
        let mut doc = EditorStateDoc::initial(&library, Some("textures/base.png")).unwrap();
        doc.schema = "wrong".to_owned();
        assert!(matches!(
            doc.validate(Some(&library)),
            Err(MediaError::InvalidEdit(_))
        ));
        doc.schema = EDITOR_STATE_SCHEMA.to_owned();
        doc.layers[0].asset = "textures/missing.png".to_owned();
        assert!(matches!(
            doc.validate(Some(&library)),
            Err(MediaError::AssetNotFound(_))
        ));
        doc.layers[0].asset = "textures/base.png".to_owned();
        doc.layers[0].group = Some(0);
        assert!(matches!(
            doc.validate(Some(&library)),
            Err(MediaError::InvalidEdit(_))
        ));
        doc.layers[0].group = None;
        doc.layers[0].opacity = 2.0;
        assert!(matches!(
            doc.validate(Some(&library)),
            Err(MediaError::InvalidEdit(_))
        ));
        doc.layers[0].opacity = 1.0;
        doc.brush.radius = 9.0;
        assert!(matches!(
            doc.validate(Some(&library)),
            Err(MediaError::InvalidEdit(_))
        ));
        // Lenient clamped() fixes ranges and then validates.
        let fixed = doc.clamped();
        fixed.validate(Some(&library)).unwrap();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn typed_ops_build_layers_groups_masks_effects_and_history() {
        let (library, root) = temp_library();
        let initial = EditorStateDoc::initial(&library, Some("textures/base.png")).unwrap();
        let ops_json = r#"[
            {"op":"add_layer","asset":"textures/top.png"},
            {"op":"set_layer_opacity","index":1,"opacity":0.5},
            {"op":"set_layer_blend","index":1,"blend":"multiply"},
            {"op":"set_layer_mask","index":1,"mask":{"kind":{"type":"brush","strokes":[{"points":[[0.2,0.5],[0.8,0.5]],"radius":0.12,"softness":0.2}]}}},
            {"op":"add_group","name":"FX"},
            {"op":"assign_layer_to_group","layer":1,"group":0},
            {"op":"set_group_opacity","index":0,"opacity":0.8},
            {"op":"add_effect","layer":0,"effect":{"type":"grain","amount":0.05}},
            {"op":"set_crop","layer":0,"crop":{"x":0.1,"y":0.1,"width":0.8,"height":0.8}},
            {"op":"set_brush","radius":0.2,"softness":0.6,"eraser":true},
            {"op":"undo"},
            {"op":"redo"},
            {"op":"set_layer_placement","index":1,"placement":{"scale":0.5,"offset_x":0.1,"offset_y":0.0,"fit":"contain"}}
        ]"#;
        let ops = parse_ops_json(ops_json).unwrap();
        assert_eq!(ops.len(), 13);
        let result = apply_ops_with_history(initial.clone(), &ops, &library).unwrap();
        result.validate(Some(&library)).unwrap();
        assert_eq!(result.layers.len(), 2);
        assert_eq!(result.layers[1].asset, "textures/top.png");
        assert_eq!(result.layers[1].blend, BlendMode::Multiply);
        assert!((result.layers[1].opacity - 0.5).abs() < 1e-6);
        assert!(matches!(result.layers[1].mask.kind, MaskKind::Brush { .. }));
        assert_eq!(result.layers[1].group, Some(0));
        assert_eq!(result.groups.len(), 1);
        assert!((result.groups[0].opacity - 0.8).abs() < 1e-6);
        assert_eq!(result.layers[0].edits.effects.len(), 1);
        assert_eq!(
            result.layers[0].edits.effects[0].kind,
            EffectKind::Grain { amount: 0.05 }
        );
        assert_eq!(result.layers[1].placement.fit, LayerFit::Contain);
        assert!((result.layers[1].placement.scale - 0.5).abs() < 1e-6);
        assert!(result.brush.eraser);
        assert!((result.brush.radius - 0.2).abs() < 1e-6);
        // Apply the JSON state to runtime composite and bake.
        let (_, composite, _) = result.to_composite(&library).unwrap();
        let baked = composite.bake().unwrap();
        assert_eq!((baked.width, baked.height), (13, 13));
        // A chain with undo back to single layer + preset + effect parameter.
        let ops = parse_ops_json(r#"{"op":"add_effect","layer":0,"effect":{"type":"contrast"}}"#)
            .unwrap();
        let with_contrast = apply_ops_with_history(initial.clone(), &ops, &library).unwrap();
        assert_eq!(with_contrast.layers[0].edits.effects.len(), 1);
        let ops = parse_ops_json(
            r#"[{"op":"add_effect","layer":0,"effect":{"type":"contrast"}},{"op":"set_effect_param","layer":0,"effect":0,"param":0,"value":1.8},{"op":"set_effect_param","layer":0,"effect":0,"param":0,"value":9.0},{"op":"apply_preset","layer":0,"preset":"film"}]"#,
        )
        .unwrap();
        let result = apply_ops_with_history(initial.clone(), &ops, &library).unwrap();
        // Clamped param then preset replaced stack with 4 clips.
        assert_eq!(result.layers[0].edits.effects.len(), 4);
        // History is per ops sequence: four edits + four undos returns to initial.
        let undo_chain = parse_ops_json(
            r#"[{"op":"add_effect","layer":0,"effect":{"type":"contrast"}},{"op":"set_effect_param","layer":0,"effect":0,"param":0,"value":1.8},{"op":"set_effect_param","layer":0,"effect":0,"param":0,"value":9.0},{"op":"apply_preset","layer":0,"preset":"film"},{"op":"undo"},{"op":"undo"},{"op":"undo"},{"op":"undo"}]"#,
        )
        .unwrap();
        let reverted = apply_ops_with_history(initial.clone(), &undo_chain, &library).unwrap();
        assert_eq!(reverted, initial);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_ops_and_history_underflow_are_errors() {
        let (library, root) = temp_library();
        let initial = EditorStateDoc::initial(&library, Some("textures/base.png")).unwrap();
        for op in [
            r#"{"op":"select_image","asset":"textures/missing.png"}"#,
            r#"{"op":"remove_layer","index":0}"#,
            r#"{"op":"move_layer","from":0,"to":5}"#,
            r#"{"op":"set_layer_opacity","index":9,"opacity":0.5}"#,
            r#"{"op":"assign_layer_to_group","layer":0,"group":0}"#,
            r#"{"op":"apply_preset","layer":0,"preset":"nope"}"#,
            r#"{"op":"undo"}"#,
            r#"{"op":"redo"}"#,
        ] {
            let ops = parse_ops_json(op).unwrap();
            assert!(
                apply_ops_with_history(initial.clone(), &ops, &library).is_err(),
                "expected error for {op}"
            );
        }
        // Wrong param index and missing preset.
        let bad_param = parse_ops_json(
            r#"[{"op":"add_effect","layer":0,"effect":{"type":"contrast"}},{"op":"set_effect_param","layer":0,"effect":0,"param":3,"value":1.0}]"#,
        )
        .unwrap();
        assert!(apply_ops_with_history(initial.clone(), &bad_param, &library).is_err());
        // Single op object parsing also works.
        let single = parse_ops_json(r#"{"op":"set_brush","radius":0.3}"#).unwrap();
        assert_eq!(single.len(), 1);
        assert!(matches!(
            parse_ops_json("not json"),
            Err(MediaError::Json(_))
        ));
        // Lasso mask JSON roundtrip through an op.
        let lasso = parse_ops_json(
            r#"[{"op":"set_layer_mask","index":0,"mask":{"kind":{"type":"lasso","points":[[0.2,0.2],[0.8,0.2],[0.8,0.8],[0.2,0.8]],"feather":0.1},"invert":true}}]"#,
        )
        .unwrap();
        let result = apply_ops_with_history(initial.clone(), &lasso, &library).unwrap();
        assert!(matches!(result.layers[0].mask.kind, MaskKind::Lasso { .. }));
        assert!(result.layers[0].mask.invert);
        // Moved effect, crop, mask stroke helper constructors compile.
        let _ = (
            CropRect::full(),
            MaskStroke {
                points: vec![[0.5, 0.5]],
                radius: 0.1,
                softness: 0.5,
                erase: false,
            },
            LayerMask::none(),
        );
        let _ = fs::remove_dir_all(root);
    }
}
