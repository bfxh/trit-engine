//! Move result, layer filter, slider state and the `move_and_slide` entry point.
//!
//! Split out of `slide.rs` in round 107; same code, own module.

use super::*;

/// Gap left between a mover and the surface it stopped at, in millimetres.
///
/// Without it, the next frame starts exactly flush, `sweep_toi` reports `t = 0`,
/// and the slide code cannot tell "already touching" from "about to enter".
pub const SKIN_MM: i64 = 1;

/// What one [`move_and_slide`] did.
#[derive(Clone, Debug)]
pub struct MoveResult {
    /// Box where the mover started.
    pub from: Aabb,
    /// Box where it ended.
    pub to: Aabb,
    /// Movement actually made, millimetres. Zero along an axis a wall blocked.
    pub delta: [i64; 3],
    /// Contacts resolved (a wall counts once per approach).
    pub slides: u8,
    /// Total millimetres of depenetration applied. Normally zero; non-zero means
    /// the mover started inside something (spawned overlapping, or pushed by
    /// another body) and was pushed out.
    pub pushed_mm: i64,
    /// Whether anything was hit at all.
    pub hit: bool,
}

impl MoveResult {
    /// Whether the mover ended up clear of every obstacle in the grid.
    pub fn is_clear(&self, grid: &Grid) -> bool {
        grid.query(self.to).is_empty()
    }
}

/// How many depenetration passes a single `move_and_slide` will make.
pub(super) const DEPENETRATE_PASSES: u8 = 4;

/// Move `start` by `delta`, stopping at the first contact and sliding along it.
///
/// `max_slides` bounds the contacts resolved in one call: two walls in a corner
/// need two, a wedge three. When it runs out the mover simply stops where it is —
/// it never ends up inside anything, it just does not get to finish the move.
pub fn move_and_slide(grid: &Grid, start: Aabb, delta: [i64; 3], max_slides: u8) -> MoveResult {
    let mut ids = Vec::new();
    slide_with(&mut ids, grid, start, delta, max_slides, None)
}

/// Which of a grid's boxes a mover has to care about.
///
/// The grid only stores boxes; the layers live on the [`StaticBody`] list it was
/// built from, in the same insertion order. `None` (the default everywhere) means
/// "every box", so a caller with no layers keeps the old behaviour bit for bit.
///
/// A pair interacts when each side's mask has the other side's layer:
/// `(a.layer & b.mask) != 0 && (b.layer & a.mask) != 0`. Both halves are needed —
/// a bullet that ignores walls is not a wall that ignores bullets.
#[derive(Clone, Copy, Debug)]
pub struct LayerFilter<'a> {
    pub(super) statics: &'a [StaticBody],
    pub(super) layer: u16,
    pub(super) mask: u16,
}

impl<'a> LayerFilter<'a> {
    /// A filter for a mover on `layer` that reacts to `mask`.
    pub fn new(statics: &'a [StaticBody], layer: u16, mask: u16) -> Self {
        Self {
            statics,
            layer,
            mask,
        }
    }

    /// Whether the box at `index` is in the filter.
    ///
    /// An index the list does not have is let through: the grid and the list are
    /// built together, so a missing entry means a caller passed a bare grid, and
    /// silently dropping every obstacle would be worse than a wrong pair.
    pub(super) fn allows(&self, index: u32) -> bool {
        self.statics
            .get(index as usize)
            .is_none_or(|wall| wall.interacts_with(self.layer, self.mask))
    }

    /// The shape at `index`, or `None` for a bare grid.
    pub(super) fn shape_at(&self, index: u32) -> Option<Shape> {
        self.statics.get(index as usize).map(StaticBody::shape)
    }
}

/// One scratch buffer, many bodies: the per-frame path.
///
/// ```text
/// let mut slider = Slider::new();
/// for body in &mut bodies {
///     *body = slider.slide(&grid, *body, velocity, 4).to;
/// }
/// ```
#[derive(Debug, Default)]
pub struct Slider {
    pub(super) ids: Vec<u32>,
}

impl Slider {
    /// An empty slider.
    pub fn new() -> Self {
        Self::default()
    }

    /// Same as [`move_and_slide`], reusing the query buffer.
    pub fn slide(
        &mut self,
        grid: &Grid,
        start: Aabb,
        delta: [i64; 3],
        max_slides: u8,
    ) -> MoveResult {
        slide_with(&mut self.ids, grid, start, delta, max_slides, None)
    }

    /// [`Slider::slide`] against only the boxes the mover interacts with.
    ///
    /// The filter carries the statics list, so this is the entry a caller with
    /// collision layers wants: a bullet can pass a wall it has no business
    /// stopping at, while the wall still stops everything that does.
    pub fn slide_filtered(
        &mut self,
        grid: &Grid,
        start: Aabb,
        delta: [i64; 3],
        max_slides: u8,
        filter: LayerFilter<'_>,
    ) -> MoveResult {
        slide_with(&mut self.ids, grid, start, delta, max_slides, Some(&filter))
    }

    /// Slide a box against statics that may be boxes or vertical capsules.
    ///
    /// The all-box path keeps the original axis-aligned slide; this one is for a
    /// space that actually contains a capsule. Broad phase is still the static
    /// AABB grid, while the narrow phase dispatches on both shapes.
    pub fn slide_filtered_shapes(
        &mut self,
        grid: &Grid,
        start: Aabb,
        delta: [i64; 3],
        max_slides: u8,
        filter: LayerFilter<'_>,
    ) -> MoveResult {
        box_shape_slide_with(&mut self.ids, grid, start, delta, max_slides, &filter)
    }

    /// Slide a vertical capsule through the same static grid.
    ///
    /// The capsule is rounded, so a corner or a floor seam no longer catches the
    /// way a box corner does. Broad phase is still the capsule's AABB; narrow
    /// phase is the closest point between the Y segment and each box.
    pub fn capsule_filtered(
        &mut self,
        grid: &Grid,
        start: [i64; 3],
        capsule: Capsule,
        delta: [i64; 3],
        max_slides: u8,
        filter: LayerFilter<'_>,
    ) -> MoveResult {
        capsule_slide_with(
            &mut self.ids,
            grid,
            start,
            capsule,
            delta,
            max_slides,
            &filter,
        )
    }
}
