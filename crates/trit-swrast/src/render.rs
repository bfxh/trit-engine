//! Renderer constants, `RenderStats`, `Swrast` and its frame-sink / view-backend impls.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Near plane in metres. Triangles crossing it are dropped, not clipped.
pub const NEAR_M: f32 = 0.15;

/// Far plane for the frustum test, metres. The fog has faded the ground to the sky
/// long before this, so nothing beyond it would have been visible anyway.
pub const FAR_M: f32 = 500.0;

/// Camera height above the procedural ground, in metres.
pub const EYE_M: f32 = 4.0;

/// Average of the two checker colours, what a distant cell fades into.
pub(super) const GROUND_MEAN: [f32; 3] = [0.405, 0.435, 0.38];

/// Checker cell size in metres. At eye height a one-metre cell covers ~150 px on
/// a 960-wide frame, which reads as bands rather than a grid.
pub(super) const CELL_M: f32 = 1.0;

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
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) culling: bool,
    pub(super) color: Vec<u8>,
    pub(super) depth: Vec<f32>,
    pub(super) stats: RenderStats,
    pub(super) frames: u64,
    pub(super) last_hash: u64,
    pub(super) anchor_m: [f32; 3],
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
    pub(super) fn render(&mut self, frame: &SceneFrame) {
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

    pub(super) fn paint_background(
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
    pub(super) fn draw_cube(&mut self, c: &[[f32; 3]], tint: [f32; 3]) -> (u32, u32) {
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
    pub(super) fn draw_capsule(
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

    pub(super) fn fill_triangle(
        &mut self,
        a: [f32; 3],
        b: [f32; 3],
        c: [f32; 3],
        rgb: [f32; 3],
    ) -> u32 {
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
