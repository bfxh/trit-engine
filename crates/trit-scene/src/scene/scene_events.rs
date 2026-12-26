//! `Scene`: event queue, subscriptions and missed-event accounting.
//!
//! Split out of `scene.rs` in round 107; same code, own module.

use super::*;

impl Scene {
    /// Drains queued events oldest-first. `dropped_events` is not reset.
    pub fn drain_events(&mut self) -> std::collections::vec_deque::Drain<'_, SceneEvent> {
        self.events.drain(..)
    }

    /// A cloned snapshot of the queued events, oldest-first.
    #[must_use]
    pub fn events(&self) -> Vec<SceneEvent> {
        self.events.iter().cloned().collect()
    }

    /// Number of events currently queued.
    #[must_use]
    pub fn queued_event_count(&self) -> usize {
        self.events.len()
    }

    /// Total events discarded because the bounded queue was full.
    ///
    /// The oldest queued event is discarded first for every overflow.
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events
    }

    /// Registers a scene event subscription starting at the current queue tail.
    ///
    /// Only events accepted after this call are delivered by
    /// [`Scene::poll_events`]. A [`SceneEventFilter::Component`] with an invalid
    /// component name fails with [`SceneError::InvalidComponentName`]; when
    /// [`MAX_SCENE_SUBSCRIPTIONS`] live subscriptions already exist the call
    /// fails with [`SceneError::LimitExceeded`] (`what == "scene
    /// subscriptions"`). Failed calls change nothing. Returned ids are
    /// non-zero, strictly increasing and never reused.
    pub fn subscribe(
        &mut self,
        filter: SceneEventFilter,
    ) -> Result<SceneSubscriptionId, SceneError> {
        if let SceneEventFilter::Component(name) = &filter {
            validate_component_name(name)?;
        }
        if self.subscriptions.len() >= MAX_SCENE_SUBSCRIPTIONS {
            return Err(SceneError::LimitExceeded {
                what: "scene subscriptions",
                limit: MAX_SCENE_SUBSCRIPTIONS,
            });
        }
        let raw = self.next_subscription_id;
        let next = raw
            .checked_add(1)
            .filter(|_| raw != 0)
            .ok_or(SceneError::LimitExceeded {
                what: "scene subscription ids",
                limit: usize::MAX,
            })?;
        let id = SceneSubscriptionId(raw);
        self.next_subscription_id = next;
        self.subscriptions.insert(
            id,
            SceneSubscription {
                filter,
                next_seq: self.event_seq,
                missed: 0,
            },
        );
        Ok(id)
    }

    /// Removes a subscription; returns whether it was live.
    ///
    /// The identifier is retired and never handed out again.
    pub fn unsubscribe(&mut self, id: SceneSubscriptionId) -> bool {
        self.subscriptions.remove(&id).is_some()
    }

    /// Returns the unread, still-queued events matching subscription `id`.
    ///
    /// Events are returned oldest-first. Every retained event up to the current
    /// queue tail is consumed for this subscription: non-matching events are
    /// skipped and the cursor ends at the tail, so a later poll never returns
    /// the same event again. Matching events evicted by the bounded queue
    /// before they were read are not returned (they are counted in
    /// [`Scene::missed_events`]). Draining the queue discards unread events
    /// without counting them as missed. An unknown or unsubscribed id yields
    /// [`SceneError::UnknownSubscription`] without changing anything.
    pub fn poll_events(&mut self, id: SceneSubscriptionId) -> Result<Vec<SceneEvent>, SceneError> {
        let Some(subscription) = self.subscriptions.get_mut(&id) else {
            return Err(SceneError::UnknownSubscription(id));
        };
        let first_seq = self.event_seq.saturating_sub(self.events.len() as u64);
        let mut matched = Vec::new();
        for (index, event) in self.events.iter().enumerate() {
            let seq = first_seq.saturating_add(index as u64);
            if seq >= subscription.next_seq && subscription.filter.matches(event) {
                matched.push(event.clone());
            }
        }
        subscription.next_seq = self.event_seq;
        Ok(matched)
    }

    /// Cumulative number of matching events evicted by the bounded queue
    /// before subscription `id` read them, or `None` for an unknown id.
    #[must_use]
    pub fn missed_events(&self, id: SceneSubscriptionId) -> Option<u64> {
        self.subscriptions
            .get(&id)
            .map(|subscription| subscription.missed)
    }

    /// Number of live subscriptions on this scene.
    #[must_use]
    pub fn subscriptions_len(&self) -> usize {
        self.subscriptions.len()
    }

    pub(crate) fn push_event(&mut self, event: SceneEvent) {
        let capacity = self.limits.event_capacity;
        let seq = self.event_seq;
        if capacity == 0 {
            self.dropped_events = self.dropped_events.saturating_add(1);
            self.record_missed(seq, &event);
            self.event_seq = seq.saturating_add(1);
            return;
        }
        while self.events.len() >= capacity {
            let evicted_seq = seq.saturating_sub(self.events.len() as u64);
            if let Some(evicted) = self.events.pop_front() {
                self.dropped_events = self.dropped_events.saturating_add(1);
                self.record_missed(evicted_seq, &evicted);
            }
        }
        self.events.push_back(event);
        self.event_seq = seq.saturating_add(1);
    }

    pub(super) fn record_missed(&mut self, seq: u64, event: &SceneEvent) {
        for subscription in self.subscriptions.values_mut() {
            if subscription.next_seq <= seq && subscription.filter.matches(event) {
                subscription.missed = subscription.missed.saturating_add(1);
            }
        }
    }
}
