//! Animation event bindings: route fired markers from clips to named events
//! with validated scene payloads.
//!
//! An [`AnimationEventRouter`] holds an ordered registry of
//! [`AnimEventBinding`]s. Each binding maps a marker name (and optionally a
//! specific clip) to an event name and a [`ComponentValue`] payload.
//! [`AnimationEventRouter::route`] consumes the [`FiredMarker`] list of one
//! advance (for example from [`crate::AdvanceReport::fired_markers`] or
//! [`crate::StateAdvanceReport::fired_markers`]) and produces
//! [`AnimationEvent`]s whose `event` name and `payload` can be handed directly
//! to an event system without this crate depending on one.
//!
//! # Rules
//!
//! - Marker names and clip names follow the shared name rule (1 to 64 bytes,
//!   no control characters).
//! - Event names must additionally satisfy
//!   [`trit_scene::validate_component_name`] (1 to 64 bytes of lowercase ASCII
//!   letters, digits, `_`, `-` or `.`).
//! - A binding's payload must pass [`ComponentValue::validate`] (finite
//!   floats, bounded text/collections/depth/nodes).
//! - A binding's optional clip filter does not require the clip to be
//!   registered anywhere; bindings may be created before clips exist.
//! - At most [`MAX_EVENT_BINDINGS`] bindings may be registered.
//! - [`AnimationEventRouter::route`] scans the fired markers in order and, for
//!   each marker, scans the bindings in registration order, emitting one
//!   event per matching binding (duplicate bindings therefore produce
//!   duplicate events). A binding matches when its `marker` equals the fired
//!   marker's name and its `clip` is `None` or equals the `clip` argument
//!   passed to `route`. The `clip` argument is also recorded in each emitted
//!   [`AnimationEvent::clip`]; `FiredMarker::clip` is not consulted.
//! - At most [`MAX_ROUTED_EVENTS`] events may be produced by one `route` call;
//!   exceeding the limit returns [`AnimError::LimitExceeded`] and no partial
//!   result.

use std::collections::BTreeMap;
use std::fmt;

use trit_scene::{validate_component_name, ComponentValue};

use crate::clip::validate_name;
use crate::error::AnimError;
use crate::player::{AdvanceReport, FiredMarker};

/// Maximum number of bindings in one [`AnimationEventRouter`].
pub const MAX_EVENT_BINDINGS: usize = 1024;
/// Maximum number of events produced by one [`AnimationEventRouter::route`]
/// call.
pub const MAX_ROUTED_EVENTS: usize = 1024;

/// Stable identifier of a registered event binding.
///
/// Identifiers are handed out in ascending order starting at `0` and are never
/// reused, even after [`AnimationEventRouter::unbind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BindingId(u64);

impl BindingId {
    /// The underlying numeric identifier.
    #[must_use]
    pub fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for BindingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "binding-{}", self.0)
    }
}

/// A rule mapping a fired clip marker to a named event with a payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnimEventBinding {
    /// Clip filter: `Some(name)` matches only markers routed for that clip,
    /// `None` matches any clip. The clip does not need to be registered.
    pub clip: Option<String>,
    /// Marker name to match exactly.
    pub marker: String,
    /// Event name emitted on a match; must satisfy the component-name rule.
    pub event: String,
    /// Payload carried by emitted events; must pass
    /// [`ComponentValue::validate`].
    pub payload: ComponentValue,
}

impl AnimEventBinding {
    /// Builds a binding that matches `marker` in any clip.
    #[must_use]
    pub fn any_clip(
        marker: impl Into<String>,
        event: impl Into<String>,
        payload: ComponentValue,
    ) -> Self {
        Self {
            clip: None,
            marker: marker.into(),
            event: event.into(),
            payload,
        }
    }

    /// Builds a binding that matches `marker` only for the named `clip`.
    #[must_use]
    pub fn for_clip(
        clip: impl Into<String>,
        marker: impl Into<String>,
        event: impl Into<String>,
        payload: ComponentValue,
    ) -> Self {
        Self {
            clip: Some(clip.into()),
            marker: marker.into(),
            event: event.into(),
            payload,
        }
    }

    /// Validates the binding without registering it.
    ///
    /// Checks the clip filter (when present), marker name, event name
    /// (component-name rule) and payload ([`ComponentValue::validate`]).
    pub fn validate(&self) -> Result<(), AnimError> {
        validate_binding(self)
    }
}

/// One event emitted by [`AnimationEventRouter::route`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnimationEvent {
    /// Clip name supplied to `route`.
    pub clip: String,
    /// Marker name that fired.
    pub marker: String,
    /// Event name from the matched binding.
    pub event: String,
    /// Payload from the matched binding.
    pub payload: ComponentValue,
}

/// A deterministic marker-to-event router.
///
/// See the module documentation for matching, ordering and limit rules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnimationEventRouter {
    bindings: BTreeMap<BindingId, AnimEventBinding>,
    next_id: u64,
}

impl AnimationEventRouter {
    /// Creates an empty router with no bindings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a binding and returns its stable identifier.
    ///
    /// Bindings are kept in registration order. Duplicate bindings are
    /// allowed and each produces its own event on a match.
    ///
    /// # Errors
    ///
    /// - [`AnimError::InvalidName`]: invalid clip filter, marker name or
    ///   event name.
    /// - [`AnimError::InvalidBinding`]: the payload fails
    ///   [`ComponentValue::validate`].
    /// - [`AnimError::LimitExceeded`]: [`MAX_EVENT_BINDINGS`] bindings are
    ///   already registered.
    pub fn bind(&mut self, binding: AnimEventBinding) -> Result<BindingId, AnimError> {
        validate_binding(&binding)?;
        if self.bindings.len() >= MAX_EVENT_BINDINGS {
            return Err(AnimError::LimitExceeded {
                what: "event bindings",
                limit: MAX_EVENT_BINDINGS,
                actual: self.bindings.len() + 1,
            });
        }
        let id = BindingId(self.next_id);
        self.next_id += 1;
        self.bindings.insert(id, binding);
        Ok(id)
    }

    /// Removes the binding with the given id, returning whether it existed.
    /// Identifiers are never reused.
    pub fn unbind(&mut self, id: BindingId) -> bool {
        self.bindings.remove(&id).is_some()
    }

    /// All bindings in registration order paired with their identifiers.
    #[must_use]
    pub fn bindings(&self) -> Vec<(BindingId, &AnimEventBinding)> {
        self.bindings
            .iter()
            .map(|(id, binding)| (*id, binding))
            .collect()
    }

    /// Looks up a binding by id.
    #[must_use]
    pub fn binding(&self, id: BindingId) -> Option<&AnimEventBinding> {
        self.bindings.get(&id)
    }

    /// Number of registered bindings.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    /// Whether no bindings are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    /// Routes fired markers of `clip` to events.
    ///
    /// Markers are processed in slice order; for each marker, bindings are
    /// processed in registration order. A binding matches when its `marker`
    /// equals the marker's name and its `clip` is `None` or equals `clip`.
    /// Unmatched markers are skipped silently. The returned events carry
    /// `clip` verbatim.
    ///
    /// # Errors
    ///
    /// - [`AnimError::InvalidName`]: `clip` is empty, too long or contains a
    ///   control character.
    /// - [`AnimError::LimitExceeded`]: more than [`MAX_ROUTED_EVENTS`] events
    ///   would be produced (reported on the first event over the limit; no
    ///   partial list is returned).
    pub fn route(
        &self,
        clip: &str,
        fired_markers: &[FiredMarker],
    ) -> Result<Vec<AnimationEvent>, AnimError> {
        validate_name("clip name", clip)?;
        let mut events = Vec::new();
        for fired in fired_markers {
            for binding in self.bindings.values() {
                if binding.marker != fired.name {
                    continue;
                }
                let clip_matches = match &binding.clip {
                    None => true,
                    Some(name) => name == clip,
                };
                if !clip_matches {
                    continue;
                }
                events.push(AnimationEvent {
                    clip: clip.to_owned(),
                    marker: fired.name.clone(),
                    event: binding.event.clone(),
                    payload: binding.payload.clone(),
                });
                if events.len() > MAX_ROUTED_EVENTS {
                    return Err(AnimError::LimitExceeded {
                        what: "routed events",
                        limit: MAX_ROUTED_EVENTS,
                        actual: events.len(),
                    });
                }
            }
        }
        Ok(events)
    }

    /// Convenience wrapper around [`Self::route`] that routes
    /// [`AdvanceReport::fired_markers`] of `clip`.
    pub fn route_advance(
        &self,
        report: &AdvanceReport,
        clip: &str,
    ) -> Result<Vec<AnimationEvent>, AnimError> {
        self.route(clip, &report.fired_markers)
    }
}

fn validate_binding(binding: &AnimEventBinding) -> Result<(), AnimError> {
    if let Some(clip) = &binding.clip {
        validate_name("clip name", clip)?;
    }
    validate_name("marker name", &binding.marker)?;
    validate_name("event name", &binding.event)?;
    if validate_component_name(&binding.event).is_err() {
        return Err(AnimError::InvalidName {
            what: "event name",
            reason: format!(
                "event name {:?} must match the component name rule (1 to 64 lowercase ASCII letters, digits, '_', '-' or '.')",
                binding.event
            ),
        });
    }
    binding
        .payload
        .validate()
        .map_err(|error| AnimError::InvalidBinding(format!("payload is invalid: {error}")))?;
    Ok(())
}
