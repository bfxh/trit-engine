//! Animation layers: a clip registry plus an ordered stack of weighted blend
//! trees mixed into one pose.
//!
//! # Model
//!
//! An [`AnimationLayerStack`] owns a clip registry (same-name replacement
//! semantics as [`crate::AnimationPlayer::add_clip`]), a typed parameter map
//! (shared [`ParameterValue`] and parameter-name rules with the state
//! machine) and a list of [`AnimationLayer`]s in registration (add) order.
//! Each layer has:
//!
//! - a non-negative `weight_q16` (`1.0 == 65536`);
//! - a strictly positive `speed_q16` time scale;
//! - a validated [`BlendTree`];
//! - a raw layer clock `time_ns` that starts at `0` and only moves forward.
//!
//! # Time
//!
//! [`AnimationLayerStack::advance`] moves every layer clock independently:
//!
//! ```text
//! effective_ns = round_half_away_from_zero(dt_ns * speed_q16 / 65536)
//! layer.time_ns = layer.time_ns.saturating_add(effective_ns)
//! ```
//!
//! computed in `i128` with ties rounded away from zero; speeds are validated
//! strictly positive, and both the effective step and the accumulated layer
//! time saturate at `u64::MAX` instead of overflowing. Every clip leaf is
//! sampled at its layer's raw `time_ns` mapped through the leaf's own
//! [`LoopMode`] (the same mapping as [`crate::AnimationClip::sample`]), so
//! `Once`, `Loop` and `PingPong` behave exactly as in the player.
//!
//! # Mixing
//!
//! [`AnimationLayerStack::sample`] samples each layer with a positive weight
//! at its own layer time and blends the poses by normalized weight. Layers
//! with `weight_q16 == 0` are skipped entirely (not sampled); when no layer
//! has a positive weight — an empty stack or all layers at weight `0` — the
//! result is an empty pose. Layers are folded in registration order (the
//! order they were added; removing and re-adding a layer puts it at the end).
//! The blend rules are exactly those of the player crossfade (see
//! [`crate::blend`]): a single contributing layer of any positive weight
//! returns exactly its tree's sample, and two contributing layers with
//! weights `w1`, `w2` blend with incoming weight `w2 / (w1 + w2)` (N layers
//! are a deterministic left fold of pairwise blends).
//!
//! [`AnimationLayerStack::apply`] samples the stack and applies the pose with
//! [`crate::apply_pose`]; sampling errors leave the scene untouched and scene
//! write errors restore the scene verbatim.

use std::collections::BTreeMap;

use trit_scene::Scene;

use crate::apply::{apply_pose, ApplyReport};
use crate::blend::{blend_weighted_poses, BlendContext, BlendTree};
use crate::clip::{validate_name, AnimationClip};
use crate::error::AnimError;
use crate::eval::ClipPose;
use crate::player::effective_dt_ns;
use crate::state::{validate_parameter_value, ParameterValue, MAX_PARAMETERS};

/// Maximum number of layers in one [`AnimationLayerStack`].
pub const MAX_LAYERS: usize = 64;

/// One layer of an [`AnimationLayerStack`].
///
/// Layers are created through [`AnimationLayerStack::add_layer`]; weight
/// changes go through [`AnimationLayerStack::set_layer_weight`]. The public
/// fields are read-only snapshots of the current layer state.
#[derive(Clone, Debug, PartialEq)]
pub struct AnimationLayer {
    /// Layer name (1 to 64 bytes, no control characters, unique in the stack).
    pub name: String,
    /// Non-negative mix weight in Q16 (`1.0 == 65536`).
    pub weight_q16: i32,
    /// Time scale in Q16; strictly positive.
    pub speed_q16: i32,
    /// The validated blend tree sampled by this layer.
    pub tree: BlendTree,
    /// Raw accumulated layer clock in nanoseconds (saturating).
    pub time_ns: u64,
}

/// A deterministic stack of weighted blend-tree layers over a clip registry.
///
/// See the module documentation for the time, ordering and mixing rules.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnimationLayerStack {
    clips: BTreeMap<String, AnimationClip>,
    layers: Vec<AnimationLayer>,
    parameters: BTreeMap<String, ParameterValue>,
}

impl AnimationLayerStack {
    /// Creates an empty layer stack.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    // ------------------------------------------------------------------
    // Clip registry
    // ------------------------------------------------------------------

    /// Registers a clip under its name, replacing and returning any previous
    /// clip with the same name (the same replacement semantics as
    /// [`crate::AnimationPlayer::add_clip`]).
    pub fn add_clip(&mut self, clip: AnimationClip) -> Option<AnimationClip> {
        self.clips.insert(clip.name().to_owned(), clip)
    }

    /// Removes and returns the clip registered under `name`, if any. Layers
    /// whose trees still reference the name fail to sample with
    /// [`AnimError::UnknownClip`] until a clip with that name is added again.
    pub fn remove_clip(&mut self, name: &str) -> Option<AnimationClip> {
        self.clips.remove(name)
    }

    /// Looks up a registered clip by name.
    #[must_use]
    pub fn clip(&self, name: &str) -> Option<&AnimationClip> {
        self.clips.get(name)
    }

    /// Registered clip names in ascending order.
    #[must_use]
    pub fn clip_names(&self) -> Vec<&str> {
        self.clips.keys().map(String::as_str).collect()
    }

    // ------------------------------------------------------------------
    // Layers
    // ------------------------------------------------------------------

    /// Adds a layer at the end of the stack (the highest registration index,
    /// folded last).
    ///
    /// # Validation
    ///
    /// - `name`: shared name rule, unique among layers
    ///   ([`AnimError::InvalidName`], [`AnimError::InvalidLayer`]).
    /// - `weight_q16`: must be non-negative ([`AnimError::InvalidLayer`]);
    ///   `0` is allowed and makes the layer contribute nothing.
    /// - `speed_q16`: must be strictly positive ([`AnimError::InvalidSpeed`]).
    /// - At most [`MAX_LAYERS`] layers ([`AnimError::LimitExceeded`]).
    /// - `tree` must pass [`BlendTree::validate`]; clip existence and
    ///   parameter values are checked when the stack is sampled.
    pub fn add_layer(
        &mut self,
        name: &str,
        weight_q16: i32,
        speed_q16: i32,
        tree: BlendTree,
    ) -> Result<(), AnimError> {
        validate_name("layer name", name)?;
        if self.layers.iter().any(|layer| layer.name == name) {
            return Err(AnimError::InvalidLayer {
                name: name.to_owned(),
                reason: "a layer with this name is already registered".to_owned(),
            });
        }
        if weight_q16 < 0 {
            return Err(AnimError::InvalidLayer {
                name: name.to_owned(),
                reason: format!("weight_q16 must be non-negative, got {weight_q16}"),
            });
        }
        if speed_q16 <= 0 {
            return Err(AnimError::InvalidSpeed(speed_q16));
        }
        if self.layers.len() >= MAX_LAYERS {
            return Err(AnimError::LimitExceeded {
                what: "layers",
                limit: MAX_LAYERS,
                actual: self.layers.len() + 1,
            });
        }
        tree.validate()?;
        self.layers.push(AnimationLayer {
            name: name.to_owned(),
            weight_q16,
            speed_q16,
            tree,
            time_ns: 0,
        });
        Ok(())
    }

    /// Removes the layer named `name`, returning whether it existed. The layer
    /// clocks of the remaining layers are unaffected.
    pub fn remove_layer(&mut self, name: &str) -> bool {
        let Some(index) = self.layers.iter().position(|layer| layer.name == name) else {
            return false;
        };
        self.layers.remove(index);
        true
    }

    /// Updates the weight of the layer named `name`.
    ///
    /// # Errors
    ///
    /// Returns [`AnimError::UnknownLayer`] when no such layer exists and
    /// [`AnimError::InvalidLayer`] when `weight_q16` is negative.
    pub fn set_layer_weight(&mut self, name: &str, weight_q16: i32) -> Result<(), AnimError> {
        let Some(layer) = self.layers.iter_mut().find(|layer| layer.name == name) else {
            return Err(AnimError::UnknownLayer(name.to_owned()));
        };
        if weight_q16 < 0 {
            return Err(AnimError::InvalidLayer {
                name: name.to_owned(),
                reason: format!("weight_q16 must be non-negative, got {weight_q16}"),
            });
        }
        layer.weight_q16 = weight_q16;
        Ok(())
    }

    /// Looks up a layer by name.
    #[must_use]
    pub fn layer(&self, name: &str) -> Option<&AnimationLayer> {
        self.layers.iter().find(|layer| layer.name == name)
    }

    /// All layers in registration (add) order.
    #[must_use]
    pub fn layers(&self) -> &[AnimationLayer] {
        &self.layers
    }

    /// Layer names in registration (add) order.
    #[must_use]
    pub fn layer_names(&self) -> Vec<&str> {
        self.layers
            .iter()
            .map(|layer| layer.name.as_str())
            .collect()
    }

    /// Number of layers (including zero-weight layers).
    #[must_use]
    pub fn len(&self) -> usize {
        self.layers.len()
    }

    /// Whether the stack has no layers.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    // ------------------------------------------------------------------
    // Parameters
    // ------------------------------------------------------------------

    /// Sets a parameter from a [`ParameterValue`].
    ///
    /// Parameter names follow the shared name rule (1 to 64 bytes, no control
    /// characters). `Float` values must be finite. Changing a parameter to a
    /// different type is an error ([`AnimError::InvalidParameter`]); setting a
    /// new name beyond [`MAX_PARAMETERS`] returns
    /// [`AnimError::LimitExceeded`].
    pub fn set_parameter(&mut self, name: &str, value: ParameterValue) -> Result<(), AnimError> {
        validate_name("parameter name", name)?;
        let value = validate_parameter_value(name, value)?;
        if let Some(existing) = self.parameters.get(name) {
            if existing.kind() != value.kind() {
                return Err(AnimError::InvalidParameter {
                    name: name.to_owned(),
                    reason: format!(
                        "parameter is {}, cannot set {}",
                        existing.kind(),
                        value.kind()
                    ),
                });
            }
        } else if self.parameters.len() >= MAX_PARAMETERS {
            return Err(AnimError::LimitExceeded {
                what: "parameters",
                limit: MAX_PARAMETERS,
                actual: self.parameters.len() + 1,
            });
        }
        self.parameters.insert(name.to_owned(), value);
        Ok(())
    }

    /// Sets a `Bool` parameter (see [`Self::set_parameter`]).
    pub fn set_bool(&mut self, name: &str, value: bool) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Bool(value))
    }

    /// Sets a `Float` parameter (see [`Self::set_parameter`]); `value` must be
    /// finite.
    pub fn set_float(&mut self, name: &str, value: f64) -> Result<(), AnimError> {
        self.set_parameter(name, ParameterValue::Float(value))
    }

    /// Looks up a parameter value.
    #[must_use]
    pub fn parameter(&self, name: &str) -> Option<ParameterValue> {
        self.parameters.get(name).copied()
    }

    /// All parameters in ascending name order.
    #[must_use]
    pub fn parameters(&self) -> &BTreeMap<String, ParameterValue> {
        &self.parameters
    }

    // ------------------------------------------------------------------
    // Playback
    // ------------------------------------------------------------------

    /// Advances every layer clock by `dt_ns` real nanoseconds scaled by that
    /// layer's own `speed_q16`.
    ///
    /// The effective step is computed in `i128` as `dt_ns * speed_q16 / 65536`
    /// rounded to nearest with ties away from zero, and the layer clock
    /// saturates at `u64::MAX`. Layers are independent; a zero-weight layer
    /// still advances so raising its weight later resumes from the elapsed
    /// time.
    pub fn advance(&mut self, dt_ns: u64) {
        for layer in &mut self.layers {
            let effective = effective_dt_ns(dt_ns, layer.speed_q16);
            layer.time_ns = layer.time_ns.saturating_add(effective);
        }
    }

    /// Samples and mixes all layers with a positive weight.
    ///
    /// Layers are sampled at their own `time_ns` and folded in registration
    /// order with normalized weights (see the module documentation). Returns
    /// an empty pose when the stack is empty or every layer has weight `0`.
    ///
    /// # Errors
    ///
    /// Errors from the first failing contributing layer are returned:
    /// [`AnimError::UnknownClip`] for an unregistered clip,
    /// [`AnimError::UnknownParameter`] or [`AnimError::InvalidParameter`] for
    /// a missing or non-`Float` `Blend1D` parameter, or a validation error
    /// from [`BlendTree::sample`].
    pub fn sample(&self) -> Result<ClipPose, AnimError> {
        let mut weighted: Vec<(f64, ClipPose)> = Vec::new();
        for layer in &self.layers {
            if layer.weight_q16 <= 0 {
                continue;
            }
            let context = BlendContext {
                clips: &self.clips,
                parameters: &self.parameters,
                time_ns: layer.time_ns,
            };
            let pose = layer.tree.sample(&context)?;
            weighted.push((f64::from(layer.weight_q16), pose));
        }
        blend_weighted_poses(&weighted)
    }

    /// Samples the stack and applies the resulting pose to `scene` atomically.
    ///
    /// Sampling happens before the scene is touched, so a sampling error
    /// leaves the scene unchanged; [`apply_pose`] guarantees that a scene
    /// write error restores the scene verbatim. Missing entities are skipped
    /// and reported in [`ApplyReport`].
    pub fn apply(&self, scene: &mut Scene) -> Result<ApplyReport, AnimError> {
        let pose = self.sample()?;
        apply_pose(scene, &pose)
    }
}
