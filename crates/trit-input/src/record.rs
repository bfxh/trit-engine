//! Recording and replaying input as text.
//!
//! The point of making input a value (M1.62) is that it can be written down. A
//! recording is the sequence of frames a loop actually saw, each with the loop
//! time it was polled at. Replaying it drives a second loop from the same file,
//! which is how a latency number can be reproduced on another machine without
//! the player.
//!
//! The format is line-oriented and meant to be read by a human in a diff:
//!
//! ```text
//! trit-input 1
//! frame 0 dropped=0 pointer=1200000,0.5,-0.25 held=87,65
//! event key 7 - -
//! event text 7 - hello world
//! frame 8333333 held=
//! ```
//!
//! - `frame <at_ns>` starts one recorded frame; `dropped=`, `pointer=` and
//!   `held=` are optional and order-free. `held=` is a comma-separated set of
//!   key codes; an empty value means no keys are down.
//! - `event <kind> <frame_id> <hit|-> <text|->` adds an event to the frame above
//!   it. `text` runs to the end of the line, so spaces need no quoting; `\\`,
//!   `\n` and `\t` are the only escapes.
//!
//! Nothing here knows about a renderer, a clock or a world: a [`Record`] is a
//! value, [`Replay`] is an [`InputSource`], and the loop cannot tell either from
//! a real device.

use std::fmt;

use crate::{InputEvent, InputFrame, InputKind, InputSource, PointerSample};

/// One frame as the loop saw it.
#[derive(Clone, Debug, PartialEq)]
pub struct RecordedFrame {
    /// Loop time (`host_ns_now`) at which this frame was polled.
    pub at_ns: u64,
    /// What the source returned.
    pub frame: InputFrame,
}

/// A sequence of frames, in poll order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    frames: Vec<RecordedFrame>,
}

/// Why a recording could not be parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordError {
    /// 1-based line number.
    pub line: usize,
    /// What was wrong there.
    pub what: &'static str,
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.what)
    }
}

impl std::error::Error for RecordError {}

const HEADER: &str = "trit-input 1";

impl Record {
    /// An empty recording.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty recording with room for `frames` frames.
    pub fn with_capacity(frames: usize) -> Self {
        Self {
            frames: Vec::with_capacity(frames),
        }
    }

    /// Append one frame. Recordings are append-only: a loop polls in time order.
    pub fn record(&mut self, at_ns: u64, frame: InputFrame) {
        self.frames.push(RecordedFrame { at_ns, frame });
    }

    /// Every frame, in order.
    pub fn frames(&self) -> &[RecordedFrame] {
        &self.frames
    }

    /// How many frames were recorded.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether nothing was recorded.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Total events across all frames.
    pub fn events(&self) -> usize {
        self.frames.iter().map(|f| f.frame.events.len()).sum()
    }

    /// Total pointer reports folded into recorded frames.
    pub fn pointers(&self) -> usize {
        self.frames
            .iter()
            .filter(|f| f.frame.pointer.is_some())
            .count()
    }

    /// The whole recording as text (always ends in a newline).
    pub fn to_text(&self) -> String {
        let mut out = String::with_capacity(32 + self.frames.len() * 32);
        out.push_str(HEADER);
        out.push('\n');
        for recorded in &self.frames {
            out.push_str("frame ");
            out.push_str(&recorded.at_ns.to_string());
            if recorded.frame.dropped != 0 {
                out.push_str(" dropped=");
                out.push_str(&recorded.frame.dropped.to_string());
            }
            if let Some(pointer) = recorded.frame.pointer {
                out.push_str(" pointer=");
                out.push_str(&pointer.sample_ns.to_string());
                out.push(',');
                out.push_str(&pointer.dx_px.to_string());
                out.push(',');
                out.push_str(&pointer.dy_px.to_string());
            }
            if !recorded.frame.held.is_empty() {
                out.push_str(" held=");
                for (index, key) in recorded.frame.held.iter().enumerate() {
                    if index != 0 {
                        out.push(',');
                    }
                    out.push_str(&key.to_string());
                }
            }
            out.push('\n');
            for event in &recorded.frame.events {
                out.push_str("event ");
                out.push_str(kind_name(event.kind));
                out.push(' ');
                out.push_str(&event.frame_id.to_string());
                out.push(' ');
                match event.hit {
                    Some(hit) => out.push_str(&hit.to_string()),
                    None => out.push('-'),
                }
                out.push(' ');
                match &event.text {
                    Some(text) => escape_into(text, &mut out),
                    None => out.push('-'),
                }
                out.push('\n');
            }
        }
        out
    }

    /// Parse a recording written by [`Record::to_text`].
    pub fn from_text(text: &str) -> Result<Self, RecordError> {
        let mut lines = text.lines().enumerate();
        let (_, header) = lines.next().ok_or(RecordError {
            line: 1,
            what: "empty recording",
        })?;
        if header.trim_end() != HEADER {
            return Err(RecordError {
                line: 1,
                what: "expected `trit-input 1`",
            });
        }
        let mut record = Self::new();
        for (index, line) in lines {
            let number = index + 1;
            if line.trim().is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("frame ") {
                record.frames.push(parse_frame(rest, number)?);
            } else if let Some(rest) = line.strip_prefix("event ") {
                let last = record.frames.last_mut().ok_or(RecordError {
                    line: number,
                    what: "event before any frame",
                })?;
                last.frame.events.push(parse_event(rest, number)?);
            } else {
                return Err(RecordError {
                    line: number,
                    what: "expected `frame` or `event`",
                });
            }
        }
        Ok(record)
    }

    /// A source that plays this recording back on the loop's clock.
    pub fn replay(self) -> Replay {
        Replay {
            frames: self.frames,
            next: 0,
            rebase: None,
            held: Vec::new(),
        }
    }
}

/// Plays a [`Record`] back as an [`InputSource`].
///
/// One poll returns everything that was recorded at or before `now_ns` since the
/// previous poll, folded exactly like a device: events in order, deltas summed,
/// dropped counts summed. A frame that is not due yet stays queued, so a replay
/// at a faster frame rate sees the same reports a slower one did, just spread
/// over more frames.
///
/// **Timestamps are rebased and clamped.** A recording carries the clock of the session that
/// produced it; the loop replaying it has its own. The first due frame fixes an
/// offset (`loop_ns - recorded_ns`) and every sample handed out is shifted by it,
/// so the spacing inside the recording survives while the absolute times belong
/// to the loop that is playing it. Without this the loop's marker order check
/// rejects the replay: an input sample may not be newer than the frame it is
/// submitted with, and a recording made in a process that had been up for a
/// minute is always "newer" than a freshly started one.
#[derive(Clone, Debug)]
pub struct Replay {
    frames: Vec<RecordedFrame>,
    next: usize,
    rebase: Option<(u64, u64)>,
    /// Keys still held after the most recent frame handed out.
    held: Vec<u32>,
}

impl Replay {
    /// Frames not yet handed out.
    pub fn remaining(&self) -> usize {
        self.frames.len() - self.next
    }

    /// Whether the recording has been fully played.
    pub fn finished(&self) -> bool {
        self.next >= self.frames.len()
    }

    /// The last frame time in the recording, if any.
    pub fn end_ns(&self) -> Option<u64> {
        self.frames.last().map(|f| f.at_ns)
    }
}

impl InputSource for Replay {
    fn poll(&mut self, now_ns: u64) -> InputFrame {
        self.take(now_ns, false)
    }
}

impl Replay {
    /// Play back exactly one recorded frame, never folding two together.
    ///
    /// [`InputSource::poll`] folds everything that came due into one report, the
    /// same way a device poll does. That is right for real-time playback, but it
    /// changes floating-point rounding: four 0.25 px reports summed then scaled is
    /// not bit-identical to four 0.25 px reports scaled one at a time. A
    /// deterministic replay — the "record it and get the same camera back" test —
    /// wants the recording's own frame boundaries, so this entry consumes at most
    /// one frame per call and leaves the rest queued even if they are due.
    ///
    /// Frames that are not due yet still return an empty frame, so a loop that
    /// runs faster than the recording simply idles some frames instead of
    /// skipping input.
    pub fn poll_one(&mut self, now_ns: u64) -> InputFrame {
        self.take(now_ns, true)
    }

    fn take(&mut self, now_ns: u64, one: bool) -> InputFrame {
        // The replay starts when it is first polled: the recording's own start time
        // maps onto `now_ns`, so a session recorded in a process five seconds old
        // still plays from the beginning of a fresh one.
        let (recorded_ns, loop_ns) = *self
            .rebase
            .get_or_insert_with(|| (self.frames.first().map_or(now_ns, |f| f.at_ns), now_ns));
        let mut events = Vec::new();
        let mut pointer: Option<PointerSample> = None;
        let mut dropped = 0u64;
        let mut held = self.held.clone();
        let mut taken = 0usize;
        while let Some(recorded) = self.frames.get(self.next) {
            if one && taken == 1 {
                break;
            }
            let due_at = recorded
                .at_ns
                .saturating_sub(recorded_ns)
                .saturating_add(loop_ns);
            if due_at > now_ns {
                break;
            }
            events.extend(recorded.frame.events.iter().cloned());
            dropped += recorded.frame.dropped;
            if let Some(sample) = recorded.frame.pointer {
                let sample = self.rebased(sample);
                // Never newer than the poll that delivered it: a replay can be
                // faster than the clock it was recorded against.
                let sample =
                    PointerSample::new(sample.sample_ns.min(now_ns), sample.dx_px, sample.dy_px);
                // Same rule as a device: deltas sum, the newest timestamp wins —
                // that is the moment the summed motion was complete.
                pointer = Some(match pointer {
                    Some(current) => PointerSample::new(
                        current.sample_ns.max(sample.sample_ns),
                        current.dx_px + sample.dx_px,
                        current.dy_px + sample.dy_px,
                    ),
                    None => sample,
                });
            }
            // Held is an absolute state, not a delta: the last frame folded into
            // this poll is the current keyboard.
            held.clone_from(&recorded.frame.held);
            self.next += 1;
            taken += 1;
        }
        self.held.clone_from(&held);
        InputFrame {
            events,
            pointer,
            dropped,
            held,
        }
    }

    /// Shift a recorded device timestamp onto the replaying loop's clock.
    fn rebased(&self, sample: PointerSample) -> PointerSample {
        let Some((recorded_ns, loop_ns)) = self.rebase else {
            return sample;
        };
        PointerSample::new(
            sample
                .sample_ns
                .saturating_sub(recorded_ns)
                .saturating_add(loop_ns),
            sample.dx_px,
            sample.dy_px,
        )
    }
}

fn kind_name(kind: InputKind) -> &'static str {
    match kind {
        InputKind::Pointer => "pointer",
        InputKind::Key => "key",
        InputKind::Text => "text",
        InputKind::Ime => "ime",
        InputKind::Wheel => "wheel",
        InputKind::Focus => "focus",
    }
}

fn kind_from(name: &str) -> Option<InputKind> {
    Some(match name {
        "pointer" => InputKind::Pointer,
        "key" => InputKind::Key,
        "text" => InputKind::Text,
        "ime" => InputKind::Ime,
        "wheel" => InputKind::Wheel,
        "focus" => InputKind::Focus,
        _ => return None,
    })
}

fn escape_into(text: &str, out: &mut String) {
    if text.is_empty() {
        out.push_str("\\0");
        return;
    }
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
}

fn unescape(text: &str) -> String {
    if text == "\\0" {
        return String::new();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn parse_frame(rest: &str, line: usize) -> Result<RecordedFrame, RecordError> {
    let mut at_ns: Option<u64> = None;
    let mut frame = InputFrame::none();
    for token in rest.split_whitespace() {
        if let Some(value) = token.strip_prefix("dropped=") {
            frame.dropped = value.parse().map_err(|_| RecordError {
                line,
                what: "dropped= is not a number",
            })?;
        } else if let Some(value) = token.strip_prefix("pointer=") {
            let mut parts = value.split(',');
            let sample_ns =
                parts
                    .next()
                    .and_then(|v| v.parse::<u64>().ok())
                    .ok_or(RecordError {
                        line,
                        what: "pointer= needs `ns,dx,dy`",
                    })?;
            let dx = parts
                .next()
                .and_then(|v| v.parse::<f32>().ok())
                .ok_or(RecordError {
                    line,
                    what: "pointer= needs `ns,dx,dy`",
                })?;
            let dy = parts
                .next()
                .and_then(|v| v.parse::<f32>().ok())
                .ok_or(RecordError {
                    line,
                    what: "pointer= needs `ns,dx,dy`",
                })?;
            if parts.next().is_some() {
                return Err(RecordError {
                    line,
                    what: "pointer= has too many fields",
                });
            }
            frame.pointer = Some(PointerSample::new(sample_ns, dx, dy));
        } else if let Some(value) = token.strip_prefix("held=") {
            let mut held = Vec::new();
            if !value.is_empty() {
                for key in value.split(',') {
                    held.push(key.parse::<u32>().map_err(|_| RecordError {
                        line,
                        what: "held= keys must be numbers",
                    })?);
                }
            }
            held.sort_unstable();
            held.dedup();
            frame.held = held;
        } else if at_ns.is_none() {
            at_ns = Some(token.parse().map_err(|_| RecordError {
                line,
                what: "frame time is not a number",
            })?);
        } else {
            return Err(RecordError {
                line,
                what: "unknown frame field",
            });
        }
    }
    let at_ns = at_ns.ok_or(RecordError {
        line,
        what: "frame has no time",
    })?;
    Ok(RecordedFrame { at_ns, frame })
}

fn parse_event(rest: &str, line: usize) -> Result<InputEvent, RecordError> {
    // `kind frame_id hit text…`: the text is the rest of the line, so split at
    // most four times.
    let mut parts = rest.splitn(4, ' ');
    let kind = parts.next().and_then(kind_from).ok_or(RecordError {
        line,
        what: "unknown event kind",
    })?;
    let frame_id = parts
        .next()
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or(RecordError {
            line,
            what: "event frame id is not a number",
        })?;
    let hit = match parts.next() {
        Some("-") => None,
        Some(value) => Some(value.parse::<u32>().map_err(|_| RecordError {
            line,
            what: "event hit is not a number",
        })?),
        None => {
            return Err(RecordError {
                line,
                what: "event is missing hit/text",
            })
        }
    };
    let text = match parts.next() {
        Some("-") | None => None,
        Some(escaped) => Some(unescape(escaped)),
    };
    Ok(InputEvent {
        frame_id,
        kind,
        hit,
        text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(frame_id: u64) -> InputEvent {
        InputEvent {
            frame_id,
            kind: InputKind::Key,
            hit: None,
            text: None,
        }
    }

    fn sample() -> Record {
        let mut record = Record::new();
        let mut first = InputFrame::pointer(PointerSample::new(1_200_000, 0.5, -0.25));
        first.events.push(key(7));
        first.events.push(InputEvent {
            frame_id: 7,
            kind: InputKind::Text,
            hit: Some(3),
            text: Some("hello world \\ end".to_string()),
        });
        record.record(0, first);

        let mut second = InputFrame::events(vec![key(8)]);
        second.dropped = 4;
        second.events.push(InputEvent {
            frame_id: 8,
            kind: InputKind::Ime,
            hit: None,
            text: Some(String::new()),
        });
        record.record(8_333_333, second);
        record.record(16_666_666, InputFrame::none());
        record
    }

    #[test]
    fn held_keys_round_trip_and_replay_as_state() {
        let mut record = Record::new();
        let mut first = InputFrame::held([87, 65]);
        first.pointer = Some(PointerSample::new(1_000, 1.0, 0.0));
        record.record(0, first);
        record.record(1_000, InputFrame::held([65]));
        record.record(2_000, InputFrame::held([]));

        let text = record.to_text();
        assert!(text.contains("held=65,87"), "sorted keys in the file");
        assert_eq!(Record::from_text(&text).unwrap(), record);

        let mut replay = record.replay();
        assert_eq!(replay.poll(0).held, vec![65, 87]);
        assert_eq!(replay.poll(1_000).held, vec![65]);
        assert!(replay.poll(2_000).held.is_empty());
    }

    #[test]
    fn text_round_trips_every_field() {
        let record = sample();
        let text = record.to_text();
        assert!(text.starts_with("trit-input 1\nframe 0 pointer=1200000,0.5,-0.25\n"));
        assert_eq!(Record::from_text(&text).unwrap(), record);
    }

    #[test]
    fn text_is_stable_across_a_second_write() {
        let once = sample().to_text();
        let twice = Record::from_text(&once).unwrap().to_text();
        assert_eq!(once, twice);
    }

    #[test]
    fn a_bad_header_is_an_error_with_a_line_number() {
        let error = Record::from_text("trit-input 2\n").unwrap_err();
        assert_eq!(error.line, 1);
        let error = Record::from_text("trit-input 1\nevent key 0 - -\n").unwrap_err();
        assert_eq!(error.line, 2);
        assert_eq!(error.what, "event before any frame");
        let error = Record::from_text("trit-input 1\nframe 0 nope=1\n").unwrap_err();
        assert_eq!(error.line, 2);
    }

    #[test]
    fn a_replay_starts_at_its_first_poll_and_then_keeps_its_spacing() {
        let mut record = Record::new();
        record.record(0, InputFrame::pointer(PointerSample::new(100, 1.0, 0.0)));
        record.record(
            1_000,
            InputFrame::pointer(PointerSample::new(900, 2.0, 0.0)),
        );
        record.record(2_000, InputFrame::events(vec![key(1)]));

        let mut replay = record.replay();
        assert_eq!(replay.remaining(), 3);
        assert_eq!(replay.end_ns(), Some(2_000));

        // First poll: the recording starts here, so only its first frame is due.
        let first = replay.poll(1_000);
        let pointer = first.pointer.expect("first frame");
        // The report happened 100 ns into the recording, i.e. before "now" — the
        // clamp pulls it to the poll; the deltas are untouched.
        assert_eq!(
            pointer.sample_ns, 1_000,
            "clamped to the poll that delivered it"
        );
        assert_eq!(pointer.dx_px, 1.0);
        assert_eq!(replay.remaining(), 2);

        // Halfway through the second frame: nothing yet.
        assert!(replay.poll(1_500).is_empty());

        // One frame later the second report is due, exactly one second after the
        // first — the spacing inside the recording is preserved.
        let second = replay.poll(2_000);
        let pointer = second.pointer.expect("second frame");
        assert_eq!(pointer.sample_ns, 1_900);
        assert_eq!(pointer.dx_px, 2.0);

        let third = replay.poll(3_000);
        assert_eq!(third.events, vec![key(1)]);
        assert!(replay.finished());
        assert!(replay.poll(9_999).is_empty());
    }

    #[test]
    fn a_stalled_poll_folds_everything_it_owes() {
        let mut record = Record::new();
        record.record(0, InputFrame::pointer(PointerSample::new(0, 1.0, 0.0)));
        record.record(
            1_000,
            InputFrame::pointer(PointerSample::new(1_000, 2.0, 0.0)),
        );
        record.record(2_000, InputFrame::events(vec![key(1)]));

        let mut replay = record.replay();
        assert_eq!(replay.poll(0).pointer.expect("first").dx_px, 1.0);
        // The loop stalled for a second: two frames are owed and fold together.
        let late = replay.poll(2_000);
        let pointer = late.pointer.expect("folded");
        assert_eq!(pointer.dx_px, 2.0, "only the second frame had a pointer");
        assert_eq!(pointer.sample_ns, 1_000, "time of the second report");
        assert_eq!(late.events, vec![key(1)]);
        assert!(replay.finished());
    }

    #[test]
    fn replay_timestamps_are_rebased_onto_the_calling_loop() {
        let mut record = Record::new();
        record.record(
            5_000_000,
            InputFrame::pointer(PointerSample::new(5_000_000, 1.0, 0.0)),
        );
        record.record(
            5_008_333,
            InputFrame::pointer(PointerSample::new(5_008_333, 1.0, 0.0)),
        );
        let mut replay = record.replay();
        let first = replay.poll(10_000).pointer.expect("first");
        assert_eq!(first.sample_ns, 10_000, "recording starts at the poll time");
        let second = replay.poll(18_333).pointer.expect("second");
        assert_eq!(second.sample_ns, 18_333, "spacing survives the shift");
    }

    #[test]
    fn a_sample_is_never_newer_than_the_poll_that_delivered_it() {
        // Recorded at 0 with a device stamp a millisecond in the future; a replay
        // running faster than that clock must still hand over "now".
        let mut record = Record::new();
        record.record(
            0,
            InputFrame::pointer(PointerSample::new(1_000_000, 1.0, 0.0)),
        );
        let mut replay = record.replay();
        assert_eq!(replay.poll(0).pointer.expect("sample").sample_ns, 0);
    }

    #[test]
    fn dropped_counts_add_up_across_a_fold() {
        let mut record = Record::new();
        let mut a = InputFrame::none();
        a.dropped = 2;
        let mut b = InputFrame::none();
        b.dropped = 5;
        record.record(0, a);
        record.record(0, b);
        let mut replay = record.replay();
        assert_eq!(replay.poll(0).dropped, 7, "both frames due at the start");
    }
}
