//! The scene container: entities, components, hierarchy and lifecycle.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use crate::events::{SceneEvent, SceneEventFilter, SceneSubscription, SceneSubscriptionId};
use crate::id::EntityId;
use crate::limits::{SceneLimits, MAX_SCENE_SUBSCRIPTIONS};
use crate::transform::{AffineTransform, Transform};
use crate::value::{is_valid_component_name, validate_component_name, ComponentValue};

mod scene_api;
mod scene_edit;
mod scene_events;
mod scene_hierarchy;
mod scene_limits;
mod types;

use self::types::*;
pub use self::types::{
    Entity, Scene, SceneError, SceneMapping, COMPONENT_NAME, COMPONENT_TRANSFORM, COMPONENT_VISIBLE,
};

impl From<&Transform> for Transform {
    fn from(value: &Transform) -> Self {
        *value
    }
}

/// Whether a string is a valid component name.
#[must_use]
pub fn component_name_is_valid(name: &str) -> bool {
    is_valid_component_name(name)
}
