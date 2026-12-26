//! `EditorStateDoc` methods and JSON helpers.
//!
//! Split out of `contract.rs` in round 107; same code, own module.

use super::*;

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
