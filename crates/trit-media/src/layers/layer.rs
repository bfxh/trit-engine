//! Layer groups and the composite layer record.
//!
//! Split out of `layers.rs` in round 107; same code, own module.

use super::*;

/// A group of layers composited in isolation before being blended onto the
/// canvas with the group's visibility, opacity, blend mode and mask.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayerGroup {
    /// Display name.
    pub name: String,
    /// Whether the whole group is rendered.
    pub visible: bool,
    /// Group opacity (`0..=1`).
    pub opacity: f32,
    /// Blend mode used when compositing the isolated group onto the backdrop.
    pub blend: BlendMode,
    /// Mask applied to the isolated group result in canvas space.
    pub mask: LayerMask,
}

impl Default for LayerGroup {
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

impl LayerGroup {
    /// Creates a visible, fully opaque `Normal` group with no mask.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    /// Returns a group with bounded opacity/mask parameters.
    pub fn clamped(&self) -> Self {
        Self {
            name: self.name.clone(),
            visible: self.visible,
            opacity: clamp_or(self.opacity, 0.0, 1.0, 1.0),
            blend: self.blend,
            mask: self.mask.clamped(),
        }
    }
}

/// One layer in a [`CompositeDocument`]: source image + its crop/effect edit
/// document + layer-level blending, placement, group membership and mask.
#[derive(Clone, Debug, PartialEq)]
pub struct CompositeLayer {
    /// Display name (usually the source asset name).
    pub name: String,
    /// Asset library id used as source, when loaded from a library.
    pub asset: Option<String>,
    /// Original source pixels.
    pub source: RgbaImage,
    /// Per-layer crop and effect stack.
    pub edits: ImageDocument,
    /// Visibility toggle.
    pub visible: bool,
    /// Layer opacity (`0..=1`).
    pub opacity: f32,
    /// Blend mode.
    pub blend: BlendMode,
    /// Placement inside the composite canvas.
    pub placement: LayerPlacement,
    /// Per-layer mask.
    pub mask: LayerMask,
    /// Optional group index into [`CompositeDocument::groups`].
    pub group: Option<usize>,
}

impl CompositeLayer {
    /// Creates a visible, fully opaque `Normal` layer with default placement,
    /// no mask, no group and a neutral edit document.
    pub fn new(name: impl Into<String>, source: RgbaImage) -> Self {
        Self {
            name: name.into(),
            asset: None,
            source,
            edits: ImageDocument::new(),
            visible: true,
            opacity: 1.0,
            blend: BlendMode::Normal,
            placement: LayerPlacement::default(),
            mask: LayerMask::none(),
            group: None,
        }
    }

    /// Bakes the layer's crop and effect stack into its edited image.
    pub fn bake_edits(&self) -> Result<RgbaImage, MediaError> {
        self.edits.bake(&self.source)
    }

    /// Canvas size contributed by this layer's crop (used for the bottom
    /// layer; the composite canvas always follows `layers[0]`).
    pub fn cropped_size(&self) -> (u32, u32) {
        let (_, _, w, h) = self
            .edits
            .crop
            .pixel_rect(self.source.width, self.source.height);
        (w, h)
    }

    /// Returns a copy with bounded opacity/placement/mask/edits parameters.
    pub fn clamped(&self) -> Self {
        Self {
            name: self.name.clone(),
            asset: self.asset.clone(),
            source: self.source.clone(),
            edits: self.edits.clamped(),
            visible: self.visible,
            opacity: clamp_or(self.opacity, 0.0, 1.0, 1.0),
            blend: self.blend,
            placement: self.placement.clamped(),
            mask: self.mask.clamped(),
            group: self.group,
        }
    }

    /// Digest of everything that affects [`CompositeLayer::bake_edits`].
    pub fn edit_digest(&self) -> u64 {
        let mut state = self.source.content_hash();
        mix_u32(&mut state, self.edits.effects.len() as u32);
        for clip in &self.edits.effects {
            mix_u32(&mut state, u32::from(clip.enabled));
            mix_effect(&mut state, clip.kind);
        }
        for value in [
            self.edits.crop.x,
            self.edits.crop.y,
            self.edits.crop.width,
            self.edits.crop.height,
        ] {
            mix_f32(&mut state, value);
        }
        state
    }

    /// Digest of everything that affects this layer's pixels when composited
    /// (edit digest + visibility/opacity/blend/placement/mask; excludes
    /// display name, asset id and group membership).
    pub fn render_digest(&self) -> u64 {
        let mut state = self.edit_digest();
        mix_u32(&mut state, u32::from(self.visible));
        mix_f32(&mut state, self.opacity);
        mix_u32(&mut state, blend_tag(self.blend));
        mix_f32(&mut state, self.placement.scale);
        mix_f32(&mut state, self.placement.offset_x);
        mix_f32(&mut state, self.placement.offset_y);
        mix_u32(
            &mut state,
            match self.placement.fit {
                LayerFit::Contain => 0,
                LayerFit::Stretch => 1,
            },
        );
        let mask_digest = self.mask.digest();
        mix_u32(&mut state, (mask_digest & 0xffff_ffff) as u32);
        mix_u32(&mut state, (mask_digest >> 32) as u32);
        state
    }
}
