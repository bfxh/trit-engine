//! **L4 · presentation** — turns a `SceneFrame` into pixels. Knows no bodies, no ticks, no loop.
//!
//! A reference rasterizer that implements [`ViewBackend`]: submit a `SceneFrame`,
//! get real pixels back.
//!
//! Everything up to this crate submitted to `HashBackend`, which mixes the frame
//! into a `u64` — enough to prove the loop hands over the right numbers, not
//! enough to prove the numbers *mean* anything. This backend does the actual
//! work: camera basis, perspective projection, z-buffered rasterization, a
//! procedural sky and ground. The loop cannot tell the difference; the output is
//! an RGBA image instead of a hash.
//!
//! Deliberate limits, because this is a reference and not a renderer worth
//! optimizing:
//!
//! - No GPU, no swapchain: one `submit` writes one framebuffer and measures how
//!   long it took, which is exactly what the `submit` stage of the latency budget
//!   needs to know. The rasterizer itself stays single-threaded; running it off
//!   the loop thread is [`RenderThread`]'s job, not its own.
//! - Instances carry a position and, for spheres, a rotation. A box hint draws
//!   its real three-axis half extents, a capsule hint draws a tessellated
//!   capsule, and an unhinted instance falls back to the asset-sized cube. A
//!   floating-sphere marker makes a rolling sphere visibly rotate. Enough to see
//!   motion, occlusion and interpolation, not a production mesh.
//! - No clipping: a triangle with any vertex behind `near` is dropped. Cubes
//!   clipping the camera pop out instead of being cut.
//! - UI is not composed and no hit testing happens here — `FrameOutput::hits` is
//!   empty, because the backend never sees the pointer.
//!
//! The ground is anchored to *world* space, but the view contract is
//! camera-relative by design (`InstanceView::transform_m` is already relative to
//! the camera). A real renderer gets the camera's world transform from the game
//! world, not from the frame, so this backend takes it out of band through
//! [`Swrast::set_world_anchor`].

#![forbid(unsafe_code)]

mod thread;

pub use thread::{now_ns, FrameSink, Handoff, RenderThread, RenderedFrame, ThreadStats};

use std::f32::consts::PI;
use std::io::{self, Write};
use std::time::Instant;

use trit_spatial::{AabbM, Frustum};
use trit_view_adapter::{shape_hint, FrameOutput, SceneFrame, ShapeView, ViewBackend, ViewError};

/// Near plane in metres. Triangles crossing it are dropped, not clipped.
pub const NEAR_M: f32 = 0.15;
/// Far plane for the frustum test, metres. The fog has faded the ground to the sky
/// long before this, so nothing beyond it would have been visible anyway.
pub const FAR_M: f32 = 500.0;

/// Camera height above the procedural ground, in metres.
pub const EYE_M: f32 = 4.0;

/// Average of the two checker colours, what a distant cell fades into.
const GROUND_MEAN: [f32; 3] = [0.405, 0.435, 0.38];

/// Checker cell size in metres. At eye height a one-metre cell covers ~150 px on
/// a 960-wide frame, which reads as bands rather than a grid.
const CELL_M: f32 = 1.0;

/// What the last submit cost and covered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RenderStats {
    /// Triangles that survived the near-plane test (six per box face pair, or
    /// the capsule mesh's count).
    pub triangles: u32,
    /// Instances rejected by the frustum test before any projection work.
    pub culled: u32,
    /// Pixels the cubes actually wrote (after the depth test).
    pub covered_px: u32,
    /// Wall time spent inside `submit`.
    pub submit_ns: u64,
}

/// A deterministic CPU rasterizer: RGBA8 framebuffer, z-buffer, no state outside
/// this struct.
#[derive(Debug)]
pub struct Swrast {
    width: u32,
    height: u32,
    culling: bool,
    color: Vec<u8>,
    depth: Vec<f32>,
    stats: RenderStats,
    frames: u64,
    last_hash: u64,
    anchor_m: [f32; 3],
}

impl Swrast {
    /// Framebuffer of `width` × `height` pixels.
    pub fn new(width: u32, height: u32) -> Self {
        assert!(width > 0 && height > 0, "framebuffer must be non-empty");
        Self {
            width,
            height,
            culling: true,
            color: vec![0; (width * height * 4) as usize],
            depth: vec![0.0; (width * height) as usize],
            stats: RenderStats::default(),
            frames: 0,
            last_hash: 0,
            anchor_m: [0.0, 0.0, 0.0],
        }
    }

    /// Where the camera stands in world space, in metres.
    ///
    /// Only used to anchor the procedural ground and its checker pattern; the
    /// scene itself is camera-relative. Call it before every submit with the
    /// camera's world position or the ground will appear frozen while the player
    /// walks.
    pub fn set_world_anchor(&mut self, anchor_m: [f32; 3]) {
        self.anchor_m = anchor_m;
    }

    /// Turn the frustum test on or off. On by default; off is for A/B runs that
    /// want to measure what it buys.
    pub fn with_culling(mut self, culling: bool) -> Self {
        self.culling = culling;
        self
    }

    /// Framebuffer size.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// RGBA8 pixels of the last submitted frame, row-major from the top left.
    pub fn pixels(&self) -> &[u8] {
        &self.color
    }

    /// Stats of the last submit.
    pub fn stats(&self) -> RenderStats {
        self.stats
    }

    /// Frames rendered so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// FNV-1a hash of the last frame, the same number `FrameOutput` reports.
    pub fn last_hash(&self) -> u64 {
        self.last_hash
    }

    /// Writes the last frame as a binary PPM (`P6`), 8 bits per channel.
    ///
    /// PPM on purpose: no encoder dependency, and every image tool reads it.
    pub fn write_ppm<W: Write>(&self, mut out: W) -> io::Result<()> {
        write!(out, "P6\n{} {}\n255\n", self.width, self.height)?;
        let mut rgb = Vec::with_capacity((self.width * self.height * 3) as usize);
        for pixel in self.color.as_chunks::<4>().0 {
            rgb.extend_from_slice(&pixel[..3]);
        }
        out.write_all(&rgb)
    }

    /// Renders one frame into the framebuffer and returns the pixels' hash.
    fn render(&mut self, frame: &SceneFrame) {
        let camera = &frame.snapshot.camera;
        let (right, up, fwd) = basis(camera.yaw_deg, camera.pitch_deg);
        let f = 1.0 / (camera.fov_y_deg * 0.5 * PI / 180.0).tan();
        let aspect = self.width as f32 / self.height as f32;

        self.paint_background(right, up, fwd, aspect, f);
        self.depth.fill(0.0);

        let mut triangles = 0u32;
        let mut covered = 0u32;
        let mut culled = 0u32;
        // Same parameters the projection below uses, so a cull decision and a
        // draw decision cannot disagree about the view.
        let frustum = Frustum::at_origin(
            camera.yaw_deg,
            camera.pitch_deg,
            camera.fov_y_deg,
            aspect,
            NEAR_M,
            FAR_M,
        );
        for instance in &frame.snapshot.instances {
            let position = trit_view_adapter::interpolate(instance, frame.alpha);
            let rotation = trit_view_adapter::interpolate_rotation(instance, frame.alpha);
            let tint = tint(instance.asset.get(), instance.flags);
            // The formal shape slot is authoritative. The `flags` hint is only
            // consulted for producers that still speak view-api/0; when both are
            // present the exact slot wins, so a 20 m wall is no longer clamped
            // to the 12.7 m hint ceiling.
            let capsule = match instance.shape {
                Some(ShapeView::Capsule {
                    radius_m,
                    half_height_m,
                }) => Some((radius_m, half_height_m)),
                Some(ShapeView::Box { .. }) => None,
                None => shape_hint::decode_capsule(instance.flags)
                    .map(|(radius, half)| (radius as f32 / 1_000.0, half as f32 / 1_000.0)),
            };
            let box_half = match instance.shape {
                Some(ShapeView::Box { half_m }) => Some(half_m),
                Some(ShapeView::Capsule { .. }) => None,
                None => shape_hint::decode_box(instance.flags).map(|half| {
                    [
                        half[0] as f32 / 1_000.0,
                        half[1] as f32 / 1_000.0,
                        half[2] as f32 / 1_000.0,
                    ]
                }),
            };
            if let Some((radius, half)) = capsule {
                let envelope = AabbM {
                    min: [
                        position[0] - radius,
                        position[1] - half - radius,
                        position[2] - radius,
                    ],
                    max: [
                        position[0] + radius,
                        position[1] + half + radius,
                        position[2] + radius,
                    ],
                };
                if self.culling && !frustum.visible(&envelope) {
                    culled += 1;
                    continue;
                }
                let (wrote, drawn) = self.draw_capsule(
                    position, radius, half, right, up, fwd, aspect, f, tint, rotation,
                );
                triangles += drawn;
                covered += wrote;
                continue;
            }
            if let Some(half) = box_half {
                let envelope = AabbM {
                    min: [
                        position[0] - half[0],
                        position[1] - half[1],
                        position[2] - half[2],
                    ],
                    max: [
                        position[0] + half[0],
                        position[1] + half[1],
                        position[2] + half[2],
                    ],
                };
                if self.culling && !frustum.visible(&envelope) {
                    culled += 1;
                    continue;
                }
                let Some(corners) = project_box(
                    position,
                    half,
                    right,
                    up,
                    fwd,
                    aspect,
                    f,
                    self.width,
                    self.height,
                ) else {
                    continue;
                };
                let (wrote, drawn) = self.draw_cube(&corners, tint);
                triangles += drawn;
                covered += wrote;
                continue;
            }
            let half_m = 0.5 + (instance.asset.get() % 3) as f32 * 0.35;
            if self.culling && !frustum.visible(&AabbM::cube(position, half_m)) {
                culled += 1;
                continue;
            }
            let Some(corners) = project_box(
                position,
                [half_m; 3],
                right,
                up,
                fwd,
                aspect,
                f,
                self.width,
                self.height,
            ) else {
                continue;
            };
            let (wrote, drawn) = self.draw_cube(&corners, tint);
            triangles += drawn;
            covered += wrote;
        }

        self.last_hash = fnv(self.color.as_slice());
        self.frames += 1;
        self.stats = RenderStats {
            triangles,
            culled,
            covered_px: covered,
            submit_ns: 0,
        };
    }

    fn paint_background(
        &mut self,
        right: [f32; 3],
        up: [f32; 3],
        fwd: [f32; 3],
        aspect: f32,
        f: f32,
    ) {
        let (w, h) = (self.width as f32, self.height as f32);
        let anchor = self.anchor_m;
        let horizon = [0.72f32, 0.80, 0.90];
        let zenith = [0.30f32, 0.48, 0.82];
        let a_step = 2.0 * aspect / (w * f);
        let a0 = aspect / f - a_step * 0.5;
        for py in 0..self.height {
            let ndc_y = 1.0 - 2.0 * (py as f32 + 0.5) / h;
            let b = ndc_y / f;
            // `right` is flat (right[1] == 0), so the ray's height is the same
            // across the whole row: a row is either entirely sky or entirely
            // ground. That turns half the framebuffer into a row fill.
            let dy = fwd[1] + up[1] * b;
            let row = py * self.width;
            if dy >= -1e-4 {
                let sky_t = (ndc_y * 0.5 + 0.5).clamp(0.0, 1.0);
                let sky = lerp3(horizon, zenith, sky_t);
                let packed = [to_u8(sky[0]), to_u8(sky[1]), to_u8(sky[2]), 255];
                let start = (row * 4) as usize;
                let end = ((row + self.width) * 4) as usize;
                for pixel in self.color[start..end].as_chunks_mut::<4>().0 {
                    pixel.copy_from_slice(&packed);
                }
                continue;
            }
            // Ray parameter for the plane y = -EYE_M; the hit point needs no
            // normalisation, and |(1, a, b)| ≈ 1 + (a² + b²)/2 is within 2% at a
            // normal field of view.
            let t = EYE_M / -dy;
            let base = [
                anchor[0] + (fwd[0] + up[0] * b) * t,
                anchor[2] + (fwd[2] + up[2] * b) * t,
            ];
            let step = [right[0] * t, right[2] * t];
            let flat_b = b * b;
            let start = (row * 4) as usize;
            let end = ((row + self.width) * 4) as usize;
            for (px, pixel) in self.color[start..end]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .enumerate()
            {
                let a = a0 + a_step * px as f32;
                let wx = base[0] + step[0] * a;
                let wz = base[1] + step[1] * a;
                let cell = (((wx / CELL_M).floor() as i64) + ((wz / CELL_M).floor() as i64)) & 1;
                let base_rgb = if cell == 0 {
                    [0.44, 0.47, 0.41]
                } else {
                    [0.37, 0.40, 0.35]
                };
                let distance = t * (1.0 + 0.5 * (a * a + flat_b));
                // One metre per cell aliases into bands long before the fog hides
                // it, so cells fade to their average as they shrink below a pixel:
                // the crudest possible mip level, and enough to keep the horizon
                // quiet.
                let lod = ((distance - 22.0) / 40.0).clamp(0.0, 1.0);
                let cell_rgb = lerp3(base_rgb, GROUND_MEAN, lod);
                let fog = (distance / (distance + 35.0)).clamp(0.0, 0.92);
                let rgb = lerp3(cell_rgb, horizon, fog);
                pixel[0] = to_u8(rgb[0]);
                pixel[1] = to_u8(rgb[1]);
                pixel[2] = to_u8(rgb[2]);
                pixel[3] = 255;
            }
        }
    }

    /// Draws the six faces of a projected cube; returns (written pixels, triangles).
    fn draw_cube(&mut self, c: &[[f32; 3]], tint: [f32; 3]) -> (u32, u32) {
        // Cube corners are indexed by bit: x = bit 0, y = bit 1, z = bit 2.
        const FACES: [[usize; 4]; 6] = [
            [0, 1, 3, 2], // -z
            [4, 6, 7, 5], // +z
            [0, 4, 5, 1], // -y
            [2, 3, 7, 6], // +y
            [0, 2, 6, 4], // -x
            [1, 5, 7, 3], // +x
        ];
        const NORMALS: [[f32; 3]; 6] = [
            [0.0, 0.0, -1.0],
            [0.0, 0.0, 1.0],
            [0.0, -1.0, 0.0],
            [0.0, 1.0, 0.0],
            [-1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
        ];
        let light = normalize3([0.42, 0.82, 0.38]);
        let mut written = 0u32;
        let mut drawn = 0u32;
        for (face, normal) in FACES.iter().zip(NORMALS.iter()) {
            let shade = 0.32 + 0.68 * dot3(*normal, light).max(0.0);
            let rgb = [tint[0] * shade, tint[1] * shade, tint[2] * shade];
            let quad = [c[face[0]], c[face[1]], c[face[2]], c[face[3]]];
            for tri in [[0usize, 1, 2], [0, 2, 3]] {
                let (a, b, dd) = (quad[tri[0]], quad[tri[1]], quad[tri[2]]);
                written += self.fill_triangle(a, b, dd, rgb);
                drawn += 1;
            }
        }
        (written, drawn)
    }

    /// Rasterize a vertical capsule as a triangle mesh: a cylinder plus two
    /// hemispherical caps. It is still the flat-shaded reference look, but the
    /// silhouette and depth now follow the rounded shape.
    ///
    /// A sphere (`half_height == 0`) uses the rotation to tint two orthogonal
    /// bands on its surface. The silhouette alone cannot show a roll, because
    /// every sphere looks the same from every angle; the bands make the
    /// orientation visible without changing the collider.
    #[allow(clippy::too_many_arguments)]
    fn draw_capsule(
        &mut self,
        center: [f32; 3],
        radius: f32,
        half_height: f32,
        right: [f32; 3],
        up: [f32; 3],
        fwd: [f32; 3],
        aspect: f32,
        f: f32,
        tint: [f32; 3],
        rotation: Option<[f32; 4]>,
    ) -> (u32, u32) {
        let light = normalize3([0.42, 0.82, 0.38]);
        let mut written = 0u32;
        let mut drawn = 0u32;
        for triangle in capsule_triangles(center, radius, half_height) {
            let mut screen = [[0.0f32; 3]; 3];
            let mut behind = false;
            for (slot, point) in screen.iter_mut().zip(triangle.iter()) {
                match project_point(*point, right, up, fwd, aspect, f, self.width, self.height) {
                    Some(projected) => *slot = projected,
                    None => {
                        behind = true;
                        break;
                    }
                }
            }
            if behind {
                continue;
            }
            let world = triangle;
            let mut normal = normalize3(cross(sub3(world[1], world[0]), sub3(world[2], world[0])));
            let face = [
                (world[0][0] + world[1][0] + world[2][0]) / 3.0,
                (world[0][1] + world[1][1] + world[2][1]) / 3.0,
                (world[0][2] + world[1][2] + world[2][2]) / 3.0,
            ];
            let axis_y = face[1].clamp(center[1] - half_height, center[1] + half_height);
            let outward = [face[0] - center[0], face[1] - axis_y, face[2] - center[2]];
            if dot3(normal, outward) < 0.0 {
                normal = [-normal[0], -normal[1], -normal[2]];
            }
            if edge(screen[0], screen[1], screen[2]) < 0.0 {
                screen.swap(1, 2);
            }
            let shade = 0.32 + 0.68 * dot3(normal, light).max(0.0);
            let mut rgb = [tint[0] * shade, tint[1] * shade, tint[2] * shade];
            if half_height <= f32::EPSILON {
                if let Some(q) = rotation {
                    let local = rotate_quat([-q[0], -q[1], -q[2], q[3]], normalize3(outward));
                    let band_x = local[0].abs() < 0.18;
                    let band_y = local[1].abs() < 0.18;
                    if band_x || band_y {
                        let marker = if band_x && band_y {
                            [1.0, 1.0, 0.92]
                        } else if band_x {
                            [1.0, 0.72, 0.18]
                        } else {
                            [0.18, 0.82, 1.0]
                        };
                        rgb = [marker[0] * shade, marker[1] * shade, marker[2] * shade];
                    }
                }
            }
            written += self.fill_triangle(screen[0], screen[1], screen[2], rgb);
            drawn += 1;
        }
        (written, drawn)
    }

    fn fill_triangle(&mut self, a: [f32; 3], b: [f32; 3], c: [f32; 3], rgb: [f32; 3]) -> u32 {
        let area = edge(a, b, c);
        if area.abs() < 1e-9 {
            return 0;
        }
        let inv_area = 1.0 / area;
        let min_x = a[0].min(b[0]).min(c[0]).floor().max(0.0) as i32;
        let max_x = a[0].max(b[0]).max(c[0]).ceil().min(self.width as f32 - 1.0) as i32;
        let min_y = a[1].min(b[1]).min(c[1]).floor().max(0.0) as i32;
        let max_y = a[1]
            .max(b[1])
            .max(c[1])
            .ceil()
            .min(self.height as f32 - 1.0) as i32;
        let mut written = 0u32;
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let p = [px as f32 + 0.5, py as f32 + 0.5, 0.0];
                let w0 = edge(b, c, p) * inv_area;
                let w1 = edge(c, a, p) * inv_area;
                let w2 = edge(a, b, p) * inv_area;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                // 1/z is affine in screen space, z itself is not.
                let inv_z = w0 * a[2] + w1 * b[2] + w2 * c[2];
                let idx = (py as u32 * self.width + px as u32) as usize;
                if inv_z <= self.depth[idx] {
                    continue;
                }
                self.depth[idx] = inv_z;
                let out = idx * 4;
                self.color[out] = to_u8(rgb[0]);
                self.color[out + 1] = to_u8(rgb[1]);
                self.color[out + 2] = to_u8(rgb[2]);
                self.color[out + 3] = 255;
                written += 1;
            }
        }
        written
    }
}

impl FrameSink for Swrast {
    fn size(&self) -> (u32, u32) {
        Swrast::size(self)
    }

    /// Every pixel, so the render thread can hand a frame over without the loop
    /// having to race the next `submit`. A 960×540 frame is 2.0 MB; the copy
    /// happens on the worker, not on the game loop.
    fn copy_pixels(&self) -> Option<Vec<u8>> {
        Some(Swrast::pixels(self).to_vec())
    }

    fn set_anchor(&mut self, anchor_m: [f32; 3]) {
        Swrast::set_world_anchor(self, anchor_m);
    }
}

impl ViewBackend for Swrast {
    fn submit(&mut self, frame: &SceneFrame) -> Result<FrameOutput, ViewError> {
        frame.validate()?;
        let start = Instant::now();
        self.render(frame);
        let elapsed = start.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        self.stats.submit_ns = elapsed;
        Ok(FrameOutput {
            frame_id: frame.frame_id,
            width: self.width,
            height: self.height,
            pixels_hash: self.last_hash,
            hits: Vec::new(),
        })
    }
}

/// Camera basis from yaw/pitch in degrees: yaw 0 looks along +z, +90 along +x.
fn basis(yaw_deg: f32, pitch_deg: f32) -> ([f32; 3], [f32; 3], [f32; 3]) {
    let yaw = yaw_deg * PI / 180.0;
    let pitch = pitch_deg * PI / 180.0;
    let (sy, cy) = (yaw.sin(), yaw.cos());
    let (sp, cp) = (pitch.sin(), pitch.cos());
    let fwd = [sy * cp, sp, cy * cp];
    // right = normalise(world up × forward), flat by construction.
    let right = normalize3([fwd[2], 0.0, -fwd[0]]);
    let up = [
        fwd[1] * right[2] - fwd[2] * right[1],
        fwd[2] * right[0] - fwd[0] * right[2],
        fwd[0] * right[1] - fwd[1] * right[0],
    ];
    (right, up, fwd)
}

/// Projects the eight corners of a box to screen space, or `None` if any corner
/// is behind the near plane (no clipping, see the crate docs).
#[allow(clippy::too_many_arguments)]
fn project_box(
    center: [f32; 3],
    half: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    fwd: [f32; 3],
    aspect: f32,
    f: f32,
    width: u32,
    height: u32,
) -> Option<[[f32; 3]; 8]> {
    let mut out = [[0.0f32; 3]; 8];
    for (i, slot) in out.iter_mut().enumerate() {
        let p = [
            center[0] + if i & 1 == 0 { -half[0] } else { half[0] },
            center[1] + if i & 2 == 0 { -half[1] } else { half[1] },
            center[2] + if i & 4 == 0 { -half[2] } else { half[2] },
        ];
        let z = dot3(p, fwd);
        if z < NEAR_M {
            return None;
        }
        let x = dot3(p, right);
        let y = dot3(p, up);
        let ndc_x = (x / z) * f / aspect;
        let ndc_y = (y / z) * f;
        *slot = [
            (ndc_x * 0.5 + 0.5) * width as f32,
            (0.5 - ndc_y * 0.5) * height as f32,
            1.0 / z,
        ];
    }
    Some(out)
}

/// Rotate `v` by the unit quaternion `q` (`[x, y, z, w]`).
fn rotate_quat(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let qv = [q[0], q[1], q[2]];
    let t = cross(qv, v);
    let t = [t[0] * 2.0, t[1] * 2.0, t[2] * 2.0];
    let w_t = [t[0] * q[3], t[1] * q[3], t[2] * q[3]];
    add3(v, add3(w_t, cross(qv, t)))
}

/// Project one camera-relative point. `None` means it is behind the near plane.
#[allow(clippy::too_many_arguments)]
fn project_point(
    p: [f32; 3],
    right: [f32; 3],
    up: [f32; 3],
    fwd: [f32; 3],
    aspect: f32,
    f: f32,
    width: u32,
    height: u32,
) -> Option<[f32; 3]> {
    let z = dot3(p, fwd);
    if z < NEAR_M {
        return None;
    }
    let x = dot3(p, right);
    let y = dot3(p, up);
    let ndc_x = (x / z) * f / aspect;
    let ndc_y = (y / z) * f;
    Some([
        (ndc_x * 0.5 + 0.5) * width as f32,
        (0.5 - ndc_y * 0.5) * height as f32,
        1.0 / z,
    ])
}

/// Triangles of a vertical capsule: a cylinder plus two hemispherical caps.
/// Segment count is deliberately low; this is a reference silhouette, not a
/// production tessellator.
fn capsule_triangles(center: [f32; 3], radius: f32, half_height: f32) -> Vec<[[f32; 3]; 3]> {
    const SEGMENTS: usize = 20;
    const CAP_RINGS: usize = 6;
    let bottom_pole = [center[0], center[1] - half_height - radius, center[2]];
    let top_pole = [center[0], center[1] + half_height + radius, center[2]];
    // Cap rings exclude the poles; a fan closes each tip. If the pole ring were
    // included as a zero-radius ring, every triangle touching it would have two
    // identical vertices and the tip would be a hole.
    let mut rings: Vec<Vec<[f32; 3]>> = Vec::with_capacity(2 * CAP_RINGS);
    for i in 1..=CAP_RINGS {
        let phi = -PI / 2.0 + (PI / 2.0) * i as f32 / CAP_RINGS as f32;
        rings.push(capsule_ring(
            center,
            radius * phi.cos(),
            center[1] - half_height + radius * phi.sin(),
        ));
    }
    for i in 0..CAP_RINGS {
        let phi = (PI / 2.0) * i as f32 / CAP_RINGS as f32;
        rings.push(capsule_ring(
            center,
            radius * phi.cos(),
            center[1] + half_height + radius * phi.sin(),
        ));
    }
    let mut triangles = Vec::with_capacity(2 * SEGMENTS + (rings.len() - 1) * SEGMENTS * 2);
    for s in 0..SEGMENTS {
        let j = (s + 1) % SEGMENTS;
        triangles.push([bottom_pole, rings[0][s], rings[0][j]]);
    }
    for pair in rings.windows(2) {
        let (lower, upper) = (&pair[0], &pair[1]);
        for s in 0..SEGMENTS {
            let j = (s + 1) % SEGMENTS;
            triangles.push([lower[s], lower[j], upper[j]]);
            triangles.push([lower[s], upper[j], upper[s]]);
        }
    }
    let last = rings.last().expect("cap rings");
    for s in 0..SEGMENTS {
        let j = (s + 1) % SEGMENTS;
        triangles.push([top_pole, last[s], last[j]]);
    }
    triangles
}

fn capsule_ring(center: [f32; 3], radius: f32, y: f32) -> Vec<[f32; 3]> {
    const SEGMENTS: usize = 20;
    let mut ring = Vec::with_capacity(SEGMENTS);
    for s in 0..SEGMENTS {
        let theta = 2.0 * PI * s as f32 / SEGMENTS as f32;
        ring.push([
            center[0] + radius * theta.cos(),
            y,
            center[2] + radius * theta.sin(),
        ]);
    }
    ring
}

fn add3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn edge(a: [f32; 3], b: [f32; 3], p: [f32; 3]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let n = dot3(v, v).sqrt();
    if n <= f32::EPSILON {
        return [0.0, 0.0, 0.0];
    }
    [v[0] / n, v[1] / n, v[2] / n]
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Stable colour per asset: hue from the id, saturation/value fixed so cubes stay
/// readable against the ground.
fn tint(asset: u64, flags: u32) -> [f32; 3] {
    let hue = ((asset.wrapping_mul(2_654_435_761) >> 8) & 0xffff) as f32 / 65_535.0;
    let mut rgb = hsv_to_rgb(hue, 0.55, 0.92);
    if flags & 1 != 0 {
        // Flagged instances read as hot: keeps golden-image diffs legible.
        rgb = [0.92, 0.36, 0.24];
    }
    rgb
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let i = (h * 6.0).floor() as i32;
    let f = h * 6.0 - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i.rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

fn fnv(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use trit_kernel::prelude::*;
    use trit_view_adapter::{CameraPose, InstanceSpec, ShapeSpec, ViewAdapter};

    const W: u32 = 64;
    const H: u32 = 48;

    /// Adapter over a two-frame hierarchy, plus the landing frame's id.
    fn setup() -> (ViewAdapter, FrameId) {
        let mut frames = FrameGraph::new();
        let universe = frames
            .add_root("Universe", FrameKind::Universe)
            .expect("root");
        let terra = frames
            .add_child(
                universe,
                "Terra",
                FrameKind::Planet,
                FrameTransform::from_translation(Vec3Mm::ZERO),
            )
            .expect("terra");
        let landing = frames
            .add_child(
                terra,
                "Terra.Landing",
                FrameKind::LandingZone,
                FrameTransform::from_translation(Vec3Mm::ZERO),
            )
            .expect("landing");
        (ViewAdapter::new(frames), landing)
    }

    fn spec(
        frame: FrameId,
        id: u64,
        asset: u64,
        at_mm: [i64; 3],
        prev_mm: Option<[i64; 3]>,
    ) -> InstanceSpec {
        InstanceSpec {
            id,
            asset,
            position: WorldPos::new(frame, Vec3Mm::new(at_mm[0], at_mm[1], at_mm[2])),
            prev_position: prev_mm.map(|p| WorldPos::new(frame, Vec3Mm::new(p[0], p[1], p[2]))),
            rotation_q30: None,
            prev_rotation_q30: None,
            shape: None,
            flags: 0,
        }
    }

    fn submit(
        adapter: &mut ViewAdapter,
        backend: &mut Swrast,
        camera: WorldPos,
        yaw_deg: f32,
        instances: &[InstanceSpec],
        alpha: f32,
    ) -> u64 {
        let snapshot = adapter
            .build_snapshot(Tick(0), camera, CameraPose::new(yaw_deg, 0.0), instances)
            .expect("snapshot");
        let frame = adapter
            .build_frame(snapshot, alpha, [0.1, 0.12, 0.16, 1.0], Vec::new())
            .expect("frame");
        backend.submit(&frame).expect("submit").pixels_hash
    }

    fn pixel(backend: &Swrast, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * backend.size().0 + x) * 4) as usize;
        let p = &backend.pixels()[idx..idx + 4];
        [p[0], p[1], p[2], p[3]]
    }

    fn centroid_x(backend: &Swrast, reference: &[u8]) -> f32 {
        let (w, h) = backend.size();
        let mut sum = 0f64;
        let mut count = 0u64;
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                if backend.pixels()[idx..idx + 3] != reference[idx..idx + 3] {
                    sum += x as f64;
                    count += 1;
                }
            }
        }
        if count == 0 {
            return f32::NAN;
        }
        (sum / count as f64) as f32
    }

    #[test]
    fn empty_scene_is_sky_over_ground_and_stable() {
        let (mut adapter, frame_id) = setup();
        let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
        let mut backend = Swrast::new(W, H);
        let first = submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
        assert_eq!(backend.stats().triangles, 0);
        assert_eq!(backend.stats().covered_px, 0);

        let top = pixel(&backend, W / 2, 2);
        let bottom = pixel(&backend, W / 2, H - 2);
        assert!(top[2] > top[0], "sky is blue: {top:?}");
        assert!(bottom[1] > bottom[2], "ground is green-grey: {bottom:?}");

        let second = submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
        assert_eq!(first, second, "same frame must hash the same");
        assert_eq!(backend.frames(), 2);
    }

    #[test]
    fn culling_drops_instances_behind_the_camera_and_keeps_the_image() {
        let (mut adapter, landing) = setup();
        let camera = WorldPos::new(landing, Vec3Mm::ZERO);
        // One cube ahead, two behind: those two must be rejected before
        // projection, and rejecting them must not change a single pixel.
        let instances = [
            spec(landing, 1, 0, [0, 0, 6_000], None),
            spec(landing, 2, 1, [0, 0, -8_000], None),
            spec(landing, 3, 2, [0, 0, -20_000], None),
        ];
        let mut on = Swrast::new(W, H);
        let hash_on = submit(&mut adapter, &mut on, camera, 0.0, &instances, 0.0);
        assert_eq!(on.stats().culled, 2);

        let mut off = Swrast::new(W, H).with_culling(false);
        let hash_off = submit(&mut adapter, &mut off, camera, 0.0, &instances, 0.0);
        assert_eq!(off.stats().culled, 0);
        assert_eq!(on.pixels(), off.pixels());
        assert_eq!(hash_on, hash_off);
    }

    #[test]
    fn a_cube_in_front_covers_pixels() {
        let (mut adapter, frame_id) = setup();
        let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
        let mut backend = Swrast::new(W, H);
        submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
        let empty = pixel(&backend, W / 2, H / 2);

        let cube = spec(frame_id, 1, 100, [0, 0, 4_000], None);
        submit(&mut adapter, &mut backend, camera, 0.0, &[cube], 0.0);
        assert!(
            backend.stats().triangles >= 6,
            "{}",
            backend.stats().triangles
        );
        assert!(backend.stats().covered_px > 0);
        assert_ne!(
            pixel(&backend, W / 2, H / 2),
            empty,
            "the cube covers the centre"
        );
    }

    #[test]
    fn a_capsule_hint_draws_a_rounded_silhouette() {
        let (mut adapter, landing) = setup();
        let camera = WorldPos::new(landing, Vec3Mm::ZERO);
        let mut backend = Swrast::new(W, H);
        submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
        let empty = backend.pixels().to_vec();

        let mesh = capsule_triangles([0.0, 0.0, 0.0], 1.0, 2.0);
        assert_eq!(mesh.len(), 480, "6 cap rings + 20 segments");
        for triangle in &mesh {
            let area = cross(
                sub3(triangle[1], triangle[0]),
                sub3(triangle[2], triangle[0]),
            );
            assert!(
                dot3(area, area) > 1e-12,
                "pole fans must not leave degenerate tip triangles"
            );
        }

        let mut capsule = spec(landing, 1, 100, [0, 0, 6_000], None);
        capsule.flags = shape_hint::with_capsule(0, 1_000, 2_000);
        submit(&mut adapter, &mut backend, camera, 0.0, &[capsule], 0.0);

        assert!(backend.stats().triangles > 100, "capsule mesh must be used");
        assert!(backend.stats().covered_px > 0);
        let row_diff = |y: u32| {
            (0..W)
                .filter(|&x| {
                    let idx = ((y * W + x) * 4) as usize;
                    backend.pixels()[idx..idx + 3] != empty[idx..idx + 3]
                })
                .count()
        };
        let centre = row_diff(H / 2);
        let near_cap = row_diff(6);
        assert!(
            centre > 10,
            "the cylinder should cover the middle: {centre}"
        );
        assert!(
            near_cap < centre,
            "the top cap must narrow: {near_cap} vs {centre}"
        );
    }

    #[test]
    fn a_rotated_sphere_shows_its_bands() {
        let (mut adapter, landing) = setup();
        let camera = WorldPos::new(landing, Vec3Mm::ZERO);
        let mut backend = Swrast::new(W, H);
        let mut sphere = spec(landing, 1, 100, [0, 0, 6_000], None);
        sphere.shape = Some(ShapeSpec::Capsule {
            radius_mm: 2_000,
            half_height_mm: 0,
        });
        sphere.flags = shape_hint::with_capsule(0, 2_000, 0);
        sphere.rotation_q30 = Some([0, 0, 0, 1_073_741_824]);
        sphere.prev_rotation_q30 = sphere.rotation_q30;
        submit(&mut adapter, &mut backend, camera, 0.0, &[sphere], 0.0);
        let flat = backend.pixels().to_vec();
        assert!(backend.stats().covered_px > 0);
        let flat = flat.as_chunks::<4>().0;

        let angle = std::f32::consts::FRAC_PI_4 * 0.5;
        let q30 = [
            0,
            0,
            (angle.sin() * 1_073_741_824.0).round() as i32,
            (angle.cos() * 1_073_741_824.0).round() as i32,
        ];
        let mut rotated = spec(landing, 1, 100, [0, 0, 6_000], None);
        rotated.shape = Some(ShapeSpec::Capsule {
            radius_mm: 2_000,
            half_height_mm: 0,
        });
        rotated.flags = shape_hint::with_capsule(0, 2_000, 0);
        rotated.rotation_q30 = Some(q30);
        rotated.prev_rotation_q30 = Some(q30);
        submit(&mut adapter, &mut backend, camera, 0.0, &[rotated], 0.0);

        let changed = flat
            .iter()
            .zip(backend.pixels().as_chunks::<4>().0)
            .filter(|(before, after)| before != after)
            .count();
        assert!(
            changed > 10,
            "the rotation bands must move: {changed} pixels"
        );
    }

    #[test]
    fn a_box_hint_uses_three_half_extents() {
        let (mut adapter, landing) = setup();
        let camera = WorldPos::new(landing, Vec3Mm::ZERO);

        let mut thin = spec(landing, 1, 100, [0, 0, 6_000], None);
        thin.flags = shape_hint::with_box(0, [500, 100, 100]);
        let mut thick = spec(landing, 2, 100, [0, 0, 6_000], None);
        thick.flags = shape_hint::with_box(0, [500, 500, 500]);

        let mut thin_backend = Swrast::new(W, H);
        submit(&mut adapter, &mut thin_backend, camera, 0.0, &[thin], 0.0);
        let mut thick_backend = Swrast::new(W, H);
        submit(&mut adapter, &mut thick_backend, camera, 0.0, &[thick], 0.0);

        let thin_px = thin_backend.stats().covered_px;
        let thick_px = thick_backend.stats().covered_px;
        assert!(thin_px > 0, "the thin box is visible");
        assert!(
            thick_px > thin_px * 2,
            "a 500 mm tall face must cover much more than a 100 mm one: {thick_px} vs {thin_px}"
        );
    }

    #[test]
    fn shape_slot_draws_a_box_past_the_hint_ceiling() {
        let (mut adapter, landing) = setup();
        let camera = WorldPos::new(landing, Vec3Mm::ZERO);
        let mut backend = Swrast::new(W, H);
        submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);

        let mut wall = spec(landing, 1, 100, [0, 0, 30_000], None);
        // The legacy hint cannot represent a 20 m half extent; the exact slot
        // still has to draw the whole wall.
        wall.flags = shape_hint::with_box(0, [20_000, 10_000, 500]);
        wall.shape = Some(ShapeSpec::Box {
            half_mm: [20_000, 10_000, 500],
        });
        submit(&mut adapter, &mut backend, camera, 0.0, &[wall], 0.0);

        assert_eq!(backend.stats().triangles, 12);
        assert!(
            backend.stats().covered_px > (W * H) / 2,
            "a 40 m wide wall at 30 m must fill most of the frame: {}",
            backend.stats().covered_px
        );
    }

    #[test]
    fn shape_slot_draws_a_capsule_past_the_hint_ceiling() {
        let (mut adapter, landing) = setup();
        let camera = WorldPos::new(landing, Vec3Mm::ZERO);
        let mut backend = Swrast::new(W, H);
        submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);

        let mut capsule = spec(landing, 1, 100, [0, 0, 30_000], None);
        // Radius 4 m / half-height 12 m is far beyond the 11-bit hint ceiling;
        // with no hint the old path would fall back to a 1 m asset cube.
        capsule.shape = Some(ShapeSpec::Capsule {
            radius_mm: 4_000,
            half_height_mm: 12_000,
        });
        submit(&mut adapter, &mut backend, camera, 0.0, &[capsule], 0.0);

        assert!(backend.stats().triangles > 100, "capsule mesh must be used");
        assert!(backend.stats().covered_px > 0);
    }

    #[test]
    fn shape_slot_wins_over_a_conflicting_legacy_hint() {
        let (mut adapter, landing) = setup();
        let camera = WorldPos::new(landing, Vec3Mm::ZERO);
        let mut backend = Swrast::new(W, H);

        let mut instance = spec(landing, 1, 100, [0, 0, 6_000], None);
        instance.flags = shape_hint::with_capsule(0, 1_000, 2_000);
        instance.shape = Some(ShapeSpec::Box {
            half_mm: [500, 500, 500],
        });
        submit(&mut adapter, &mut backend, camera, 0.0, &[instance], 0.0);

        assert_eq!(
            backend.stats().triangles,
            12,
            "the exact box must win over the capsule hint"
        );
    }

    #[test]
    fn depth_test_keeps_the_near_cube() {
        let (mut adapter, frame_id) = setup();
        let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
        let near = spec(frame_id, 1, 100, [0, 0, 3_000], None);
        let far = spec(frame_id, 2, 101, [0, 0, 6_000], None);

        let mut backend = Swrast::new(W, H);
        submit(
            &mut adapter,
            &mut backend,
            camera,
            0.0,
            std::slice::from_ref(&near),
            0.0,
        );
        let near_only = pixel(&backend, W / 2, H / 2);
        submit(
            &mut adapter,
            &mut backend,
            camera,
            0.0,
            std::slice::from_ref(&far),
            0.0,
        );
        let far_only = pixel(&backend, W / 2, H / 2);
        assert_ne!(near_only, far_only, "the two assets must differ in colour");

        // Far submitted first, so only the depth test can keep the near cube.
        submit(&mut adapter, &mut backend, camera, 0.0, &[far, near], 0.0);
        assert_eq!(
            pixel(&backend, W / 2, H / 2),
            near_only,
            "the near cube wins regardless of submission order"
        );
    }

    #[test]
    fn alpha_places_the_cube_between_the_last_two_steps() {
        let (mut adapter, frame_id) = setup();
        let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
        let moved = spec(
            frame_id,
            1,
            100,
            [2_000, 0, 5_000],
            Some([-2_000, 0, 5_000]),
        );
        let mut backend = Swrast::new(W, H);
        submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
        let empty = backend.pixels().to_vec();

        submit(
            &mut adapter,
            &mut backend,
            camera,
            0.0,
            std::slice::from_ref(&moved),
            0.0,
        );
        let at_prev = centroid_x(&backend, &empty);
        submit(
            &mut adapter,
            &mut backend,
            camera,
            0.0,
            std::slice::from_ref(&moved),
            1.0,
        );
        let at_now = centroid_x(&backend, &empty);
        submit(
            &mut adapter,
            &mut backend,
            camera,
            0.0,
            std::slice::from_ref(&moved),
            0.5,
        );
        let at_half = centroid_x(&backend, &empty);

        assert!(
            at_prev < at_half && at_half < at_now,
            "{at_prev} {at_half} {at_now}"
        );
        let centre = W as f32 / 2.0;
        assert!(
            (at_half - centre).abs() < 1.0,
            "half alpha sits near the centre: {at_half}"
        );
    }

    #[test]
    fn yaw_puts_the_side_cube_in_the_middle() {
        let (mut adapter, frame_id) = setup();
        let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
        let cube = spec(frame_id, 1, 100, [2_000, 0, 4_000], None);
        let mut backend = Swrast::new(W, H);
        submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
        let empty = pixel(&backend, W / 2, H / 2);

        submit(
            &mut adapter,
            &mut backend,
            camera,
            0.0,
            std::slice::from_ref(&cube),
            0.0,
        );
        assert_eq!(
            pixel(&backend, W / 2, H / 2),
            empty,
            "26.6 deg to the right is off centre at yaw 0"
        );

        submit(
            &mut adapter,
            &mut backend,
            camera,
            26.565,
            std::slice::from_ref(&cube),
            0.0,
        );
        assert_ne!(pixel(&backend, W / 2, H / 2), empty, "yawed onto the cube");
    }

    #[test]
    fn world_anchor_moves_the_ground_but_not_the_sky() {
        let (mut adapter, frame_id) = setup();
        let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
        let mut backend = Swrast::new(W, H);
        backend.set_world_anchor([0.0, 0.0, 0.0]);
        submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
        let first = backend.pixels().to_vec();

        backend.set_world_anchor([0.5, 0.0, 0.0]);
        submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
        let second = backend.pixels().to_vec();

        let row = |img: &[u8], y: u32| -> Vec<u8> {
            let start = (y * W * 4) as usize;
            img[start..start + (W * 4) as usize].to_vec()
        };
        assert_eq!(
            row(&first, 2),
            row(&second, 2),
            "sky does not depend on the anchor"
        );
        assert_ne!(row(&first, H - 2), row(&second, H - 2), "the checker does");
    }

    #[test]
    fn write_ppm_has_a_header_and_rgb_payload() {
        let (mut adapter, frame_id) = setup();
        let camera = WorldPos::new(frame_id, Vec3Mm::ZERO);
        let mut backend = Swrast::new(32, 24);
        submit(&mut adapter, &mut backend, camera, 0.0, &[], 0.0);
        let mut out = Vec::new();
        backend.write_ppm(&mut out).expect("write");
        let header = b"P6\n32 24\n255\n";
        assert!(out.starts_with(header));
        assert_eq!(out.len(), header.len() + 32 * 24 * 3);
    }
}
