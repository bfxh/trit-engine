//! Multi-layer image compositing: blend modes, placement, groups, per-layer
//! analytic/brush/lasso masks and a digest-keyed composite cache.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::effects::ImageDocument;
use crate::image::{MediaError, RgbaImage};

/// Maximum number of layers in one composite document.
pub const MAX_LAYERS: usize = 8;
/// Maximum number of layer groups in one composite document.
pub const MAX_GROUPS: usize = 4;
/// Maximum number of brush strokes stored in one brush mask.
pub const MAX_BRUSH_STROKES: usize = 64;
/// Maximum number of points stored in one brush stroke or lasso polygon.
pub const MAX_MASK_POINTS: usize = 256;

const MAX_EDITED_CACHE: usize = 16;
const MAX_MASK_CACHE: usize = 16;
const MAX_GROUP_CACHE: usize = 8;

/// Layer blend mode applied when compositing onto the layers below.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    /// Standard source-over blending.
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

impl Default for BlendMode {
    fn default() -> Self {
        Self::Normal
    }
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

/// One freehand brush stroke in normalized canvas coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MaskStroke {
    /// Stroke polyline points (`0..=1` canvas coordinates).
    #[serde(default)]
    pub points: Vec<[f32; 2]>,
    /// Brush radius as a fraction of the canvas' smaller side (`0.005..=0.5`).
    #[serde(default = "default_brush_radius")]
    pub radius: f32,
    /// Edge softness (`0` hard edge, `1` fades across the whole radius).
    #[serde(default = "default_brush_softness")]
    pub softness: f32,
    /// When true the stroke erases previously painted mask coverage.
    #[serde(default)]
    pub erase: bool,
}

fn default_brush_radius() -> f32 {
    0.08
}
fn default_brush_softness() -> f32 {
    0.35
}

impl MaskStroke {
    /// Creates a stroke with clamped coordinates and parameters.
    pub fn clamped(mut self) -> Self {
        self.radius = clamp_or(self.radius, 0.005, 0.5, 0.08);
        self.softness = clamp_or(self.softness, 0.0, 1.0, 0.35);
        self.points = clamp_points(&self.points);
        self
    }
}

/// Shape of a per-layer mask. Mask coordinates are normalized canvas
/// coordinates: `(0, 0)` top-left, `(1, 1)` bottom-right.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MaskKind {
    /// No mask (full visibility).
    None,
    /// Linear gradient along `angle_deg` (`0` = left to right, `90` = top to
    /// bottom). `start` / `end` are normalized positions along the axis; a
    /// reversed range (`start > end`) reverses the gradient.
    Linear {
        /// Gradient axis angle in degrees.
        #[serde(default)]
        angle_deg: f32,
        /// Fully transparent start position (`0..=1`).
        #[serde(default = "default_linear_start")]
        start: f32,
        /// Fully opaque end position (`0..=1`).
        #[serde(default = "default_linear_end")]
        end: f32,
    },
    /// Elliptical radial mask: fully visible inside `1 - feather` of the
    /// ellipse, fading to transparent at the ellipse edge.
    Radial {
        /// Ellipse center X (`0..=1`).
        #[serde(default = "default_half")]
        center_x: f32,
        /// Ellipse center Y (`0..=1`).
        #[serde(default = "default_half")]
        center_y: f32,
        /// Ellipse radius X (`0.05..=2`).
        #[serde(default = "default_radial_radius")]
        radius_x: f32,
        /// Ellipse radius Y (`0.05..=2`).
        #[serde(default = "default_radial_radius")]
        radius_y: f32,
        /// Feather width as a fraction of the radius (`0..=1`).
        #[serde(default = "default_feather")]
        feather: f32,
    },
    /// Freehand brush mask made of ordered paint/erase strokes.
    Brush {
        /// Ordered strokes (max [`MAX_BRUSH_STROKES`]).
        #[serde(default)]
        strokes: Vec<MaskStroke>,
    },
    /// Closed freehand lasso polygon mask with a soft feather.
    Lasso {
        /// Closed polygon points (max [`MAX_MASK_POINTS`], needs >= 3 points).
        #[serde(default)]
        points: Vec<[f32; 2]>,
        /// Feather width as a fraction of the smaller canvas side (`0..=1`).
        #[serde(default = "default_lasso_feather")]
        feather: f32,
    },
}

fn default_linear_start() -> f32 {
    0.35
}
fn default_linear_end() -> f32 {
    0.65
}
fn default_half() -> f32 {
    0.5
}
fn default_radial_radius() -> f32 {
    0.35
}
fn default_feather() -> f32 {
    0.35
}
fn default_lasso_feather() -> f32 {
    0.15
}

impl Default for MaskKind {
    fn default() -> Self {
        Self::None
    }
}

impl MaskKind {
    /// Default linear gradient (left to right, soft middle band).
    pub const fn linear() -> Self {
        Self::Linear {
            angle_deg: 0.0,
            start: 0.35,
            end: 0.65,
        }
    }

    /// Default radial mask (centered circle with soft edge).
    pub const fn radial() -> Self {
        Self::Radial {
            center_x: 0.5,
            center_y: 0.5,
            radius_x: 0.35,
            radius_y: 0.35,
            feather: 0.35,
        }
    }

    /// Empty brush mask.
    pub fn brush() -> Self {
        Self::Brush {
            strokes: Vec::new(),
        }
    }

    /// Empty lasso mask.
    pub fn lasso() -> Self {
        Self::Lasso {
            points: Vec::new(),
            feather: default_lasso_feather(),
        }
    }

    /// Returns a mask kind with finite, bounded, size-limited data.
    pub fn clamped(&self) -> Self {
        match self {
            Self::None => Self::None,
            Self::Linear {
                angle_deg,
                start,
                end,
            } => Self::Linear {
                angle_deg: clamp_or(*angle_deg, -360.0, 360.0, 0.0),
                start: clamp_or(*start, 0.0, 1.0, 0.35),
                end: clamp_or(*end, 0.0, 1.0, 0.65),
            },
            Self::Radial {
                center_x,
                center_y,
                radius_x,
                radius_y,
                feather,
            } => Self::Radial {
                center_x: clamp_or(*center_x, 0.0, 1.0, 0.5),
                center_y: clamp_or(*center_y, 0.0, 1.0, 0.5),
                radius_x: clamp_or(*radius_x, 0.05, 2.0, 0.35),
                radius_y: clamp_or(*radius_y, 0.05, 2.0, 0.35),
                feather: clamp_or(*feather, 0.0, 1.0, 0.35),
            },
            Self::Brush { strokes } => {
                let start = strokes.len().saturating_sub(MAX_BRUSH_STROKES);
                let strokes = strokes[start..]
                    .iter()
                    .cloned()
                    .map(MaskStroke::clamped)
                    .filter(|stroke| !stroke.points.is_empty())
                    .collect();
                Self::Brush { strokes }
            }
            Self::Lasso { points, feather } => Self::Lasso {
                points: clamp_points(points),
                feather: clamp_or(*feather, 0.0, 1.0, 0.15),
            },
        }
    }

    /// Raw mask value at normalized canvas position `(nx, ny)` without
    /// inversion (`0` hidden, `1` visible). Brush/lasso kinds evaluate in a
    /// square normalized space (use [`LayerMask::rasterize`] for aspect-exact
    /// per-pixel masks in [`CompositeDocument::bake`]).
    pub fn value_at(&self, nx: f32, ny: f32) -> f32 {
        match self.clamped() {
            Self::None => 1.0,
            Self::Linear {
                angle_deg,
                start,
                end,
            } => {
                let (sin, cos) = angle_deg.to_radians().sin_cos();
                let t = (nx - 0.5) * cos + (ny - 0.5) * sin + 0.5;
                gradient(start, end, t)
            }
            Self::Radial {
                center_x,
                center_y,
                radius_x,
                radius_y,
                feather,
            } => {
                let dx = (nx - center_x) / radius_x.max(0.001);
                let dy = (ny - center_y) / radius_y.max(0.001);
                let distance = (dx * dx + dy * dy).sqrt();
                let inner = (1.0 - feather).clamp(0.0, 1.0);
                if feather <= 0.0001 {
                    if distance <= 1.0 {
                        1.0
                    } else {
                        0.0
                    }
                } else {
                    1.0 - smoothstep(inner, 1.0, distance)
                }
            }
            Self::Brush { strokes } => {
                let mut value = 0.0f32;
                for stroke in &strokes {
                    let coverage =
                        polyline_coverage(nx, ny, &stroke.points, stroke.radius, stroke.softness);
                    if stroke.erase {
                        value *= 1.0 - coverage;
                    } else {
                        value = value.max(coverage);
                    }
                }
                value
            }
            Self::Lasso { points, feather } => lasso_coverage(nx, ny, &points, feather),
        }
    }
}

/// Per-layer mask with optional inversion.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayerMask {
    /// Mask shape and parameters.
    pub kind: MaskKind,
    /// Inverts the mask when true.
    pub invert: bool,
}

impl Default for LayerMask {
    fn default() -> Self {
        Self::none()
    }
}

impl LayerMask {
    /// No mask.
    pub const fn none() -> Self {
        Self {
            kind: MaskKind::None,
            invert: false,
        }
    }

    /// Whether the mask has no effect (kind `None` with invert false).
    pub fn is_noop(&self) -> bool {
        matches!(self.kind, MaskKind::None) && !self.invert
    }

    /// Whether this mask uses a rasterized buffer (brush/lasso) during bake.
    pub fn needs_raster(&self) -> bool {
        matches!(self.kind, MaskKind::Brush { .. } | MaskKind::Lasso { .. })
    }

    /// Returns a mask with bounded parameters.
    pub fn clamped(&self) -> Self {
        Self {
            kind: self.kind.clamped(),
            invert: self.invert,
        }
    }

    /// Mask visibility factor in `0..=1` at normalized canvas coordinates.
    pub fn factor_at(&self, nx: f32, ny: f32) -> f32 {
        let mut value = self.kind.value_at(nx, ny);
        if self.invert {
            value = 1.0 - value;
        }
        value.clamp(0.0, 1.0)
    }

    /// Stable digest of mask parameters and point data (for cache keys).
    pub fn digest(&self) -> u64 {
        let mut state = 0xcbf2_9ce4_8422_2325u64;
        mix_u32(&mut state, u32::from(self.invert));
        match &self.kind {
            MaskKind::None => mix_u32(&mut state, 0),
            MaskKind::Linear {
                angle_deg,
                start,
                end,
            } => {
                mix_u32(&mut state, 1);
                mix_f32(&mut state, *angle_deg);
                mix_f32(&mut state, *start);
                mix_f32(&mut state, *end);
            }
            MaskKind::Radial {
                center_x,
                center_y,
                radius_x,
                radius_y,
                feather,
            } => {
                mix_u32(&mut state, 2);
                for value in [center_x, center_y, radius_x, radius_y, feather] {
                    mix_f32(&mut state, *value);
                }
            }
            MaskKind::Brush { strokes } => {
                mix_u32(&mut state, 3);
                mix_u32(&mut state, strokes.len() as u32);
                for stroke in strokes {
                    mix_u32(&mut state, u32::from(stroke.erase));
                    mix_f32(&mut state, stroke.radius);
                    mix_f32(&mut state, stroke.softness);
                    mix_u32(&mut state, stroke.points.len() as u32);
                    for point in &stroke.points {
                        mix_f32(&mut state, point[0]);
                        mix_f32(&mut state, point[1]);
                    }
                }
            }
            MaskKind::Lasso { points, feather } => {
                mix_u32(&mut state, 4);
                mix_f32(&mut state, *feather);
                mix_u32(&mut state, points.len() as u32);
                for point in points {
                    mix_f32(&mut state, point[0]);
                    mix_f32(&mut state, point[1]);
                }
            }
        }
        state
    }

    /// Rasterizes the mask (including inversion) into a `width * height`
    /// row-major buffer of factors in `0..=1`. Brush radii and lasso feather
    /// are normalized to the canvas' smaller side.
    pub fn rasterize(&self, width: u32, height: u32) -> Vec<f32> {
        let w = width.max(1);
        let h = height.max(1);
        let wf = w as f32;
        let hf = h as f32;
        let count = (w as usize) * (h as usize);
        let clamped = self.clamped();
        let mut out = match &clamped.kind {
            MaskKind::None | MaskKind::Linear { .. } | MaskKind::Radial { .. } => {
                let mut values = Vec::with_capacity(count);
                for y in 0..h {
                    let ny = (y as f32 + 0.5) / hf;
                    for x in 0..w {
                        let nx = (x as f32 + 0.5) / wf;
                        values.push(clamped.factor_at(nx, ny));
                    }
                }
                return values;
            }
            MaskKind::Brush { strokes } => {
                let mut buf = vec![0.0f32; count];
                let min_dim = wf.min(hf);
                for stroke in strokes {
                    if stroke.points.is_empty() {
                        continue;
                    }
                    let radius_px = stroke.radius * min_dim;
                    if radius_px <= 0.01 {
                        continue;
                    }
                    let mut segments: Vec<([f32; 2], [f32; 2])> = Vec::new();
                    if stroke.points.len() == 1 {
                        let p = [stroke.points[0][0] * wf, stroke.points[0][1] * hf];
                        segments.push((p, p));
                    } else {
                        for pair in stroke.points.windows(2) {
                            segments.push((
                                [pair[0][0] * wf, pair[0][1] * hf],
                                [pair[1][0] * wf, pair[1][1] * hf],
                            ));
                        }
                    }
                    for (a, b) in segments {
                        let min_x = ((a[0].min(b[0]) - radius_px - 1.0).floor() as i64)
                            .clamp(0, w as i64 - 1) as u32;
                        let max_x = ((a[0].max(b[0]) + radius_px + 1.0).ceil() as i64)
                            .clamp(0, w as i64 - 1) as u32;
                        let min_y = ((a[1].min(b[1]) - radius_px - 1.0).floor() as i64)
                            .clamp(0, h as i64 - 1) as u32;
                        let max_y = ((a[1].max(b[1]) + radius_px + 1.0).ceil() as i64)
                            .clamp(0, h as i64 - 1) as u32;
                        for y in min_y..=max_y {
                            let py = y as f32 + 0.5;
                            for x in min_x..=max_x {
                                let px = x as f32 + 0.5;
                                let distance = point_segment_distance(px, py, a, b);
                                let coverage = brush_coverage(distance, radius_px, stroke.softness);
                                if coverage <= 0.0 {
                                    continue;
                                }
                                let index = (y as usize) * (w as usize) + x as usize;
                                if stroke.erase {
                                    buf[index] *= 1.0 - coverage;
                                } else if coverage > buf[index] {
                                    buf[index] = coverage;
                                }
                            }
                        }
                    }
                }
                buf
            }
            MaskKind::Lasso { points, feather } => {
                let mut buf = vec![0.0f32; count];
                if points.len() < 3 {
                    return buf;
                }
                let pixel_points: Vec<[f32; 2]> =
                    points.iter().map(|p| [p[0] * wf, p[1] * hf]).collect();
                let feather_px = feather * wf.min(hf);
                for y in 0..h {
                    let py = y as f32 + 0.5;
                    for x in 0..w {
                        let px = x as f32 + 0.5;
                        let inside = point_in_polygon(px, py, &pixel_points);
                        let value = if feather_px <= 0.0001 {
                            if inside {
                                1.0
                            } else {
                                0.0
                            }
                        } else {
                            let distance = polygon_distance(px, py, &pixel_points);
                            let t = (0.5 + 0.5 * distance / feather_px).clamp(0.0, 1.0);
                            if inside {
                                t
                            } else {
                                1.0 - t
                            }
                        };
                        buf[(y as usize) * (w as usize) + x as usize] = value;
                    }
                }
                buf
            }
        };
        if clamped.invert {
            for value in &mut out {
                *value = 1.0 - *value;
            }
        }
        out
    }
}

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

/// Cache statistics for a [`CompositeCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Number of layer edit bakes served from cache.
    pub edited_hits: u64,
    /// Number of layer edit bakes computed and cached.
    pub edited_misses: u64,
    /// Number of raster mask builds served from cache.
    pub mask_hits: u64,
    /// Number of raster mask builds computed and cached.
    pub mask_misses: u64,
    /// Number of isolated group composites served from cache.
    pub group_hits: u64,
    /// Number of isolated group composites computed and cached.
    pub group_misses: u64,
}

/// Digest-keyed cache for layer edit bakes, rasterized brush/lasso masks and
/// isolated group composites. Pass it to [`CompositeDocument::bake_with_cache`]
/// across frames; entries are reused while their digests are unchanged and
/// stale entries are simply never hit again.
#[derive(Clone, Debug, Default)]
pub struct CompositeCache {
    edited: HashMap<u64, RgbaImage>,
    masks: HashMap<u64, Vec<f32>>,
    groups: HashMap<u64, RgbaImage>,
    stats: CacheStats,
}

impl CompositeCache {
    /// Empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Current hit/miss statistics.
    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Number of cached edited layer images.
    pub fn edited_len(&self) -> usize {
        self.edited.len()
    }

    /// Number of cached raster masks.
    pub fn mask_len(&self) -> usize {
        self.masks.len()
    }

    /// Number of cached group composites.
    pub fn group_len(&self) -> usize {
        self.groups.len()
    }

    /// Clears cached images/masks and resets statistics.
    pub fn clear(&mut self) {
        self.edited.clear();
        self.masks.clear();
        self.groups.clear();
        self.stats = CacheStats::default();
    }
}

/// Multi-layer image document. `layers[0]` is the bottom/base layer; later
/// layers are composited on top in order. The output canvas size is the
/// cropped size of `layers[0]`. Layers referencing a valid group index are
/// composited in isolation as a group (at the position of the group's first
/// member) and then blended onto the main canvas with the group's settings.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct CompositeDocument {
    /// Layers bottom-to-top (`layers[0]` defines the canvas size).
    pub layers: Vec<CompositeLayer>,
    /// Isolated layer groups referenced by `CompositeLayer::group`.
    pub groups: Vec<LayerGroup>,
}

impl CompositeDocument {
    /// Maximum layer count.
    pub const MAX_LAYERS: usize = MAX_LAYERS;
    /// Maximum group count.
    pub const MAX_GROUPS: usize = MAX_GROUPS;

    /// Empty document.
    pub fn new() -> Self {
        Self::default()
    }

    /// Document with a single base layer.
    pub fn single(name: impl Into<String>, source: RgbaImage) -> Self {
        Self {
            layers: vec![CompositeLayer::new(name, source)],
            groups: Vec::new(),
        }
    }

    /// Appends a visible layer on top, returning its index.
    pub fn add_layer(
        &mut self,
        name: impl Into<String>,
        source: RgbaImage,
    ) -> Result<usize, MediaError> {
        if self.layers.len() >= Self::MAX_LAYERS {
            return Err(MediaError::InvalidEdit(format!(
                "layer limit reached ({})",
                Self::MAX_LAYERS
            )));
        }
        self.layers.push(CompositeLayer::new(name, source));
        Ok(self.layers.len() - 1)
    }

    /// Removes layer `index`; the last remaining layer cannot be removed.
    pub fn remove_layer(&mut self, index: usize) -> Result<CompositeLayer, MediaError> {
        if index >= self.layers.len() {
            return Err(MediaError::InvalidEdit(format!(
                "layer index {index} out of range ({})",
                self.layers.len()
            )));
        }
        if self.layers.len() <= 1 {
            return Err(MediaError::InvalidEdit(
                "cannot remove the last layer".to_owned(),
            ));
        }
        Ok(self.layers.remove(index))
    }

    /// Moves a layer from `from` to `to` (bottom-to-top indices).
    pub fn move_layer(&mut self, from: usize, to: usize) -> Result<(), MediaError> {
        let len = self.layers.len();
        if from >= len || to >= len {
            return Err(MediaError::InvalidEdit(format!(
                "layer move {from}->{to} out of range ({len})"
            )));
        }
        let layer = self.layers.remove(from);
        self.layers.insert(to, layer);
        Ok(())
    }

    /// Adds a new group, returning its index.
    pub fn add_group(&mut self, name: impl Into<String>) -> Result<usize, MediaError> {
        if self.groups.len() >= Self::MAX_GROUPS {
            return Err(MediaError::InvalidEdit(format!(
                "group limit reached ({})",
                Self::MAX_GROUPS
            )));
        }
        self.groups.push(LayerGroup::new(name));
        Ok(self.groups.len() - 1)
    }

    /// Removes group `index`; member layers become ungrouped and higher group
    /// indices are shifted down.
    pub fn remove_group(&mut self, index: usize) -> Result<LayerGroup, MediaError> {
        if index >= self.groups.len() {
            return Err(MediaError::InvalidEdit(format!(
                "group index {index} out of range ({})",
                self.groups.len()
            )));
        }
        let removed = self.groups.remove(index);
        for layer in &mut self.layers {
            layer.group = match layer.group {
                Some(group) if group == index => None,
                Some(group) if group > index => Some(group - 1),
                other => other,
            };
        }
        Ok(removed)
    }

    /// Assigns layer `layer` to group `group` (or `None` to ungroup).
    pub fn assign_layer_to_group(
        &mut self,
        layer: usize,
        group: Option<usize>,
    ) -> Result<(), MediaError> {
        let Some(entry) = self.layers.get_mut(layer) else {
            return Err(MediaError::InvalidEdit(format!(
                "layer index {layer} out of range ({})",
                self.layers.len()
            )));
        };
        if let Some(group) = group {
            if group >= self.groups.len() {
                return Err(MediaError::InvalidEdit(format!(
                    "group index {group} out of range ({})",
                    self.groups.len()
                )));
            }
        }
        entry.group = group;
        Ok(())
    }

    /// Composite canvas size (cropped size of the bottom layer), or `None`
    /// for an empty document.
    pub fn canvas_size(&self) -> Option<(u32, u32)> {
        self.layers.first().map(CompositeLayer::cropped_size)
    }

    /// Composites all visible layers and groups bottom-to-top with per-layer
    /// opacity, blend mode, placement and mask. Uses a temporary cache.
    pub fn bake(&self) -> Result<RgbaImage, MediaError> {
        let mut cache = CompositeCache::new();
        self.bake_with_cache(&mut cache)
    }

    /// Composites all visible layers and groups using `cache` for layer edit
    /// bakes, brush/lasso mask rasters and isolated group composites.
    pub fn bake_with_cache(&self, cache: &mut CompositeCache) -> Result<RgbaImage, MediaError> {
        let Some((canvas_w, canvas_h)) = self.canvas_size() else {
            return Err(MediaError::InvalidEdit(
                "composite document has no layers".to_owned(),
            ));
        };
        let count = (canvas_w as usize) * (canvas_h as usize);
        let mut main = vec![[0.0f32; 4]; count];
        let mut processed_groups = vec![false; self.groups.len()];
        for layer in &self.layers {
            if let Some(group_index) = layer.group.filter(|index| *index < self.groups.len()) {
                if processed_groups[group_index] {
                    continue;
                }
                processed_groups[group_index] = true;
                let group = self.groups[group_index].clamped();
                if !group.visible || group.opacity <= 0.0 {
                    continue;
                }
                let members: Vec<&CompositeLayer> = self
                    .layers
                    .iter()
                    .filter(|member| member.group == Some(group_index))
                    .collect();
                if members.is_empty() {
                    continue;
                }
                let group_image =
                    self.group_composite_cached(&members, canvas_w, canvas_h, cache)?;
                let group_mask = group.mask.clamped();
                let mask_raster = raster_for_mask(&group_mask, canvas_w, canvas_h, cache);
                for y in 0..canvas_h {
                    let ny = (y as f32 + 0.5) / canvas_h as f32;
                    for x in 0..canvas_w {
                        let index = (y as usize) * (canvas_w as usize) + x as usize;
                        let pixel = group_image.pixel(x, y);
                        let alpha = f32::from(pixel[3]) / 255.0;
                        if alpha <= 0.0 {
                            continue;
                        }
                        let mask_factor = match mask_raster.as_deref() {
                            Some(buffer) => buffer[index],
                            None => {
                                let nx = (x as f32 + 0.5) / canvas_w as f32;
                                group_mask.factor_at(nx, ny)
                            }
                        };
                        let effective_alpha = alpha * group.opacity * mask_factor;
                        if effective_alpha <= 0.0 {
                            continue;
                        }
                        let source_rgb = [
                            f32::from(pixel[0]) / 255.0,
                            f32::from(pixel[1]) / 255.0,
                            f32::from(pixel[2]) / 255.0,
                        ];
                        main[index] =
                            composite_pixel(main[index], source_rgb, effective_alpha, group.blend);
                    }
                }
                continue;
            }
            if !layer.visible || !layer.opacity.is_finite() || layer.opacity <= 0.0 {
                continue;
            }
            composite_layer_cached(&mut main, canvas_w, canvas_h, layer, cache)?;
        }
        premultiplied_to_image(&main, canvas_w, canvas_h)
    }

    fn group_composite_cached(
        &self,
        members: &[&CompositeLayer],
        canvas_w: u32,
        canvas_h: u32,
        cache: &mut CompositeCache,
    ) -> Result<RgbaImage, MediaError> {
        let mut key = 0xcbf2_9ce4_8422_2325u64;
        mix_u32(&mut key, canvas_w);
        mix_u32(&mut key, canvas_h);
        mix_u32(&mut key, members.len() as u32);
        for member in members {
            let digest = member.render_digest();
            mix_u32(&mut key, (digest & 0xffff_ffff) as u32);
            mix_u32(&mut key, (digest >> 32) as u32);
        }
        if let Some(image) = cache.groups.get(&key) {
            cache.stats.group_hits += 1;
            return Ok(image.clone());
        }
        cache.stats.group_misses += 1;
        let count = (canvas_w as usize) * (canvas_h as usize);
        let mut isolated = vec![[0.0f32; 4]; count];
        for member in members {
            if !member.visible || !member.opacity.is_finite() || member.opacity <= 0.0 {
                continue;
            }
            composite_layer_cached(&mut isolated, canvas_w, canvas_h, member, cache)?;
        }
        let image = premultiplied_to_image(&isolated, canvas_w, canvas_h)?;
        if cache.groups.len() >= MAX_GROUP_CACHE {
            cache.groups.clear();
        }
        cache.groups.insert(key, image.clone());
        Ok(image)
    }
}

fn composite_layer_cached(
    canvas: &mut [[f32; 4]],
    canvas_w: u32,
    canvas_h: u32,
    layer: &CompositeLayer,
    cache: &mut CompositeCache,
) -> Result<(), MediaError> {
    let edit_key = layer.edit_digest();
    let edited = if let Some(image) = cache.edited.get(&edit_key) {
        cache.stats.edited_hits += 1;
        image.clone()
    } else {
        cache.stats.edited_misses += 1;
        let image = layer.bake_edits()?;
        if cache.edited.len() >= MAX_EDITED_CACHE {
            cache.edited.clear();
        }
        cache.edited.insert(edit_key, image.clone());
        image
    };
    let mask = layer.mask.clamped();
    let mask_raster = raster_for_mask(&mask, canvas_w, canvas_h, cache);
    let placement = layer.placement.clamped();
    let opacity = layer.opacity.clamp(0.0, 1.0);
    let (lw, lh) = (edited.width.max(1) as f32, edited.height.max(1) as f32);
    let (cwf, chf) = (canvas_w as f32, canvas_h as f32);
    let (target_w, target_h) = match placement.fit {
        LayerFit::Contain => {
            let fit = (cwf / lw).min(chf / lh) * placement.scale;
            (lw * fit, lh * fit)
        }
        LayerFit::Stretch => (cwf * placement.scale, chf * placement.scale),
    };
    let tw = target_w.round().clamp(1.0, 8192.0) as u32;
    let th = target_h.round().clamp(1.0, 8192.0) as u32;
    let scaled = if tw == edited.width && th == edited.height {
        edited
    } else {
        edited.resize_bilinear(tw, th)?
    };
    let offset_x = ((cwf - tw as f32) * 0.5 + placement.offset_x * cwf).round() as i64;
    let offset_y = ((chf - th as f32) * 0.5 + placement.offset_y * chf).round() as i64;
    let start_x = (-offset_x).max(0) as u32;
    let start_y = (-offset_y).max(0) as u32;
    let end_x = (canvas_w as i64 - offset_x).clamp(0, tw as i64) as u32;
    let end_y = (canvas_h as i64 - offset_y).clamp(0, th as i64) as u32;
    for sy in start_y..end_y {
        let cy = offset_y + sy as i64;
        if cy < 0 || cy >= canvas_h as i64 {
            continue;
        }
        let ny = (cy as f32 + 0.5) / chf;
        for sx in start_x..end_x {
            let cx = offset_x + sx as i64;
            if cx < 0 || cx >= canvas_w as i64 {
                continue;
            }
            let source = scaled.pixel(sx, sy);
            let source_alpha = f32::from(source[3]) / 255.0;
            if source_alpha <= 0.0 {
                continue;
            }
            let index = (cy as usize) * (canvas_w as usize) + cx as usize;
            let mask_factor = match mask_raster.as_deref() {
                Some(buffer) => buffer[index],
                None => {
                    let nx = (cx as f32 + 0.5) / cwf;
                    mask.factor_at(nx, ny)
                }
            };
            let alpha = source_alpha * opacity * mask_factor;
            if alpha <= 0.0 {
                continue;
            }
            let source_rgb = [
                f32::from(source[0]) / 255.0,
                f32::from(source[1]) / 255.0,
                f32::from(source[2]) / 255.0,
            ];
            canvas[index] = composite_pixel(canvas[index], source_rgb, alpha, layer.blend);
        }
    }
    Ok(())
}

fn raster_for_mask(
    mask: &LayerMask,
    width: u32,
    height: u32,
    cache: &mut CompositeCache,
) -> Option<Vec<f32>> {
    if !mask.needs_raster() {
        return None;
    }
    let mut key = mask.digest();
    mix_u32(&mut key, width);
    mix_u32(&mut key, height);
    if let Some(buffer) = cache.masks.get(&key) {
        cache.stats.mask_hits += 1;
        return Some(buffer.clone());
    }
    cache.stats.mask_misses += 1;
    let buffer = mask.rasterize(width, height);
    if cache.masks.len() >= MAX_MASK_CACHE {
        cache.masks.clear();
    }
    cache.masks.insert(key, buffer.clone());
    Some(buffer)
}

fn premultiplied_to_image(
    canvas: &[[f32; 4]],
    width: u32,
    height: u32,
) -> Result<RgbaImage, MediaError> {
    let mut pixels = Vec::with_capacity(canvas.len() * 4);
    for pixel in canvas {
        let alpha = pixel[3].clamp(0.0, 1.0);
        let inv = if alpha > 0.00001 { 1.0 / alpha } else { 0.0 };
        pixels.push(to_u8(pixel[0] * inv));
        pixels.push(to_u8(pixel[1] * inv));
        pixels.push(to_u8(pixel[2] * inv));
        pixels.push(to_u8(alpha));
    }
    RgbaImage::new(width, height, pixels)
}

fn composite_pixel(
    backdrop: [f32; 4],
    source_rgb: [f32; 3],
    source_alpha: f32,
    blend: BlendMode,
) -> [f32; 4] {
    let backdrop_alpha = backdrop[3].clamp(0.0, 1.0);
    if source_alpha <= 0.0 {
        return backdrop;
    }
    let backdrop_rgb = if backdrop_alpha > 0.00001 {
        [
            backdrop[0] / backdrop_alpha,
            backdrop[1] / backdrop_alpha,
            backdrop[2] / backdrop_alpha,
        ]
    } else {
        [0.0; 3]
    };
    let blended = blend.blend(backdrop_rgb, source_rgb);
    let mut out = [0.0f32; 4];
    for channel in 0..3 {
        let effective =
            (1.0 - backdrop_alpha) * source_rgb[channel] + backdrop_alpha * blended[channel];
        out[channel] = source_alpha * effective + (1.0 - source_alpha) * backdrop[channel];
    }
    out[3] = source_alpha + backdrop_alpha * (1.0 - source_alpha);
    out
}

fn gradient(start: f32, end: f32, t: f32) -> f32 {
    if (end - start).abs() <= 0.0001 {
        if t >= start {
            1.0
        } else {
            0.0
        }
    } else if start < end {
        smoothstep(start, end, t)
    } else {
        1.0 - smoothstep(end, start, t)
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn clamp_points(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    if points.is_empty() {
        return Vec::new();
    }
    let stride = points.len().div_ceil(MAX_MASK_POINTS).max(1);
    points
        .iter()
        .step_by(stride)
        .take(MAX_MASK_POINTS)
        .map(|point| {
            [
                clamp_or(point[0], 0.0, 1.0, 0.0),
                clamp_or(point[1], 0.0, 1.0, 0.0),
            ]
        })
        .collect()
}

fn point_segment_distance(px: f32, py: f32, a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length_sq = dx * dx + dy * dy;
    if length_sq <= 1.0e-8 {
        return ((px - a[0]).powi(2) + (py - a[1]).powi(2)).sqrt();
    }
    let t = (((px - a[0]) * dx + (py - a[1]) * dy) / length_sq).clamp(0.0, 1.0);
    let cx = a[0] + dx * t;
    let cy = a[1] + dy * t;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

fn brush_coverage(distance: f32, radius: f32, softness: f32) -> f32 {
    let softness = softness.clamp(0.0, 1.0);
    if softness <= 0.0001 {
        return 1.0 - smoothstep((radius - 0.5).max(0.0), radius + 0.5, distance);
    }
    let inner = radius * (1.0 - softness);
    let outer = radius.max(inner + 0.001);
    1.0 - smoothstep(inner, outer, distance)
}

fn polyline_coverage(nx: f32, ny: f32, points: &[[f32; 2]], radius: f32, softness: f32) -> f32 {
    if points.is_empty() {
        return 0.0;
    }
    let radius = radius.clamp(0.001, 1.0);
    let mut best = f32::INFINITY;
    if points.len() == 1 {
        best = point_segment_distance(nx, ny, points[0], points[0]);
    } else {
        for pair in points.windows(2) {
            best = best.min(point_segment_distance(nx, ny, pair[0], pair[1]));
        }
    }
    brush_coverage(best, radius, softness)
}

fn point_in_polygon(px: f32, py: f32, points: &[[f32; 2]]) -> bool {
    let mut inside = false;
    let len = points.len();
    if len < 3 {
        return false;
    }
    let mut j = len - 1;
    for i in 0..len {
        let (xi, yi) = (points[i][0], points[i][1]);
        let (xj, yj) = (points[j][0], points[j][1]);
        let intersects = ((yi > py) != (yj > py))
            && (px < (xj - xi) * (py - yi) / (yj - yi + f32::EPSILON) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn polygon_distance(px: f32, py: f32, points: &[[f32; 2]]) -> f32 {
    let mut best = f32::INFINITY;
    let len = points.len();
    for i in 0..len {
        let a = points[i];
        let b = points[(i + 1) % len];
        best = best.min(point_segment_distance(px, py, a, b));
    }
    best
}

fn lasso_coverage(nx: f32, ny: f32, points: &[[f32; 2]], feather: f32) -> f32 {
    if points.len() < 3 {
        return 0.0;
    }
    let inside = point_in_polygon(nx, ny, points);
    let feather = feather.clamp(0.0, 1.0);
    if feather <= 0.0001 {
        return if inside { 1.0 } else { 0.0 };
    }
    let distance = polygon_distance(nx, ny, points);
    let t = (0.5 + 0.5 * distance / feather).clamp(0.0, 1.0);
    if inside {
        t
    } else {
        1.0 - t
    }
}

fn blend_tag(mode: BlendMode) -> u32 {
    match mode {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
        BlendMode::Screen => 2,
        BlendMode::Overlay => 3,
        BlendMode::Darken => 4,
        BlendMode::Lighten => 5,
        BlendMode::Add => 6,
    }
}

fn mix_effect(state: &mut u64, kind: crate::effects::EffectKind) {
    use crate::effects::EffectKind;
    let (tag, values): (u32, [f32; 2]) = match kind {
        EffectKind::Brightness { amount } => (0, [amount, 0.0]),
        EffectKind::Contrast { amount } => (1, [amount, 0.0]),
        EffectKind::Saturation { amount } => (2, [amount, 0.0]),
        EffectKind::HueShift { degrees } => (3, [degrees, 0.0]),
        EffectKind::Blur { radius_px } => (4, [radius_px, 0.0]),
        EffectKind::Tint { hue_deg, strength } => (5, [hue_deg, strength]),
        EffectKind::Vignette { strength, radius } => (6, [strength, radius]),
        EffectKind::Grain { amount } => (7, [amount, 0.0]),
    };
    mix_u32(state, tag);
    mix_f32(state, values[0]);
    mix_f32(state, values[1]);
}

fn mix_u32(state: &mut u64, value: u32) {
    for byte in value.to_le_bytes() {
        *state ^= u64::from(byte);
        *state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn mix_f32(state: &mut u64, value: f32) {
    mix_u32(state, value.to_bits());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::{CropRect, EffectKind};

    fn solid(width: u32, height: u32, color: [u8; 4]) -> RgbaImage {
        RgbaImage::filled(width, height, color).unwrap()
    }

    #[test]
    fn single_layer_bake_is_pixel_identical() {
        let source = RgbaImage::new(
            3,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255, 128, 64, 32, 255,
                10, 20, 30, 255,
            ],
        )
        .unwrap();
        let doc = CompositeDocument::single("base", source.clone());
        assert_eq!(doc.canvas_size(), Some((3, 2)));
        assert_eq!(doc.bake().unwrap(), source);
    }

    #[test]
    fn blend_modes_match_reference_formulas() {
        let backdrop = [0.5, 0.25, 0.8];
        let source = [0.4, 0.75, 0.5];
        let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1.0e-6);
        assert!(close(BlendMode::Normal.blend(backdrop, source), source));
        assert!(close(
            BlendMode::Multiply.blend(backdrop, source),
            [0.2, 0.1875, 0.4]
        ));
        assert!(close(
            BlendMode::Screen.blend(backdrop, source),
            [0.7, 0.8125, 0.9]
        ));
        assert!(close(
            BlendMode::Overlay.blend([0.4, 0.6, 0.5], [0.5, 0.5, 0.5]),
            [0.4, 0.6, 0.5]
        ));
        assert!(close(
            BlendMode::Darken.blend(backdrop, source),
            [0.4, 0.25, 0.5]
        ));
        assert!(close(
            BlendMode::Lighten.blend(backdrop, source),
            [0.5, 0.75, 0.8]
        ));
        assert!(close(
            BlendMode::Add.blend(backdrop, source),
            [0.9, 1.0, 1.0]
        ));
    }

    #[test]
    fn multi_layer_order_opacity_blend_and_visibility() {
        let base = solid(4, 4, [100, 80, 60, 255]);
        let top = solid(4, 4, [220, 200, 180, 255]);
        let mut doc = CompositeDocument::single("base", base.clone());
        doc.add_layer("top", top.clone()).unwrap();
        let normal = doc.bake().unwrap();
        assert_eq!(normal.pixel(0, 0), [220, 200, 180, 255]);
        doc.layers[1].opacity = 0.5;
        let half = doc.bake().unwrap();
        let p = half.pixel(1, 1);
        assert!((i32::from(p[0]) - 160).abs() <= 2, "p={p:?}");
        assert!((i32::from(p[1]) - 140).abs() <= 2, "p={p:?}");
        assert!((i32::from(p[2]) - 120).abs() <= 2, "p={p:?}");
        doc.layers[1].opacity = 1.0;
        doc.layers[1].blend = BlendMode::Multiply;
        let mult = doc.bake().unwrap().pixel(0, 0);
        assert!((i32::from(mult[0]) - 86).abs() <= 2, "mult={mult:?}");
        doc.layers[1].blend = BlendMode::Screen;
        let screen = doc.bake().unwrap().pixel(0, 0);
        assert!(screen[0] > 220 && screen[0] < 240, "screen={screen:?}");
        doc.layers[1].visible = false;
        assert_eq!(doc.bake().unwrap(), base);
        doc.layers[1].visible = true;
        doc.layers[1].blend = BlendMode::Normal;
        doc.move_layer(1, 0).unwrap();
        assert_eq!(doc.bake().unwrap().pixel(0, 0), base.pixel(0, 0));
    }

    #[test]
    fn layers_use_their_own_crop_effects_and_limits() {
        let base = solid(8, 8, [10, 20, 30, 255]);
        let mut doc = CompositeDocument::single("base", base);
        doc.layers[0].edits.crop = CropRect {
            x: 0.5,
            y: 0.5,
            width: 0.5,
            height: 0.5,
        };
        assert_eq!(doc.canvas_size(), Some((4, 4)));
        let top = solid(4, 4, [200, 100, 50, 255]);
        let index = doc.add_layer("top", top).unwrap();
        doc.layers[index]
            .edits
            .add_effect(EffectKind::Brightness { amount: -0.5 })
            .unwrap();
        let baked = doc.bake().unwrap();
        assert_eq!((baked.width, baked.height), (4, 4));
        let p = baked.pixel(0, 0);
        assert!(p[0] > 60 && p[0] < 95, "brightness effect applied: {p:?}");
        while doc.layers.len() < CompositeDocument::MAX_LAYERS {
            doc.add_layer("extra", solid(2, 2, [1, 2, 3, 255])).unwrap();
        }
        assert!(matches!(
            doc.add_layer("overflow", solid(2, 2, [1, 2, 3, 255])),
            Err(MediaError::InvalidEdit(_))
        ));
        let mut single = CompositeDocument::single("only", solid(2, 2, [1, 2, 3, 255]));
        assert!(matches!(
            single.remove_layer(0),
            Err(MediaError::InvalidEdit(_))
        ));
    }

    #[test]
    fn placement_contain_scale_and_offsets() {
        let base = solid(8, 8, [0, 0, 0, 255]);
        let top = solid(2, 2, [255, 255, 255, 255]);
        let mut doc = CompositeDocument::single("base", base);
        doc.add_layer("top", top).unwrap();
        assert_eq!(doc.bake().unwrap().pixel(0, 0), [255, 255, 255, 255]);
        doc.layers[1].placement.scale = 0.5;
        let baked = doc.bake().unwrap();
        assert_eq!(baked.pixel(4, 4), [255, 255, 255, 255]);
        assert_eq!(baked.pixel(0, 0), [0, 0, 0, 255]);
        doc.layers[1].placement.offset_x = 0.4;
        let baked = doc.bake().unwrap();
        assert_eq!(baked.pixel(0, 4), [0, 0, 0, 255]);
        assert_eq!(baked.pixel(7, 4), [255, 255, 255, 255]);
        doc.layers[1].placement = LayerPlacement {
            fit: LayerFit::Stretch,
            ..LayerPlacement::default()
        };
        assert_eq!(doc.bake().unwrap().pixel(0, 0), [255, 255, 255, 255]);
    }

    #[test]
    fn linear_and_radial_masks_with_invert() {
        let base = solid(16, 16, [0, 0, 0, 255]);
        let top = solid(16, 16, [255, 255, 255, 255]);
        let mut doc = CompositeDocument::single("base", base);
        doc.add_layer("top", top).unwrap();
        doc.layers[1].mask.kind = MaskKind::Linear {
            angle_deg: 0.0,
            start: 0.1,
            end: 0.9,
        };
        let baked = doc.bake().unwrap();
        assert!(
            baked.pixel(0, 8)[0] < 30,
            "left hidden: {:?}",
            baked.pixel(0, 8)
        );
        assert!(
            baked.pixel(15, 8)[0] > 225,
            "right visible: {:?}",
            baked.pixel(15, 8)
        );
        let mid = baked.pixel(8, 8)[0];
        assert!(mid > 50 && mid < 220, "middle blended: {mid}");
        doc.layers[1].mask.invert = true;
        let inverted = doc.bake().unwrap();
        assert!(inverted.pixel(0, 8)[0] > 225);
        assert!(inverted.pixel(15, 8)[0] < 30);
        doc.layers[1].mask = LayerMask {
            kind: MaskKind::Radial {
                center_x: 0.5,
                center_y: 0.5,
                radius_x: 0.3,
                radius_y: 0.3,
                feather: 0.2,
            },
            invert: false,
        };
        let radial = doc.bake().unwrap();
        assert_eq!(radial.pixel(8, 8), [255, 255, 255, 255]);
        assert_eq!(radial.pixel(0, 0), [0, 0, 0, 255]);
        assert_eq!(LayerMask::none().factor_at(0.2, 0.2), 1.0);
        let hard = LayerMask {
            kind: MaskKind::Radial {
                center_x: 0.5,
                center_y: 0.5,
                radius_x: 0.25,
                radius_y: 0.25,
                feather: 0.0,
            },
            invert: false,
        };
        assert_eq!(hard.factor_at(0.5, 0.5), 1.0);
        assert_eq!(hard.factor_at(0.0, 0.0), 0.0);
        assert!((0.0..=1.0).contains(&hard.factor_at(0.3, 0.3)));
        let bad = MaskKind::Radial {
            center_x: f32::NAN,
            center_y: 4.0,
            radius_x: -1.0,
            radius_y: 99.0,
            feather: 9.0,
        }
        .clamped();
        assert_eq!(
            bad,
            MaskKind::Radial {
                center_x: 0.5,
                center_y: 1.0,
                radius_x: 0.05,
                radius_y: 2.0,
                feather: 1.0,
            }
        );
    }

    #[test]
    fn brush_mask_paints_and_erases_strokes() {
        let base = solid(32, 32, [0, 0, 0, 255]);
        let top = solid(32, 32, [255, 255, 255, 255]);
        let mut doc = CompositeDocument::single("base", base);
        doc.add_layer("top", top).unwrap();
        doc.layers[1].mask = LayerMask {
            kind: MaskKind::Brush {
                strokes: vec![MaskStroke {
                    points: vec![[0.25, 0.5], [0.75, 0.5]],
                    radius: 0.12,
                    softness: 0.0,
                    erase: false,
                }],
            },
            invert: false,
        };
        let baked = doc.bake().unwrap();
        assert_eq!(baked.pixel(16, 16), [255, 255, 255, 255]);
        assert_eq!(baked.pixel(16, 2), [0, 0, 0, 255]);
        if let MaskKind::Brush { strokes } = &mut doc.layers[1].mask.kind {
            strokes.push(MaskStroke {
                points: vec![[0.5, 0.5]],
                radius: 0.1,
                softness: 0.0,
                erase: true,
            });
        }
        let erased = doc.bake().unwrap();
        assert_eq!(erased.pixel(16, 16), [0, 0, 0, 255]);
        assert_eq!(erased.pixel(7, 16), [255, 255, 255, 255]);
        doc.layers[1].mask.invert = true;
        let inverted = doc.bake().unwrap();
        assert_eq!(inverted.pixel(16, 16), [255, 255, 255, 255]);
        assert_eq!(inverted.pixel(16, 2), [255, 255, 255, 255]);
        let huge = MaskKind::Brush {
            strokes: (0..100)
                .map(|i| MaskStroke {
                    points: (0..400)
                        .map(|p| [i as f32 / 100.0, p as f32 / 400.0])
                        .collect(),
                    radius: 99.0,
                    softness: -5.0,
                    erase: false,
                })
                .collect(),
        }
        .clamped();
        if let MaskKind::Brush { strokes } = huge {
            assert_eq!(strokes.len(), MAX_BRUSH_STROKES);
            assert!(strokes.iter().all(|s| s.points.len() <= MAX_MASK_POINTS));
            assert_eq!(strokes[0].radius, 0.5);
            assert_eq!(strokes[0].softness, 0.0);
        } else {
            panic!("expected brush");
        }
    }

    #[test]
    fn lasso_mask_fills_polygon_with_feather_and_invert() {
        let base = solid(32, 32, [0, 0, 0, 255]);
        let top = solid(32, 32, [255, 255, 255, 255]);
        let mut doc = CompositeDocument::single("base", base);
        doc.add_layer("top", top).unwrap();
        let square = vec![[0.25, 0.25], [0.75, 0.25], [0.75, 0.75], [0.25, 0.75]];
        doc.layers[1].mask = LayerMask {
            kind: MaskKind::Lasso {
                points: square.clone(),
                feather: 0.0,
            },
            invert: false,
        };
        let baked = doc.bake().unwrap();
        assert_eq!(baked.pixel(16, 16), [255, 255, 255, 255]);
        assert_eq!(baked.pixel(2, 2), [0, 0, 0, 255]);
        doc.layers[1].mask.kind = MaskKind::Lasso {
            points: square.clone(),
            feather: 0.25,
        };
        let soft = doc.bake().unwrap();
        assert!(
            soft.pixel(16, 16)[0] > 235,
            "soft centre: {:?}",
            soft.pixel(16, 16)
        );
        assert_eq!(soft.pixel(0, 0), [0, 0, 0, 255]);
        let edge = soft.pixel(8, 16)[0];
        assert!(edge > 10 && edge < 245, "feathered edge={edge}");
        doc.layers[1].mask.invert = true;
        let inverted = doc.bake().unwrap();
        assert!(
            inverted.pixel(16, 16)[0] < 20,
            "inverted centre: {:?}",
            inverted.pixel(16, 16)
        );
        assert_eq!(inverted.pixel(1, 1), [255, 255, 255, 255]);
        doc.layers[1].mask = LayerMask {
            kind: MaskKind::Lasso {
                points: vec![[0.1, 0.1], [0.2, 0.2]],
                feather: 0.1,
            },
            invert: false,
        };
        assert_eq!(doc.bake().unwrap(), solid(32, 32, [0, 0, 0, 255]));
        assert!(doc.layers[1].mask.needs_raster());
    }

    #[test]
    fn groups_composite_in_isolation_and_keep_cache_hits() {
        let base = solid(8, 8, [200, 100, 50, 255]);
        let top = solid(8, 8, [128, 128, 128, 255]);
        let mut doc = CompositeDocument::single("base", base);
        doc.add_layer("top", top).unwrap();
        let group = doc.add_group("G").unwrap();
        doc.assign_layer_to_group(1, Some(group)).unwrap();
        doc.groups[group].opacity = 0.5;
        let mixed = doc.bake().unwrap().pixel(0, 0);
        assert!((i32::from(mixed[0]) - 164).abs() <= 2, "mixed={mixed:?}");
        assert!((i32::from(mixed[2]) - 89).abs() <= 2, "mixed={mixed:?}");
        doc.groups[group].opacity = 1.0;
        doc.groups[group].blend = BlendMode::Multiply;
        let multiplied = doc.bake().unwrap().pixel(0, 0);
        assert!(
            (i32::from(multiplied[0]) - 100).abs() <= 3,
            "group multiply={multiplied:?}"
        );
        assert!(multiplied[2] < 35, "group multiply={multiplied:?}");
        doc.groups[group].visible = false;
        assert_eq!(doc.bake().unwrap(), solid(8, 8, [200, 100, 50, 255]));
        doc.groups[group].visible = true;
        doc.groups[group].blend = BlendMode::Normal;
        doc.groups[group].mask = LayerMask {
            kind: MaskKind::Linear {
                angle_deg: 0.0,
                start: 0.1,
                end: 0.2,
            },
            invert: false,
        };
        let masked = doc.bake().unwrap();
        assert_eq!(masked.pixel(0, 0)[0], 200, "group mask hides left");
        assert_eq!(masked.pixel(7, 0)[0], 128, "group mask shows right");
        let mut cache = CompositeCache::new();
        doc.groups[group].mask = LayerMask::none();
        doc.bake_with_cache(&mut cache).unwrap();
        let first = cache.stats();
        assert_eq!(first.edited_misses, 2);
        assert_eq!(first.group_misses, 1);
        doc.bake_with_cache(&mut cache).unwrap();
        let second = cache.stats();
        assert_eq!(
            second.edited_hits, 1,
            "base layer only; group composite is cached"
        );
        assert_eq!(second.group_hits, 1);
        doc.groups[group].opacity = 0.4;
        doc.bake_with_cache(&mut cache).unwrap();
        assert_eq!(cache.stats().group_hits, 2);
        doc.layers[1].opacity = 0.5;
        doc.bake_with_cache(&mut cache).unwrap();
        assert_eq!(cache.stats().group_misses, 2);
        doc.remove_group(group).unwrap();
        assert_eq!(doc.layers[1].group, None);
        assert_eq!(doc.groups.len(), 0);
        // After ungrouping the brush/lasso raster cache hits on repeat bakes.
        doc.layers[1].mask.kind = MaskKind::Brush {
            strokes: vec![MaskStroke {
                points: vec![[0.5, 0.5]],
                radius: 0.2,
                softness: 0.5,
                erase: false,
            }],
        };
        doc.bake_with_cache(&mut cache).unwrap();
        doc.bake_with_cache(&mut cache).unwrap();
        assert!(cache.stats().mask_hits >= 1);
        assert!(matches!(
            doc.assign_layer_to_group(1, Some(0)),
            Err(MediaError::InvalidEdit(_))
        ));
    }

    #[test]
    fn cache_reuses_unchanged_layers_after_editing_one() {
        let base = solid(8, 8, [10, 20, 30, 255]);
        let top = solid(8, 8, [40, 50, 60, 255]);
        let mut doc = CompositeDocument::single("base", base);
        doc.add_layer("top", top).unwrap();
        let mut cache = CompositeCache::new();
        doc.bake_with_cache(&mut cache).unwrap();
        assert_eq!(cache.stats().edited_misses, 2);
        doc.bake_with_cache(&mut cache).unwrap();
        assert_eq!(cache.stats().edited_hits, 2);
        assert_eq!(cache.edited_len(), 2);
        doc.layers[1]
            .edits
            .add_effect(EffectKind::Grain { amount: 0.1 })
            .unwrap();
        doc.bake_with_cache(&mut cache).unwrap();
        assert_eq!(cache.stats().edited_hits, 3);
        assert_eq!(cache.stats().edited_misses, 3);
        cache.clear();
        assert_eq!(cache.stats(), CacheStats::default());
        assert_eq!(cache.edited_len(), 0);
    }
}
