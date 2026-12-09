//! World positions and camera-relative render conversion.

use crate::error::KernelError;
use crate::frame::FrameGraph;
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
    /// The subtraction happens in `i64` millimetres before any float conversion;
    /// only the local result is narrowed to `f32`. This is the M0 version of the
    /// render rule: never upload absolute world coordinates to the GPU.
    pub fn render_relative(
        &self,
        camera: WorldPos,
        point: WorldPos,
    ) -> Result<[f32; 3], KernelError> {
        let camera_world = self.resolve(camera)?.world_mm;
        let point_world = self.resolve(point)?.world_mm;
        let delta_mm = point_world
            .checked_sub(camera_world)
            .ok_or(KernelError::Overflow)?;
        let [x, y, z] = delta_mm.to_meters_f64();
        Ok([x as f32, y as f32, z as f32])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::FrameKind;
    use crate::math::FrameTransform;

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
}
