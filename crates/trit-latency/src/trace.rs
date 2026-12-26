//! `FrameTrace`, `TraceRing` and their impls.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// One frame, seven monotonic markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameTrace {
    pub(super) frame_id: u64,
    pub(super) t: [Ns; MARKER_COUNT],
}

impl FrameTrace {
    /// Builds a trace after checking that markers are non-decreasing.
    pub fn new(frame_id: u64, t: [Ns; MARKER_COUNT]) -> Result<Self, TraceError> {
        let trace = Self { frame_id, t };
        trace.validate()?;
        Ok(trace)
    }

    /// Monotonic origin this frame should be compared against.
    pub fn frame_id(&self) -> u64 {
        self.frame_id
    }

    /// Timestamp of one marker.
    pub fn at(&self, marker: Marker) -> Ns {
        self.t[marker.index()]
    }

    /// Duration of one stage.
    ///
    /// `InputAge` is clamped at zero: with late latch the sample is often newer
    /// than the tick, and [`FrameTrace::input_lead`] reports that case instead.
    pub fn stage(&self, stage: Stage) -> Ns {
        let (from, to) = stage.bounds();
        self.at(to).saturating_sub(self.at(from))
    }

    /// Input sample to photon, i.e. the number that matters.
    pub fn end_to_end(&self) -> Ns {
        self.at(Marker::PresentEnd)
            .saturating_sub(self.at(Marker::Input))
    }

    /// How much newer the sample was than the tick start.
    ///
    /// `Some` means the frame consumed a sample that arrived *after* the tick
    /// began — the normal case for a late-latched camera. `None` means the
    /// sample predates the tick and [`Stage::InputAge`] carries its staleness.
    pub fn input_lead(&self) -> Option<Ns> {
        let input = self.at(Marker::Input);
        let sim_start = self.at(Marker::SimStart);
        (input > sim_start).then(|| input - sim_start)
    }

    /// How old the consumed sample is when the frame is handed off.
    ///
    /// [`Stage::InputAge`] measures staleness at tick start and reads zero for
    /// late-latched samples by design. This is the number the loop actually
    /// pays: from the sample's own timestamp to `submit start`, covering both a
    /// stale sample and a late-latch lead.
    pub fn latch_age(&self) -> Ns {
        self.at(Marker::SubmitStart)
            .saturating_sub(self.at(Marker::Input))
    }

    /// Checks marker order, allowing the sample to arrive after the tick.
    ///
    /// Every marker from `sim start` to `present end` must be non-decreasing.
    /// `input` is the sample's own timestamp, so it may sit anywhere before
    /// `submit start`: before the tick (stale sample, see [`Stage::InputAge`])
    /// or after it (late latch, see [`FrameTrace::input_lead`]). A sample later
    /// than `submit start` cannot have been recorded into this frame.
    pub fn validate(&self) -> Result<(), TraceError> {
        for pair in Marker::ALL[1..].windows(2) {
            let (earlier, later) = (pair[0], pair[1]);
            if self.at(later) < self.at(earlier) {
                return Err(TraceError::OutOfOrder { later, earlier });
            }
        }
        let (input, submit) = (self.at(Marker::Input), self.at(Marker::SubmitStart));
        if input > submit {
            return Err(TraceError::SampleAfterSubmit { input, submit });
        }
        Ok(())
    }
}

/// Fixed-capacity ring of the most recent traces.
#[derive(Clone, Debug)]
pub struct TraceRing {
    pub(super) capacity: usize,
    pub(super) frames: VecDeque<FrameTrace>,
}

impl TraceRing {
    /// Ring holding at most `capacity` frames; zero is treated as one.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            frames: VecDeque::new(),
        }
    }

    /// Pushes a frame, evicting the oldest when full.
    pub fn push(&mut self, trace: FrameTrace) {
        if self.frames.len() == self.capacity {
            self.frames.pop_front();
        }
        self.frames.push_back(trace);
    }

    /// Frames currently retained.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Whether the ring is empty.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Iterates oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = &FrameTrace> {
        self.frames.iter()
    }

    /// Drops every retained frame.
    pub fn clear(&mut self) {
        self.frames.clear();
    }

    /// Aggregates the retained frames into a report.
    pub fn report(&self) -> LatencyReport {
        let mut per_stage: [Vec<Ns>; 6] = std::array::from_fn(|_| Vec::new());
        let mut end_to_end = Vec::with_capacity(self.frames.len());
        let mut late_latch_frames = 0;
        for frame in &self.frames {
            for (slot, stage) in per_stage.iter_mut().zip(Stage::ALL) {
                slot.push(frame.stage(stage));
            }
            end_to_end.push(frame.end_to_end());
            late_latch_frames += usize::from(frame.input_lead().is_some());
        }
        let rows = Stage::ALL
            .into_iter()
            .zip(per_stage)
            .map(|(stage, samples)| StageRow {
                stage,
                stats: Percentiles::from_samples(&samples).unwrap_or_default(),
            })
            .collect();
        LatencyReport {
            frames: self.frames.len(),
            rows,
            end_to_end: Percentiles::from_samples(&end_to_end).unwrap_or_default(),
            late_latch_frames,
        }
    }
}

impl Default for TraceRing {
    fn default() -> Self {
        Self::new(1024)
    }
}
