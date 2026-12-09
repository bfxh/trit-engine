//! D-03 adapter: engine -> LSSMJ view contract.
//!
//! Canonical view types live in `lssmj-view` (LSSMJ). This crate only maps
//! kernel `WorldPos` to camera-relative `InstanceView` and builds
//! `SceneFrame`; it must not define a second view contract.
//!
//! Boundary:
//! - engine owns `WorldSnapshot`, tick, physics, replay hash;
//! - LSSMJ owns `ViewSnapshot` / `SceneFrame` / `FrameOutput` / input;
//! - this adapter is the only engine-side bridge.

#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt;

use trit_kernel::prelude::*;

pub use lssmj_view::{
    interpolate, AssetId, CameraState, EntityId, FrameOutput, HitEntry, InputEvent, InputKind,
    InstanceView, SceneFrame, UiItem, ViewBackend, ViewError, ViewSnapshot, VIEW_API_VERSION,
};

/// Engine-side instance input before it is made camera-relative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstanceSpec {
    pub id: u64,
    pub asset: u64,
    pub position: WorldPos,
    pub prev_position: Option<WorldPos>,
    pub flags: u32,
}

#[derive(Debug)]
pub enum AdapterError {
    Kernel(KernelError),
    View(ViewError),
    FrameIdExhausted,
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kernel(error) => write!(f, "kernel: {error}"),
            Self::View(error) => write!(f, "view: {error}"),
            Self::FrameIdExhausted => f.write_str("view frame id exhausted"),
        }
    }
}

impl Error for AdapterError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Kernel(error) => Some(error),
            Self::View(error) => Some(error),
            Self::FrameIdExhausted => None,
        }
    }
}

impl From<KernelError> for AdapterError {
    fn from(error: KernelError) -> Self {
        Self::Kernel(error)
    }
}

impl From<ViewError> for AdapterError {
    fn from(error: ViewError) -> Self {
        Self::View(error)
    }
}

/// Engine-side adapter. It owns the kernel frame graph and turns authoritative
/// positions into camera-relative `InstanceView`s.
#[derive(Debug)]
pub struct ViewAdapter {
    graph: FrameGraph,
    next_view_frame_id: u64,
}

impl ViewAdapter {
    pub fn new(graph: FrameGraph) -> Self {
        Self {
            graph,
            next_view_frame_id: 0,
        }
    }

    pub fn graph(&self) -> &FrameGraph {
        &self.graph
    }

    pub fn build_snapshot(
        &self,
        tick: Tick,
        camera: WorldPos,
        instances: &[InstanceSpec],
    ) -> Result<ViewSnapshot, AdapterError> {
        let mut views = Vec::with_capacity(instances.len());
        for spec in instances {
            let transform_m = self.graph.render_relative(camera, spec.position)?;
            let prev_transform_m = match spec.prev_position {
                Some(previous) => Some(self.graph.render_relative(camera, previous)?),
                None => None,
            };
            views.push(InstanceView {
                id: EntityId::new(spec.id),
                asset: AssetId::new(spec.asset),
                transform_m,
                prev_transform_m,
                flags: spec.flags,
            });
        }

        let view_frame = lssmj_view::FrameId::new(camera.frame.get());
        Ok(ViewSnapshot {
            tick: tick.0,
            frame_id: view_frame,
            camera: CameraState {
                frame: view_frame,
                yaw_deg: 0.0,
                pitch_deg: 0.0,
                fov_y_deg: 60.0,
                near_m: 0.1,
                far_m: 10_000.0,
            },
            instances: views,
        })
    }

    pub fn build_frame(
        &mut self,
        snapshot: ViewSnapshot,
        alpha: f32,
        clear_rgba: [f32; 4],
        ui: Vec<UiItem>,
    ) -> Result<SceneFrame, AdapterError> {
        if !alpha.is_finite() || !(0.0..=1.0).contains(&alpha) {
            return Err(AdapterError::View(ViewError::InvalidAlpha(alpha)));
        }
        let frame_id = self.next_view_frame_id;
        self.next_view_frame_id = self
            .next_view_frame_id
            .checked_add(1)
            .ok_or(AdapterError::FrameIdExhausted)?;
        let frame = SceneFrame {
            frame_id,
            snapshot,
            alpha,
            clear_rgba,
            ui,
        };
        frame.validate()?;
        Ok(frame)
    }

    pub fn submit<B: ViewBackend>(
        &self,
        backend: &mut B,
        frame: &SceneFrame,
    ) -> Result<FrameOutput, AdapterError> {
        backend.submit(frame).map_err(AdapterError::View)
    }

    /// Takes the input batch LSSMJ routed for the next tick. The engine turns
    /// these raw `InputEvent`s into commands; the adapter does not interpret UI
    /// semantics or mutate world state.
    pub fn drain_input<B: ViewBackend>(&self, backend: &mut B) -> Vec<InputEvent> {
        backend.drain_input()
    }
}

/// Deterministic fake backend used by the golden case. A real LSSMJ backend
/// must produce the same `FrameOutput` for the same `SceneFrame`.
#[derive(Debug, Default)]
pub struct HashBackend {
    inputs: Vec<InputEvent>,
}

impl HashBackend {
    pub fn with_inputs(inputs: Vec<InputEvent>) -> Self {
        Self { inputs }
    }
}

impl ViewBackend for HashBackend {
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        frame.validate()?;
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        mix_u64(&mut hash, frame.frame_id);
        mix_u32(&mut hash, frame.snapshot.tick as u32);
        mix_u32(&mut hash, frame.snapshot.frame_id.get() as u32);
        mix_f32(&mut hash, frame.alpha);
        for channel in frame.clear_rgba {
            mix_f32(&mut hash, channel);
        }
        for instance in &frame.snapshot.instances {
            mix_u64(&mut hash, instance.id.get());
            mix_u64(&mut hash, instance.asset.get());
            for value in interpolate(instance, frame.alpha) {
                mix_f32(&mut hash, value);
            }
            mix_u32(&mut hash, instance.flags);
        }
        let hits = frame
            .ui
            .iter()
            .map(|item| HitEntry {
                id: item.id,
                rect: item.rect,
            })
            .collect();

        Ok(FrameOutput {
            frame_id: frame.frame_id,
            width: 640,
            height: 480,
            pixels_hash: hash,
            hits,
        })
    }

    fn drain_input(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.inputs)
    }
}

fn mix_u64(state: &mut u64, value: u64) {
    *state ^= value;
    *state = state.wrapping_mul(0x100_0000_01b3);
}

fn mix_u32(state: &mut u64, value: u32) {
    mix_u64(state, u64::from(value));
}

fn mix_f32(state: &mut u64, value: f32) {
    mix_u32(state, value.to_bits());
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_kernel::{FrameKind, FrameTransform, Vec3Mm};

    fn graph() -> (FrameGraph, FrameId, FrameId) {
        let mut graph = FrameGraph::new();
        let system = graph.add_root("system", FrameKind::StarSystem).unwrap();
        let planet = graph
            .add_child(
                system,
                "planet",
                FrameKind::Planet,
                FrameTransform::from_translation(Vec3Mm::new(100_000, 0, 0)),
            )
            .unwrap();
        (graph, system, planet)
    }

    fn approx(actual: [f32; 3], expected: [f32; 3]) {
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-5, "{actual} != {expected}");
        }
    }

    fn spec(planet: FrameId, prev: bool) -> InstanceSpec {
        InstanceSpec {
            id: 42,
            asset: 7,
            position: WorldPos::new(planet, Vec3Mm::new(1_000, 2_000, 3_000)),
            prev_position: prev.then(|| WorldPos::new(planet, Vec3Mm::new(-1_000, -2_000, -3_000))),
            flags: 0b101,
        }
    }

    #[test]
    fn camera_relative_positions_use_kernel_composition() {
        let (graph, system, planet) = graph();
        let adapter = ViewAdapter::new(graph);
        let snapshot = adapter
            .build_snapshot(
                Tick(9),
                WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
                &[spec(planet, false)],
            )
            .unwrap();

        assert_eq!(snapshot.tick, 9);
        assert_eq!(snapshot.frame_id.get(), system.get());
        assert_eq!(snapshot.instances.len(), 1);
        approx(snapshot.instances[0].transform_m, [101.0, 2.0, 3.0]);
        assert_eq!(snapshot.instances[0].prev_transform_m, None);
    }

    #[test]
    fn frame_id_increments_and_interpolates_at_half_alpha() {
        let (graph, system, planet) = graph();
        let mut adapter = ViewAdapter::new(graph);
        let snapshot = adapter
            .build_snapshot(
                Tick(1),
                WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
                &[spec(planet, true)],
            )
            .unwrap();

        let frame = adapter
            .build_frame(
                snapshot.clone(),
                0.5,
                [0.0, 0.0, 0.0, 1.0],
                vec![UiItem {
                    id: 7,
                    rect: [10.0, 20.0, 30.0, 40.0],
                }],
            )
            .unwrap();
        assert_eq!(frame.frame_id, 0);
        approx(
            interpolate(&frame.snapshot.instances[0], frame.alpha),
            [100.0, 0.0, 0.0],
        );

        let next = adapter
            .build_frame(snapshot, 0.5, [0.0, 0.0, 0.0, 1.0], vec![])
            .unwrap();
        assert_eq!(next.frame_id, 1);
    }

    #[test]
    fn golden_backend_is_deterministic_and_returns_hits() {
        let (graph, system, planet) = graph();
        let mut adapter = ViewAdapter::new(graph);
        let snapshot = adapter
            .build_snapshot(
                Tick(3),
                WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
                &[spec(planet, true)],
            )
            .unwrap();
        let frame = adapter
            .build_frame(
                snapshot,
                0.25,
                [0.1, 0.2, 0.3, 1.0],
                vec![UiItem {
                    id: 11,
                    rect: [1.0, 2.0, 3.0, 4.0],
                }],
            )
            .unwrap();

        let mut backend = HashBackend::default();
        let first = adapter.submit(&mut backend, &frame).unwrap();
        let second = adapter.submit(&mut backend, &frame).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.frame_id, 0);
        assert_eq!(first.width, 640);
        assert_eq!(first.hits.len(), 1);
        assert_eq!(first.hits[0].id, 11);
    }

    #[test]
    fn adapter_drains_routed_input_once() {
        let (graph, _, _) = graph();
        let adapter = ViewAdapter::new(graph);
        let mut backend = HashBackend::with_inputs(vec![InputEvent {
            frame_id: 5,
            kind: InputKind::Pointer,
            hit: Some(9),
            text: Some("down".to_owned()),
        }]);

        let first = adapter.drain_input(&mut backend);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].frame_id, 5);
        assert_eq!(first[0].hit, Some(9));
        assert!(adapter.drain_input(&mut backend).is_empty());
    }

    #[test]
    fn invalid_alpha_is_rejected() {
        let (graph, system, planet) = graph();
        let mut adapter = ViewAdapter::new(graph);
        let snapshot = adapter
            .build_snapshot(
                Tick(1),
                WorldPos::new(system, Vec3Mm::new(0, 0, 0)),
                &[spec(planet, false)],
            )
            .unwrap();

        for alpha in [1.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let error = adapter
                .build_frame(snapshot.clone(), alpha, [0.0; 4], vec![])
                .unwrap_err();
            assert!(matches!(
                error,
                AdapterError::View(ViewError::InvalidAlpha(_))
            ));
        }
    }
}
