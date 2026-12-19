//! **L1 · device input** — samples in, one frame out, no renderer required.
//!
//! Until now input was a side channel of the presentation contract: the loop
//! asked the *renderer* for `drain_input` and `latest_pointer`, so a headless
//! replay, a network source or a test could not produce input at all without
//! pretending to be a backend. This crate is the other half of the boundary:
//! presentation goes out through the renderer contract, input comes in through
//! [`InputSource`], and neither knows the other.
//!
//! Two rules live here, and they are the same rules the loop already relied on:
//!
//! - **A frame gets one input frame.** However many device reports arrived since
//!   the last frame, the loop sees one [`InputFrame`]. Reports do not queue up
//!   across frames; a device faster than the frame rate is folded, not buffered
//!   (§5.14 measured why: 1 kHz into 120 Hz, the un-folded path lost motion).
//! - **Pointer deltas fold, timestamps do not.** Folding sums the deltas and
//!   keeps the newest device timestamp — that is the moment the summed motion
//!   was complete, and it is what the latency markers measure against.
//!
//! [`QueueInput`] is the deterministic source: a script (or a replay file, or a
//! test) pushes timestamped events and pointer deltas and polls them at the
//! loop's clock. It is how "input from somewhere that is not a renderer" is
//! testable.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::{BTreeSet, VecDeque};

pub use lssmj_view::{InputEvent, InputKind, PointerSample};

mod actions;
mod bindings;
mod record;
pub use actions::{ActionMap, ActionState, InputState, KeyConflict};
pub use bindings::{
    BindingsError, BindingsIoError, BINDINGS_HEADER, MAX_ACTIONS, MAX_AXES, MAX_BINDINGS_BYTES,
    MAX_BINDING_NAME_LEN, MAX_KEYS_PER_BINDING,
};
pub use record::{Record, RecordError, RecordedFrame, Replay};

/// Everything one frame's worth of devices produced.
///
/// `events` is ordered as the device reported it and is meant to be applied once
/// per frame (the loop hands it to the first fixed step only). `pointer` is
/// already folded: at most one sample per frame, deltas summed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InputFrame {
    /// Discrete events: key presses, buttons, text.
    pub events: Vec<InputEvent>,
    /// Folded pointer delta for this frame, if the device reported anything.
    pub pointer: Option<PointerSample>,
    /// Report sources the source had to drop because its queue was full.
    ///
    /// Non-zero means the app is not polling often enough; the loop records it
    /// instead of pretending the motion existed.
    pub dropped: u64,
    /// Keys held after this frame, sorted and unique.
    ///
    /// `events` says what happened; this says what is still down. A game that
    /// wants "walk while W is held" must not reconstruct that from a stream of
    /// key events, because a frame can miss the press or fold several repeats.
    /// This is the state the loop actually sampled.
    pub held: Vec<u32>,
}

impl InputFrame {
    /// An empty frame: nothing happened.
    pub fn none() -> Self {
        Self::default()
    }

    /// A frame with one pointer sample and no events.
    pub fn pointer(sample: PointerSample) -> Self {
        Self {
            pointer: Some(sample),
            ..Self::default()
        }
    }

    /// A frame with events and no pointer motion.
    pub fn events(events: Vec<InputEvent>) -> Self {
        Self {
            events,
            ..Self::default()
        }
    }

    /// A frame whose only state is the set of keys held.
    pub fn held(keys: impl IntoIterator<Item = u32>) -> Self {
        let mut held: Vec<u32> = keys.into_iter().collect();
        held.sort_unstable();
        held.dedup();
        Self {
            held,
            ..Self::default()
        }
    }

    /// Whether this frame carries nothing at all.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.pointer.is_none() && self.held.is_empty()
    }
}

/// Somewhere input comes from.
///
/// The clock is the loop's, so a source never needs its own timer: `now_ns` is
/// the same axis the latency markers use. Implementations must not block — the
/// loop calls this at the top of every frame.
pub trait InputSource {
    /// Everything that arrived at or before `now_ns`, folded into one frame.
    fn poll(&mut self, now_ns: u64) -> InputFrame;
}

/// A source that never reports anything.
///
/// The default for servers, benchmarks and anything that drives the camera
/// itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullInput;

impl InputSource for NullInput {
    fn poll(&mut self, _now_ns: u64) -> InputFrame {
        InputFrame::none()
    }
}

/// A timestamped script of events and pointer deltas.
///
/// Retained reports with `at_ns <= now_ns` come out of the next poll in timestamp
/// order, with insertion order preserved for ties within each channel. Reports
/// may be pushed out of order; overflow drops the earliest timestamp first.
/// This is the source used by replays and by the input-layering tests.
#[derive(Clone, Debug)]
pub struct QueueInput {
    events: VecDeque<(u64, InputEvent)>,
    pointers: VecDeque<(u64, PointerSample)>,
    key_changes: VecDeque<(u64, u32, bool)>,
    keys: BTreeSet<u32>,
    capacity: usize,
    dropped: u64,
    /// Pointer samples folded into frames so far (one dropped-by-folding is not
    /// a lost sample: the deltas survive in the sum).
    folded: u64,
}

impl Default for QueueInput {
    fn default() -> Self {
        Self::new()
    }
}

impl QueueInput {
    /// A queue that holds 1 024 reports per channel before dropping the oldest.
    pub fn new() -> Self {
        Self::with_capacity(1_024)
    }

    /// A queue with an explicit bound per channel, clamped to at least one.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            events: VecDeque::new(),
            pointers: VecDeque::new(),
            key_changes: VecDeque::new(),
            keys: BTreeSet::new(),
            capacity: capacity.max(1),
            dropped: 0,
            folded: 0,
        }
    }

    /// Queue an event in timestamp order, preserving insertion order for ties.
    pub fn push_event(&mut self, at_ns: u64, event: InputEvent) {
        let index = self.events.partition_point(|(at, _)| *at <= at_ns);
        self.events.insert(index, (at_ns, event));
        if self.events.len() > self.capacity {
            self.events.pop_front();
            self.dropped += 1;
        }
    }

    /// Queue a key going down or up at `at_ns`.
    ///
    /// Changes apply in timestamp order, with insertion order for ties; the
    /// frame carries the complete held snapshot, not just the change.
    pub fn push_key(&mut self, at_ns: u64, key: u32, down: bool) {
        let index = self.key_changes.partition_point(|(at, _, _)| *at <= at_ns);
        self.key_changes.insert(index, (at_ns, key, down));
        if self.key_changes.len() > self.capacity {
            self.key_changes.pop_front();
            self.dropped += 1;
        }
    }

    /// Queue a pointer delta in timestamp order, with insertion order for ties.
    pub fn push_pointer(&mut self, at_ns: u64, dx_px: f32, dy_px: f32) {
        let index = self.pointers.partition_point(|(at, _)| *at <= at_ns);
        self.pointers
            .insert(index, (at_ns, PointerSample::new(at_ns, dx_px, dy_px)));
        if self.pointers.len() > self.capacity {
            self.pointers.pop_front();
            self.dropped += 1;
        }
    }

    /// Discard queued reports and held keys, for example on focus loss.
    ///
    /// Diagnostic counters are retained; discarded reports do not count as
    /// overflow. The next poll has no held keys unless new presses arrive.
    pub fn reset(&mut self) {
        self.events.clear();
        self.pointers.clear();
        self.key_changes.clear();
        self.keys.clear();
    }

    /// Reports still waiting for a poll.
    pub fn len(&self) -> usize {
        self.events.len() + self.pointers.len() + self.key_changes.len()
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reports dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Pointer reports folded into frames so far.
    pub fn folded(&self) -> u64 {
        self.folded
    }
}

impl InputSource for QueueInput {
    fn poll(&mut self, now_ns: u64) -> InputFrame {
        let mut events = Vec::new();
        while let Some((at, _)) = self.events.front() {
            if *at > now_ns {
                break;
            }
            let (_, event) = self.events.pop_front().expect("front");
            events.push(event);
        }

        let mut pointer: Option<PointerSample> = None;
        while let Some((at, _)) = self.pointers.front() {
            if *at > now_ns {
                break;
            }
            let (_, sample) = self.pointers.pop_front().expect("front");
            self.folded += 1;
            pointer = Some(match pointer {
                None => sample,
                // Deltas add, timestamp is the newest: the summed motion was
                // only complete when the last report landed.
                Some(prev) => PointerSample::new(
                    prev.sample_ns.max(sample.sample_ns),
                    prev.dx_px + sample.dx_px,
                    prev.dy_px + sample.dy_px,
                ),
            });
        }

        while let Some((at, _, _)) = self.key_changes.front() {
            if *at > now_ns {
                break;
            }
            let (_, key, down) = self.key_changes.pop_front().expect("front");
            if down {
                self.keys.insert(key);
            } else {
                self.keys.remove(&key);
            }
        }

        InputFrame {
            events,
            pointer,
            dropped: self.dropped,
            held: self.keys.iter().copied().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(id: u64) -> InputEvent {
        InputEvent {
            frame_id: id,
            kind: InputKind::Key,
            hit: None,
            text: None,
        }
    }

    #[test]
    fn events_come_out_in_order_and_only_once_due() {
        let mut q = QueueInput::new();
        q.push_event(100, key(1));
        q.push_event(200, key(2));
        q.push_event(900, key(3));

        let first = q.poll(250);
        assert_eq!(first.events.len(), 2);
        assert_eq!(first.events, vec![key(1), key(2)]);
        assert!(first.pointer.is_none());

        let second = q.poll(250);
        assert!(second.is_empty(), "nothing is due twice");

        let third = q.poll(1_000);
        assert_eq!(third.events, vec![key(3)]);
    }

    #[test]
    fn eight_reports_become_one_sample_with_the_newest_stamp() {
        let mut q = QueueInput::new();
        for i in 0..8u64 {
            // 1 kHz device: one report every 125 µs, 0.5 px each.
            q.push_pointer(1_000 + i * 125, 0.5, -0.25);
        }
        let frame = q.poll(3_000);
        let pointer = frame.pointer.expect("folded");
        assert_eq!(pointer.dx_px, 4.0);
        assert_eq!(pointer.dy_px, -2.0);
        assert_eq!(pointer.sample_ns, 1_000 + 7 * 125);
        assert_eq!(q.folded(), 8);
        assert_eq!(q.dropped(), 0);
    }

    #[test]
    fn reports_after_now_stay_queued() {
        let mut q = QueueInput::new();
        q.push_pointer(1_000, 1.0, 0.0);
        q.push_pointer(2_000, 1.0, 0.0);
        let frame = q.poll(1_500);
        assert_eq!(frame.pointer.map(|p| p.dx_px), Some(1.0));
        assert_eq!(q.len(), 1);
    }

    #[test]
    fn a_full_queue_drops_the_oldest_and_says_so() {
        let mut q = QueueInput::with_capacity(2);
        q.push_pointer(1, 1.0, 0.0);
        q.push_pointer(2, 1.0, 0.0);
        q.push_pointer(3, 1.0, 0.0);
        assert_eq!(q.dropped(), 1);
        let frame = q.poll(10);
        assert_eq!(frame.pointer.map(|p| p.dx_px), Some(2.0));
        assert_eq!(frame.dropped, 1);
    }

    #[test]
    fn empty_and_none_frames_are_the_same_thing() {
        let mut q = QueueInput::new();
        assert!(q.poll(10).is_empty());
        assert!(NullInput.poll(10).is_empty());
        assert!(InputFrame::none().is_empty());
        assert_eq!(InputFrame::default(), InputFrame::none());
    }

    #[test]
    fn a_held_key_lasts_until_a_release_and_normalises_order() {
        let mut q = QueueInput::new();
        q.push_key(0, 87, true);
        q.push_key(0, 65, true);
        q.push_key(0, 87, true);
        let frame = q.poll(0);
        assert_eq!(frame.held, vec![65, 87], "sorted and unique");

        let still = q.poll(10);
        assert_eq!(still.held, vec![65, 87], "state survives a quiet poll");

        q.push_key(20, 87, false);
        let released = q.poll(20);
        assert_eq!(released.held, vec![65]);
    }

    #[test]
    fn unordered_events_are_sorted_with_stable_ties_even_after_a_poll() {
        let mut q = QueueInput::new();
        for (at, id) in [(50, 5), (10, 1), (30, 3), (30, 4), (20, 2)] {
            q.push_event(at, key(id));
        }
        assert_eq!(q.poll(25).events, vec![key(1), key(2)]);
        assert_eq!(q.len(), 3);
        q.push_event(30, key(6));
        q.push_event(5, key(0));
        assert_eq!(q.poll(30).events, vec![key(0), key(3), key(4), key(6)]);
        assert_eq!(q.poll(50).events, vec![key(5)]);
        assert!(q.poll(50).is_empty());
    }

    #[test]
    fn unordered_key_changes_apply_in_time_order_with_stable_ties() {
        let mut q = QueueInput::new();
        q.push_key(30, 87, false);
        q.push_key(10, 87, true);
        q.push_key(20, 87, false);
        q.push_key(20, 87, true);
        q.push_key(20, 65, true);
        q.push_key(20, 65, false);
        assert!(q.poll(9).held.is_empty());
        assert_eq!(q.poll(10).held, vec![87]);
        assert_eq!(q.poll(20).held, vec![87], "last same-time change wins");
        assert_eq!(q.len(), 1);
        assert!(q.poll(30).held.is_empty());
    }

    #[test]
    fn unordered_pointer_reports_fold_only_due_motion() {
        let mut q = QueueInput::new();
        q.push_pointer(30, 3.0, -3.0);
        q.push_pointer(10, 1.0, -1.0);
        q.push_pointer(20, 2.0, -2.0);
        assert!(q.poll(9).pointer.is_none());
        assert_eq!(q.poll(15).pointer, Some(PointerSample::new(10, 1.0, -1.0)));
        assert_eq!(q.len(), 2);
        assert_eq!(q.poll(30).pointer, Some(PointerSample::new(30, 5.0, -5.0)));
        assert_eq!(q.folded(), 3);
        assert!(q.poll(30).pointer.is_none());
    }

    #[test]
    fn pointer_folding_preserves_time_order_and_same_time_insertion_order() {
        let mut q = QueueInput::new();
        q.push_pointer(20, -1.0e20, 0.0);
        q.push_pointer(10, 1.0e20, 0.0);
        q.push_pointer(20, 1.0, 0.0);
        assert_eq!(q.poll(20).pointer, Some(PointerSample::new(20, 1.0, 0.0)));
    }

    #[test]
    fn capacity_drops_earliest_timestamp_in_every_channel_including_new_reports() {
        let mut q = QueueInput::with_capacity(2);
        for at in [30, 10, 20, 5] {
            q.push_event(at, key(at));
            q.push_pointer(at, at as f32, 0.0);
            q.push_key(at, at as u32, true);
        }
        assert_eq!(q.len(), 6, "capacity is per channel");
        assert_eq!(q.dropped(), 6);
        let first = q.poll(25);
        assert_eq!(first.events, vec![key(20)]);
        assert_eq!(first.pointer, Some(PointerSample::new(20, 20.0, 0.0)));
        assert_eq!(first.held, vec![20]);
        assert_eq!(first.dropped, 6);
        assert_eq!(q.len(), 3);
        let last = q.poll(30);
        assert_eq!(last.events, vec![key(30)]);
        assert_eq!(last.pointer, Some(PointerSample::new(30, 30.0, 0.0)));
        assert_eq!(last.held, vec![20, 30]);
        assert_eq!(last.dropped, 6, "diagnostics stay cumulative");
        assert_eq!(q.folded(), 2);
    }

    #[test]
    fn capacity_drops_oldest_insertion_when_timestamps_tie() {
        let mut q = QueueInput::with_capacity(2);
        for id in [1, 2, 3] {
            q.push_event(0, key(id));
            q.push_pointer(0, id as f32, 0.0);
            q.push_key(0, id as u32, true);
        }
        let frame = q.poll(0);
        assert_eq!(frame.events, vec![key(2), key(3)]);
        assert_eq!(frame.pointer, Some(PointerSample::new(0, 5.0, 0.0)));
        assert_eq!(frame.held, vec![2, 3]);
        assert_eq!(frame.dropped, 3);
    }

    #[test]
    fn reset_discards_all_channels_and_held_keys_but_keeps_diagnostics() {
        let mut q = QueueInput::with_capacity(1);
        q.push_event(1, key(1));
        q.push_event(2, key(2));
        q.push_key(0, 87, true);
        q.push_pointer(0, 1.0, 0.0);
        assert_eq!(q.poll(0).held, vec![87]);
        q.push_key(100, 38, true);
        q.push_pointer(100, 2.0, 0.0);
        assert_eq!(q.len(), 3);
        q.reset();
        assert!(q.is_empty());
        assert_eq!(q.folded(), 1);
        assert_eq!(q.dropped(), 1);
        assert_eq!(
            q.poll(1_000),
            InputFrame {
                dropped: 1,
                ..InputFrame::none()
            }
        );
        q.reset();
        q.push_key(1_001, 87, true);
        assert_eq!(q.poll(1_001).held, vec![87], "new input works after reset");
    }

    #[test]
    fn timestamps_at_u64_max_do_not_wrap_or_block_earlier_reports() {
        let mut q = QueueInput::with_capacity(0);
        q.push_event(u64::MAX, key(2));
        q.push_event(0, key(1));
        q.push_pointer(u64::MAX, 1.0, 0.0);
        q.push_key(u64::MAX, 87, true);
        assert_eq!(q.dropped(), 1, "zero capacity is clamped to one");
        assert!(q.poll(u64::MAX - 1).is_empty());
        let frame = q.poll(u64::MAX);
        assert_eq!(frame.events, vec![key(2)]);
        assert_eq!(frame.pointer, Some(PointerSample::new(u64::MAX, 1.0, 0.0)));
        assert_eq!(frame.held, vec![87]);
    }
}
