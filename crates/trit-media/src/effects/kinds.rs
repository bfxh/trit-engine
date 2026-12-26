//! Effect limits, parameter spec, effect kinds, their defaults and specs.
//!
//! Split out of `effects.rs` in round 107; same code, own module.

use super::*;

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

pub(super) fn default_brightness() -> f32 {
    0.1
}

pub(super) fn default_contrast() -> f32 {
    1.15
}

pub(super) fn default_saturation() -> f32 {
    1.2
}

pub(super) fn default_hue() -> f32 {
    20.0
}

pub(super) fn default_blur() -> f32 {
    3.0
}

pub(super) fn default_tint_hue() -> f32 {
    205.0
}

pub(super) fn default_tint_strength() -> f32 {
    0.25
}

pub(super) fn default_vignette_strength() -> f32 {
    0.35
}

pub(super) fn default_vignette_radius() -> f32 {
    0.7
}

pub(super) fn default_grain() -> f32 {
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

pub(super) fn spec(
    name: &'static str,
    min: f32,
    max: f32,
    value: f32,
    unit: ParamUnit,
) -> EffectParamSpec {
    EffectParamSpec {
        name,
        min,
        max,
        value,
        unit,
    }
}
