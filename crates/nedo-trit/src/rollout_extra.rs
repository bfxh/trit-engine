//! Coupled cloth + deformable-body / animated-body ("joint") rollouts,
//! mirroring NeDO's `DeformableBody` and `JointBody` solvers, plus
//! tetrahedral bodies, skinned bodies and surface-bound attachments.
//!
//! Everything here is pure Rust and shares the cloth energy / DAT kernels
//! from the parent module. Body vertices are appended after the cloth vertices
//! in a combined mesh so the same contact detector and DAT projection operate
//! on cloth-cloth, cloth-body and body-cloth pairs.

use super::*;

/// Parameters for `DeformableBody` (NeDO sample config: 100 / 800 / membrane).
#[derive(Clone, Debug)]
pub(super) struct DeformableParams {
    pub target_stiffness: f32,
    pub membrane_stiffness: f32,
    /// "membrane", "laplacian" or "none".
    pub regularization: String,
    pub init_substeps: usize,
    /// True = JointBody (body is prescribed, no body network / elasticity).
    pub joint_mode: bool,
}

impl Default for DeformableParams {
    fn default() -> Self {
        Self {
            target_stiffness: 100.0,
            membrane_stiffness: 800.0,
            regularization: "membrane".into(),
            init_substeps: 8,
            joint_mode: false,
        }
    }
}

/// Cloth model plus a deformable/animated body (surface or tet) and the
/// combined "joint" model used for contacts and DAT.
pub(super) struct CoupledScene {
    pub cloth: ClothModel,
    pub joint: ClothModel,
    pub body_rest: Vec<V3>,
    pub body_faces: Vec<[usize; 3]>,
    pub body_edges: Vec<[usize; 2]>,
    pub body_neighbors: Vec<Vec<usize>>,
    pub body_component_ids: Vec<usize>,
    pub body_component_count: usize,
    body_dm_inv: Vec<DmInv>,
    body_area: Vec<f32>,
    /// Present when the body is a tetrahedral mesh (NeDO TetModel).
    pub body_tet: Option<ClothModel>,
}

impl CoupledScene {
    #[allow(clippy::too_many_arguments)]
    fn assemble(
        cloth: ClothModel,
        body_rest: Vec<V3>,
        body_faces: Vec<[usize; 3]>,
        body_edges: Vec<[usize; 2]>,
        body_neighbors: Vec<Vec<usize>>,
        body_component_ids: Vec<usize>,
        body_component_count: usize,
        body_dm_inv: Vec<DmInv>,
        body_area: Vec<f32>,
        body_tet: Option<ClothModel>,
        cfg: &Config,
    ) -> Self {
        let nv = cloth.vertex_count();
        let mut rest = cloth.rest.clone();
        rest.extend_from_slice(&body_rest);
        let mut faces = cloth.faces.clone();
        for f in &body_faces {
            faces.push([f[0] + nv, f[1] + nv, f[2] + nv]);
        }
        let joint = ClothModel::build(rest, faces, cfg);
        Self {
            cloth,
            joint,
            body_rest,
            body_faces,
            body_edges,
            body_neighbors,
            body_component_ids,
            body_component_count,
            body_dm_inv,
            body_area,
            body_tet,
        }
    }

    pub(super) fn new(
        cloth: ClothModel,
        body_rest: Vec<V3>,
        body_faces: Vec<[usize; 3]>,
        cfg: &Config,
    ) -> Self {
        let body_model = ClothModel::build(body_rest.clone(), body_faces.clone(), cfg);
        Self::assemble(
            cloth,
            body_rest,
            body_faces,
            body_model.edges.clone(),
            body_model.neighbors.clone(),
            body_model.component_ids.clone(),
            body_model.component_count,
            body_model.dm_inv.clone(),
            body_model.area.clone(),
            None,
            cfg,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_tet(
        cloth: ClothModel,
        body_rest: Vec<V3>,
        body_tets: Vec<[usize; 4]>,
        cfg: &Config,
        density: f32,
        mu: f32,
        lam: f32,
    ) -> Self {
        let body_model = ClothModel::build_tet(
            body_rest.clone(),
            body_tets,
            cfg,
            density,
            None,
            None,
            mu,
            lam,
        );
        let body_faces = body_model.faces.clone();
        let body_edges = body_model.edges.clone();
        let body_neighbors = body_model.neighbors.clone();
        let body_component_ids = body_model.component_ids.clone();
        let body_component_count = body_model.component_count;
        Self::assemble(
            cloth,
            body_rest,
            body_faces,
            body_edges,
            body_neighbors,
            body_component_ids,
            body_component_count,
            Vec::new(),
            Vec::new(),
            Some(body_model),
            cfg,
        )
    }
}

/// Detect all contact pairs on the combined mesh, dropping body-body pairs
/// (NeDO's joint detector handles cloth-cloth, cloth-body and body-cloth).
pub(super) fn detect_joint(scene: &CoupledScene, pos: &[V3], cfg: &Config) -> ContactPairs {
    let nv = scene.cloth.vertex_count();
    let nf = scene.cloth.face_count();
    let ne = scene.cloth.edge_count();
    let mut c = detect_contacts(&scene.joint, pos, cfg.query_radius, cfg);
    c.vt.retain(|&(v, f)| !(v >= nv && f >= nf));
    c.ee.retain(|&(ea, eb)| !(ea >= ne && eb >= ne));
    c
}

/// Stable neo-Hookean tet elasticity for the body block at `x[nv..]`.
fn body_tet_gradient(
    body_tet: &ClothModel,
    x: &[V3],
    nv: usize,
    grad: &mut [V3],
    tet_term: &mut f64,
    compute_energy: bool,
) {
    let tet = body_tet.tet.as_ref().expect("tet body model");
    for (ti, &[i, j, k, l]) in tet.tets.iter().enumerate() {
        let ids = [nv + i, nv + j, nv + k, nv + l];
        let dm = &tet.dm_inv[ti];
        let e1 = x[ids[1]] - x[ids[0]];
        let e2 = x[ids[2]] - x[ids[0]];
        let e3 = x[ids[3]] - x[ids[0]];
        let f0 = e1 * dm[0] + e2 * dm[3] + e3 * dm[6];
        let f1 = e1 * dm[1] + e2 * dm[4] + e3 * dm[7];
        let f2 = e1 * dm[2] + e2 * dm[5] + e3 * dm[8];
        let c0 = f1.cross(f2);
        let c1 = f2.cross(f0);
        let c2 = f0.cross(f1);
        let mu = tet.mu;
        let lam = tet.lam;
        let stretch = f0.dot(c0) - 1.0 - mu / lam;
        let invariant = f0.len_sq() + f1.len_sq() + f2.len_sq();
        let vol = tet.volume[ti];
        let value = vol
            * (0.5 * mu * (invariant - 3.0) + 0.5 * lam * stretch * stretch - 0.5 * mu * mu / lam);
        if compute_energy {
            *tet_term += value as f64;
        }
        let pressure = lam * stretch;
        let s0 = f0 * mu + c0 * pressure;
        let s1 = f1 * mu + c1 * pressure;
        let s2 = f2 * mu + c2 * pressure;
        let gj = (s0 * dm[0] + s1 * dm[1] + s2 * dm[2]) * vol;
        let gk = (s0 * dm[3] + s1 * dm[4] + s2 * dm[5]) * vol;
        let gl = (s0 * dm[6] + s1 * dm[7] + s2 * dm[8]) * vol;
        grad[ids[0]] -= gj + gk + gl;
        grad[ids[1]] += gj;
        grad[ids[2]] += gk;
        grad[ids[3]] += gl;
    }
}

#[allow(clippy::too_many_arguments)]
fn combined_energy_and_grad(
    scene: &CoupledScene,
    x: &[V3],
    inertial: &[V3],
    previous: &[V3],
    body_target: &[V3],
    contacts: &ContactPairs,
    cfg: &Config,
    params: &DeformableParams,
    stitches: &StitchData,
    attachment_targets: Option<&[V3]>,
    compute_energy: bool,
    include_body: bool,
) -> (Vec<V3>, EnergyTerms) {
    let nv = scene.cloth.vertex_count();
    let nb = scene.body_rest.len();
    let (mut grad, mut terms) = scene.cloth.energy_and_grad_with_stitches(
        &x[..nv],
        &inertial[..nv],
        &previous[..nv],
        None,
        &ContactPairs::default(),
        cfg,
        stitches,
        compute_energy,
        attachment_targets,
    );
    grad.resize(nv + nb, V3::ZERO);
    let friction = cfg.friction;
    let epsilon = cfg.friction_eps * cfg.dt;
    for &(v, f) in &contacts.vt {
        let ff = scene.joint.faces[f];
        let p = x[v];
        let (cl, bary) = triangle_closest_point(x[ff[0]], x[ff[1]], x[ff[2]], p);
        let sep = p - cl;
        let ids = [v, ff[0], ff[1], ff[2]];
        let weights = [1.0, -bary.x(), -bary.y(), -bary.z()];
        scene.joint.accumulate_cloth_contact(
            x,
            previous,
            ids,
            weights,
            sep,
            cfg,
            friction,
            epsilon,
            &mut grad,
            &mut terms.0,
            compute_energy,
        );
    }
    for &(ea, eb) in &contacts.ee {
        let a = scene.joint.edges[ea];
        let b = scene.joint.edges[eb];
        let ids = [a[0], a[1], b[0], b[1]];
        let (s, t) =
            closest_point_edge_edge(x[ids[0]], x[ids[1]], x[ids[2]], x[ids[3]], cfg.edge_eps);
        let sep =
            (x[ids[0]] + (x[ids[1]] - x[ids[0]]) * s) - (x[ids[2]] + (x[ids[3]] - x[ids[2]]) * t);
        let weights = [1.0 - s, s, t - 1.0, -t];
        scene.joint.accumulate_cloth_contact(
            x,
            previous,
            ids,
            weights,
            sep,
            cfg,
            friction,
            epsilon,
            &mut grad,
            &mut terms.0,
            compute_energy,
        );
    }
    if !include_body {
        return (grad, EnergyTerms(terms.0));
    }
    // Body target spring (NeDO default target_stiffness = 100).
    let kt = params.target_stiffness;
    if kt > 0.0 {
        for j in 0..nb {
            let d = x[nv + j] - body_target[j];
            grad[nv + j] += d * kt;
            if compute_energy {
                terms.0[11] += (0.5 * kt * d.len_sq()) as f64;
            }
        }
    }
    if let Some(body_tet) = &scene.body_tet {
        // Volumetric body: stable neo-Hookean tet elasticity.
        body_tet_gradient(body_tet, x, nv, &mut grad, &mut terms.0[10], compute_energy);
        return (grad, EnergyTerms(terms.0));
    }
    // Surface body regularization toward the target shape.
    let kreg = params.membrane_stiffness;
    if kreg > 0.0 {
        match params.regularization.as_str() {
            "membrane" => {
                let bulk = 3.0 * kreg;
                let slope = (bulk * (1e-10 - 1.0) - kreg) / 2e-10;
                for (fi, f) in scene.body_faces.iter().enumerate() {
                    let [i, j, k] = *f;
                    let a = x[nv + j] - x[nv + i];
                    let b = x[nv + k] - x[nv + i];
                    let (value, g1, g2) = stretching(
                        a,
                        b,
                        scene.body_dm_inv[fi],
                        scene.body_area[fi],
                        kreg,
                        bulk,
                        slope,
                        compute_energy,
                        true,
                    );
                    grad[nv + i] -= g1 + g2;
                    grad[nv + j] += g1;
                    grad[nv + k] += g2;
                    if compute_energy {
                        terms.0[12] += value as f64;
                    }
                }
            }
            "laplacian" => {
                for &[u, v] in &scene.body_edges {
                    let delta = (x[nv + u] - body_target[u]) - (x[nv + v] - body_target[v]);
                    let force = delta * kreg;
                    grad[nv + u] += force;
                    grad[nv + v] -= force;
                    if compute_energy {
                        terms.0[12] += (0.5 * kreg * delta.len_sq()) as f64;
                    }
                }
            }
            _ => {}
        }
    }
    (grad, EnergyTerms(terms.0))
}

/// Mutable state shared by deformable-body and joint-body rollouts.
pub(super) struct CoupledState {
    pub cloth_pos: Vec<V3>,
    pub cloth_vel: Vec<V3>,
    pub cloth_prev_vel: Option<Vec<V3>>,
    pub cloth_history: Option<History>,
    pub body_pos: Vec<V3>,
    pub body_history: Option<History>,
    pub snapshot: Option<Snapshot>,
    pub frame: usize,
}

impl CoupledState {
    pub(super) fn new(scene: &CoupledScene) -> Self {
        let nv = scene.cloth.vertex_count();
        Self {
            cloth_pos: scene.cloth.rest.clone(),
            cloth_vel: vec![V3::ZERO; nv],
            cloth_prev_vel: None,
            cloth_history: None,
            body_pos: scene.body_rest.clone(),
            body_history: None,
            snapshot: None,
            frame: 0,
        }
    }

    fn combined(&self) -> Vec<V3> {
        let mut out = self.cloth_pos.clone();
        out.extend_from_slice(&self.body_pos);
        out
    }
}

pub(super) struct CoupledSolver<'a> {
    pub scene: &'a CoupledScene,
    pub net: &'a Network,
    pub cfg: &'a Config,
    pub params: &'a DeformableParams,
    pub stitches: &'a StitchData,
    pub attachment_bindings: &'a [SurfaceAttachment],
    pub prescribe_pins: bool,
}

impl<'a> CoupledSolver<'a> {
    fn resolve_attachments(
        &self,
        candidate: &[V3],
        nv: usize,
        base_override: Option<&[V3]>,
    ) -> Option<Vec<V3>> {
        if self.stitches.attachment_ids.is_empty() {
            return None;
        }
        let base = match base_override {
            Some(b) if b.len() == self.stitches.attachment_ids.len() => b,
            _ => &self.stitches.attachment_targets,
        };
        if self.attachment_bindings.is_empty() {
            return Some(base.to_vec());
        }
        Some(bodies::resolve_surface_targets(
            self.attachment_bindings,
            base,
            &candidate[nv..],
        ))
    }

    pub(super) fn step(
        &self,
        state: &mut CoupledState,
        body_next: &[V3],
        compute_energy: bool,
    ) -> EnergyTerms {
        self.step_control(state, body_next, compute_energy, &Control::default())
    }

    pub(super) fn step_control(
        &self,
        state: &mut CoupledState,
        body_next: &[V3],
        compute_energy: bool,
        control: &Control,
    ) -> EnergyTerms {
        let nv = self.scene.cloth.vertex_count();
        let nb = self.scene.body_rest.len();
        let ntot = nv + nb;
        assert_eq!(body_next.len(), nb);
        let pins: Vec<(usize, V3)> = self
            .scene
            .cloth
            .pinned
            .iter()
            .enumerate()
            .filter(|(_, p)| **p)
            .enumerate()
            .map(|(k, (i, _))| {
                (
                    i,
                    control
                        .pin_targets
                        .get(k)
                        .copied()
                        .unwrap_or(self.scene.cloth.rest[i]),
                )
            })
            .collect();
        if self.prescribe_pins {
            for &(i, target) in &pins {
                state.cloth_pos[i] = target;
            }
        }
        let cfg = self.cfg;
        let dt = cfg.dt;
        let current = state.combined();
        let damping = if cfg.damping_rate != 0.0 {
            (-cfg.damping_rate * dt).exp()
        } else {
            1.0
        };
        let vel_scale = dt * damping;
        let gravity_step = cfg.gravity * dt * dt;
        let prev_vel = state
            .cloth_prev_vel
            .clone()
            .unwrap_or_else(|| vec![V3::ZERO; nv]);
        let mut inertial = vec![V3::ZERO; ntot];
        let mut target_comb = vec![V3::ZERO; ntot];
        for i in 0..nv {
            let inert = state.cloth_pos[i] + state.cloth_vel[i] * vel_scale;
            inertial[i] = inert;
            let t = match cfg.initialization.as_str() {
                "inertial" => inert,
                "gravity" => V3::new(inert.x(), inert.y() - gravity_step, inert.z()),
                _ => {
                    let dy = clamp(
                        (prev_vel[i].y() - state.cloth_vel[i].y()) * dt,
                        0.0,
                        gravity_step,
                    );
                    V3::new(inert.x(), inert.y() - dy, inert.z())
                }
            };
            target_comb[i] = t;
        }
        inertial[nv..].copy_from_slice(&current[nv..]);
        target_comb[nv..].copy_from_slice(body_next);
        for &(i, target) in &pins {
            inertial[i] = target;
            target_comb[i] = target;
        }

        let mut snapshot: Snapshot;
        let mut candidate: Vec<V3>;
        if cfg.dat {
            if !cfg.reuse_contacts || state.snapshot.is_none() {
                state.snapshot = Some(Snapshot {
                    reference: current.clone(),
                    contacts: detect_joint(self.scene, &current, cfg),
                });
            }
            snapshot = state.snapshot.clone().unwrap();
            candidate = current.clone();
            for _ in 0..self.params.init_substeps.max(1) {
                let proj = dat_project(&self.scene.joint, &snapshot, &target_comb, &candidate, cfg);
                candidate = proj.positions;
                if !proj.needs_refresh {
                    break;
                }
                snapshot = Snapshot {
                    reference: candidate.clone(),
                    contacts: detect_joint(self.scene, &candidate, cfg),
                };
            }
            state.snapshot = Some(snapshot.clone());
        } else {
            candidate = target_comb.clone();
            snapshot = Snapshot {
                reference: candidate.clone(),
                contacts: detect_joint(self.scene, &candidate, cfg),
            };
            state.snapshot = Some(snapshot.clone());
        }
        for &(i, target) in &pins {
            candidate[i] = target;
        }
        let ncomp_c = cfg.component_count(self.scene.cloth.component_count);
        let ncomp_b = cfg.component_count(self.scene.body_component_count);
        let zeros_c;
        let cids_c: &[usize] = if ncomp_c <= 1 {
            zeros_c = vec![0usize; nv];
            &zeros_c
        } else {
            &self.scene.cloth.component_ids
        };
        let zeros_b;
        let cids_b: &[usize] = if ncomp_b <= 1 {
            zeros_b = vec![0usize; nb];
            &zeros_b
        } else {
            &self.scene.body_component_ids
        };
        if state.cloth_history.is_none() {
            state.cloth_history = Some(History {
                last_gradient: vec![V3::ZERO; nv],
                last_update: vec![V3::ZERO; nv],
                log_scale: vec![[cfg.initial_scale.ln(); 3]; ncomp_c],
            });
        }
        if state.body_history.is_none() {
            state.body_history = Some(History {
                last_gradient: vec![V3::ZERO; nb],
                last_update: vec![V3::ZERO; nb],
                log_scale: vec![[cfg.initial_scale.ln(); 3]; ncomp_b],
            });
        }
        let pinned_body = vec![false; nb];
        let max_ls = cfg.max_log_scale();
        let att_base = if control.attachment_targets.len() == self.stitches.attachment_ids.len()
            && !self.stitches.attachment_ids.is_empty()
        {
            Some(control.attachment_targets.as_slice())
        } else {
            None
        };
        for _ in 0..cfg.iterations {
            let chapter = state.cloth_history.as_ref().unwrap().clone();
            let bhistory = state.body_history.as_ref().unwrap().clone();
            let att = self.resolve_attachments(&candidate, nv, att_base);
            let (grad, _) = combined_energy_and_grad(
                self.scene,
                &candidate,
                &inertial,
                &current,
                body_next,
                &snapshot.contacts,
                cfg,
                self.params,
                self.stitches,
                att.as_deref(),
                false,
                !self.params.joint_mode,
            );
            // Cloth network update.
            let features_c = node_features_components(
                &grad[..nv],
                &self.scene.cloth.pinned,
                &chapter,
                cids_c,
                ncomp_c,
            );
            let (dir_c, ctrl_c) = self.net.forward_components(
                &features_c,
                &self.scene.cloth.neighbors,
                cids_c,
                ncomp_c,
            );
            let ls_c = update_log_scales(&chapter.log_scale, &ctrl_c, max_ls);
            let mut proposal = candidate.clone();
            for i in 0..nv {
                let d = V3::new(dir_c[i * 3], dir_c[i * 3 + 1], dir_c[i * 3 + 2]);
                let ls = ls_c[cids_c[i]];
                proposal[i] = candidate[i]
                    + V3::new(
                        d.x() * ls[0].exp(),
                        d.y() * ls[1].exp(),
                        d.z() * ls[2].exp(),
                    );
            }
            for &(i, target) in &pins {
                proposal[i] = target;
            }
            // Body update: learned optimizer for deformable bodies, direct
            // prescribed target for JointBody.
            let mut ls_b = vec![[0.0f32; 3]; ncomp_b];
            if self.params.joint_mode {
                proposal[nv..].copy_from_slice(body_next);
            } else {
                let features_b =
                    node_features_components(&grad[nv..], &pinned_body, &bhistory, cids_b, ncomp_b);
                let (dir_b, ctrl_b) = self.net.forward_components(
                    &features_b,
                    &self.scene.body_neighbors,
                    cids_b,
                    ncomp_b,
                );
                ls_b = update_log_scales(&bhistory.log_scale, &ctrl_b, max_ls);
                for j in 0..nb {
                    let d = V3::new(dir_b[j * 3], dir_b[j * 3 + 1], dir_b[j * 3 + 2]);
                    let ls = ls_b[cids_b[j]];
                    proposal[nv + j] = candidate[nv + j]
                        + V3::new(
                            d.x() * ls[0].exp(),
                            d.y() * ls[1].exp(),
                            d.z() * ls[2].exp(),
                        );
                }
            }
            if cfg.dat {
                let proj = dat_project(&self.scene.joint, &snapshot, &proposal, &candidate, cfg);
                proposal = proj.positions;
                if proj.needs_refresh {
                    snapshot = Snapshot {
                        reference: proposal.clone(),
                        contacts: detect_joint(self.scene, &proposal, cfg),
                    };
                    state.snapshot = Some(snapshot.clone());
                }
            } else {
                snapshot = Snapshot {
                    reference: proposal.clone(),
                    contacts: detect_joint(self.scene, &proposal, cfg),
                };
                state.snapshot = Some(snapshot.clone());
            }
            let update: Vec<V3> = (0..ntot).map(|i| proposal[i] - candidate[i]).collect();
            let raw_grad_c: Vec<V3> = (0..nv)
                .map(|i| {
                    if self.scene.cloth.pinned[i] {
                        V3::ZERO
                    } else {
                        grad[i]
                    }
                })
                .collect();
            state.cloth_history = Some(History {
                last_gradient: raw_grad_c,
                last_update: update[..nv].to_vec(),
                log_scale: ls_c,
            });
            if !self.params.joint_mode {
                state.body_history = Some(History {
                    last_gradient: grad[nv..].to_vec(),
                    last_update: update[nv..].to_vec(),
                    log_scale: ls_b,
                });
            }
            candidate = proposal;
        }
        for &(i, target) in &pins {
            candidate[i] = target;
        }
        // Finish: update cloth velocity and positions.
        let new_vel: Vec<V3> = (0..nv)
            .map(|i| (candidate[i] - state.cloth_pos[i]) / dt)
            .collect();
        state.cloth_prev_vel = Some(state.cloth_vel.clone());
        state.cloth_vel = new_vel;
        state.cloth_pos = candidate[..nv].to_vec();
        state.body_pos = candidate[nv..].to_vec();
        state.frame += 1;
        if compute_energy {
            let att = self.resolve_attachments(&candidate, nv, att_base);
            let (_, t) = combined_energy_and_grad(
                self.scene,
                &candidate,
                &inertial,
                &current,
                body_next,
                &snapshot.contacts,
                cfg,
                self.params,
                self.stitches,
                att.as_deref(),
                true,
                !self.params.joint_mode,
            );
            t
        } else {
            EnergyTerms::default()
        }
    }
}

/// Signed distance from a point to an oriented triangle mesh (positive outside).
pub(super) fn signed_distance_to_mesh(verts: &[V3], faces: &[[usize; 3]], p: V3) -> f32 {
    let mut best_d2 = f32::INFINITY;
    let mut best_cl = verts[0];
    for f in faces {
        let a = verts[f[0]];
        let b = verts[f[1]];
        let c = verts[f[2]];
        let (cl, _) = triangle_closest_point(a, b, c, p);
        let d2 = (p - cl).len_sq();
        if d2 < best_d2 {
            best_d2 = d2;
            best_cl = cl;
        }
    }
    let d = (p - best_cl).len();
    // Parity ray cast is robust for closed meshes with sharp concavities or
    // moving LBS poses where the nearest face normal alone can be misleading.
    let dir = V3::new(1.0, 0.000_123, 0.000_357).normalized();
    let mut hits = 0usize;
    for f in faces {
        if ray_hits_triangle(p, dir, verts[f[0]], verts[f[1]], verts[f[2]]) {
            hits += 1;
        }
    }
    if hits % 2 == 1 { -d } else { d }
}

/// Metrics for coupled rollouts: cloth-vs-body penetration and edge stretch.
pub(super) struct CoupledMetrics {
    pub body_max_depth_mm: f32,
    pub penetrating_vertices: usize,
    pub min_gap_mm: f32,
    pub edge_max: f32,
}

pub(super) fn coupled_metrics(scene: &CoupledScene, state: &CoupledState) -> CoupledMetrics {
    let mut max_depth = 0.0f32;
    let mut penetrating = 0usize;
    let mut min_gap = f32::INFINITY;
    for &p in &state.cloth_pos {
        let gap = signed_distance_to_mesh(&state.body_pos, &scene.body_faces, p);
        min_gap = min_gap.min(gap);
        if gap < 0.0 {
            penetrating += 1;
            max_depth = max_depth.max(-gap);
        }
    }
    let mut edge_max = 0.0f32;
    for (e, &[u, v]) in scene.cloth.edges.iter().enumerate() {
        if scene.cloth.rest_edge_len[e] > 1e-12 {
            let ratio =
                (state.cloth_pos[v] - state.cloth_pos[u]).len() / scene.cloth.rest_edge_len[e];
            edge_max = edge_max.max(ratio);
        }
    }
    CoupledMetrics {
        body_max_depth_mm: max_depth * 1000.0,
        penetrating_vertices: penetrating,
        min_gap_mm: min_gap * 1000.0,
        edge_max,
    }
}

/// CLI driver for coupled scenes: `deform`, `joint`, `tet_deform`,
/// `tet_joint`, `skinned`.
pub(super) fn run_coupled_cli(
    ntp_path: &str,
    args: &mut SceneArgs,
    cfg: &Config,
    net: &Network,
    frames: usize,
    print_every: usize,
) {
    let scene_kind = args.scene.clone();
    let joint = matches!(scene_kind.as_str(), "joint" | "tet_joint" | "skinned");
    let tet_body = matches!(scene_kind.as_str(), "tet_deform" | "tet_joint");
    let skinned = scene_kind == "skinned";
    // Coupled scenes use one cloth layer; keep the caller's layer count irrelevant.
    args.layers = 1;
    let cloth = super::build_scene(args, cfg).model;
    let mut skinned_body: Option<SkinnedBody> = None;
    let (coupled, params, label) = if tet_body {
        let cell = (args.sphere_radius * 0.5).max(0.025);
        let (nx, ny, nz) = (4usize, 2usize, 4usize);
        let (mut rest, tets) = cuboid_tets_for_scene(nx, ny, nz, cell);
        let shift = V3::new(-0.5 * nx as f32 * cell, 0.0, -0.5 * nz as f32 * cell);
        for p in &mut rest {
            *p += shift;
        }
        let mu = 60000.0 / (2.0 * 1.4);
        let lam = 60000.0 * 0.4 / (1.4 * 0.2) + mu;
        let coupled = CoupledScene::new_tet(cloth, rest, tets, cfg, 800.0, mu, lam);
        let params = DeformableParams {
            joint_mode: joint,
            target_stiffness: 100.0,
            ..DeformableParams::default()
        };
        (
            coupled,
            params,
            if joint {
                "JointBody (tet block animation)"
            } else {
                "DeformableBody (tet block)"
            },
        )
    } else if skinned {
        let body = if args.body_obj.is_empty() {
            SkinnedBody::tube_x(args.sphere_radius * 0.75, args.side * 0.75, 10, 6)
        } else {
            let text = std::fs::read_to_string(&args.body_obj)
                .unwrap_or_else(|e| panic!("failed to read OBJ {}: {e}", args.body_obj));
            let (verts, faces) = parse_obj(&text);
            let b = SkinnedBody::auto_rig(verts, faces, 0, 3);
            // Keep the rest mesh grounded if the loaded mesh sits above y = 0.
            b
        };
        let coupled = CoupledScene::new(cloth, body.rest.clone(), body.faces.clone(), cfg);
        skinned_body = Some(body);
        let params = DeformableParams {
            joint_mode: true,
            ..DeformableParams::default()
        };
        (coupled, params, "SkinnedBody (skeleton LBS)")
    } else {
        let mut sphere = BodyComponent::icosphere(args.sphere_radius, args.sphere_subdivisions);
        sphere.translate(V3::new(0.0, args.sphere_radius, 0.0));
        let coupled = CoupledScene::new(cloth, sphere.verts.clone(), sphere.faces.clone(), cfg);
        let params = DeformableParams {
            joint_mode: joint,
            ..DeformableParams::default()
        };
        (
            coupled,
            params,
            if joint {
                "JointBody (animated body)"
            } else {
                "DeformableBody"
            },
        )
    };
    let mut stitches = StitchData::default();
    let mut bindings: Vec<SurfaceAttachment> = Vec::new();
    if args.attach_body {
        // Bind the cloth's center row to the body surface; targets are
        // re-evaluated from the body's local triangle frames every iteration.
        let n = args.res;
        stitches.attachment_stiffness = 50.0;
        for j in 0..n {
            let id = (n / 2) * n + j;
            let binding = bodies::bind_to_surface(
                stitches.attachment_ids.len(),
                coupled.cloth.rest[id],
                &coupled.body_rest,
                &coupled.body_faces,
            );
            let target = bodies::surface_target(&coupled.body_rest, &binding);
            stitches.attachment_ids.push(id);
            stitches.attachment_targets.push(target);
            bindings.push(binding);
        }
    }
    let solver = CoupledSolver {
        scene: &coupled,
        net,
        cfg,
        params: &params,
        stitches: &stitches,
        attachment_bindings: &bindings,
        prescribe_pins: args.prescribe_pins,
    };
    let mut state = CoupledState::new(&coupled);
    let nv = coupled.cloth.vertex_count();
    let nb = coupled.body_rest.len();
    println!(
        "Rust-only NeDO {} rollout: scene={} NTP={} cloth_verts={} body_verts={} body_faces={} tets={} iterations={} dat={} scale_scope={} frames={}",
        label,
        scene_kind,
        ntp_path,
        nv,
        nb,
        coupled.body_faces.len(),
        coupled
            .body_tet
            .as_ref()
            .and_then(|m| m.tet.as_ref())
            .map(|t| t.tets.len())
            .unwrap_or(0),
        cfg.iterations,
        cfg.dat,
        cfg.scale_scope,
        frames
    );
    let start = std::time::Instant::now();
    let mut last_terms = EnergyTerms::default();
    let mut worst_depth = 0.0f32;
    let mut worst_pen = 0usize;
    for f in 0..frames {
        let body_next: Vec<V3> = if skinned {
            let body = skinned_body.as_ref().unwrap();
            let phase = 2.0 * std::f32::consts::PI * (f as f32) / 50.0;
            let mut rots = vec![Mat3::IDENTITY; body.joints.len()];
            if rots.len() >= 2 {
                rots[1] = Mat3::rot_z(0.55 * phase.sin());
            }
            if rots.len() >= 3 {
                rots[2] = Mat3::rot_z(0.8 * phase.sin());
            }
            body.pose(&rots, &vec![V3::ZERO; body.joints.len()])
        } else if joint {
            // Move the body horizontally in a small circle.
            let period = 40.0f32;
            let phase = 2.0 * std::f32::consts::PI * (f as f32) / period;
            let amp = 0.04f32;
            let shift = V3::new(amp * phase.sin(), 0.0, amp * phase.cos());
            coupled.body_rest.iter().map(|p| *p + shift).collect()
        } else {
            coupled.body_rest.clone()
        };
        let show = f % print_every == 0 || f + 1 == frames;
        let terms = solver.step(&mut state, &body_next, show);
        last_terms = terms;
        if show {
            let m = coupled_metrics(&coupled, &state);
            worst_depth = worst_depth.max(m.body_max_depth_mm);
            worst_pen = worst_pen.max(m.penetrating_vertices);
            let mut dev = 0.0f64;
            for j in 0..nb {
                dev += (state.body_pos[j] - coupled.body_rest[j]).len_sq() as f64;
            }
            let rms_mm = (dev / nb as f64).sqrt() * 1000.0;
            println!(
                "frame {:4} body_depth_mm={:7.3} penetrating_verts={:3} min_gap_mm={:8.3} edge_max={:.3} body_rms_mm={:7.3}",
                state.frame,
                m.body_max_depth_mm,
                m.penetrating_vertices,
                m.min_gap_mm,
                m.edge_max,
                rms_mm
            );
        }
    }
    let m = coupled_metrics(&coupled, &state);
    println!(
        "done in {:.2}s: body_max_depth_mm={:.3} (worst {:.3}), penetrating_verts={} (worst {}), min_gap_mm={:.3}, edge_max={:.3}",
        start.elapsed().as_secs_f64(),
        m.body_max_depth_mm,
        worst_depth,
        m.penetrating_vertices,
        worst_pen,
        m.min_gap_mm,
        m.edge_max
    );
    if args.attach_body {
        println!(
            "attachments: count={} stiffness={:.1} body_bound=true",
            stitches.attachment_ids.len(),
            stitches.attachment_stiffness
        );
    }
    let total = last_terms.total();
    print!("final energy total={total:.6e}");
    for (name, v) in TERM_NAMES.iter().zip(last_terms.0) {
        print!(" {name}={v:.3e}");
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small_cloth(n: usize, side: f32, y: f32) -> ClothModel {
        let cfg = Config {
            filter_rings: 2,
            ..Config::default()
        };
        let mut rest = Vec::new();
        for j in 0..n {
            for i in 0..n {
                rest.push(V3::new(
                    (i as f32 / (n - 1) as f32 - 0.5) * side,
                    y,
                    (j as f32 / (n - 1) as f32 - 0.5) * side,
                ));
            }
        }
        let mut faces = Vec::new();
        for j in 0..n - 1 {
            for i in 0..n - 1 {
                let a = j * n + i;
                faces.push([a, a + 1, a + n + 1]);
                faces.push([a, a + n + 1, a + n]);
            }
        }
        ClothModel::build(rest, faces, &cfg)
    }

    #[test]
    fn coupled_energy_gradient_matches_fd() {
        let cfg = Config {
            gravity: 0.0,
            dt: 0.01,
            cloth_contact_stiffness: 100.0,
            friction: 0.0,
            cloth_friction: Some(0.0),
            ..Config::default()
        };
        let cloth = small_cloth(4, 0.2, 0.01);
        let body_rest = vec![
            V3::new(-0.3, 0.0, -0.3),
            V3::new(0.3, 0.0, -0.3),
            V3::new(0.3, 0.0, 0.3),
            V3::new(-0.3, 0.0, 0.3),
        ];
        let body_faces = vec![[0, 1, 2], [0, 2, 3]];
        let scene = CoupledScene::new(cloth, body_rest, body_faces, &cfg);
        let nv = scene.cloth.vertex_count();
        let nb = scene.body_rest.len();
        let mut x: Vec<V3> = (0..nv + nb)
            .map(|k| {
                if k < nv {
                    scene.cloth.rest[k] + V3::new(0.0, 0.01 * (k as f32 * 0.7).sin(), 0.0)
                } else {
                    scene.body_rest[k - nv] + V3::new(0.0, 0.002 * (k as f32).sin(), 0.0)
                }
            })
            .collect();
        x[2] = V3::new(0.0, 0.0025, 0.0);
        let previous = x.clone();
        let inertial = x.clone();
        let target = scene.body_rest.clone();
        let contacts = detect_joint(&scene, &x, &cfg);
        assert!(
            contacts
                .vt
                .iter()
                .any(|&(v, f)| v == 2 && f >= scene.cloth.face_count())
        );
        let params = DeformableParams::default();
        let dummy = StitchData::default();
        let (grad, terms) = combined_energy_and_grad(
            &scene, &x, &inertial, &previous, &target, &contacts, &cfg, &params, &dummy, None,
            true, true,
        );
        assert!(terms.0[6] + terms.0[7] > 0.0);
        let eps = 1e-5f32;
        let mut worst = (0.0f32, 0usize, 0usize, 0.0f32, 0.0f32);
        for idx in 0..nv {
            for c in 0..3 {
                let mut xp = x.clone();
                let mut xm = x.clone();
                let vp = xp[idx].comp(c) + eps;
                xp[idx].set(c, vp);
                let vm = xm[idx].comp(c) - eps;
                xm[idx].set(c, vm);
                let (_, ep) = combined_energy_and_grad(
                    &scene, &xp, &inertial, &previous, &target, &contacts, &cfg, &params, &dummy,
                    None, true, true,
                );
                let (_, em) = combined_energy_and_grad(
                    &scene, &xm, &inertial, &previous, &target, &contacts, &cfg, &params, &dummy,
                    None, true, true,
                );
                let fd = ((ep.total() - em.total()) / (2.0 * eps as f64)) as f32;
                let g = grad[idx].comp(c);
                let rel = (fd - g).abs() / (1.0 + fd.abs().max(g.abs()));
                if rel > worst.0 {
                    worst = (rel, idx, c, fd, g);
                }
            }
        }
        assert!(worst.0 < 5e-3, "coupled FD mismatch: {worst:?}");

        // Body target-spring + membrane gradient in a well-deformed state.
        let xb: Vec<V3> = (0..nv)
            .map(|k| scene.cloth.rest[k])
            .chain(scene.body_rest.iter().enumerate().map(|(i, p)| {
                let t = i as f32;
                *p + V3::new(
                    0.04 * (t * 0.7 + 0.3).sin(),
                    0.06 * (t * 1.1).cos(),
                    0.03 * t,
                )
            }))
            .collect();
        let current_b = xb.clone();
        let inertial_b = xb.clone();
        let (grad_b, _) = combined_energy_and_grad(
            &scene,
            &xb,
            &inertial_b,
            &current_b,
            &target,
            &ContactPairs::default(),
            &cfg,
            &params,
            &dummy,
            None,
            true,
            true,
        );
        let eps_b = 1e-4f32;
        let mut worst_b = 0.0f32;
        for idx in nv..nv + nb {
            for c in 0..3 {
                let mut xp = xb.clone();
                let mut xm = xb.clone();
                let vp = xp[idx].comp(c) + eps_b;
                xp[idx].set(c, vp);
                let vm = xm[idx].comp(c) - eps_b;
                xm[idx].set(c, vm);
                let (_, ep) = combined_energy_and_grad(
                    &scene,
                    &xp,
                    &inertial_b,
                    &current_b,
                    &target,
                    &ContactPairs::default(),
                    &cfg,
                    &params,
                    &dummy,
                    None,
                    true,
                    true,
                );
                let (_, em) = combined_energy_and_grad(
                    &scene,
                    &xm,
                    &inertial_b,
                    &current_b,
                    &target,
                    &ContactPairs::default(),
                    &cfg,
                    &params,
                    &dummy,
                    None,
                    true,
                    true,
                );
                let fd = ((ep.total() - em.total()) / (2.0 * eps_b as f64)) as f32;
                let g = grad_b[idx].comp(c);
                let rel = (fd - g).abs() / (1.0 + fd.abs().max(g.abs()));
                worst_b = worst_b.max(rel);
            }
        }
        assert!(
            worst_b < 5e-3,
            "body spring/membrane FD mismatch: {worst_b}"
        );
    }

    #[test]
    fn tet_body_coupled_gradient_matches_fd() {
        let cfg = Config {
            gravity: 0.0,
            dt: 0.01,
            cloth_contact_stiffness: 100.0,
            friction: 0.0,
            cloth_friction: Some(0.0),
            ..Config::default()
        };
        let cloth = small_cloth(3, 0.1, 0.09);
        let (mut rest, tets) = cuboid_tets_for_scene(2, 1, 1, 0.04);
        for p in &mut rest {
            *p += V3::new(-0.04, 0.0, -0.02);
        }
        let mu = 100000.0 / (2.0 * 1.4);
        let lam = 100000.0 * 0.4 / (1.4 * 0.2) + mu;
        let scene = CoupledScene::new_tet(cloth, rest, tets, &cfg, 1000.0, mu, lam);
        let nv = scene.cloth.vertex_count();
        let nb = scene.body_rest.len();
        let mut x: Vec<V3> = (0..nv + nb)
            .map(|k| {
                if k < nv {
                    scene.cloth.rest[k]
                } else {
                    scene.body_rest[k - nv] + V3::new(0.01, 0.015, -0.005)
                }
            })
            .collect();
        x[0] += V3::new(0.0, 0.004, 0.0);
        // Perturb a single body vertex so the tet body carries real strain
        // (a uniform offset would be a rigid translation with zero energy).
        x[nv + nb - 1] += V3::new(0.004, -0.003, 0.002);
        let previous = x.clone();
        let inertial = x.clone();
        let target = scene.body_rest.clone();
        let contacts = detect_joint(&scene, &x, &cfg);
        let params = DeformableParams {
            membrane_stiffness: 0.0,
            ..DeformableParams::default()
        };
        let dummy = StitchData::default();
        let (grad, terms) = combined_energy_and_grad(
            &scene, &x, &inertial, &previous, &target, &contacts, &cfg, &params, &dummy, None,
            true, true,
        );
        assert!(
            terms.0[10] > 1e-3,
            "tet body elasticity not active: {}",
            terms.0[10]
        );
        let eps = 1e-4f32;
        let mut worst = 0.0f32;
        for idx in nv..nv + nb {
            for c in 0..3 {
                let mut xp = x.clone();
                let mut xm = x.clone();
                let vp = xp[idx].comp(c) + eps;
                xp[idx].set(c, vp);
                let vm = xm[idx].comp(c) - eps;
                xm[idx].set(c, vm);
                let (_, ep) = combined_energy_and_grad(
                    &scene, &xp, &inertial, &previous, &target, &contacts, &cfg, &params, &dummy,
                    None, true, true,
                );
                let (_, em) = combined_energy_and_grad(
                    &scene, &xm, &inertial, &previous, &target, &contacts, &cfg, &params, &dummy,
                    None, true, true,
                );
                let fd = ((ep.total() - em.total()) / (2.0 * eps as f64)) as f32;
                let g = grad[idx].comp(c);
                let rel = (fd - g).abs() / (1.0 + fd.abs().max(g.abs()));
                worst = worst.max(rel);
            }
        }
        assert!(worst < 5e-3, "tet body coupled FD mismatch: {worst}");
    }

    #[test]
    fn joint_detector_keeps_cross_pairs_and_drops_body_self() {
        let cfg = Config::default();
        let cloth = small_cloth(4, 0.2, 0.01);
        let body = vec![
            V3::new(-0.05, 0.0, -0.05),
            V3::new(0.05, 0.0, -0.05),
            V3::new(0.05, 0.0, 0.05),
            V3::new(-0.05, 0.0, 0.05),
        ];
        let faces = vec![[0, 1, 2], [0, 2, 3]];
        let scene = CoupledScene::new(cloth, body, faces, &cfg);
        let nv = scene.cloth.vertex_count();
        let mut pos = scene.cloth.rest.clone();
        pos.extend_from_slice(&scene.body_rest);
        pos[5] = V3::new(0.0, 0.006, 0.0);
        let c = detect_joint(&scene, &pos, &cfg);
        assert!(
            c.vt.iter()
                .all(|&(v, f)| !(v >= nv && f >= scene.cloth.face_count()))
        );
        assert!(
            c.ee.iter()
                .all(|&(a, b)| !(a >= scene.cloth.edge_count() && b >= scene.cloth.edge_count()))
        );
        assert!(
            c.vt.iter()
                .any(|&(v, f)| v < nv && f >= scene.cloth.face_count())
        );
    }

    #[test]
    fn surface_attachment_follows_deforming_body() {
        let verts = vec![
            V3::new(0.0, 0.0, 0.0),
            V3::new(1.0, 0.0, 0.0),
            V3::new(0.0, 1.0, 0.0),
        ];
        let faces = vec![[0, 1, 2]];
        let p = V3::new(0.25, 0.25, 0.1);
        let binding = bodies::bind_to_surface(0, p, &verts, &faces);
        let base = vec![p];
        let target0 =
            bodies::resolve_surface_targets(std::slice::from_ref(&binding), &base, &verts)[0];
        assert!((target0 - p).len() < 1e-5);
        // Stretch and shear the triangle; the offset must follow its local frame.
        let moved = vec![
            V3::new(0.0, 0.0, 0.0),
            V3::new(2.0, 0.0, 0.0),
            V3::new(0.0, 1.0, 0.0),
        ];
        let target1 = bodies::resolve_surface_targets(&[binding], &base, &moved)[0];
        assert!((target1 - V3::new(0.5, 0.25, 0.1)).len() < 1e-5);
    }

    #[test]
    fn sdf_and_obj_and_skinned_bodies_work() {
        // Analytic SDF sphere matches mesh sphere radius semantics.
        let sphere = BodyComponent::from_sdf(SdfShape::Sphere {
            center: V3::new(0.0, 0.5, 0.0),
            radius: 0.5,
        });
        let (p, n, sd) = sphere.query(V3::new(0.0, 1.5, 0.0));
        assert!((sd - 0.5).abs() < 1e-5);
        assert!((p - V3::new(0.0, 1.0, 0.0)).len() < 1e-5);
        assert!(n.y() > 0.99);
        let inside = sphere.query(V3::new(0.0, 0.5, 0.0));
        assert!((inside.2 + 0.5).abs() < 1e-5);

        let torus = BodyComponent::from_sdf(SdfShape::Torus {
            center: V3::ZERO,
            major: 0.2,
            minor: 0.05,
        });
        let q = torus.query(V3::new(0.25, 0.0, 0.0));
        assert!((q.2).abs() < 1e-5, "torus sd {}", q.2);

        // OBJ parsing + closed mesh parity query.
        let obj = "v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 3 2\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";
        let (v, f) = parse_obj(obj);
        assert_eq!(v.len(), 4);
        assert_eq!(f.len(), 4);
        let comp = BodyComponent::from_mesh(v, f);
        assert!(comp.closed);
        let (_, _, sd_out) = comp.query(V3::new(0.6, 0.6, 0.6));
        assert!(
            sd_out > 0.0,
            "closed mesh outside should be positive, got {sd_out}"
        );
        let (_, _, sd_in) = comp.query(V3::new(0.05, 0.05, 0.05));
        assert!(
            sd_in < 0.0,
            "closed mesh inside should be negative, got {sd_in}"
        );

        // LBS skinned tube moves vertices when a child bone rotates.
        let body = SkinnedBody::tube_x(0.05, 0.3, 8, 4);
        let mut rot = vec![Mat3::IDENTITY; body.joints.len()];
        if rot.len() >= 2 {
            rot[1] = Mat3::rot_z(0.6);
        }
        let zero = vec![V3::ZERO; body.joints.len()];
        let posed = body.pose(&rot, &zero);
        let moved = body
            .rest
            .iter()
            .zip(&posed)
            .map(|(a, b)| (*a - *b).len())
            .fold(0.0f32, f32::max);
        assert!(moved > 0.01, "skinned body did not deform: {moved}");
        let rigid = vec![Mat3::IDENTITY; body.joints.len()];
        let posed_rest = body.pose(&rigid, &zero);
        for (a, b) in body.rest.iter().zip(&posed_rest) {
            assert!((*a - *b).len() < 1e-5);
        }
    }

    #[test]
    fn coupled_dynamic_pins_and_attachment_targets_follow_control() {
        let cfg = Config {
            gravity: 0.0,
            dt: 0.01,
            dat: false,
            iterations: 1,
            initial_scale: 0.02,
            cloth_contact_stiffness: 0.0,
            ..Config::default()
        };
        let net = Network::zeros_for_test();
        let mut cloth = small_cloth(3, 0.2, 0.1);
        cloth.pinned[0] = true;
        let body_rest = vec![
            V3::new(-0.3, 0.0, -0.3),
            V3::new(0.3, 0.0, -0.3),
            V3::new(0.3, 0.0, 0.3),
            V3::new(-0.3, 0.0, 0.3),
        ];
        let faces = vec![[0, 1, 2], [0, 2, 3]];
        let scene = CoupledScene::new(cloth, body_rest.clone(), faces, &cfg);
        let params = DeformableParams {
            joint_mode: true,
            ..DeformableParams::default()
        };
        let mut stitches = StitchData::default();
        stitches.attachment_ids.push(8);
        stitches.attachment_targets.push(scene.cloth.rest[8]);
        stitches.attachment_stiffness = 50.0;
        let solver = CoupledSolver {
            scene: &scene,
            net: &net,
            cfg: &cfg,
            params: &params,
            stitches: &stitches,
            attachment_bindings: &[],
            prescribe_pins: true,
        };
        let mut state = CoupledState::new(&scene);
        let mut pin_target = scene.cloth.rest[0];
        let mut att_target = scene.cloth.rest[8];
        for f in 0..5 {
            pin_target += V3::new(0.01, 0.0, 0.0);
            att_target += V3::new(0.0, 0.02, 0.0);
            let control = Control {
                pin_targets: vec![pin_target],
                attachment_targets: vec![att_target],
            };
            solver.step_control(&mut state, &body_rest, false, &control);
            assert!(
                (state.cloth_pos[0] - pin_target).len() < 1e-6,
                "coupled dynamic pin drifted at frame {f}: {:?}",
                state.cloth_pos[0]
            );
        }
        // Attachment control overrides the static base targets and feeds the
        // energy gradient (zero network direction leaves positions still, so
        // verify the resolved target and gradient pull directly).
        let resolved = solver
            .resolve_attachments(
                &state.combined(),
                scene.cloth.vertex_count(),
                Some(std::slice::from_ref(&att_target)),
            )
            .unwrap();
        assert_eq!(resolved, vec![att_target]);
        let candidate = state.combined();
        let inertial = candidate.clone();
        let (grad, _) = combined_energy_and_grad(
            &scene,
            &candidate,
            &inertial,
            &candidate,
            &body_rest,
            &ContactPairs::default(),
            &cfg,
            &params,
            &stitches,
            Some(std::slice::from_ref(&att_target)),
            true,
            false,
        );
        let target_gap = candidate[8].y() - att_target.y();
        assert!(target_gap < 0.0, "attachment target should be above");
        assert!(
            grad[8].y() < 0.0,
            "attachment gradient should pull vertex toward target: {:?}",
            grad[8]
        );
    }

    #[test]
    fn component_features_use_independent_scales() {
        let pinned = vec![false; 6];
        let gradient = vec![
            V3::new(1.0, 0.0, 0.0),
            V3::new(2.0, 0.0, 0.0),
            V3::new(0.0, 0.0, 0.0),
            V3::new(0.01, 0.0, 0.0),
            V3::new(0.02, 0.0, 0.0),
            V3::new(0.0, 0.0, 0.0),
        ];
        let cids = vec![0, 0, 0, 1, 1, 1];
        let history = History {
            last_gradient: vec![V3::ZERO; 6],
            last_update: vec![V3::new(0.1, 0.0, 0.0); 6],
            log_scale: vec![[0.0, 0.0, 0.0], [-5.0, -5.0, -5.0]],
        };
        let feats = node_features_components(&gradient, &pinned, &history, &cids, 2);
        // Channel 6 is soft_clip(last_update / exp(log_scale)): component 0 has
        // log_scale 0 (scale 1 -> ~0.0999), component 1 has log_scale -5
        // (tiny update scale -> amplified to the soft-clip ceiling ~10).
        let u0 = feats[0][6];
        let u1 = feats[3][6];
        assert!(u0 < 0.2, "comp0 update channel {u0}");
        assert!(u1 > 5.0, "comp1 update channel {u1}");
        // Raw normalized gradient channel uses each component's own RMS peak
        // (comp 0 peak 2, comp 1 peak 0.02), so the two entries are not
        // collapsed onto a shared scale.
        let g0 = feats[0][0];
        let g1 = feats[3][0];
        assert!(g0 > 0.0 && g1 > 0.0, "normalized gradients {g0} {g1}");
        assert!((g1 - 1.334).abs() < 0.03, "comp1 grad {g1}");
        let scales = update_log_scales(&history.log_scale, &[[1.0; 3], [-1.0; 3]], None);
        assert_eq!(scales, vec![[1.0; 3], [-6.0; 3]]);
        let scene_cloth = small_cloth(3, 0.2, 0.0);
        assert_eq!(scene_cloth.component_count, 1);
        // Two disconnected copies must form two solver components.
        let rest1 = scene_cloth.rest.clone();
        let mut rest = rest1.clone();
        rest.extend(rest1.iter().map(|p| *p + V3::new(1.0, 0.0, 0.0)));
        let n = rest1.len();
        let mut faces = scene_cloth.faces.clone();
        faces.extend(
            scene_cloth
                .faces
                .iter()
                .map(|f| [f[0] + n, f[1] + n, f[2] + n]),
        );
        let two = ClothModel::build(rest, faces, &Config::default());
        assert_eq!(two.component_count, 2);
        assert_ne!(two.component_ids[0], two.component_ids[n]);
    }
}
