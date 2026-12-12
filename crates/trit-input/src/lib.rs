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

mod record;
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
/// Deterministic by construction: whatever is pushed with `at_ns <= now_ns`
/// comes out of the next poll, in order, and nothing else does. This is the
/// source used by replays and by the input-layering tests.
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

    /// A queue with an explicit bound, in reports per channel.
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

    /// Queue one event at `at_ns`.
    pub fn push_event(&mut self, at_ns: u64, event: InputEvent) {
        if self.events.len() >= self.capacity {
            self.events.pop_front();
            self.dropped += 1;
        }
        self.events.push_back((at_ns, event));
    }

    /// Queue a key going down or up at `at_ns`.
    ///
    /// The state is applied in time order at the next poll; the frame then
    /// carries the complete set of keys held, not just the change.
    pub fn push_key(&mut self, at_ns: u64, key: u32, down: bool) {
        if self.key_changes.len() >= self.capacity {
            self.key_changes.pop_front();
            self.dropped += 1;
        }
        self.key_changes.push_back((at_ns, key, down));
    }

    /// Queue one pointer delta at `at_ns` (a 1 kHz device pushes ~8 per frame).
    pub fn push_pointer(&mut self, at_ns: u64, dx_px: f32, dy_px: f32) {
        if self.pointers.len() >= self.capacity {
            self.pointers.pop_front();
            self.dropped += 1;
        }
        self.pointers
            .push_back((at_ns, PointerSample::new(at_ns, dx_px, dy_px)));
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
}
