//! Effect clips, crop rects, image documents, presets and preset tables.
//!
//! Split out of `effects.rs` in round 107; same code, own module.

use super::*;

/// One entry in the ordered effect clip stack.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectClip {
    /// Effect kind and parameters.
    pub kind: EffectKind,
    /// Disabled clips stay in the stack but are skipped by [`ImageDocument::bake`].
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

pub(super) fn default_enabled() -> bool {
    true
}

impl EffectClip {
    /// Creates an enabled clip with clamped parameters.
    pub fn new(kind: EffectKind) -> Self {
        Self {
            kind: kind.clamped(),
            enabled: true,
        }
    }
}

/// Normalized crop rectangle relative to the source image (`0..=1`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CropRect {
    /// Left offset fraction.
    pub x: f32,
    /// Top offset fraction.
    pub y: f32,
    /// Width fraction (`0.05..=1`).
    pub width: f32,
    /// Height fraction (`0.05..=1`).
    pub height: f32,
}

impl CropRect {
    /// Full-image crop.
    pub const fn full() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        }
    }

    /// Centered crop with the requested output aspect ratio (`width / height`).
    pub fn centered_aspect(aspect: f32) -> Self {
        let aspect = if aspect.is_finite() && aspect > 0.0 {
            aspect.clamp(0.1, 10.0)
        } else {
            1.0
        };
        let (width, height) = if aspect >= 1.0 {
            (1.0, 1.0 / aspect)
        } else {
            (aspect, 1.0)
        };
        Self {
            x: (1.0 - width) * 0.5,
            y: (1.0 - height) * 0.5,
            width,
            height,
        }
        .clamped()
    }

    /// Returns a crop rectangle with finite, in-range values that stays inside
    /// the source image.
    pub fn clamped(self) -> Self {
        let width = clamp_or(self.width, 0.05, 1.0, 1.0);
        let height = clamp_or(self.height, 0.05, 1.0, 1.0);
        let max_x = (1.0 - width).max(0.0);
        let max_y = (1.0 - height).max(0.0);
        let x = clamp_or(self.x, 0.0, max_x, 0.0);
        let y = clamp_or(self.y, 0.0, max_y, 0.0);
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Converts the crop to pixel bounds `(x, y, width, height)` for a source
    /// image, guaranteeing at least one pixel in each dimension.
    pub fn pixel_rect(self, source_width: u32, source_height: u32) -> (u32, u32, u32, u32) {
        let crop = self.clamped();
        let w = source_width.max(1);
        let h = source_height.max(1);
        let x0 = ((crop.x * w as f32).floor() as u32).min(w - 1);
        let y0 = ((crop.y * h as f32).floor() as u32).min(h - 1);
        let x1 = (((crop.x + crop.width) * w as f32).round() as u32).clamp(x0 + 1, w);
        let y1 = (((crop.y + crop.height) * h as f32).round() as u32).clamp(y0 + 1, h);
        (x0, y0, x1 - x0, y1 - y0)
    }
}

impl Default for CropRect {
    fn default() -> Self {
        Self::full()
    }
}

/// Non-destructive edit document over one source image: crop plus ordered
/// effect clips.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageDocument {
    /// Normalized crop rectangle.
    pub crop: CropRect,
    /// Ordered effect clips applied after cropping (first to last).
    pub effects: Vec<EffectClip>,
}

impl ImageDocument {
    /// Largest number of effect clips in one document.
    pub const MAX_EFFECTS: usize = MAX_EFFECTS;

    /// Empty document (full crop, no effects).
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an enabled effect clip, returning its index.
    pub fn add_effect(&mut self, kind: EffectKind) -> Result<usize, MediaError> {
        if self.effects.len() >= Self::MAX_EFFECTS {
            return Err(MediaError::InvalidEdit(format!(
                "effect stack limit reached ({})",
                Self::MAX_EFFECTS
            )));
        }
        self.effects.push(EffectClip::new(kind));
        Ok(self.effects.len() - 1)
    }

    /// Removes the effect clip at `index`.
    pub fn remove_effect(&mut self, index: usize) -> Result<EffectClip, MediaError> {
        if index >= self.effects.len() {
            return Err(MediaError::InvalidEdit(format!(
                "effect index {index} out of range ({})",
                self.effects.len()
            )));
        }
        Ok(self.effects.remove(index))
    }

    /// Moves an effect clip from `from` to `to` (both in range).
    pub fn move_effect(&mut self, from: usize, to: usize) -> Result<(), MediaError> {
        let len = self.effects.len();
        if from >= len || to >= len {
            return Err(MediaError::InvalidEdit(format!(
                "effect move {from}->{to} out of range ({len})"
            )));
        }
        let clip = self.effects.remove(from);
        self.effects.insert(to, clip);
        Ok(())
    }

    /// Replaces the effect stack with a preset's clips.
    pub fn apply_preset(&mut self, preset: &EffectPreset) {
        self.effects = preset.effects.clone();
    }

    /// Returns a clamped copy (bounds crop and all effect parameters).
    pub fn clamped(&self) -> Self {
        Self {
            crop: self.crop.clamped(),
            effects: self
                .effects
                .iter()
                .map(|clip| EffectClip {
                    kind: clip.kind.clamped(),
                    enabled: clip.enabled,
                })
                .collect(),
        }
    }

    /// Renders the crop and enabled effect stack into a new image, without
    /// modifying `source`. Disabled clips are skipped; order is top to bottom.
    pub fn bake(&self, source: &RgbaImage) -> Result<RgbaImage, MediaError> {
        let (cx, cy, cw, ch) = self.crop.pixel_rect(source.width, source.height);
        let mut pixels = Vec::with_capacity((cw * ch) as usize);
        for y in cy..cy + ch {
            let row_start = ((y * source.width + cx) * 4) as usize;
            let row_end = row_start + (cw * 4) as usize;
            pixels.extend_from_slice(&source.pixels[row_start..row_end]);
        }
        let mut working = RgbaImage::new(cw, ch, pixels)?;
        if !self.effects.iter().any(|clip| clip.enabled) {
            return Ok(working);
        }

        let width = working.width as usize;
        let height = working.height as usize;
        let mut f32_pixels: Vec<[f32; 4]> = working
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                [
                    f32::from(p[0]) / 255.0,
                    f32::from(p[1]) / 255.0,
                    f32::from(p[2]) / 255.0,
                    f32::from(p[3]) / 255.0,
                ]
            })
            .collect();
        for clip in &self.effects {
            if !clip.enabled {
                continue;
            }
            let kind = clip.kind.clamped();
            match kind {
                EffectKind::Blur { radius_px } => {
                    blur_rgb(&mut f32_pixels, width, height, radius_px);
                }
                EffectKind::Vignette { strength, radius } => {
                    apply_vignette(&mut f32_pixels, width, height, strength, radius);
                }
                EffectKind::Grain { amount } => {
                    apply_grain(&mut f32_pixels, width, amount);
                }
                other => {
                    for pixel in &mut f32_pixels {
                        apply_pixelwise(pixel, other);
                    }
                }
            }
        }
        for (index, pixel) in f32_pixels.iter().enumerate() {
            let offset = index * 4;
            working.pixels[offset] = to_u8(pixel[0]);
            working.pixels[offset + 1] = to_u8(pixel[1]);
            working.pixels[offset + 2] = to_u8(pixel[2]);
            working.pixels[offset + 3] = to_u8(pixel[3]);
        }
        Ok(working)
    }
}

/// Built-in effect stack preset (shown as effect assets in the editor).
#[derive(Clone, Debug, PartialEq)]
pub struct EffectPreset {
    /// Stable identifier.
    pub id: &'static str,
    /// English display name.
    pub name: &'static str,
    /// Short English description.
    pub description: &'static str,
    /// Effect clips applied by this preset.
    pub effects: Vec<EffectClip>,
}

/// Built-in non-destructive effect presets.
pub fn effect_presets() -> Vec<EffectPreset> {
    let clip = |kind: EffectKind| EffectClip::new(kind);
    vec![
        EffectPreset {
            id: "original",
            name: "Original",
            description: "No effects; source crop only",
            effects: Vec::new(),
        },
        EffectPreset {
            id: "warm",
            name: "Warm",
            description: "Soft warm sunlight and lifted contrast",
            effects: vec![
                clip(EffectKind::Brightness { amount: 0.05 }),
                clip(EffectKind::Contrast { amount: 1.08 }),
                clip(EffectKind::Tint {
                    hue_deg: 32.0,
                    strength: 0.18,
                }),
            ],
        },
        EffectPreset {
            id: "cool",
            name: "Cool",
            description: "Cool blue grade with gentle brightness",
            effects: vec![
                clip(EffectKind::Brightness { amount: 0.03 }),
                clip(EffectKind::Contrast { amount: 1.06 }),
                clip(EffectKind::Tint {
                    hue_deg: 214.0,
                    strength: 0.22,
                }),
            ],
        },
        EffectPreset {
            id: "mono",
            name: "Mono",
            description: "Greyscale with crisp contrast",
            effects: vec![
                clip(EffectKind::Saturation { amount: 0.0 }),
                clip(EffectKind::Contrast { amount: 1.15 }),
            ],
        },
        EffectPreset {
            id: "soft",
            name: "Soft Focus",
            description: "Approximate Gaussian blur, glow and soft vignette",
            effects: vec![
                clip(EffectKind::Blur { radius_px: 4.0 }),
                clip(EffectKind::Brightness { amount: 0.06 }),
                clip(EffectKind::Vignette {
                    strength: 0.18,
                    radius: 0.8,
                }),
            ],
        },
        EffectPreset {
            id: "film",
            name: "Film",
            description: "Muted saturation, grain and vignette",
            effects: vec![
                clip(EffectKind::Contrast { amount: 1.12 }),
                clip(EffectKind::Saturation { amount: 0.88 }),
                clip(EffectKind::Grain { amount: 0.07 }),
                clip(EffectKind::Vignette {
                    strength: 0.3,
                    radius: 0.72,
                }),
            ],
        },
        EffectPreset {
            id: "neon",
            name: "Neon",
            description: "High saturation violet neon grade",
            effects: vec![
                clip(EffectKind::Saturation { amount: 1.45 }),
                clip(EffectKind::Contrast { amount: 1.18 }),
                clip(EffectKind::Tint {
                    hue_deg: 286.0,
                    strength: 0.22,
                }),
            ],
        },
        EffectPreset {
            id: "sunset",
            name: "Sunset",
            description: "Orange tint, warmth and corner vignette",
            effects: vec![
                clip(EffectKind::Tint {
                    hue_deg: 18.0,
                    strength: 0.26,
                }),
                clip(EffectKind::Saturation { amount: 1.2 }),
                clip(EffectKind::Brightness { amount: 0.04 }),
                clip(EffectKind::Vignette {
                    strength: 0.25,
                    radius: 0.75,
                }),
            ],
        },
    ]
}
