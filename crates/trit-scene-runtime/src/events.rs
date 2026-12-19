//! Bounded runtime event queue with deterministic ordering, eviction and
//! sequence-based subscriptions.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use trit_scene::{validate_component_name, ComponentValue, SceneError};

/// Default capacity of the runtime event queue.
pub const DEFAULT_EVENT_CAPACITY: usize = 1024;
/// Largest accepted capacity for one [`Events`] queue.
pub const MAX_EVENT_CAPACITY: usize = 65_536;
/// Maximum number of live subscriptions on one [`Events`] queue.
pub const MAX_SUBSCRIPTIONS: usize = 256;

/// One emitted runtime event.
///
/// This is independent of [`trit_scene::SceneEvent`], the scene's own
/// lifecycle queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventRecord {
    /// Step tick during which the event was emitted (`ctx.time.tick`, the
    /// 0-based step number).
    pub tick: u64,
    /// Event name (`[a-z0-9_.-]`, 1..=64 bytes).
    pub name: String,
    /// Validated payload.
    pub payload: ComponentValue,
}

/// A non-zero, monotonically allocated subscription identifier.
///
/// Ids are never reused: unsubscribing frees the subscription but not its id.
/// Identifiers handed out by [`Events::subscribe`] are always non-zero; the
/// raw value is public for diagnostics and test construction, and `0` is
/// rejected by checkpoint validation and never matches a live subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SubscriptionId(
    /// The raw identifier value (non-zero for issued subscriptions).
    pub u64,
);

impl SubscriptionId {
    /// Wraps a raw non-zero identifier (`None` for `0`).
    #[must_use]
    pub const fn new(raw: u64) -> Option<Self> {
        if raw == 0 {
            None
        } else {
            Some(Self(raw))
        }
    }

    /// The raw numeric value (always non-zero).
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for SubscriptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Which events a subscription receives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventFilter {
    /// Every event.
    All,
    /// Only events whose name equals the stored name. The name obeys the
    /// component/event name rule (`[a-z0-9_.-]`, 1..=64 bytes).
    Name(String),
}

impl EventFilter {
    /// Creates an [`EventFilter::All`] filter.
    #[must_use]
    pub fn all() -> Self {
        Self::All
    }

    /// Creates a name filter, validating the name immediately.
    ///
    /// An invalid name returns [`EventError::InvalidName`].
    pub fn name(name: impl Into<String>) -> Result<Self, EventError> {
        let name = name.into();
        validate_component_name(&name).map_err(|_| EventError::InvalidName(name.clone()))?;
        Ok(Self::Name(name))
    }

    /// Whether an event with this name passes the filter.
    #[must_use]
    pub fn matches(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Name(expected) => expected == name,
        }
    }
}

/// Why an event queue operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventError {
    /// The capacity was `0` or larger than [`MAX_EVENT_CAPACITY`].
    InvalidCapacity(usize),
    /// The event name breaks the `[a-z0-9_.-]`, 1..=64 byte rule.
    InvalidName(String),
    /// The payload failed [`ComponentValue::validate`].
    InvalidValue(SceneError),
    /// No live subscription has this identifier (it was never issued,
    /// unsubscribed, or rolled back).
    UnknownSubscription(SubscriptionId),
    /// A capacity limit was exceeded (for example [`MAX_SUBSCRIPTIONS`]).
    LimitExceeded {
        /// What was being limited (`subscriptions`).
        what: &'static str,
        /// The configured limit.
        limit: usize,
    },
}

impl fmt::Display for EventError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCapacity(capacity) => write!(
                f,
                "event capacity {capacity} is outside 1..={MAX_EVENT_CAPACITY}"
            ),
            Self::InvalidName(name) => write!(f, "invalid event name {name:?}"),
            Self::InvalidValue(error) => write!(f, "invalid event payload: {error}"),
            Self::UnknownSubscription(id) => write!(f, "unknown subscription {id}"),
            Self::LimitExceeded { what, limit } => {
                write!(f, "{what} limit of {limit} exceeded")
            }
        }
    }
}

impl std::error::Error for EventError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidValue(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Subscription {
    filter: EventFilter,
    /// Next event sequence number this subscription has not read yet.
    next_seq: u64,
    /// Cumulative number of matching events evicted by capacity before this
    /// subscription read them.
    missed: u64,
}

/// A bounded FIFO queue of runtime events.
///
/// - Capacity is fixed at construction in `1..=`[`MAX_EVENT_CAPACITY`];
///   [`Events::default`] uses [`DEFAULT_EVENT_CAPACITY`].
/// - [`Events::emit`] validates the name (`[a-z0-9_.-]`, 1..=64 bytes) and the
///   payload before touching the queue; a rejected emit changes nothing.
/// - When the queue is full, the oldest record is discarded and
///   [`Events::dropped_events`] is incremented.
/// - Records drain oldest-first in emission order. Draining and clearing keep
///   the dropped and emitted counters.
///
/// # Event sequence and subscriptions
///
/// Every accepted emit receives the next event sequence number, starting at
/// `0` and increasing by one (`next_seq` / `emitted_total`). The queue always
/// holds a contiguous suffix of emitted events: the record at index `i` of
/// `len` queued records has sequence number `next_seq - len + i`.
///
/// [`Events::subscribe`] registers an [`EventFilter`] with a cursor at the
/// current sequence number, so a new subscription only ever receives events
/// emitted after it was created. [`Events::poll_events`] returns the matching
/// records still present in the queue that this subscription has not read yet,
/// in emission order, and advances its cursor to the queue tail (past all
/// retained events, matching or not). Because the cursor is sequence based:
///
/// - Polling twice never returns a record twice; a second poll without new
///   emits returns an empty vector.
/// - Events evicted by capacity before they were read are never returned, but
///   each matching evicted record increments the subscription's missed counter
///   (query it with [`Events::missed_events`]). Eviction is evaluated per
///   subscription at the moment the oldest record is discarded, so already
///   read events and non-matching events are never counted as missed.
/// - Draining or clearing the queue discards queued records without counting
///   them as missed; the next poll simply skips to the queue tail.
///
/// Subscriptions, cursors and sequence numbers are part of the `Events` value:
/// they are captured by runtime rollback and by checkpoints, and `Clone` /
/// `PartialEq` include them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Events {
    capacity: usize,
    queue: VecDeque<EventRecord>,
    dropped: u64,
    emitted_total: u64,
    next_seq: u64,
    next_subscription_id: u64,
    subscriptions: BTreeMap<SubscriptionId, Subscription>,
}

impl Default for Events {
    fn default() -> Self {
        Self {
            capacity: DEFAULT_EVENT_CAPACITY,
            queue: VecDeque::new(),
            dropped: 0,
            emitted_total: 0,
            next_seq: 0,
            next_subscription_id: 1,
            subscriptions: BTreeMap::new(),
        }
    }
}

impl Events {
    /// Creates an empty queue with an explicit capacity.
    ///
    /// Capacity must be in `1..=`[`MAX_EVENT_CAPACITY`]; `0` and values above
    /// the limit are rejected with [`EventError::InvalidCapacity`].
    pub fn new(capacity: usize) -> Result<Self, EventError> {
        if capacity == 0 || capacity > MAX_EVENT_CAPACITY {
            return Err(EventError::InvalidCapacity(capacity));
        }
        Ok(Self {
            capacity,
            ..Self::default()
        })
    }

    /// Appends an event, evicting the oldest record when the queue is full.
    ///
    /// `name` must satisfy the component-name rule (`[a-z0-9_.-]`, 1..=64
    /// bytes) and `payload` must pass [`ComponentValue::validate`]. Validation
    /// failures return an error and leave the queue, the dropped counter and
    /// the emitted counter untouched.
    ///
    /// When the queue is full the oldest record is discarded first: the
    /// dropped counter increases and every live subscription that has not yet
    /// read that record (cursor at or before its sequence number) and whose
    /// filter matches its name has its missed counter incremented. The new
    /// record is then appended with the next sequence number.
    pub fn emit(
        &mut self,
        tick: u64,
        name: &str,
        payload: impl Into<ComponentValue>,
    ) -> Result<(), EventError> {
        validate_component_name(name).map_err(|_| EventError::InvalidName(name.to_owned()))?;
        let payload = payload.into();
        payload.validate().map_err(EventError::InvalidValue)?;
        while self.queue.len() >= self.capacity {
            let evicted_seq = self.next_seq.saturating_sub(self.queue.len() as u64);
            if let Some(evicted) = self.queue.pop_front() {
                self.dropped = self.dropped.saturating_add(1);
                for subscription in self.subscriptions.values_mut() {
                    if subscription.next_seq <= evicted_seq
                        && subscription.filter.matches(&evicted.name)
                    {
                        subscription.missed = subscription.missed.saturating_add(1);
                    }
                }
            }
        }
        self.queue.push_back(EventRecord {
            tick,
            name: name.to_owned(),
            payload,
        });
        self.emitted_total = self.emitted_total.saturating_add(1);
        self.next_seq = self.next_seq.saturating_add(1);
        Ok(())
    }

    /// Number of queued records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Whether the queue is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Configured capacity.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Iterates queued records oldest-first.
    pub fn iter(&self) -> std::collections::vec_deque::Iter<'_, EventRecord> {
        self.queue.iter()
    }

    /// Removes and returns every queued record, oldest-first.
    ///
    /// The dropped and emitted counters are not reset. Subscription cursors
    /// are not changed; queued records that were never polled are discarded
    /// silently (not counted as missed).
    pub fn drain(&mut self) -> Vec<EventRecord> {
        self.queue.drain(..).collect()
    }

    /// Alias for [`Events::drain`]: removes and returns every queued record,
    /// oldest-first.
    pub fn take_events(&mut self) -> Vec<EventRecord> {
        self.drain()
    }

    /// Removes every queued record. Counters are not reset.
    ///
    /// Subscription cursors are not changed; queued records that were never
    /// polled are discarded silently (not counted as missed).
    pub fn clear(&mut self) {
        self.queue.clear();
    }

    /// Total records discarded because the queue was full (oldest first).
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.dropped
    }

    /// Total records accepted by [`Events::emit`] since construction,
    /// including records that were later evicted or drained.
    #[must_use]
    pub fn emitted_total(&self) -> u64 {
        self.emitted_total
    }

    /// Sequence number that the next accepted event will receive; always equal
    /// to [`Events::emitted_total`].
    #[must_use]
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Registers a subscription that starts at the current queue tail.
    ///
    /// Only events emitted after this call are delivered by
    /// [`Events::poll_events`]. A [`EventFilter::Name`] violates the
    /// component-name rule with [`EventError::InvalidName`]; when
    /// [`MAX_SUBSCRIPTIONS`] live subscriptions already exist, subscription
    /// fails with [`EventError::LimitExceeded`] (`what == "subscriptions"`).
    /// Failed calls change nothing. Returned ids are non-zero, strictly
    /// increasing and never reused.
    pub fn subscribe(&mut self, filter: EventFilter) -> Result<SubscriptionId, EventError> {
        if let EventFilter::Name(name) = &filter {
            validate_component_name(name).map_err(|_| EventError::InvalidName(name.clone()))?;
        }
        if self.subscriptions.len() >= MAX_SUBSCRIPTIONS {
            return Err(EventError::LimitExceeded {
                what: "subscriptions",
                limit: MAX_SUBSCRIPTIONS,
            });
        }
        let raw = self.next_subscription_id;
        let next = raw.checked_add(1).ok_or(EventError::LimitExceeded {
            what: "subscription ids",
            limit: usize::MAX,
        })?;
        let id = SubscriptionId(raw);
        self.next_subscription_id = next;
        self.subscriptions.insert(
            id,
            Subscription {
                filter,
                next_seq: self.next_seq,
                missed: 0,
            },
        );
        Ok(id)
    }

    /// Removes a subscription; returns whether it existed.
    ///
    /// The id is retired and never handed out again.
    pub fn unsubscribe(&mut self, id: SubscriptionId) -> bool {
        self.subscriptions.remove(&id).is_some()
    }

    /// Number of live subscriptions.
    #[must_use]
    pub fn subscriptions_len(&self) -> usize {
        self.subscriptions.len()
    }

    /// Cumulative number of matching events that were evicted by capacity
    /// before subscription `id` read them, or `None` for an unknown id.
    #[must_use]
    pub fn missed_events(&self, id: SubscriptionId) -> Option<u64> {
        self.subscriptions
            .get(&id)
            .map(|subscription| subscription.missed)
    }

    /// Returns the unread, still-queued records matching subscription `id`.
    ///
    /// Records are returned oldest-first in emission order. Every retained
    /// record up to the current queue tail is consumed for this subscription:
    /// non-matching records are skipped and the cursor ends at the tail, so a
    /// later poll never returns the same record again. Matching records that
    /// were already evicted by capacity are not returned (they are counted in
    /// [`Events::missed_events`] instead). An unknown or unsubscribed id
    /// returns [`EventError::UnknownSubscription`] without changing anything.
    pub fn poll_events(&mut self, id: SubscriptionId) -> Result<Vec<EventRecord>, EventError> {
        let subscription = self
            .subscriptions
            .get_mut(&id)
            .ok_or(EventError::UnknownSubscription(id))?;
        let first_seq = self.next_seq.saturating_sub(self.queue.len() as u64);
        let mut matched = Vec::new();
        for (index, record) in self.queue.iter().enumerate() {
            let seq = first_seq.saturating_add(index as u64);
            if seq >= subscription.next_seq && subscription.filter.matches(&record.name) {
                matched.push(record.clone());
            }
        }
        subscription.next_seq = self.next_seq;
        Ok(matched)
    }

    /// Captures every internal field for checkpoint serialization.
    pub(crate) fn snapshot_parts(&self) -> EventsSnapshot {
        EventsSnapshot {
            capacity: self.capacity,
            queue: self.queue.iter().cloned().collect(),
            dropped: self.dropped,
            emitted_total: self.emitted_total,
            next_seq: self.next_seq,
            next_subscription_id: self.next_subscription_id,
            subscriptions: self
                .subscriptions
                .iter()
                .map(|(id, subscription)| SubscriptionSnapshot {
                    id: id.0,
                    filter: subscription.filter.clone(),
                    next_seq: subscription.next_seq,
                    missed: subscription.missed,
                })
                .collect(),
        }
    }

    /// Rebuilds an `Events` queue from checkpoint data, validating every
    /// invariant (capacity, queue length, record names and payloads, counters,
    /// subscription ids, filters, cursors and the next subscription id).
    pub(crate) fn from_snapshot_parts(parts: EventsSnapshot) -> Result<Self, String> {
        let EventsSnapshot {
            capacity,
            queue,
            dropped,
            emitted_total,
            next_seq,
            next_subscription_id,
            subscriptions,
        } = parts;
        if capacity == 0 || capacity > MAX_EVENT_CAPACITY {
            return Err(format!(
                "event capacity {capacity} is outside 1..={MAX_EVENT_CAPACITY}"
            ));
        }
        if queue.len() > capacity {
            return Err(format!(
                "event queue length {} exceeds capacity {capacity}",
                queue.len()
            ));
        }
        if emitted_total < queue.len() as u64 {
            return Err(format!(
                "emitted_total {emitted_total} is smaller than the queued record count {}",
                queue.len()
            ));
        }
        if dropped.saturating_add(queue.len() as u64) > emitted_total {
            return Err(format!(
                "dropped {dropped} plus queued records {} exceeds emitted_total {emitted_total}",
                queue.len()
            ));
        }
        if next_seq != emitted_total {
            return Err(format!(
                "next_seq {next_seq} must equal emitted_total {emitted_total}"
            ));
        }
        if next_seq < queue.len() as u64 {
            return Err(format!(
                "next_seq {next_seq} is smaller than the queued record count {}",
                queue.len()
            ));
        }
        for record in &queue {
            validate_component_name(&record.name)
                .map_err(|_| format!("invalid event name {:?}", record.name))?;
            record
                .payload
                .validate()
                .map_err(|error| format!("invalid event payload for {:?}: {error}", record.name))?;
        }
        if subscriptions.len() > MAX_SUBSCRIPTIONS {
            return Err(format!(
                "subscription count {} exceeds the limit of {MAX_SUBSCRIPTIONS}",
                subscriptions.len()
            ));
        }
        if next_subscription_id == 0 {
            return Err("next_subscription_id must be non-zero".to_owned());
        }
        let mut subscription_map = BTreeMap::new();
        let mut previous_id = 0u64;
        for subscription in subscriptions {
            if subscription.id == 0 {
                return Err("subscription id must be non-zero".to_owned());
            }
            if subscription.id <= previous_id {
                return Err(format!(
                    "subscription id {} is duplicated or out of ascending order",
                    subscription.id
                ));
            }
            if subscription.id >= next_subscription_id {
                return Err(format!(
                    "subscription id {} must be smaller than next_subscription_id {next_subscription_id}",
                    subscription.id
                ));
            }
            if subscription.next_seq > next_seq {
                return Err(format!(
                    "subscription {} cursor {} exceeds next_seq {next_seq}",
                    subscription.id, subscription.next_seq
                ));
            }
            if let EventFilter::Name(name) = &subscription.filter {
                validate_component_name(name)
                    .map_err(|_| format!("invalid subscription filter name {name:?}"))?;
            }
            previous_id = subscription.id;
            subscription_map.insert(
                SubscriptionId(subscription.id),
                Subscription {
                    filter: subscription.filter,
                    next_seq: subscription.next_seq,
                    missed: subscription.missed,
                },
            );
        }
        Ok(Self {
            capacity,
            queue: queue.into(),
            dropped,
            emitted_total,
            next_seq,
            next_subscription_id,
            subscriptions: subscription_map,
        })
    }

    /// Validates the internal invariants of this queue (used before restoring
    /// a checkpoint).
    pub(crate) fn validate(&self) -> Result<(), String> {
        Self::from_snapshot_parts(self.snapshot_parts()).map(|_| ())
    }
}

/// Owned snapshot of one subscription used by checkpoint serialization.
pub(crate) struct SubscriptionSnapshot {
    pub(crate) id: u64,
    pub(crate) filter: EventFilter,
    pub(crate) next_seq: u64,
    pub(crate) missed: u64,
}

/// Owned snapshot of every [`Events`] field used by checkpoint
/// serialization.
pub(crate) struct EventsSnapshot {
    pub(crate) capacity: usize,
    pub(crate) queue: Vec<EventRecord>,
    pub(crate) dropped: u64,
    pub(crate) emitted_total: u64,
    pub(crate) next_seq: u64,
    pub(crate) next_subscription_id: u64,
    pub(crate) subscriptions: Vec<SubscriptionSnapshot>,
}

impl<'a> IntoIterator for &'a Events {
    type Item = &'a EventRecord;
    type IntoIter = std::collections::vec_deque::Iter<'a, EventRecord>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
