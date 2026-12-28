//! On-device tiny neural skin-weight refiner.
//!
//! This is not a pretrained semantic model. It is a deterministic, per-asset
//! `2*hidden + 3 -> hidden -> bones` tanh MLP trained with SGD on the mesh
//! being rigged, distilling the geodesic-voxel teacher into a compact local
//! model. It runs in pure Rust with no external runtime and gives the editor a
//! concrete path to swap in a larger pretrained ternary model later.

use crate::error::RigError;

/// Small deterministic xorshift generator used for weight initialization.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_unit(&mut self) -> f32 {
        let bits = (self.next_u64() >> 40) as u32; // 24 bits
        bits as f32 / 16_777_216.0
    }

    fn next_signed(&mut self) -> f32 {
        self.next_unit() * 2.0 - 1.0
    }
}

/// A tiny fully connected neural network mapping per-vertex features to bone
/// logits.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalSkinNet {
    /// Number of input features.
    pub input_dim: usize,
    /// Number of hidden units.
    pub hidden_dim: usize,
    /// Number of output bone logits.
    pub output_dim: usize,
    first_weights: Vec<f32>,
    first_bias: Vec<f32>,
    second_weights: Vec<f32>,
    second_bias: Vec<f32>,
}

impl LocalSkinNet {
    /// Creates a deterministically initialized network.
    pub fn new(
        input_dim: usize,
        hidden_dim: usize,
        output_dim: usize,
        seed: u64,
    ) -> Result<Self, RigError> {
        if input_dim == 0 || hidden_dim == 0 || output_dim == 0 {
            return Err(RigError::InvalidOption {
                name: "neural",
                reason: "input, hidden and output dimensions must be positive",
            });
        }
        let mut rng = Rng::new(seed);
        let first_scale = 0.35 / (input_dim as f32).sqrt();
        let second_scale = 0.15 / (hidden_dim as f32).sqrt();
        let first_weights = (0..hidden_dim * input_dim)
            .map(|_| rng.next_signed() * first_scale)
            .collect();
        let first_bias = vec![0.0; hidden_dim];
        let second_weights = (0..output_dim * hidden_dim)
            .map(|_| rng.next_signed() * second_scale)
            .collect();
        let second_bias = vec![0.0; output_dim];
        Ok(Self {
            input_dim,
            hidden_dim,
            output_dim,
            first_weights,
            first_bias,
            second_weights,
            second_bias,
        })
    }

    /// Runs a forward pass and returns the raw bone logits.
    #[must_use]
    pub fn forward(&self, input: &[f32]) -> Vec<f32> {
        debug_assert_eq!(input.len(), self.input_dim);
        let mut hidden = vec![0.0f32; self.hidden_dim];
        for (unit, hidden_value) in hidden.iter_mut().enumerate() {
            let row = &self.first_weights[unit * self.input_dim..(unit + 1) * self.input_dim];
            let mut sum = self.first_bias[unit];
            for (weight, value) in row.iter().zip(input.iter()) {
                sum += weight * value;
            }
            *hidden_value = sum.tanh();
        }
        let mut logits = vec![0.0f32; self.output_dim];
        for (bone, logit) in logits.iter_mut().enumerate() {
            let row = &self.second_weights[bone * self.hidden_dim..(bone + 1) * self.hidden_dim];
            let mut sum = self.second_bias[bone];
            for (weight, value) in row.iter().zip(hidden.iter()) {
                sum += weight * value;
            }
            *logit = sum;
        }
        logits
    }

    /// Returns probabilities after softmax over the output logits.
    #[must_use]
    pub fn predict(&self, input: &[f32]) -> Vec<f32> {
        softmax(&self.forward(input))
    }

    /// Trains on `(input, target_probabilities)` pairs with SGD + weight decay.
    ///
    /// Returns `(loss_before, loss_after)` where loss is the mean per-vertex
    /// half-squared error between predicted probabilities and targets.
    pub fn train(
        &mut self,
        inputs: &[Vec<f32>],
        targets: &[Vec<f32>],
        epochs: u16,
        learning_rate: f32,
    ) -> (f32, f32) {
        let loss_before = self.evaluate(inputs, targets);
        let weight_decay = 1.0e-4f32;
        for epoch in 0..epochs {
            let lr = learning_rate / (1.0 + f32::from(epoch) * 0.05);
            for (input, target) in inputs.iter().zip(targets.iter()) {
                self.sgd_step(input, target, lr, weight_decay);
            }
        }
        let loss_after = self.evaluate(inputs, targets);
        (loss_before, loss_after)
    }

    fn evaluate(&self, inputs: &[Vec<f32>], targets: &[Vec<f32>]) -> f32 {
        if inputs.is_empty() {
            return 0.0;
        }
        let mut total = 0.0f32;
        for (input, target) in inputs.iter().zip(targets.iter()) {
            let prediction = self.predict(input);
            total += half_squared_error(&prediction, target);
        }
        total / inputs.len() as f32
    }

    fn sgd_step(&mut self, input: &[f32], target: &[f32], lr: f32, weight_decay: f32) {
        let hidden_dim = self.hidden_dim;
        let input_dim = self.input_dim;
        let output_dim = self.output_dim;

        let mut hidden = vec![0.0f32; hidden_dim];
        for (unit, hidden_value) in hidden.iter_mut().enumerate() {
            let row = &self.first_weights[unit * input_dim..(unit + 1) * input_dim];
            let mut sum = self.first_bias[unit];
            for (weight, value) in row.iter().zip(input.iter()) {
                sum += weight * value;
            }
            *hidden_value = sum.tanh();
        }

        let mut logits = vec![0.0f32; output_dim];
        for (bone, logit) in logits.iter_mut().enumerate() {
            let row = &self.second_weights[bone * hidden_dim..(bone + 1) * hidden_dim];
            let mut sum = self.second_bias[bone];
            for (weight, value) in row.iter().zip(hidden.iter()) {
                sum += weight * value;
            }
            *logit = sum;
        }
        let prediction = softmax(&logits);

        let mut diff = vec![0.0f32; output_dim];
        let mut dot_diff_prediction = 0.0f32;
        for bone in 0..output_dim {
            diff[bone] = prediction[bone] - target[bone];
            dot_diff_prediction += diff[bone] * prediction[bone];
        }
        let mut logit_grad = vec![0.0f32; output_dim];
        for bone in 0..output_dim {
            logit_grad[bone] = prediction[bone] * (diff[bone] - dot_diff_prediction);
        }

        // Backprop to hidden units using the pre-update second-layer weights.
        let mut hidden_grad = vec![0.0f32; hidden_dim];
        for bone in 0..output_dim {
            let row = &self.second_weights[bone * hidden_dim..(bone + 1) * hidden_dim];
            for (unit, grad) in hidden_grad.iter_mut().enumerate() {
                *grad += row[unit] * logit_grad[bone];
            }
        }
        for (unit, grad) in hidden_grad.iter_mut().enumerate() {
            *grad *= 1.0 - hidden[unit] * hidden[unit];
        }

        // Update second layer.
        for bone in 0..output_dim {
            let grad = logit_grad[bone];
            let row = &mut self.second_weights[bone * hidden_dim..(bone + 1) * hidden_dim];
            for (unit, weight) in row.iter_mut().enumerate() {
                let gradient = grad * hidden[unit];
                *weight = *weight * (1.0 - lr * weight_decay) - lr * gradient;
            }
            self.second_bias[bone] -= lr * grad;
        }
        // Update first layer.
        for unit in 0..hidden_dim {
            let grad = hidden_grad[unit];
            let row = &mut self.first_weights[unit * input_dim..(unit + 1) * input_dim];
            for (feature, weight) in row.iter_mut().enumerate() {
                let gradient = grad * input[feature];
                *weight = *weight * (1.0 - lr * weight_decay) - lr * gradient;
            }
            self.first_bias[unit] -= lr * grad;
        }
    }
}

/// Numerically stable softmax.
pub(crate) fn softmax(logits: &[f32]) -> Vec<f32> {
    let max = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut output: Vec<f32> = logits.iter().map(|value| (value - max).exp()).collect();
    let sum: f32 = output.iter().sum();
    if sum.is_finite() && sum > 0.0 {
        for value in &mut output {
            *value /= sum;
        }
    } else {
        let uniform = 1.0 / output.len().max(1) as f32;
        output.fill(uniform);
    }
    output
}

fn half_squared_error(prediction: &[f32], target: &[f32]) -> f32 {
    let mut sum = 0.0f32;
    for (p, t) in prediction.iter().zip(target.iter()) {
        let diff = p - t;
        sum += diff * diff;
    }
    0.5 * sum
}
