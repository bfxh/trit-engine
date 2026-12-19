//! Edit commands, their validation, and their outcome.
//!
//! Validation is complete before the world is touched: half extents, checked
//! box arithmetic, zone existence and target existence are all decided first.
//! Each command then performs at most one world mutation.

use trit_world::{Aabb, Body, World, LAYER_DEFAULT};

use crate::EditorError;

/// Largest number of broad-phase cells one spawned or added box may touch.
///
/// The world grids store one hash bucket per cell a box overlaps, so an arithmetically
/// valid but enormous box (for example `max_mm = [i64::MAX; 3]`) would abort the process
/// on allocation. [`EditCommand::SpawnBox`] and [`EditCommand::AddStatic`] reject such a
/// box with [`EditorError::BoundsTooLarge`] before touching the world. The limit is
/// generous for real level geometry: at 2000 mm cells it still allows a 200 m cube or a
/// 2 km x 2 km one-cell-thick floor.
pub const MAX_BOX_CELLS: u64 = 1_048_576;

/// A reference to a body currently selected in the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    /// Zone holding the body.
    pub zone: u64,
    /// World-wide body id.
    pub body: u64,
}

/// One editing request. All coordinates are integer millimetres.
///
/// Zones are created by the caller before the world is handed to
/// [`crate::EditorDocument::new`]; commands never create zones implicitly.
/// `SpawnBox` and `AddStatic` also refuse a box that would touch more than
/// [`MAX_BOX_CELLS`] broad-phase cells (see [`EditorError::BoundsTooLarge`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditCommand {
    /// Spawn an axis-aligned box body in an existing zone.
    SpawnBox {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// Centre in millimetres.
        center_mm: [i64; 3],
        /// Half extents in millimetres; each must be strictly greater than zero.
        half_mm: [i64; 3],
        /// Initial velocity in millimetres per second.
        velocity_mm_s: [i64; 3],
        /// Mass; `0` means immovable.
        mass: u32,
        /// Package asset id; `0` selects the frame default.
        asset: u64,
    },
    /// Move an existing body to a new centre, forgetting its previous centre.
    TeleportBody {
        /// Zone holding the body.
        zone: u64,
        /// Body id.
        id: u64,
        /// New centre in millimetres; `center ± half` must fit in `i64`.
        center_mm: [i64; 3],
    },
    /// Set an existing body's velocity.
    SetVelocity {
        /// Zone holding the body.
        zone: u64,
        /// Body id.
        id: u64,
        /// New velocity in millimetres per second.
        velocity_mm_s: [i64; 3],
    },
    /// Point an existing body at another package asset.
    SetBodyAsset {
        /// Zone holding the body.
        zone: u64,
        /// Body id.
        id: u64,
        /// Package asset id; `0` selects the frame default.
        asset: u64,
    },
    /// Remove an existing body. The id counter is not decremented.
    DespawnBody {
        /// Zone holding the body.
        zone: u64,
        /// Body id.
        id: u64,
    },
    /// Add an axis-aligned static box to an existing zone.
    AddStatic {
        /// Target zone; must exist and be non-zero.
        zone: u64,
        /// Lower corner in millimetres; each axis must be `<= max_mm`.
        min_mm: [i64; 3],
        /// Upper corner in millimetres; `max - min` must fit in `i64`.
        max_mm: [i64; 3],
        /// Package asset id; `0` selects the frame default.
        asset: u64,
    },
    /// Remove an existing static box.
    RemoveStatic {
        /// Zone holding the static.
        zone: u64,
        /// Static id.
        id: u64,
    },
}

impl EditCommand {
    /// Short label stored with the undo entry (and used for transaction-less edits).
    pub fn label(&self) -> &'static str {
        match self {
            Self::SpawnBox { .. } => "spawn box",
            Self::TeleportBody { .. } => "teleport body",
            Self::SetVelocity { .. } => "set velocity",
            Self::SetBodyAsset { .. } => "set body asset",
            Self::DespawnBody { .. } => "despawn body",
            Self::AddStatic { .. } => "add static",
            Self::RemoveStatic { .. } => "remove static",
        }
    }
}

/// What a successful command produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    /// A new body was spawned with this id.
    Body(u64),
    /// A new static was added with this id.
    Static(u64),
    /// An existing body or static was changed or removed.
    Changed,
}

/// Result of one successful [`crate::EditorDocument::execute`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandReport {
    /// Id or change marker produced by the command.
    pub outcome: CommandOutcome,
    /// Previously selected body that this command removed, if any.
    pub selection_cleared: Option<Selection>,
}

/// The body `id` in `zone`, or the explicit error naming what is missing.
pub(crate) fn body_in_zone(world: &World, zone: u64, id: u64) -> Result<Body, EditorError> {
    require_zone(world, zone)?;
    world
        .zone(zone)
        .and_then(|z| z.body(id))
        .copied()
        .ok_or(EditorError::BodyNotFound { zone, id })
}

fn require_zone(world: &World, zone: u64) -> Result<(), EditorError> {
    if zone == 0 || world.zone(zone).is_none() {
        return Err(EditorError::ZoneNotFound(zone));
    }
    Ok(())
}

/// `center ± half` with checked arithmetic; `half` must be non-negative.
fn checked_box(center: [i64; 3], half: [i64; 3]) -> Result<Aabb, EditorError> {
    let mut min = [0i64; 3];
    let mut max = [0i64; 3];
    for axis in 0..3 {
        let lo = center[axis]
            .checked_sub(half[axis])
            .ok_or(EditorError::CoordinateOverflow { axis })?;
        let hi = center[axis]
            .checked_add(half[axis])
            .ok_or(EditorError::CoordinateOverflow { axis })?;
        if lo > hi {
            return Err(EditorError::InvertedBounds { axis });
        }
        min[axis] = lo;
        max[axis] = hi;
    }
    Ok(Aabb { min, max })
}

/// Raw static corners: `min <= max` and `max - min` must fit in `i64`.
///
/// The width check matters because the scene format stores `(max - min) / 2`
/// when it reads a static back; a wider box would produce text that cannot be
/// reloaded.
fn checked_static_bounds(min: [i64; 3], max: [i64; 3]) -> Result<Aabb, EditorError> {
    for axis in 0..3 {
        if min[axis] > max[axis] {
            return Err(EditorError::InvertedBounds { axis });
        }
        max[axis]
            .checked_sub(min[axis])
            .ok_or(EditorError::CoordinateOverflow { axis })?;
    }
    Ok(Aabb { min, max })
}

/// Broad-phase cells `aabb` overlaps on a grid with `cell_mm` cells.
///
/// Mirrors the world grid's `div_euclid` cell range in `i128`, so the product cannot
/// overflow before it saturates at `u128::MAX`.
fn touched_cells(aabb: &Aabb, cell_mm: i64) -> u128 {
    let cell = i128::from(cell_mm.max(1));
    let mut cells: u128 = 1;
    for axis in 0..3 {
        let lo = i128::from(aabb.min[axis]).div_euclid(cell);
        let hi = i128::from(aabb.max[axis]).div_euclid(cell);
        let span = (hi - lo + 1) as u128;
        cells = cells.saturating_mul(span);
    }
    cells
}

/// Reject boxes whose grid insertion would exhaust memory.
fn check_box_cells(aabb: &Aabb, cell_mm: i64) -> Result<(), EditorError> {
    let cells = touched_cells(aabb, cell_mm);
    if cells > u128::from(MAX_BOX_CELLS) {
        return Err(EditorError::BoundsTooLarge { cells });
    }
    Ok(())
}

/// The cell size of `zone`'s grids; the zone was just checked to exist.
fn zone_cell_mm(world: &World, zone: u64) -> i64 {
    world
        .zone(zone)
        .map(|zone| zone.grid().cell_mm())
        .unwrap_or(1)
}

/// Validate `command` against `world`, then apply it.
///
/// On `Err` the world is left unchanged. On `Ok` the world has exactly one
/// command applied and the returned outcome names what was created or changed.
pub(crate) fn apply(
    world: &mut World,
    command: &EditCommand,
) -> Result<CommandOutcome, EditorError> {
    match *command {
        EditCommand::SpawnBox {
            zone,
            center_mm,
            half_mm,
            velocity_mm_s,
            mass,
            asset,
        } => {
            require_zone(world, zone)?;
            if half_mm.iter().any(|extent| *extent <= 0) {
                return Err(EditorError::NonPositiveHalf(half_mm));
            }
            let aabb = checked_box(center_mm, half_mm)?;
            check_box_cells(&aabb, zone_cell_mm(world, zone))?;
            let id = world.spawn_filtered_asset(
                zone,
                aabb,
                velocity_mm_s,
                mass,
                LAYER_DEFAULT,
                u16::MAX,
                asset,
            );
            Ok(CommandOutcome::Body(id))
        }
        EditCommand::TeleportBody {
            zone,
            id,
            center_mm,
        } => {
            let body = body_in_zone(world, zone, id)?;
            // The world computes the new box unchecked; reject overflow first.
            checked_box(center_mm, body.half_mm)?;
            if world.teleport_body(zone, id, center_mm) {
                Ok(CommandOutcome::Changed)
            } else {
                Err(EditorError::BodyNotFound { zone, id })
            }
        }
        EditCommand::SetVelocity {
            zone,
            id,
            velocity_mm_s,
        } => {
            body_in_zone(world, zone, id)?;
            if world.set_velocity(zone, id, velocity_mm_s) {
                Ok(CommandOutcome::Changed)
            } else {
                Err(EditorError::BodyNotFound { zone, id })
            }
        }
        EditCommand::SetBodyAsset { zone, id, asset } => {
            body_in_zone(world, zone, id)?;
            if world.set_body_asset(zone, id, asset) {
                Ok(CommandOutcome::Changed)
            } else {
                Err(EditorError::BodyNotFound { zone, id })
            }
        }
        EditCommand::DespawnBody { zone, id } => {
            body_in_zone(world, zone, id)?;
            if world.despawn(zone, id) {
                Ok(CommandOutcome::Changed)
            } else {
                Err(EditorError::BodyNotFound { zone, id })
            }
        }
        EditCommand::AddStatic {
            zone,
            min_mm,
            max_mm,
            asset,
        } => {
            require_zone(world, zone)?;
            let aabb = checked_static_bounds(min_mm, max_mm)?;
            check_box_cells(&aabb, zone_cell_mm(world, zone))?;
            let id = world.add_static_asset(zone, aabb, asset);
            Ok(CommandOutcome::Static(id))
        }
        EditCommand::RemoveStatic { zone, id } => {
            require_zone(world, zone)?;
            let exists = world
                .zone(zone)
                .is_some_and(|z| z.statics().iter().any(|wall| wall.id() == id));
            if !exists {
                return Err(EditorError::StaticNotFound { zone, id });
            }
            if world.remove_static(zone, id) {
                Ok(CommandOutcome::Changed)
            } else {
                Err(EditorError::StaticNotFound { zone, id })
            }
        }
    }
}
