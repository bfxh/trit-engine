//! `EditorOp`, op application, history and JSON op parsing.
//!
//! Split out of `contract.rs` in round 107; same code, own module.

use super::*;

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

pub(super) fn layer_mut(
    doc: &mut EditorStateDoc,
    index: usize,
) -> Result<&mut LayerDoc, MediaError> {
    let len = doc.layers.len();
    doc.layers
        .get_mut(index)
        .ok_or_else(|| edit_error(format!("layer index {index} out of range ({len})")))
}

pub(super) fn group_mut(
    doc: &mut EditorStateDoc,
    index: usize,
) -> Result<&mut GroupDoc, MediaError> {
    let len = doc.groups.len();
    doc.groups
        .get_mut(index)
        .ok_or_else(|| edit_error(format!("group index {index} out of range ({len})")))
}

pub(super) fn effect_range_error(index: usize, len: usize) -> MediaError {
    edit_error(format!("effect index {index} out of range ({len})"))
}

pub(super) fn edit_error(message: String) -> MediaError {
    MediaError::InvalidEdit(message)
}

pub(super) fn clamp_or(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}
