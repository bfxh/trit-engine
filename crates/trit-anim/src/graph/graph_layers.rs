//! `AnimationGraph`: layer management.
//!
//! Split out of `graph.rs` in round 107; same code, own module.

use super::*;

impl AnimationGraph {
    /// Adds a layer at the end of the layer list.
    ///
    /// Validates the layer shape ([`AnimationGraphLayer::validate_shape`]),
    /// layer-name uniqueness and the [`MAX_LAYERS`] limit. Clip, parameter
    /// and state machine references are checked by [`Self::validate`] (or
    /// [`Self::instantiate`]).
    pub fn add_layer(&mut self, layer: AnimationGraphLayer) -> Result<(), AnimError> {
        layer.validate_shape()?;
        if self
            .layers
            .iter()
            .any(|existing| existing.name == layer.name)
        {
            return Err(AnimError::InvalidLayer {
                name: layer.name.clone(),
                reason: "a layer with this name is already registered".to_owned(),
            });
        }
        if self.layers.len() >= MAX_LAYERS {
            return Err(AnimError::LimitExceeded {
                what: "layers",
                limit: MAX_LAYERS,
                actual: self.layers.len() + 1,
            });
        }
        self.layers.push(layer);
        Ok(())
    }

    /// Removes and returns whether the layer named `name` existed. Remaining
    /// layers keep their order.
    pub fn remove_layer(&mut self, name: &str) -> bool {
        let Some(index) = self.layers.iter().position(|layer| layer.name == name) else {
            return false;
        };
        self.layers.remove(index);
        true
    }

    /// Updates the weight of the layer named `name`.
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
    pub fn layer(&self, name: &str) -> Option<&AnimationGraphLayer> {
        self.layers.iter().find(|layer| layer.name == name)
    }

    /// All layers in registration order.
    #[must_use]
    pub fn layers(&self) -> &[AnimationGraphLayer] {
        &self.layers
    }

    /// Layer names in registration order.
    #[must_use]
    pub fn layer_names(&self) -> Vec<&str> {
        self.layers
            .iter()
            .map(|layer| layer.name.as_str())
            .collect()
    }

    // ------------------------------------------------------------------
    // State machines
    // ------------------------------------------------------------------
}
