//! Brush strokes, mask kinds and `LayerMask`.
//!
//! Split out of `layers.rs` in round 107; same code, own module.

use super::*;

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

pub(super) fn default_brush_radius() -> f32 {
    0.08
}

pub(super) fn default_brush_softness() -> f32 {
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
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MaskKind {
    /// No mask (full visibility).
    #[default]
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

pub(super) fn default_linear_start() -> f32 {
    0.35
}

pub(super) fn default_linear_end() -> f32 {
    0.65
}

pub(super) fn default_half() -> f32 {
    0.5
}

pub(super) fn default_radial_radius() -> f32 {
    0.35
}

pub(super) fn default_feather() -> f32 {
    0.35
}

pub(super) fn default_lasso_feather() -> f32 {
    0.15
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
