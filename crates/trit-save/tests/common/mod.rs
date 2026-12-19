//! Shared helpers for the `trit-save` integration tests.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use trit_kernel::prelude::*;
use trit_runtime::{Runtime, RuntimeCheckpoint, World};
use trit_save::{body_digest, MAGIC};
use trit_view_adapter::{HashBackend, PointerSample};
use trit_world::Aabb;

pub const STEP: u64 = 10_000_000;
pub const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// A unique temporary directory that removes itself on drop.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "trit-save-{tag}-{}-{stamp}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn join(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Where the sample camera sits and which frames the graph has.
pub struct Place {
    pub landing: FrameId,
    /// Extra frame `Terra.Outpost` present only when requested; its id is 5.
    pub outpost: Option<FrameId>,
    pub camera: WorldPos,
}

/// A small solar-system graph with deterministic frame ids (1..=4, plus 5 when
/// `extra_frame` is set), mirroring the graph used by the runtime checkpoint
/// tests.
pub fn scene(extra_frame: bool) -> (FrameGraph, Place) {
    let mut graph = FrameGraph::new();
    let universe = graph
        .add_root("Universe", FrameKind::Universe)
        .expect("root frame");
    let sol = graph
        .add_child(
            universe,
            "Sol",
            FrameKind::StarSystem,
            FrameTransform::from_translation(Vec3Mm::ZERO),
        )
        .expect("sol frame");
    let terra = graph
        .add_child(
            sol,
            "Terra",
            FrameKind::Planet,
            FrameTransform::from_translation(Vec3Mm::new(149_597_870_700_000, 0, 0)),
        )
        .expect("terra frame");
    let landing = graph
        .add_child(
            terra,
            "Terra.Landing",
            FrameKind::LandingZone,
            FrameTransform::from_translation(Vec3Mm::new(0, 6_371_000_000, 0)),
        )
        .expect("landing frame");
    let outpost = if extra_frame {
        Some(
            graph
                .add_child(
                    terra,
                    "Terra.Outpost",
                    FrameKind::LandingZone,
                    FrameTransform::from_translation(Vec3Mm::new(1_000_000, 6_371_000_000, 0)),
                )
                .expect("outpost frame"),
        )
    } else {
        None
    };
    let camera = WorldPos::new(landing, Vec3Mm::new(10_000, 0, 0));
    (
        graph,
        Place {
            landing,
            outpost,
            camera,
        },
    )
}

/// A deterministic runtime on a fresh copy of the sample graph.
pub fn runtime_with(extra_frame: bool) -> Runtime {
    let (graph, place) = scene(extra_frame);
    Runtime::new(graph, place.camera, 0.2, 89.0)
        .with_fixed_step_ns(STEP)
        .with_max_steps(4)
}

/// A world with one moving body.
pub fn sample_world() -> World {
    let mut world = World::new(1_000);
    world.spawn(1, Aabb::new([-100; 3], [100; 3]), [1_000, 0, 0], 1);
    world
}

/// Run `frames` rendered frames with a fresh device sample at `pointer_ns` and
/// an optional camera move per tick.
pub fn advance_with(runtime: &mut Runtime, frames: u32, move_camera: bool, pointer_ns: u64) {
    let mut backend =
        HashBackend::default().with_pointer(PointerSample::new(pointer_ns, 24.0, -6.0));
    for index in 0..frames {
        let outcome = runtime
            .frame_with_dt(&mut backend, &[], CLEAR, STEP, |camera, _| {
                if move_camera {
                    camera.local_mm.x += 250;
                    camera.local_mm.y += i64::from(index);
                }
            })
            .expect("frame runs")
            .expect("frame rendered");
        assert_eq!(outcome.steps, 1);
    }
}

/// [`advance_with`] using the default pointer timestamp for the first call.
pub fn advance(runtime: &mut Runtime, frames: u32, move_camera: bool) {
    advance_with(runtime, frames, move_camera, 1_000);
}

/// A realistic checkpoint: two scenes, moving camera, pointer rotation, ticks.
pub fn sample_checkpoint() -> RuntimeCheckpoint {
    let mut runtime = runtime_with(false).with_world(sample_world());
    runtime.attach_scene(sample_world());
    advance(&mut runtime, 3, true);
    runtime.checkpoint()
}

/// A minimal checkpoint with no scenes that still belongs to the sample graph.
pub fn small_checkpoint() -> RuntimeCheckpoint {
    let (graph, place) = scene(false);
    let mut runtime = Runtime::new(graph, place.camera, 0.2, 89.0).with_fixed_step_ns(STEP);
    advance(&mut runtime, 1, true);
    runtime.checkpoint()
}

/// Wrap a body into a full `TRITSAVE 1` container with the correct digest.
pub fn wrap_body(body: &[u8]) -> Vec<u8> {
    let mut out = format!("{MAGIC}\n{}\n", body_digest(body)).into_bytes();
    out.extend_from_slice(body);
    out
}

/// Independently encode a body (deliberately not using crate internals).
#[allow(clippy::too_many_arguments)]
pub fn raw_body(
    slot: &str,
    generation: u64,
    label_len: &str,
    label: &[u8],
    tick: &str,
    next_frame: &str,
    scenes: &str,
    state: &str,
    payload_len: &str,
    payload: &[u8],
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!("slot {slot}\ngeneration {generation}\nlabel_len {label_len}\nlabel ").as_bytes(),
    );
    body.extend_from_slice(label);
    body.extend_from_slice(
        format!(
            "\ntick {tick}\nnext_frame {next_frame}\nscenes {scenes}\nstate {state}\npayload_len {payload_len}\npayload\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(payload);
    body
}

/// Encode a container whose metadata matches `checkpoint`.
pub fn container_for(
    slot: &str,
    generation: u64,
    label: &str,
    checkpoint: &RuntimeCheckpoint,
) -> Vec<u8> {
    let payload = checkpoint.to_text();
    let body = raw_body(
        slot,
        generation,
        &label.len().to_string(),
        label.as_bytes(),
        &checkpoint.next_tick().to_string(),
        &checkpoint.next_frame().to_string(),
        &checkpoint.scene_count().to_string(),
        checkpoint.state().name(),
        &payload.len().to_string(),
        payload.as_bytes(),
    );
    wrap_body(&body)
}

/// Split a valid body into its metadata lines (including the trailing newline
/// of `state ...`) and the `payload\n<payload>` tail.
pub fn split_body(body: &[u8]) -> (&[u8], &[u8]) {
    let marker = b"\npayload\n";
    let position = body
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("payload marker present");
    let cut = position + 1;
    (&body[..cut], &body[cut..])
}

/// Replace (or add) one `name value` line in the metadata part of a body,
/// leaving the payload untouched.
pub fn with_meta_line(body: &[u8], name: &str, value: &str) -> Vec<u8> {
    let (meta, tail) = split_body(body);
    let meta_text = std::str::from_utf8(meta).expect("metadata is UTF-8");
    let prefix = format!("{name} ");
    let mut out = String::new();
    let mut found = false;
    for line in meta_text.split_inclusive('\n') {
        if line.starts_with(&prefix) {
            out.push_str(&prefix);
            out.push_str(value);
            out.push('\n');
            found = true;
        } else {
            out.push_str(line);
        }
    }
    assert!(found, "metadata line `{name}` not found");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(tail);
    bytes
}

/// Everything after the magic and digest lines of a container.
pub fn body_of(container: &[u8]) -> &[u8] {
    let first = container
        .iter()
        .position(|&byte| byte == b'\n')
        .expect("magic line");
    let second = container[first + 1..]
        .iter()
        .position(|&byte| byte == b'\n')
        .expect("digest line")
        + first
        + 1;
    &container[second + 1..]
}

/// Re-wrap a body under an explicit digest line (without checking it).
pub fn wrap_with_digest(body: &[u8], digest: &str) -> Vec<u8> {
    let mut out = format!("{MAGIC}\n{digest}\n").into_bytes();
    out.extend_from_slice(body);
    out
}

/// Remove one `name value` line from the metadata part of a body.
pub fn without_meta_line(body: &[u8], name: &str) -> Vec<u8> {
    let (meta, tail) = split_body(body);
    let meta_text = std::str::from_utf8(meta).expect("metadata is UTF-8");
    let prefix = format!("{name} ");
    let mut out = String::new();
    let mut removed = false;
    for line in meta_text.split_inclusive('\n') {
        if line.starts_with(&prefix) {
            removed = true;
        } else {
            out.push_str(line);
        }
    }
    assert!(removed, "metadata line `{name}` not found");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(tail);
    bytes
}

/// Replace the raw label bytes of a body with `label`, adjusting `label_len`
/// to match unless `fixed_len` overrides the declared length.
pub fn with_label(body: &[u8], label: &[u8], fixed_len: Option<&str>) -> Vec<u8> {
    let (meta, tail) = split_body(body);
    let meta_text = std::str::from_utf8(meta).expect("metadata is UTF-8");
    let mut out: Vec<u8> = Vec::new();
    for line in meta_text.split_inclusive('\n') {
        if line.starts_with("label_len ") {
            out.extend_from_slice(b"label_len ");
            match fixed_len {
                Some(text) => out.extend_from_slice(text.as_bytes()),
                None => out.extend_from_slice(label.len().to_string().as_bytes()),
            }
            out.push(b'\n');
        } else if line.starts_with("label ") {
            out.extend_from_slice(b"label ");
            out.extend_from_slice(label);
            out.push(b'\n');
        } else {
            out.extend_from_slice(line.as_bytes());
        }
    }
    out.extend_from_slice(tail);
    out
}
