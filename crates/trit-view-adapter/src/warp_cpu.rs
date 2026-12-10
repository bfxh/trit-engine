//! Forward rasterizer for the late warp, as a CPU golden reference.
//!
//! [`crate::warp::DepthWarp`] answers "where does this one pixel go". This module
//! answers "what does the whole frame look like afterwards", which is the only
//! way to see the two things a per-point formula cannot show:
//!
//! 1. **collisions** — two source pixels landing on one destination pixel;
//!    the nearer one *to the new camera* must win;
//! 2. **holes** — destination pixels nothing maps onto, split into border loss
//!    (content that left the frame) and interior disocclusion (background
//!    revealed behind a nearer surface).
//!
//! The intended use is a golden image: run this on the CPU for a known camera
//! delta, then diff the GPU pass against it. Small buffers only — this is a
//! correctness oracle, not a fast path.
//!
//! Conventions match [`crate::warp`]: NDC is `[-1, 1]` with `+Y` up, and pixel
//! `(x, y)` covers NDC `[(x + 0.5) / w * 2 - 1, 1 - (y + 0.5) / h * 2]`.
//! Depth is linear metres along the camera's `+Z`.

use crate::warp::DepthWarp;

/// Why a [`DepthFrame`] was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// Zero width or height.
    Empty,
    /// `color` or `depth` does not hold `width * height` entries.
    LengthMismatch {
        /// Pixels the buffer should hold.
        expected: usize,
        /// Colour entries supplied.
        color: usize,
        /// Depth entries supplied.
        depth: usize,
    },
}

impl core::fmt::Display for FrameError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FrameError::Empty => f.write_str("frame has zero width or height"),
            FrameError::LengthMismatch {
                expected,
                color,
                depth,
            } => write!(
                f,
                "frame needs {expected} pixels, got {color} colours and {depth} depths"
            ),
        }
    }
}

impl std::error::Error for FrameError {}

/// A rendered frame: RGBA colour plus linear depth, row-major.
#[derive(Clone, Debug, PartialEq)]
pub struct DepthFrame {
    width: u32,
    height: u32,
    color: Vec<[u8; 4]>,
    depth: Vec<f32>,
}

impl DepthFrame {
    /// Builds a frame after checking the buffer lengths.
    pub fn new(
        width: u32,
        height: u32,
        color: Vec<[u8; 4]>,
        depth: Vec<f32>,
    ) -> Result<Self, FrameError> {
        if width == 0 || height == 0 {
            return Err(FrameError::Empty);
        }
        let expected = width as usize * height as usize;
        if color.len() != expected || depth.len() != expected {
            return Err(FrameError::LengthMismatch {
                expected,
                color: color.len(),
                depth: depth.len(),
            });
        }
        Ok(Self {
            width,
            height,
            color,
            depth,
        })
    }

    /// Frame width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Frame height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Colour buffer, row-major.
    pub fn color(&self) -> &[[u8; 4]] {
        &self.color
    }

    /// Linear depth buffer in metres, row-major.
    pub fn depth(&self) -> &[f32] {
        &self.depth
    }

    fn index(&self, x: u32, y: u32) -> usize {
        y as usize * self.width as usize + x as usize
    }

    /// Nearest valid depth in the frame; `f32::INFINITY` when every pixel is
    /// invalid.
    pub fn min_depth_m(&self) -> f32 {
        self.depth
            .iter()
            .copied()
            .filter(|d| d.is_finite() && *d > 0.0)
            .fold(f32::INFINITY, f32::min)
    }

    /// NDC of the centre of pixel `(x, y)`.
    pub fn ndc_of_pixel(&self, x: u32, y: u32) -> [f32; 2] {
        [
            (x as f32 + 0.5) / self.width as f32 * 2.0 - 1.0,
            1.0 - (y as f32 + 0.5) / self.height as f32 * 2.0,
        ]
    }

    fn pixel_of_ndc(&self, ndc: [f32; 2]) -> Option<(u32, u32)> {
        let fx = (ndc[0] + 1.0) * 0.5 * self.width as f32;
        let fy = (1.0 - ndc[1]) * 0.5 * self.height as f32;
        if !(0.0..self.width as f32).contains(&fx) || !(0.0..self.height as f32).contains(&fy) {
            return None;
        }
        Some((fx as u32, fy as u32))
    }
}

/// Why a destination pixel has no source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hole {
    /// No hole.
    None,
    /// The pixel maps outside the old frame: content that was never rendered.
    Border,
    /// The pixel is inside the old frame but nothing visible there maps onto it:
    /// background revealed behind a nearer surface.
    Disocclusion,
}

/// Result of warping one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct WarpedFrame {
    width: u32,
    height: u32,
    color: Vec<[u8; 4]>,
    holes: Vec<Hole>,
    written: usize,
}

impl WarpedFrame {
    /// Destination width.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Destination height.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Warped colour; holes are left as `[0, 0, 0, 0]`.
    pub fn color(&self) -> &[[u8; 4]] {
        &self.color
    }

    /// Per-pixel hole classification, row-major.
    pub fn holes(&self) -> &[Hole] {
        &self.holes
    }

    /// Source pixels that landed inside the destination.
    pub fn written(&self) -> usize {
        self.written
    }

    /// Destination pixels with no source at all.
    pub fn hole_count(&self) -> usize {
        self.holes.iter().filter(|h| **h != Hole::None).count()
    }

    /// Border holes: content that left the frame.
    pub fn border_holes(&self) -> usize {
        self.holes.iter().filter(|h| **h == Hole::Border).count()
    }

    /// Interior holes: background revealed by a nearer surface.
    pub fn disocclusions(&self) -> usize {
        self.holes
            .iter()
            .filter(|h| **h == Hole::Disocclusion)
            .count()
    }

    /// Mutable colour buffer, for [`fill_holes`].
    pub(crate) fn color_mut(&mut self) -> &mut [[u8; 4]] {
        &mut self.color
    }

    /// Colour of pixel `(x, y)`.
    fn color_at(&self, x: u32, y: u32) -> [u8; 4] {
        self.color[(y as usize) * self.width as usize + x as usize]
    }

    /// Whether pixel `(x, y)` still has no content.
    fn is_hole(&self, x: u32, y: u32) -> bool {
        self.holes[(y as usize) * self.width as usize + x as usize] != Hole::None
    }
}

/// How to fill the holes a warp leaves behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoleFill {
    /// Replicate the nearest written pixel along the same row ("stretch").
    ///
    /// Cheap, no history, no extra memory — and visibly wrong on anything with
    /// structure: a 20 px hole becomes a 20 px-long smear of the pixel next to
    /// it. The point of measuring it is to know *how long* the smears are, which
    /// is what decides whether the trick is usable at a given guard band.
    RowStretch,
    /// Copy the previous warped frame at the same pixel.
    ///
    /// Costs one frame buffer and one frame of latency in the filled area: what
    /// goes into the hole is what was on screen one frame ago, which is correct
    /// for static content and wrong for anything moving.
    Temporal,
}

/// What a fill pass did, and how far it had to reach.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FillStats {
    /// Holes that got content.
    pub filled: usize,
    /// Holes that stayed empty (no donor available).
    pub unfilled: usize,
    /// Mean horizontal distance to the donor pixel, in pixels.
    pub donor_mean_px: f32,
    /// 95th percentile donor distance, pixels.
    pub donor_p95_px: u32,
    /// Longest donor distance, pixels.
    pub donor_max_px: u32,
    /// Filled pixels whose donor was farther than 8 px — the smears people see.
    pub long_stretches: usize,
    /// Filled pixels that came from the previous frame instead of this one.
    pub from_previous: usize,
}

/// Fills `frame`'s holes in place and reports how far the fill reached.
///
/// `previous` is required for [`HoleFill::Temporal`] and ignored otherwise. It
/// is the *previous warped frame in current screen space*, not the previous
/// source frame: filling from a frame that has not been re-projected would put
/// stale geometry back at the wrong place.
///
/// Donor distance counts only [`HoleFill::RowStretch`] donors; a temporal fill is
/// a different kind of wrong (one frame of history) and is reported separately.
pub fn fill_holes(
    frame: &mut WarpedFrame,
    policy: HoleFill,
    previous: Option<&WarpedFrame>,
) -> FillStats {
    let (width, height) = (frame.width, frame.height);
    let mut stats = FillStats::default();
    let mut distances: Vec<u32> = Vec::new();

    for y in 0..height {
        match policy {
            HoleFill::RowStretch => {
                // Two sweeps per row: nearest written pixel to the left and to
                // the right. Filled pixels never become donors, otherwise a
                // single source pixel would creep across the whole hole.
                let mut left: Vec<Option<u32>> = vec![None; width as usize];
                let mut last = None;
                for x in 0..width {
                    left[x as usize] = last;
                    if !frame.is_hole(x, y) {
                        last = Some(x);
                    }
                }
                let mut right = None;
                for x in (0..width).rev() {
                    let donor = match (left[x as usize], right) {
                        (Some(l), Some(r)) => {
                            if x - l <= r - x {
                                Some(l)
                            } else {
                                Some(r)
                            }
                        }
                        (Some(l), None) => Some(l),
                        (None, Some(r)) => Some(r),
                        (None, None) => None,
                    };
                    if frame.is_hole(x, y) {
                        match donor {
                            Some(d) => {
                                let color = frame.color_at(d, y);
                                frame.color_mut()[(y as usize) * width as usize + x as usize] =
                                    color;
                                let distance = x.abs_diff(d);
                                distances.push(distance);
                                stats.filled += 1;
                                if distance > 8 {
                                    stats.long_stretches += 1;
                                }
                            }
                            None => stats.unfilled += 1,
                        }
                    }
                    if !frame.is_hole(x, y) && right.is_none() {
                        right = Some(x);
                    }
                }
            }
            HoleFill::Temporal => {
                let Some(previous) = previous else {
                    stats.unfilled += frame.holes.iter().filter(|h| **h != Hole::None).count();
                    return stats;
                };
                if previous.width != width || previous.height != height {
                    stats.unfilled += frame.holes.iter().filter(|h| **h != Hole::None).count();
                    return stats;
                }
                for x in 0..width {
                    if !frame.is_hole(x, y) {
                        continue;
                    }
                    let color = previous.color_at(x, y);
                    if color == [0, 0, 0, 0] {
                        stats.unfilled += 1;
                    } else {
                        frame.color_mut()[(y as usize) * width as usize + x as usize] = color;
                        stats.filled += 1;
                        stats.from_previous += 1;
                    }
                }
            }
        }
    }

    if !distances.is_empty() {
        distances.sort_unstable();
        stats.donor_mean_px =
            distances.iter().map(|d| *d as f32).sum::<f32>() / distances.len() as f32;
        stats.donor_max_px = *distances.last().expect("non-empty");
        stats.donor_p95_px =
            distances[((distances.len() as f64 * 0.95) as usize).min(distances.len() - 1)];
    }
    stats
}

/// Warps `src` with `warp` by forward-mapping every pixel.
///
/// Collisions are resolved by keeping the pixel nearest to the **new** camera,
/// which is why the depth test uses [`DepthWarp::reproject_with_depth`]'s second
/// value rather than the old depth.
///
/// Hole classification probes the reverse warp at the frame's nearest depth: if
/// that point lies outside the old frame the content never existed there
/// (border); if it lies inside, the content existed but something nearer
/// covered it (disocclusion). The probe is conservative — it assumes the hole is
/// bounded by the nearest surface in the frame.
pub fn warp_frame(src: &DepthFrame, warp: &DepthWarp) -> WarpedFrame {
    let (width, height) = (src.width(), src.height());
    let pixels = width as usize * height as usize;
    let mut color = vec![[0_u8; 4]; pixels];
    let mut zbuf = vec![f32::INFINITY; pixels];
    let mut written = 0;

    for y in 0..height {
        for x in 0..width {
            let idx = src.index(x, y);
            let Some((ndc, depth_new)) =
                warp.reproject_with_depth(src.ndc_of_pixel(x, y), src.depth[idx])
            else {
                continue;
            };
            let Some((dx, dy)) = src.pixel_of_ndc(ndc) else {
                continue;
            };
            let dest = dy as usize * width as usize + dx as usize;
            if depth_new < zbuf[dest] {
                zbuf[dest] = depth_new;
                color[dest] = src.color[idx];
                written += 1;
            }
        }
    }

    let reverse = warp.reversed();
    let probe_depth = src.min_depth_m();
    let mut holes = vec![Hole::None; pixels];
    for dy in 0..height {
        for dx in 0..width {
            let dest = dy as usize * width as usize + dx as usize;
            if zbuf[dest].is_finite() {
                continue;
            }
            let ndc = src.ndc_of_pixel(dx, dy);
            holes[dest] = match reverse.reproject(ndc, probe_depth) {
                Some(old_ndc)
                    if (-1.0..=1.0).contains(&old_ndc[0]) && (-1.0..=1.0).contains(&old_ndc[1]) =>
                {
                    Hole::Disocclusion
                }
                _ => Hole::Border,
            };
        }
    }

    WarpedFrame {
        width,
        height,
        color,
        holes,
        written,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::warp::{DepthWarp, WarpSource};
    use crate::CameraPose;

    const W: u32 = 32;
    const H: u32 = 18;

    fn pose() -> CameraPose {
        CameraPose::new(0.0, 0.0)
    }

    fn source() -> WarpSource {
        WarpSource::new(pose(), W as f32 / H as f32)
    }

    /// Flat plane at `depth_m`, colour ramp along x so shifts are measurable.
    fn plane(depth_m: f32) -> DepthFrame {
        let mut color = Vec::with_capacity((W * H) as usize);
        let mut depth = Vec::with_capacity((W * H) as usize);
        for _y in 0..H {
            for x in 0..W {
                color.push([x as u8 * 8, 0, 0, 255]);
                depth.push(depth_m);
            }
        }
        DepthFrame::new(W, H, color, depth).expect("well formed")
    }

    /// Foreground slab at `near_m` covering columns `[x0, x1)`, background at
    /// `far_m`.
    fn step_edge(near_m: f32, far_m: f32, x0: u32, x1: u32) -> DepthFrame {
        let mut color = Vec::with_capacity((W * H) as usize);
        let mut depth = Vec::with_capacity((W * H) as usize);
        for _y in 0..H {
            for x in 0..W {
                if (x0..x1).contains(&x) {
                    color.push([0, 0, 255, 255]);
                    depth.push(near_m);
                } else {
                    color.push([255, 0, 0, 255]);
                    depth.push(far_m);
                }
            }
        }
        DepthFrame::new(W, H, color, depth).expect("well formed")
    }

    #[test]
    fn rejects_malformed_buffers() {
        assert_eq!(
            DepthFrame::new(0, 4, vec![], vec![]),
            Err(FrameError::Empty)
        );
        assert_eq!(
            DepthFrame::new(2, 2, vec![[0; 4]; 3], vec![1.0; 4]),
            Err(FrameError::LengthMismatch {
                expected: 4,
                color: 3,
                depth: 4,
            })
        );
    }

    #[test]
    fn identity_warp_copies_the_frame() {
        let frame = step_edge(2.0, 20.0, 8, 16);
        let identity = DepthWarp::between(source(), source(), [0.0; 3]);
        let out = warp_frame(&frame, &identity);

        assert_eq!(out.color(), frame.color());
        assert_eq!(out.hole_count(), 0, "identity must not lose pixels");
        assert_eq!(out.written(), (W * H) as usize);
    }

    #[test]
    fn translation_on_a_plane_shifts_and_leaves_no_disocclusion() {
        // 2 m away and 0.5 m to the right: a flat plane cannot reveal anything
        // behind it, and the shift is ~4 px, large enough to measure.
        let frame = plane(2.0);
        let warp = DepthWarp::between(source(), source(), [0.5, 0.0, 0.0]);
        let out = warp_frame(&frame, &warp);

        assert_eq!(out.disocclusions(), 0, "a plane has no parallax holes");
        assert!(out.border_holes() > 0, "a strip must leave the frame");

        // Inside the frame the image shifts left by a constant amount, so a
        // destination pixel carries the colour of a source further right.
        let shift_px = shift_pixels(&warp, 2.0);
        let y = H / 2;
        let mut matched = 0;
        for dx in 10..26_u32 {
            let got = out.color()[(y * W + dx) as usize][0] as i32 / 8;
            let expected = dx as i32 - shift_px;
            if (got - expected).abs() <= 1 {
                matched += 1;
            }
        }
        assert!(matched >= 14, "only {matched}/16 pixels matched the shift");
    }

    /// Rounded horizontal pixel shift at `depth_m`; negative means "moves left".
    fn shift_pixels(warp: &DepthWarp, depth_m: f32) -> i32 {
        let ndc = warp.shift_ndc(depth_m).expect("centre");
        (ndc[0] * 0.5 * W as f32).round() as i32
    }

    #[test]
    fn step_edge_reveals_background_behind_the_nearer_surface() {
        // Slab at 2 m over columns 8..16, background at 20 m: moving right pulls
        // the slab left much faster than the background, so background is
        // revealed on the slab's right edge.
        let frame = step_edge(2.0, 20.0, 8, 16);
        let warp = DepthWarp::between(source(), source(), [0.6, 0.0, 0.0]);
        let out = warp_frame(&frame, &warp);

        assert!(out.disocclusions() > 0, "the slab must reveal background");
        let mut min_x = u32::MAX;
        let mut max_x = 0;
        for y in 0..H {
            for x in 0..W {
                if out.holes()[(y * W + x) as usize] == Hole::Disocclusion {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                }
            }
        }
        // The revealed strip sits just right of where the slab moved to, and
        // well left of the frame edge.
        assert!(min_x >= 7, "unexpected hole at x={min_x}");
        assert!(max_x <= 17, "unexpected hole at x={max_x}");
    }

    #[test]
    fn nearer_pixel_wins_a_collision() {
        // Background at 50 m, a far marker at x=13 and a near column at x=14
        // (9 m). With 0.6 m of camera motion the near column shifts ~1.05 px and
        // the far one ~0.19 px, so both land on destination pixel 13 — and the
        // loop reaches x=13 first, so the near pixel must win by depth, not by
        // visit order.
        let mut color = vec![[9_u8, 0, 0, 255]; (W * H) as usize];
        let mut depth = vec![50.0_f32; (W * H) as usize];
        for y in 0..H {
            color[(y * W + 13) as usize] = [2, 0, 0, 255];
            color[(y * W + 14) as usize] = [1, 0, 0, 255];
            depth[(y * W + 14) as usize] = 9.0;
        }
        let frame = DepthFrame::new(W, H, color, depth).expect("well formed");
        let warp = DepthWarp::between(source(), source(), [0.6, 0.0, 0.0]);
        let out = warp_frame(&frame, &warp);

        let near_visible = out.color().iter().filter(|px| px[0] == 1).count();
        assert_eq!(
            near_visible, H as usize,
            "one destination pixel per row must hold the near colour"
        );
        let far_marker_visible = out.color().iter().filter(|px| px[0] == 2).count();
        assert_eq!(far_marker_visible, 0, "the far pixel must be overwritten");
    }

    #[test]
    fn stretch_fills_every_hole_and_reports_the_reach() {
        // 0.5 m sideways at 2 m is ~4 px of shift on a flat plane, so the only
        // holes are a 4 px border strip on one edge.
        let frame = plane(2.0);
        let warp = DepthWarp::between(source(), source(), [0.5, 0.0, 0.0]);
        let mut out = warp_frame(&frame, &warp);
        let holes = out.hole_count();
        assert!(holes > 0);

        let stats = fill_holes(&mut out, HoleFill::RowStretch, None);

        assert_eq!(stats.filled, holes, "a row-wise donor exists on every row");
        assert_eq!(stats.unfilled, 0);
        assert!(
            (1..=6).contains(&stats.donor_max_px),
            "donor max {} px does not match a ~4 px strip",
            stats.donor_max_px
        );
        assert!(stats.donor_mean_px >= 1.0);
        assert_eq!(stats.long_stretches, 0, "a 4 px strip is not a long smear");
    }

    #[test]
    fn stretch_leaves_written_pixels_alone() {
        let frame = step_edge(2.0, 20.0, 8, 16);
        let warp = DepthWarp::between(source(), source(), [0.6, 0.0, 0.0]);
        let before = warp_frame(&frame, &warp);
        let mut after = before.clone();

        fill_holes(&mut after, HoleFill::RowStretch, None);

        for (i, px) in before.color().iter().enumerate() {
            if before.holes()[i] == Hole::None {
                assert_eq!(px, &after.color()[i], "written pixel {i} changed");
            }
        }
        assert_eq!(after.holes(), before.holes(), "classification is preserved");
    }

    #[test]
    fn temporal_fills_from_the_previous_frame_only() {
        let frame = plane(2.0);
        let now = warp_frame(
            &frame,
            &DepthWarp::between(source(), source(), [0.9, 0.0, 0.0]),
        );
        let previous = warp_frame(
            &frame,
            &DepthWarp::between(source(), source(), [0.4, 0.0, 0.0]),
        );
        let holes = now.hole_count();
        let mut out = now.clone();

        let stats = fill_holes(&mut out, HoleFill::Temporal, Some(&previous));

        assert!(
            stats.filled > 0,
            "the smaller shift must cover part of the gap"
        );
        assert_eq!(stats.filled + stats.unfilled, holes);
        assert_eq!(stats.filled, stats.from_previous);
        for (i, px) in out.color().iter().enumerate() {
            if now.holes()[i] != Hole::None && px != &[0, 0, 0, 0] {
                assert_eq!(px, &previous.color()[i], "pixel {i} is not from history");
            }
        }
    }

    #[test]
    fn temporal_without_history_reports_the_holes_it_could_not_fill() {
        let frame = plane(2.0);
        let mut out = warp_frame(
            &frame,
            &DepthWarp::between(source(), source(), [0.5, 0.0, 0.0]),
        );
        let holes = out.hole_count();

        let stats = fill_holes(&mut out, HoleFill::Temporal, None);

        assert_eq!(stats.filled, 0);
        assert_eq!(stats.unfilled, holes);
    }

    #[test]
    fn a_hole_with_no_donor_on_its_row_stays_empty() {
        // 50 m of sideways motion at 2 m: every destination pixel is a border
        // hole, so no row has a single written pixel to stretch from.
        let frame = plane(2.0);
        let warp = DepthWarp::between(source(), source(), [50.0, 0.0, 0.0]);
        let mut out = warp_frame(&frame, &warp);
        let holes = out.hole_count();

        let stats = fill_holes(&mut out, HoleFill::RowStretch, None);

        assert_eq!(stats.filled, 0);
        assert_eq!(stats.unfilled, holes);
    }
}
