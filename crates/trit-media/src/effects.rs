//! Non-destructive image crop and effect clip stack.

use serde::{Deserialize, Serialize};

use crate::image::{MediaError, RgbaImage};

/// Multiplicative limit on the effect stack length.
pub const MAX_EFFECTS: usize = 8;

/// Unit hint for effect parameter sliders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamUnit {
    /// Plain scalar (for example contrast factor or saturation).
    Scalar,
    /// Fraction in `0..=1` displayed as percent.
    Percent,
    /// Signed fraction in `-1..=1` displayed as percent.
    SignedPercent,
    /// Pixels.
    Pixel,
    /// Degrees.
    Degree,
}

/// Description of one editable effect parameter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectParamSpec {
    /// Short English parameter name.
    pub name: &'static str,
    /// Minimum value.
    pub min: f32,
    /// Maximum value.
    pub max: f32,
    /// Current value (clamped).
    pub value: f32,
    /// UI unit hint.
    pub unit: ParamUnit,
}

/// Deterministic non-destructive image effect clip.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EffectKind {
    /// Additive brightness offset (`-1..=1`).
    Brightness {
        /// Brightness offset added to RGB.
        #[serde(default = "default_brightness")]
        amount: f32,
    },
    /// Contrast factor around mid-grey (`0..=2`, 1 = neutral).
    Contrast {
        /// Contrast factor.
        #[serde(default = "default_contrast")]
        amount: f32,
    },
    /// Saturation factor (`0..=2`, 0 = greyscale, 1 = neutral).
    Saturation {
        /// Saturation factor.
        #[serde(default = "default_saturation")]
        amount: f32,
    },
    /// Hue rotation in degrees (`-180..=180`).
    HueShift {
        /// Rotation angle in degrees.
        #[serde(default = "default_hue")]
        degrees: f32,
    },
    /// Approximate Gaussian blur with separable box passes (`0..=24` px).
    Blur {
        /// Blur radius in pixels.
        #[serde(default = "default_blur")]
        radius_px: f32,
    },
    /// Colorize towards a hue-derived colour (`0..=1` strength).
    Tint {
        /// Hue angle in degrees.
        #[serde(default = "default_tint_hue")]
        hue_deg: f32,
        /// Blend strength.
        #[serde(default = "default_tint_strength")]
        strength: f32,
    },
    /// Radial vignette darkening towards the corners.
    Vignette {
        /// Darkening strength (`0..=1`).
        #[serde(default = "default_vignette_strength")]
        strength: f32,
        /// Start radius in normalized corner distance (`0.1..=1.2`).
        #[serde(default = "default_vignette_radius")]
        radius: f32,
    },
    /// Deterministic luminance grain.
    Grain {
        /// Grain amplitude (`0..=0.3`).
        #[serde(default = "default_grain")]
        amount: f32,
    },
}

fn default_brightness() -> f32 {
    0.1
}
fn default_contrast() -> f32 {
    1.15
}
fn default_saturation() -> f32 {
    1.2
}
fn default_hue() -> f32 {
    20.0
}
fn default_blur() -> f32 {
    3.0
}
fn default_tint_hue() -> f32 {
    205.0
}
fn default_tint_strength() -> f32 {
    0.25
}
fn default_vignette_strength() -> f32 {
    0.35
}
fn default_vignette_radius() -> f32 {
    0.7
}
fn default_grain() -> f32 {
    0.06
}

impl EffectKind {
    /// Default palette entries in showcase order; each has tasteful
    /// non-neutral defaults so adding it visibly changes the image.
    pub fn palette() -> [EffectKind; 8] {
        [
            Self::Brightness { amount: 0.1 },
            Self::Contrast { amount: 1.15 },
            Self::Saturation { amount: 1.2 },
            Self::HueShift { degrees: 20.0 },
            Self::Blur { radius_px: 3.0 },
            Self::Tint {
                hue_deg: 205.0,
                strength: 0.25,
            },
            Self::Vignette {
                strength: 0.35,
                radius: 0.7,
            },
            Self::Grain { amount: 0.06 },
        ]
    }

    /// Stable English display name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Brightness { .. } => "Brightness",
            Self::Contrast { .. } => "Contrast",
            Self::Saturation { .. } => "Saturation",
            Self::HueShift { .. } => "Hue shift",
            Self::Blur { .. } => "Blur",
            Self::Tint { .. } => "Tint",
            Self::Vignette { .. } => "Vignette",
            Self::Grain { .. } => "Grain",
        }
    }

    /// Number of editable parameters (one or two).
    pub fn param_count(self) -> usize {
        match self {
            Self::Vignette { .. } | Self::Tint { .. } => 2,
            _ => 1,
        }
    }

    /// Returns the effect with every parameter finite and clamped to its
    /// documented range.
    pub fn clamped(self) -> Self {
        match self {
            Self::Brightness { amount } => Self::Brightness {
                amount: clamp_or(amount, -1.0, 1.0, 0.0),
            },
            Self::Contrast { amount } => Self::Contrast {
                amount: clamp_or(amount, 0.0, 2.0, 1.0),
            },
            Self::Saturation { amount } => Self::Saturation {
                amount: clamp_or(amount, 0.0, 2.0, 1.0),
            },
            Self::HueShift { degrees } => Self::HueShift {
                degrees: clamp_or(degrees, -180.0, 180.0, 0.0),
            },
            Self::Blur { radius_px } => Self::Blur {
                radius_px: clamp_or(radius_px, 0.0, 24.0, 0.0),
            },
            Self::Tint { hue_deg, strength } => Self::Tint {
                hue_deg: clamp_or(hue_deg, -180.0, 180.0, 0.0),
                strength: clamp_or(strength, 0.0, 1.0, 0.0),
            },
            Self::Vignette { strength, radius } => Self::Vignette {
                strength: clamp_or(strength, 0.0, 1.0, 0.0),
                radius: clamp_or(radius, 0.1, 1.2, 0.7),
            },
            Self::Grain { amount } => Self::Grain {
                amount: clamp_or(amount, 0.0, 0.3, 0.0),
            },
        }
    }

    /// Parameter metadata in slider order with current values.
    pub fn params(self) -> Vec<EffectParamSpec> {
        let effect = self.clamped();
        match effect {
            Self::Brightness { amount } => {
                vec![spec("amount", -1.0, 1.0, amount, ParamUnit::SignedPercent)]
            }
            Self::Contrast { amount } => {
                vec![spec("contrast", 0.0, 2.0, amount, ParamUnit::Scalar)]
            }
            Self::Saturation { amount } => {
                vec![spec("saturation", 0.0, 2.0, amount, ParamUnit::Scalar)]
            }
            Self::HueShift { degrees } => {
                vec![spec("degrees", -180.0, 180.0, degrees, ParamUnit::Degree)]
            }
            Self::Blur { radius_px } => {
                vec![spec("radius", 0.0, 24.0, radius_px, ParamUnit::Pixel)]
            }
            Self::Tint { hue_deg, strength } => vec![
                spec("hue", -180.0, 180.0, hue_deg, ParamUnit::Degree),
                spec("strength", 0.0, 1.0, strength, ParamUnit::Percent),
            ],
            Self::Vignette { strength, radius } => vec![
                spec("strength", 0.0, 1.0, strength, ParamUnit::Percent),
                spec("radius", 0.1, 1.2, radius, ParamUnit::Scalar),
            ],
            Self::Grain { amount } => vec![spec("amount", 0.0, 0.3, amount, ParamUnit::Percent)],
        }
    }

    /// Returns a new effect with parameter `index` set to `value` (clamped).
    /// Out-of-range indices return the unchanged effect.
    pub fn set_param(self, index: usize, value: f32) -> Self {
        let updated = match self {
            Self::Brightness { .. } if index == 0 => Self::Brightness { amount: value },
            Self::Contrast { .. } if index == 0 => Self::Contrast { amount: value },
            Self::Saturation { .. } if index == 0 => Self::Saturation { amount: value },
            Self::HueShift { .. } if index == 0 => Self::HueShift { degrees: value },
            Self::Blur { .. } if index == 0 => Self::Blur { radius_px: value },
            Self::Tint { hue_deg, strength } => match index {
                0 => Self::Tint {
                    hue_deg: value,
                    strength,
                },
                1 => Self::Tint {
                    hue_deg,
                    strength: value,
                },
                _ => return self,
            },
            Self::Vignette { strength, radius } => match index {
                0 => Self::Vignette {
                    strength: value,
                    radius,
                },
                1 => Self::Vignette {
                    strength,
                    radius: value,
                },
                _ => return self,
            },
            Self::Grain { .. } if index == 0 => Self::Grain { amount: value },
            other => return other,
        };
        updated.clamped()
    }
}

fn spec(name: &'static str, min: f32, max: f32, value: f32, unit: ParamUnit) -> EffectParamSpec {
    EffectParamSpec {
        name,
        min,
        max,
        value,
        unit,
    }
}

/// One entry in the ordered effect clip stack.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectClip {
    /// Effect kind and parameters.
    pub kind: EffectKind,
    /// Disabled clips stay in the stack but are skipped by [`ImageDocument::bake`].
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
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

fn clamp_or(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

fn to_u8(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8
}

fn luminance(rgb: [f32; 3]) -> f32 {
    rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722
}

fn apply_pixelwise(pixel: &mut [f32; 4], effect: EffectKind) {
    let mut rgb = [pixel[0], pixel[1], pixel[2]];
    match effect {
        EffectKind::Brightness { amount } => {
            rgb[0] += amount;
            rgb[1] += amount;
            rgb[2] += amount;
        }
        EffectKind::Contrast { amount } => {
            for channel in &mut rgb {
                *channel = (*channel - 0.5) * amount + 0.5;
            }
        }
        EffectKind::Saturation { amount } => {
            let lum = luminance(rgb);
            for channel in &mut rgb {
                *channel = lum + (*channel - lum) * amount;
            }
        }
        EffectKind::HueShift { degrees } => {
            rgb = hue_rotate(rgb, degrees);
        }
        EffectKind::Tint { hue_deg, strength } => {
            let color = hsv_to_rgb(hue_deg.rem_euclid(360.0), 0.65, 1.0);
            let lum = luminance(rgb).clamp(0.0, 1.0);
            for channel in 0..3 {
                let target = color[channel] * (0.25 + 0.75 * lum);
                rgb[channel] = rgb[channel] * (1.0 - strength) + target * strength;
            }
        }
        EffectKind::Blur { .. } | EffectKind::Vignette { .. } | EffectKind::Grain { .. } => {}
    }
    pixel[0] = rgb[0].clamp(0.0, 1.0);
    pixel[1] = rgb[1].clamp(0.0, 1.0);
    pixel[2] = rgb[2].clamp(0.0, 1.0);
}

fn hue_rotate(rgb: [f32; 3], degrees: f32) -> [f32; 3] {
    let radians = degrees.to_radians();
    let (sin, cos) = radians.sin_cos();
    let matrix = [
        [
            0.213 + cos * 0.787 - sin * 0.213,
            0.715 - cos * 0.715 - sin * 0.715,
            0.072 - cos * 0.072 + sin * 0.928,
        ],
        [
            0.213 - cos * 0.213 + sin * 0.143,
            0.715 + cos * 0.285 + sin * 0.140,
            0.072 - cos * 0.072 - sin * 0.283,
        ],
        [
            0.213 - cos * 0.213 - sin * 0.787,
            0.715 - cos * 0.715 + sin * 0.715,
            0.072 + cos * 0.928 + sin * 0.072,
        ],
    ];
    [
        matrix[0][0] * rgb[0] + matrix[0][1] * rgb[1] + matrix[0][2] * rgb[2],
        matrix[1][0] * rgb[0] + matrix[1][1] * rgb[1] + matrix[1][2] * rgb[2],
        matrix[2][0] * rgb[0] + matrix[2][1] * rgb[1] + matrix[2][2] * rgb[2],
    ]
}

fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> [f32; 3] {
    let h = (hue / 60.0).rem_euclid(6.0);
    let c = value * saturation;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = value - c;
    [r + m, g + m, b + m]
}

fn apply_vignette(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    strength: f32,
    radius: f32,
) {
    if strength <= 0.0 {
        return;
    }
    let wf = width.max(1) as f32;
    let hf = height.max(1) as f32;
    let diagonal = (2.0_f32).sqrt();
    for y in 0..height {
        let dy = ((y as f32 + 0.5) / hf * 2.0 - 1.0) / diagonal;
        for x in 0..width {
            let dx = ((x as f32 + 0.5) / wf * 2.0 - 1.0) / diagonal;
            let distance = (dx * dx + dy * dy).sqrt();
            let factor = smoothstep(radius, 1.05, distance) * strength;
            let keep = 1.0 - factor;
            let pixel = &mut pixels[y * width + x];
            pixel[0] = (pixel[0] * keep).clamp(0.0, 1.0);
            pixel[1] = (pixel[1] * keep).clamp(0.0, 1.0);
            pixel[2] = (pixel[2] * keep).clamp(0.0, 1.0);
        }
    }
}

fn apply_grain(pixels: &mut [[f32; 4]], width: usize, amount: f32) {
    if amount <= 0.0 {
        return;
    }
    for (index, pixel) in pixels.iter_mut().enumerate() {
        let x = (index % width.max(1)) as u32;
        let y = (index / width.max(1)) as u32;
        let delta = (hash2(x, y) - 0.5) * 2.0 * amount;
        pixel[0] = (pixel[0] + delta).clamp(0.0, 1.0);
        pixel[1] = (pixel[1] + delta).clamp(0.0, 1.0);
        pixel[2] = (pixel[2] + delta).clamp(0.0, 1.0);
    }
}

fn hash2(x: u32, y: u32) -> f32 {
    let mut h = x
        .wrapping_mul(374_761_393)
        .wrapping_add(y.wrapping_mul(668_265_263))
        .wrapping_add(0x9e37_79b9);
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^= h >> 16;
    f32::from((h & 0xffff) as u16) / 65535.0
}

fn blur_rgb(pixels: &mut [[f32; 4]], width: usize, height: usize, radius_px: f32) {
    if radius_px < 0.5 || width == 0 || height == 0 {
        return;
    }
    let box_radius = ((radius_px * 0.6).round() as usize).max(1);
    let mut scratch = vec![[0.0f32; 4]; pixels.len()];
    for _ in 0..3 {
        // Horizontal pass: pixels -> scratch.
        let window = (2 * box_radius + 1) as f32;
        for y in 0..height {
            let row = y * width;
            let mut sum = [0.0f32; 3];
            for offset in 0..=2 * box_radius {
                let sx = offset.saturating_sub(box_radius).min(width - 1);
                let p = pixels[row + sx];
                sum[0] += p[0];
                sum[1] += p[1];
                sum[2] += p[2];
            }
            for x in 0..width {
                let source = pixels[row + x];
                scratch[row + x] = [
                    (sum[0] / window).clamp(0.0, 1.0),
                    (sum[1] / window).clamp(0.0, 1.0),
                    (sum[2] / window).clamp(0.0, 1.0),
                    source[3],
                ];
                let remove_x = x.saturating_sub(box_radius).min(width - 1);
                let add_x = (x + box_radius + 1).min(width - 1);
                let remove = pixels[row + if x < box_radius { 0 } else { remove_x }];
                let add = pixels[row + add_x];
                sum[0] += add[0] - remove[0];
                sum[1] += add[1] - remove[1];
                sum[2] += add[2] - remove[2];
            }
        }
        // Vertical pass: scratch -> pixels.
        for x in 0..width {
            let mut sum = [0.0f32; 3];
            for offset in 0..=2 * box_radius {
                let sy = offset.saturating_sub(box_radius).min(height - 1);
                let p = scratch[sy * width + x];
                sum[0] += p[0];
                sum[1] += p[1];
                sum[2] += p[2];
            }
            for y in 0..height {
                let source = scratch[y * width + x];
                pixels[y * width + x] = [
                    (sum[0] / window).clamp(0.0, 1.0),
                    (sum[1] / window).clamp(0.0, 1.0),
                    (sum[2] / window).clamp(0.0, 1.0),
                    source[3],
                ];
                let remove_y = if y < box_radius {
                    0
                } else {
                    (y - box_radius).min(height - 1)
                };
                let add_y = (y + box_radius + 1).min(height - 1);
                let remove = scratch[remove_y * width + x];
                let add = scratch[add_y * width + x];
                sum[0] += add[0] - remove[0];
                sum[1] += add[1] - remove[1];
                sum[2] += add[2] - remove[2];
            }
        }
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() <= 1.0e-6 {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(width: u32, height: u32) -> RgbaImage {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&[
                    (x * 255 / width.max(1)) as u8,
                    (y * 255 / height.max(1)) as u8,
                    128,
                    255,
                ]);
            }
        }
        RgbaImage::new(width, height, pixels).expect("gradient")
    }

    #[test]
    fn full_crop_without_effects_is_pixel_identical() {
        let source = gradient(8, 8);
        let doc = ImageDocument::new();
        let baked = doc.bake(&source).expect("bake");
        assert_eq!(baked, source);
    }

    #[test]
    fn crop_extracts_expected_region_and_dimensions() {
        let source = gradient(8, 4);
        let doc = ImageDocument {
            crop: CropRect {
                x: 0.25,
                y: 0.5,
                width: 0.5,
                height: 0.5,
            },
            effects: Vec::new(),
        };
        let baked = doc.bake(&source).expect("bake");
        assert_eq!((baked.width, baked.height), (4, 2));
        assert_eq!(baked.pixel(0, 0), source.pixel(2, 2));
        assert_eq!(baked.pixel(3, 1), source.pixel(5, 3));
        // Crop clamps invalid values.
        let clamped = CropRect {
            x: 0.9,
            y: -2.0,
            width: 0.5,
            height: f32::NAN,
        }
        .clamped();
        assert!(clamped.x + clamped.width <= 1.0001);
        assert_eq!(clamped.y, 0.0);
        assert_eq!(clamped.height, 1.0);
        let square = CropRect::centered_aspect(1.0);
        assert!((square.width - 1.0).abs() < 1e-6);
        assert!((square.height - 1.0).abs() < 1e-6);
        let wide = CropRect::centered_aspect(16.0 / 9.0);
        assert!((wide.width - 1.0).abs() < 1e-6);
        assert!((wide.height - 9.0 / 16.0).abs() < 1e-4);
        assert!((wide.y - (1.0 - wide.height) * 0.5).abs() < 1e-6);
    }

    #[test]
    fn brightness_contrast_saturation_and_hue_are_deterministic() {
        let source = RgbaImage::filled(2, 2, [100, 120, 140, 255]).expect("image");
        let mut doc = ImageDocument::new();
        doc.add_effect(EffectKind::Brightness { amount: 0.1 })
            .unwrap();
        let bright = doc.bake(&source).unwrap();
        assert!(bright.pixel(0, 0)[0] > 100);
        let again = doc.bake(&source).unwrap();
        assert_eq!(bright, again);

        let mut mono = ImageDocument::new();
        mono.add_effect(EffectKind::Saturation { amount: 0.0 })
            .unwrap();
        let baked = mono.bake(&source).unwrap();
        let p = baked.pixel(0, 0);
        assert_eq!(p[0], p[1]);
        assert_eq!(p[1], p[2]);

        let mut zero = ImageDocument::new();
        zero.add_effect(EffectKind::HueShift { degrees: 0.0 })
            .unwrap();
        assert_eq!(zero.bake(&source).unwrap(), source);

        let mut contrast = ImageDocument::new();
        contrast
            .add_effect(EffectKind::Contrast { amount: 2.0 })
            .unwrap();
        let baked = contrast
            .bake(&RgbaImage::filled(1, 1, [200, 200, 200, 255]).unwrap())
            .unwrap();
        assert_eq!(baked.pixel(0, 0)[0], 255);
        assert_eq!(baked.pixel(0, 0)[3], 255);
    }

    #[test]
    fn blur_smooths_an_impulse_and_preserves_alpha() {
        let mut source = RgbaImage::filled(9, 9, [0, 0, 0, 255]).expect("image");
        let center = ((4 * 9 + 4) * 4) as usize;
        source.pixels[center] = 255;
        source.pixels[center + 1] = 255;
        source.pixels[center + 2] = 255;
        let mut doc = ImageDocument::new();
        doc.add_effect(EffectKind::Blur { radius_px: 3.0 }).unwrap();
        let baked = doc.bake(&source).unwrap();
        let c = baked.pixel(4, 4);
        assert!(c[0] < 255 && c[0] > 0, "impulse center blurred: {c:?}");
        let neighbour = baked.pixel(5, 4);
        assert!(
            neighbour[0] > 0,
            "energy spread to neighbour: {neighbour:?}"
        );
        assert!(baked.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn vignette_darkens_corners_not_centre() {
        let source = RgbaImage::filled(16, 16, [220, 220, 220, 255]).expect("image");
        let mut doc = ImageDocument::new();
        doc.add_effect(EffectKind::Vignette {
            strength: 0.8,
            radius: 0.4,
        })
        .unwrap();
        let baked = doc.bake(&source).unwrap();
        let centre = baked.pixel(8, 8);
        let corner = baked.pixel(0, 0);
        assert_eq!(centre[0], 220);
        assert!(corner[0] < centre[0] - 10, "corner={corner:?}");
    }

    #[test]
    fn grain_is_deterministic_and_changes_pixels() {
        let source = RgbaImage::filled(12, 12, [128, 128, 128, 255]).expect("image");
        let mut doc = ImageDocument::new();
        doc.add_effect(EffectKind::Grain { amount: 0.1 }).unwrap();
        let a = doc.bake(&source).unwrap();
        let b = doc.bake(&source).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, source);
        assert!(a.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn effect_stack_is_ordered_toggleable_and_reorderable() {
        let source = gradient(6, 6);
        let mut first = ImageDocument::new();
        first.add_effect(EffectKind::Grain { amount: 0.2 }).unwrap();
        first
            .add_effect(EffectKind::Blur { radius_px: 3.0 })
            .unwrap();
        let mut second = ImageDocument::new();
        second
            .add_effect(EffectKind::Blur { radius_px: 3.0 })
            .unwrap();
        second
            .add_effect(EffectKind::Grain { amount: 0.2 })
            .unwrap();
        assert_ne!(first.bake(&source).unwrap(), second.bake(&source).unwrap());
        first.move_effect(0, 1).unwrap();
        assert_eq!(first.bake(&source).unwrap(), second.bake(&source).unwrap());
        first.effects[0].enabled = false;
        first.effects[1].enabled = false;
        assert_eq!(first.bake(&source).unwrap(), source);
        assert!(matches!(
            first.move_effect(0, 5),
            Err(MediaError::InvalidEdit(_))
        ));
        assert!(matches!(
            first.remove_effect(9),
            Err(MediaError::InvalidEdit(_))
        ));
        // Stack limit.
        let mut full = ImageDocument::new();
        for _ in 0..ImageDocument::MAX_EFFECTS {
            full.add_effect(EffectKind::Brightness { amount: 0.1 })
                .unwrap();
        }
        assert!(matches!(
            full.add_effect(EffectKind::Brightness { amount: 0.1 }),
            Err(MediaError::InvalidEdit(_))
        ));
    }

    #[test]
    fn effect_params_clamp_and_roundtrip() {
        let tint = EffectKind::Tint {
            hue_deg: 400.0,
            strength: 2.0,
        }
        .clamped();
        assert_eq!(
            tint,
            EffectKind::Tint {
                hue_deg: 180.0,
                strength: 1.0
            }
        );
        let params = tint.params();
        assert_eq!(params.len(), 2);
        assert_eq!(params[0].value, 180.0);
        assert_eq!(params[1].value, 1.0);
        let changed = tint.set_param(0, -45.0);
        assert_eq!(
            changed,
            EffectKind::Tint {
                hue_deg: -45.0,
                strength: 1.0
            }
        );
        let changed2 = changed.set_param(1, 0.25);
        assert_eq!(
            changed2,
            EffectKind::Tint {
                hue_deg: -45.0,
                strength: 0.25
            }
        );
        let vignette = EffectKind::Vignette {
            strength: 5.0,
            radius: -1.0,
        }
        .clamped();
        assert_eq!(
            vignette,
            EffectKind::Vignette {
                strength: 1.0,
                radius: 0.1
            }
        );
        let clamped = EffectKind::Brightness { amount: f32::NAN }.clamped();
        assert_eq!(clamped, EffectKind::Brightness { amount: 0.0 });
        for kind in EffectKind::palette() {
            let effect = kind.clamped();
            for index in 0..effect.param_count() {
                let spec = effect.params()[index];
                assert!(spec.min < spec.max);
                let high = effect.set_param(index, 1000.0);
                assert_eq!(high.params()[index].value, spec.max);
                let low = effect.set_param(index, -1000.0);
                assert_eq!(low.params()[index].value, spec.min);
            }
        }
    }

    #[test]
    fn preset_stack_can_be_applied_and_baked() {
        let source = gradient(16, 16);
        let presets = effect_presets();
        assert!(presets.len() >= 6);
        assert!(presets.iter().all(|preset| !preset.id.is_empty()));
        let mut doc = ImageDocument::new();
        for preset in &presets {
            doc.apply_preset(preset);
            let baked = doc.bake(&source).expect("preset bake");
            assert_eq!((baked.width, baked.height), (16, 16));
            if preset.id != "original" {
                assert_ne!(baked, source, "preset {} should change pixels", preset.id);
            }
        }
    }
}
