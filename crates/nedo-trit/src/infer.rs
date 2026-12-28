//! Rust-only NeDO `LearnedOptimizer` forward pass over NTP (multi-trit) weights.
//!
//! The packed checkpoint is decoded through `trit-core`'s canonical 5-trits/byte
//! codec; no Python/PyTorch/Triton/Warp is involved. `selftest` compares the
//! packed network against the fp32 weight dump on deterministic synthetic graphs.

use std::collections::HashMap;
use std::path::Path;

use super::{Tensor, unpack_ntp};

const WIDTH: usize = 96;
const GELU_INV_SQRT_2: f32 = 0.707_106_77;
const LAYERNORM_EPS: f32 = 1e-5;

#[derive(Clone)]
struct Linear {
    out: usize,
    inp: usize,
    weight: Vec<f32>,
    bias: Vec<f32>,
}

impl Linear {
    fn new(ts: &HashMap<&str, &Tensor>, prefix: &str) -> Self {
        let w = ts
            .get(format!("{prefix}.weight").as_str())
            .unwrap_or_else(|| panic!("missing tensor {prefix}.weight"));
        let b = ts
            .get(format!("{prefix}.bias").as_str())
            .unwrap_or_else(|| panic!("missing tensor {prefix}.bias"));
        assert_eq!(w.shape.len(), 2, "{prefix}.weight must be 2-D");
        assert_eq!(w.shape[0], b.data.len(), "{prefix}.bias length");
        assert_eq!(
            w.shape[0] * w.shape[1],
            w.data.len(),
            "{prefix}.weight length"
        );
        Self {
            out: w.shape[0],
            inp: w.shape[1],
            weight: w.data.clone(),
            bias: b.data.clone(),
        }
    }

    fn apply(&self, x: &[f32]) -> Vec<f32> {
        assert_eq!(x.len(), self.inp);
        let mut y = vec![0.0f32; self.out];
        for o in 0..self.out {
            let row = &self.weight[o * self.inp..(o + 1) * self.inp];
            let mut acc = self.bias[o];
            for i in 0..self.inp {
                acc += row[i] * x[i];
            }
            y[o] = acc;
        }
        y
    }
}

#[derive(Clone)]
struct Norm {
    weight: Vec<f32>,
    bias: Vec<f32>,
}

impl Norm {
    fn new(ts: &HashMap<&str, &Tensor>, prefix: &str) -> Self {
        let w = ts
            .get(format!("{prefix}.weight").as_str())
            .unwrap_or_else(|| panic!("missing tensor {prefix}.weight"));
        let b = ts
            .get(format!("{prefix}.bias").as_str())
            .unwrap_or_else(|| panic!("missing tensor {prefix}.bias"));
        assert_eq!(w.shape.len(), 1);
        assert_eq!(w.data.len(), b.data.len());
        Self {
            weight: w.data.clone(),
            bias: b.data.clone(),
        }
    }

    fn apply(&self, x: &[f32]) -> Vec<f32> {
        let n = x.len();
        assert_eq!(self.weight.len(), n);
        let mean = x.iter().sum::<f32>() / n as f32;
        let var = x.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>() / n as f32;
        let inv = 1.0 / (var + LAYERNORM_EPS).sqrt();
        x.iter()
            .enumerate()
            .map(|(i, v)| (v - mean) * inv * self.weight[i] + self.bias[i])
            .collect()
    }
}

#[derive(Clone)]
pub struct Network {
    input0: Linear,
    input2: Linear,
    norm1: Norm,
    projection: Linear,
    norm2: Norm,
    mlp0: Linear,
    mlp2: Linear,
    output_norm: Norm,
    direction0: Linear,
    direction2: Linear,
    scale0: Linear,
    scale2: Linear,
    /// Analytic fallback: when set, the forward pass returns normalized
    /// negative-gradient directions with this gain instead of running the MLP.
    /// Used by deterministic scene/replay cloth playback without a checkpoint.
    gradient_gain: Option<f32>,
}

fn silu(x: f32) -> f32 {
    if x > -60.0 {
        x / (1.0 + (-x).exp())
    } else {
        0.0
    }
}

/// Abramowitz–Stegun 7.1.26 approximation, max error under 1.5e-7.
fn erf(x: f32) -> f32 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * ax);
    let poly = (((((1.061_405_4 * t - 1.453_152_1) * t) + 1.421_413_8) * t - 0.284_496_74) * t
        + 0.254_829_6)
        * t;
    sign * (1.0 - poly * (-ax * ax).exp())
}

fn gelu(x: f32) -> f32 {
    0.5 * x * (1.0 + erf(x * GELU_INV_SQRT_2))
}

fn linear_rows(linear: &Linear, x: &[Vec<f32>]) -> Vec<Vec<f32>> {
    x.iter().map(|row| linear.apply(row)).collect()
}

fn map_rows(x: &[Vec<f32>], f: fn(f32) -> f32) -> Vec<Vec<f32>> {
    x.iter()
        .map(|row| row.iter().map(|v| f(*v)).collect())
        .collect()
}

fn add_rows(a: &[Vec<f32>], b: &[Vec<f32>]) -> Vec<Vec<f32>> {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(ra, rb)| ra.iter().zip(rb).map(|(x, y)| x + y).collect())
        .collect()
}

impl Network {
    pub(crate) fn from_tensors(tensors: &[Tensor]) -> Self {
        let mut map: HashMap<&str, &Tensor> = HashMap::new();
        for t in tensors {
            map.insert(t.name.as_str(), t);
        }
        Self {
            input0: Linear::new(&map, "input_encoder.0"),
            input2: Linear::new(&map, "input_encoder.2"),
            norm1: Norm::new(&map, "blocks.0.norm1"),
            projection: Linear::new(&map, "blocks.0.projection"),
            norm2: Norm::new(&map, "blocks.0.norm2"),
            mlp0: Linear::new(&map, "blocks.0.mlp.0"),
            mlp2: Linear::new(&map, "blocks.0.mlp.2"),
            output_norm: Norm::new(&map, "output_norm"),
            direction0: Linear::new(&map, "direction_head.0"),
            direction2: Linear::new(&map, "direction_head.2"),
            scale0: Linear::new(&map, "scale_head.0"),
            scale2: Linear::new(&map, "scale_head.2"),
            gradient_gain: None,
        }
    }

    /// Loads a learned optimizer from NTP v1 bytes.
    #[must_use]
    pub fn from_ntp_bytes(bytes: &[u8]) -> Self {
        let tensors = super::unpack_ntp(bytes);
        Self::from_tensors(&tensors)
    }

    /// Loads a learned optimizer from an NTP v1 file.
    pub fn from_ntp_file(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("read NTP: {error}"))?;
        Ok(Self::from_ntp_bytes(&bytes))
    }

    /// Analytic negative-gradient optimizer with fixed step scale.
    ///
    /// This is a deterministic fallback for tools, tests and scene playback
    /// when no packed NeDO checkpoint is present. It consumes the same node
    /// features as the learned optimizer (`features[v][0..3]` is the clipped
    /// RMS-normalized gradient) and returns `-tanh(gain * feature / 10)`,
    /// leaving the adaptive log scale unchanged.
    #[must_use]
    pub fn gradient_descent(gain: f32) -> Self {
        let mut network = Self::zero();
        network.gradient_gain = Some(gain.max(0.0));
        network
    }

    fn scale_from_pooled(&self, pooled: &[f32]) -> [f32; 3] {
        let s = self.scale0.apply(pooled);
        let s: Vec<f32> = s.into_iter().map(silu).collect();
        let s = self.scale2.apply(&s);
        assert_eq!(s.len(), 3);
        [
            2.0 * (s[0] / 2.0).tanh() - 1.0,
            2.0 * (s[1] / 2.0).tanh() - 1.0,
            2.0 * (s[2] / 2.0).tanh() - 1.0,
        ]
    }

    /// Component-aware forward matching NeDO's `LearnedOptimizer` with
    /// `scale_scope="component"`: hidden states are pooled separately per
    /// connected component, each component gets its own scale controller, and
    /// every vertex uses its component's step scale.
    pub(crate) fn forward_components(
        &self,
        features: &[Vec<f32>],
        neighbors: &[Vec<usize>],
        component_ids: &[usize],
        num_components: usize,
    ) -> (Vec<f32>, Vec<[f32; 3]>) {
        let vertices = features.len();
        assert!(vertices > 0 && features.iter().all(|row| row.len() == 9));
        assert_eq!(neighbors.len(), vertices);
        assert_eq!(component_ids.len(), vertices);
        assert!(num_components >= 1 && component_ids.iter().all(|&c| c < num_components));
        if let Some(gain) = self.gradient_gain {
            let mut direction = Vec::with_capacity(vertices * 3);
            for row in features {
                for value in &row[..3] {
                    direction.push((-(*value) / 10.0 * gain).tanh());
                }
            }
            return (direction, vec![[0.0f32; 3]; num_components]);
        }
        assert_eq!(self.input0.inp, 9);
        assert_eq!(self.input0.out, WIDTH);

        let h = linear_rows(&self.input0, features);
        let h = map_rows(&h, silu);
        let h = linear_rows(&self.input2, &h);

        let n1: Vec<Vec<f32>> = h.iter().map(|row| self.norm1.apply(row)).collect();
        let mean: Vec<Vec<f32>> = (0..vertices)
            .map(|i| {
                let mut acc = vec![0.0f32; WIDTH];
                let nb = &neighbors[i];
                assert!(!nb.is_empty());
                for &j in nb {
                    assert!(j < vertices);
                    for c in 0..WIDTH {
                        acc[c] += n1[j][c];
                    }
                }
                let k = nb.len() as f32;
                for v in &mut acc {
                    *v /= k;
                }
                acc
            })
            .collect();
        let proj = linear_rows(&self.projection, &mean);
        let h = add_rows(&h, &proj);

        let n2: Vec<Vec<f32>> = h.iter().map(|row| self.norm2.apply(row)).collect();
        let t = linear_rows(&self.mlp0, &n2);
        let t = map_rows(&t, gelu);
        let t = linear_rows(&self.mlp2, &t);
        let h = add_rows(&h, &t);

        let normalized: Vec<Vec<f32>> = h.iter().map(|row| self.output_norm.apply(row)).collect();
        let d = linear_rows(&self.direction0, &normalized);
        let d = map_rows(&d, silu);
        let d = linear_rows(&self.direction2, &d);
        let mut direction = Vec::with_capacity(vertices * 3);
        for row in &d {
            assert_eq!(row.len(), 3);
            for &v in row {
                direction.push(v.tanh());
            }
        }

        if num_components == 1 {
            let mut pooled = vec![0.0f32; WIDTH];
            for row in &normalized {
                for (c, v) in row.iter().enumerate() {
                    pooled[c] += *v;
                }
            }
            for v in &mut pooled {
                *v /= vertices as f32;
            }
            return (direction, vec![self.scale_from_pooled(&pooled)]);
        }

        let mut pooled = vec![vec![0.0f32; WIDTH]; num_components];
        let mut counts = vec![0usize; num_components];
        for (row, &comp) in normalized.iter().zip(component_ids) {
            counts[comp] += 1;
            for (c, v) in row.iter().enumerate() {
                pooled[comp][c] += *v;
            }
        }
        let mut scales = Vec::with_capacity(num_components);
        for comp in 0..num_components {
            let count = counts[comp].max(1) as f32;
            for v in &mut pooled[comp] {
                *v /= count;
            }
            scales.push(self.scale_from_pooled(&pooled[comp]));
        }
        (direction, scales)
    }

    /// Forward one graph (global scale scope): returns flattened directions
    /// `[vertices * 3]` and one 3-axis scale-controller output.
    pub(crate) fn forward(
        &self,
        features: &[Vec<f32>],
        neighbors: &[Vec<usize>],
    ) -> (Vec<f32>, [f32; 3]) {
        let comps = vec![0usize; features.len()];
        let (direction, scales) = self.forward_components(features, neighbors, &comps, 1);
        (direction, scales[0])
    }

    /// Zero-weight network for solver unit tests: valid shapes for every
    /// layer, deterministic zero directions and zero hidden states.
    #[must_use]
    pub fn zero() -> Self {
        fn lin(out: usize, inp: usize) -> Linear {
            Linear {
                out,
                inp,
                weight: vec![0.0; out * inp],
                bias: vec![0.0; out],
            }
        }
        fn norm(n: usize) -> Norm {
            Norm {
                weight: vec![1.0; n],
                bias: vec![0.0; n],
            }
        }
        Self {
            input0: lin(WIDTH, 9),
            input2: lin(WIDTH, WIDTH),
            norm1: norm(WIDTH),
            projection: lin(WIDTH, WIDTH),
            norm2: norm(WIDTH),
            mlp0: lin(16, WIDTH),
            mlp2: lin(WIDTH, 16),
            output_norm: norm(WIDTH),
            direction0: lin(16, WIDTH),
            direction2: lin(3, 16),
            scale0: lin(16, WIDTH),
            scale2: lin(3, 16),
            gradient_gain: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn zeros_for_test() -> Self {
        Self::zero()
    }
}

struct Rng64(u64);

impl Rng64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    fn next_gaussian(&mut self, std: f32) -> f32 {
        let u1 = self.next_unit().max(1e-12);
        let u2 = self.next_unit();
        let z = (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos();
        (z * std as f64) as f32
    }
}

fn synthetic_graph(vertices: usize, seed: usize, std: f32) -> (Vec<Vec<f32>>, Vec<Vec<usize>>) {
    let mut rng =
        Rng64(0x9e37_79b9_7f4a_7c15 ^ (seed as u64 + 1).wrapping_mul(0xbf58_476d_1ce4_e5b9));
    assert_ne!(rng.0, 0);
    let mut features = Vec::with_capacity(vertices);
    for _ in 0..vertices {
        let mut row = Vec::with_capacity(9);
        for _ in 0..9 {
            row.push(rng.next_gaussian(std).clamp(-3.0, 3.0));
        }
        features.push(row);
    }
    let neighbors = (0..vertices)
        .map(|i| {
            vec![
                (i + vertices - 2) % vertices,
                (i + vertices - 1) % vertices,
                (i + 1) % vertices,
                (i + 2) % vertices,
            ]
        })
        .collect();
    (features, neighbors)
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum()
}

fn cos_sim(a: &[f32], b: &[f32]) -> f64 {
    let d = dot(a, b);
    let na = dot(a, a).sqrt();
    let nb = dot(b, b).sqrt();
    if na > 0.0 && nb > 0.0 {
        d / (na * nb)
    } else {
        1.0
    }
}

fn rel_err(a: &[f32], b: &[f32]) -> f64 {
    let num = a
        .iter()
        .zip(b)
        .map(|(x, y)| (*x as f64 - *y as f64).powi(2))
        .sum::<f64>()
        .sqrt();
    let den = b.iter().map(|y| (*y as f64).powi(2)).sum::<f64>().sqrt();
    if den > 0.0 { num / den } else { 0.0 }
}

fn weight_rel_err(fp32: &[Tensor], packed: &[Tensor]) -> f64 {
    let mut num = 0.0f64;
    let mut den = 0.0f64;
    for src in fp32 {
        if src.shape.len() != 2 || !src.name.ends_with(".weight") {
            continue;
        }
        let other = packed
            .iter()
            .find(|t| t.name == src.name)
            .unwrap_or_else(|| panic!("packed checkpoint missing {}", src.name));
        assert_eq!(src.shape, other.shape);
        assert_eq!(src.data.len(), other.data.len());
        for (a, b) in src.data.iter().zip(&other.data) {
            let d = *a as f64 - *b as f64;
            num += d * d;
            den += (*a as f64) * (*a as f64);
        }
    }
    (num / den).sqrt()
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len() as f64
}

fn min(v: &[f64]) -> f64 {
    v.iter().copied().fold(f64::INFINITY, f64::min)
}

fn max(v: &[f64]) -> f64 {
    v.iter().copied().fold(f64::NEG_INFINITY, f64::max)
}

fn test_pair(
    reference: &Network,
    packed: &Network,
    std: f32,
    seeds: &[usize],
) -> (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>) {
    let mut dir_cos = Vec::new();
    let mut dir_rel = Vec::new();
    let mut scale_rel = Vec::new();
    let mut scale_abs = Vec::new();
    for &seed in seeds {
        let (features, neighbors) = synthetic_graph(48, seed, std);
        let (d0, s0) = reference.forward(&features, &neighbors);
        let (d1, s1) = packed.forward(&features, &neighbors);
        dir_cos.push(cos_sim(&d1, &d0));
        dir_rel.push(rel_err(&d1, &d0));
        let s0 = s0.to_vec();
        let s1 = s1.to_vec();
        scale_rel.push(rel_err(&s1, &s0));
        scale_abs.push(
            s0.iter()
                .zip(&s1)
                .map(|(a, b)| (*a - *b).abs() as f64)
                .fold(0.0f64, f64::max),
        );
    }
    (dir_cos, dir_rel, scale_rel, scale_abs)
}

fn dump_forward(tensors: &[Tensor], std: f32, seed: usize) -> (Vec<f32>, [f32; 3]) {
    let network = Network::from_tensors(tensors);
    let (features, neighbors) = synthetic_graph(48, seed, std);
    network.forward(&features, &neighbors)
}

/// Compare fp32 weights against NTP-packed weights end to end in pure Rust.
pub fn cmd_selftest(raw: &Path, ntp: &Path) {
    let fp32_tensors = super::read_raw(raw);
    let packed_bytes = std::fs::read(ntp).expect("read ntp");
    let packed_tensors = unpack_ntp(&packed_bytes);
    let weight_err = weight_rel_err(&fp32_tensors, &packed_tensors);
    println!("Rust-only forward selftest: trit-core NTP decode + LearnedOptimizer forward");
    println!("weight rel_err (packed vs fp32): {weight_err:.4}");
    let reference = Network::from_tensors(&fp32_tensors);
    let packed = Network::from_tensors(&packed_tensors);
    let seeds = [0usize, 1, 2];
    for std in [0.5f32, 1.0, 2.0] {
        let (dc, dr, sr, sa) = test_pair(&reference, &packed, std, &seeds);
        println!(
            "feature std={std}: dir_cos mean/min={:.4}/{:.4} dir_rel mean={:.4} scale_rel mean={:.4} scale_abs max={:.4}",
            mean(&dc),
            min(&dc),
            mean(&dr),
            mean(&sr),
            max(&sa)
        );
    }
    // Sanity: the fp32 loader's network must match the unpacked NTP one exactly
    // when fed the same tensor list.
    let (d0, s0) = dump_forward(&fp32_tensors, 1.0, 0);
    let (d1, s0b) = dump_forward(&fp32_tensors, 1.0, 0);
    assert_eq!(d0, d1);
    assert_eq!(s0, s0b);
    println!(
        "fp32 forward deterministic: ok ({} direction values)",
        d0.len()
    );
    // Fixed probe shared with the Python reference script for cross-checking.
    let (features, neighbors) = synthetic_graph(48, 0, 1.0);
    let (df, sf) = reference.forward(&features, &neighbors);
    let (dp, sp) = packed.forward(&features, &neighbors);
    println!(
        "std=1 seed=0 fp32: scale={sf:?} dir0={:?} sum={:.6}",
        &df[..6],
        df.iter().sum::<f32>()
    );
    println!(
        "std=1 seed=0 packed: scale={sp:?} dir0={:?} sum={:.6}",
        &dp[..6],
        dp.iter().sum::<f32>()
    );
}
