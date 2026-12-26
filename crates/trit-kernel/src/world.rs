//! World positions and camera-relative render conversion.

use crate::error::KernelError;
use crate::frame::{FrameGraph, SUB_MILLIMETRE_SCALE};
use crate::id::FrameId;
use crate::math::Vec3Mm;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorldPos {
    pub frame: FrameId,
    pub local_mm: Vec3Mm,
}

impl WorldPos {
    pub const fn new(frame: FrameId, local_mm: Vec3Mm) -> Self {
        Self { frame, local_mm }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedWorldPos {
    pub world_mm: Vec3Mm,
    pub frame_path: Vec<FrameId>,
}

impl FrameGraph {
    pub fn resolve(&self, position: WorldPos) -> Result<ResolvedWorldPos, KernelError> {
        let transform = self.world_transform(position.frame)?;
        let world_mm = transform
            .transform_point(position.local_mm)
            .ok_or(KernelError::Overflow)?;
        Ok(ResolvedWorldPos {
            world_mm,
            frame_path: self.path(position.frame)?,
        })
    }

    /// Convert two world positions into a camera-relative `f32` metre vector.
    ///
    /// The subtraction happens in fixed-point `1/256 mm` integer units before
    /// any float conversion; only the local result is narrowed to `f32`. This
    /// is the M0 version of the render rule: never upload absolute world
    /// coordinates to the GPU. Subtracting the unrounded world positions (not
    /// two already-rounded millimetre positions) keeps the relative vector
    /// within ~1/512 mm of the exact value instead of letting each side's
    /// rounding add up to a full millimetre.
    pub fn render_relative(
        &self,
        camera: WorldPos,
        point: WorldPos,
    ) -> Result<[f32; 3], KernelError> {
        let camera_units = self.world_point_units(camera)?;
        let point_units = self.world_point_units(point)?;
        let mut relative_m = [0.0_f32; 3];
        for (out, (point_axis, camera_axis)) in relative_m
            .iter_mut()
            .zip(point_units.into_iter().zip(camera_units))
        {
            let delta_units = point_axis
                .checked_sub(camera_axis)
                .ok_or(KernelError::Overflow)?;
            *out = (delta_units as f64 / (SUB_MILLIMETRE_SCALE * 1000.0)) as f32;
        }
        Ok(relative_m)
    }

    /// World position of `position` in fixed-point `1/256 mm` units, before
    /// the final rounding to integer millimetres.
    fn world_point_units(&self, position: WorldPos) -> Result<[i128; 3], KernelError> {
        let (mut translation, rotation) = self.world_translation_units(position.frame)?;
        let rotated_local = rotation.rotate_vec3(position.local_mm.to_f64());
        for (sum, value) in translation.iter_mut().zip(rotated_local) {
            let scaled = value * SUB_MILLIMETRE_SCALE;
            if !scaled.is_finite() {
                return Err(KernelError::Overflow);
            }
            *sum = sum
                .checked_add(scaled.round() as i128)
                .ok_or(KernelError::Overflow)?;
        }
        Ok(translation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::FrameKind;
    use crate::math::{FrameTransform, Quat};

    fn translated(x: i64, y: i64, z: i64) -> FrameTransform {
        FrameTransform::from_translation(Vec3Mm::new(x, y, z))
    }

    fn graph() -> (FrameGraph, FrameId, FrameId, FrameId) {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let system = graph
            .add_child(
                universe,
                "Sol",
                FrameKind::StarSystem,
                translated(100, 0, 0),
            )
            .unwrap();
        let planet = graph
            .add_child(system, "Terra", FrameKind::Planet, translated(10, 20, 0))
            .unwrap();
        (graph, universe, system, planet)
    }

    #[test]
    fn resolves_world_position_through_frames() {
        let (graph, _, _, planet) = graph();
        let position = WorldPos::new(planet, Vec3Mm::new(1, 2, 3));
        let resolved = graph.resolve(position).unwrap();
        assert_eq!(resolved.world_mm, Vec3Mm::new(111, 22, 3));
        assert_eq!(resolved.frame_path.len(), 3);
    }

    #[test]
    fn render_relative_subtracts_before_float_conversion() {
        let (graph, _, system, planet) = graph();
        let camera = WorldPos::new(system, Vec3Mm::new(0, 0, 0));
        let point = WorldPos::new(planet, Vec3Mm::new(1_000, 2_000, 3_000));
        let relative = graph.render_relative(camera, point).unwrap();

        // system world = (100,0,0); planet world = (110,20,0).
        // point world = planet + (1000,2000,3000) = (1110,2020,3000)
        // camera world = (100,0,0); delta = (1010,2020,3000) mm = (1.01,2.02,3.0) m.
        assert!((relative[0] - 1.01_f32).abs() < 1e-5);
        assert!((relative[1] - 2.02_f32).abs() < 1e-5);
        assert!((relative[2] - 3.0_f32).abs() < 1e-5);
    }

    #[test]
    fn same_position_has_zero_relative_render_position() {
        let (graph, _, _, planet) = graph();
        let camera = WorldPos::new(planet, Vec3Mm::new(5, 6, 7));
        let relative = graph.render_relative(camera, camera).unwrap();
        assert_eq!(relative, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn missing_frame_is_explicit() {
        let (graph, _, _, _) = graph();
        let position = WorldPos::new(FrameId::new(999), Vec3Mm::ZERO);
        assert_eq!(
            graph.resolve(position).unwrap_err(),
            KernelError::FrameNotFound(FrameId::new(999))
        );
    }

    #[test]
    fn render_relative_keeps_sub_millimetre_precision_in_rotated_frames() {
        let mut graph = FrameGraph::new();
        let universe = graph.add_root("Universe", FrameKind::Universe).unwrap();
        let planet = graph
            .add_child(
                universe,
                "Terra",
                FrameKind::Planet,
                FrameTransform::new(
                    Vec3Mm::new(1_000_000_000_000, 0, 0),
                    Quat::from_axis_angle([0.0, 0.0, 1.0], 0.30),
                ),
            )
            .unwrap();

        // The camera sits at the planet origin and the point is 1 m along the
        // planet's local +X. The relative vector is that 1 m rotated by 0.30
        // rad: (955.336, 295.520, 0) mm. Rounding both world positions to whole
        // millimetres first would report (955, 296) mm instead.
        let camera = WorldPos::new(planet, Vec3Mm::ZERO);
        let point = WorldPos::new(planet, Vec3Mm::new(1_000, 0, 0));
        let relative = graph.render_relative(camera, point).unwrap();
        assert!((f64::from(relative[0]) - 0.955_336_488_9).abs() < 1e-6);
        assert!((f64::from(relative[1]) - 0.295_520_206_7).abs() < 1e-6);
        assert_eq!(relative[2], 0.0);
    }
}
