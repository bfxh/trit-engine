//! `TimeBase`, `Mark` and `FrameClock`.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Bridge between the host's nanosecond clock and this process's [`Instant`].
///
/// `PointerSample::sample_ns` is stamped by whoever owns the device, on a host
/// clock this process cannot read directly (`QueryPerformanceCounter`,
/// `CLOCK_MONOTONIC`, raw event timestamps …). `Instant` has no defined epoch,
/// so it cannot produce that number on its own — but one `(Instant, host_ns)`
/// pair captured together is enough to translate.
///
/// Between anchors the two oscillators are assumed to run at the same rate.
/// At 100 ppm a 16.7 ms frame drifts about 2 ns, so re-anchoring once per frame
/// (what [`FrameClock::begin_frame`] does) keeps the error far below anything
/// the GPU contributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeBase {
    pub(super) anchor: Instant,
    pub(super) anchor_ns: Ns,
}

impl TimeBase {
    /// Base anchored at `anchor`, which the host clock read as `anchor_ns`.
    pub fn new(anchor: Instant, anchor_ns: Ns) -> Self {
        Self { anchor, anchor_ns }
    }

    /// Host nanoseconds at the anchor.
    pub fn anchor_ns(&self) -> Ns {
        self.anchor_ns
    }

    /// Re-anchors, absorbing any drift accumulated since the previous anchor.
    pub fn rebase(&mut self, anchor: Instant, anchor_ns: Ns) {
        self.anchor = anchor;
        self.anchor_ns = anchor_ns;
    }

    /// Host timestamp of an [`Instant`], saturating at zero before the anchor.
    pub fn host_ns(&self, at: Instant) -> Ns {
        if at >= self.anchor {
            self.anchor_ns
                .saturating_add((at - self.anchor).as_nanos() as u64)
        } else {
            self.anchor_ns
                .saturating_sub((self.anchor - at).as_nanos() as u64)
        }
    }

    /// Host timestamp of now, as this process sees it.
    pub fn host_ns_now(&self) -> Ns {
        self.host_ns(Instant::now())
    }
}

/// One recorded marker, before it is converted to the host axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    Unset,
    At(Instant),
    Host(Ns),
}

/// Records markers for the frame currently in flight.
///
/// Every mark ends up as [`Ns`] on the [`TimeBase`]'s host axis. `FrameClock::new`
/// anchors that axis at zero, so an unaligned clock behaves exactly like a plain
/// stopwatch; [`FrameClock::with_time_base`] is what makes `Marker::Input`
/// comparable with a sample's own timestamp.
#[derive(Debug)]
pub struct FrameClock {
    pub(super) base: TimeBase,
    pub(super) frame_id: u64,
    pub(super) marks: [Mark; MARKER_COUNT],
}

impl FrameClock {
    /// Clock whose origin is now, on a private zero-based axis.
    pub fn new() -> Self {
        Self::with_origin(Instant::now())
    }

    /// Clock sharing an existing origin, e.g. one captured at process start.
    ///
    /// The axis starts at zero and is unrelated to any host timestamp; use
    /// [`FrameClock::with_time_base`] when markers must line up with samples.
    pub fn with_origin(origin: Instant) -> Self {
        Self::with_time_base(TimeBase::new(origin, 0))
    }

    /// Clock whose markers are host timestamps.
    pub fn with_time_base(base: TimeBase) -> Self {
        Self {
            base,
            frame_id: 0,
            marks: [Mark::Unset; MARKER_COUNT],
        }
    }

    /// The clock's current host-axis anchor.
    pub fn time_base(&self) -> TimeBase {
        self.base
    }

    /// Host timestamp this clock would give to `Instant::now()`.
    pub fn host_ns_now(&self) -> Ns {
        self.base.host_ns_now()
    }

    /// Starts a frame now, re-anchoring to the host clock's current reading.
    pub fn frame(&mut self, frame_id: u64) {
        let now = Instant::now();
        let host_now = self.base.host_ns(now);
        self.begin_frame(frame_id, now, host_now);
    }

    /// Starts a frame at an explicit `Instant` and host timestamp.
    ///
    /// Re-anchor every frame with one pair captured as close together as
    /// possible; `host_now` should be the host clock read at `now`.
    ///
    /// `Marker::Input` is seeded with `host_now`: a frame that consumes no new
    /// sample has no input staleness to report, and its end-to-end then reads
    /// "frame start to photon". [`FrameClock::mark_sample`] overrides it.
    pub fn begin_frame(&mut self, frame_id: u64, now: Instant, host_now: Ns) {
        self.base.rebase(now, host_now);
        self.frame_id = frame_id;
        self.marks = [Mark::Unset; MARKER_COUNT];
        self.marks[Marker::Input.index()] = Mark::Host(host_now);
    }

    /// Records a marker at `Instant::now()`.
    pub fn mark(&mut self, marker: Marker) {
        self.marks[marker.index()] = Mark::At(Instant::now());
    }

    /// Records a marker at an explicit time; used by replay and tests.
    pub fn mark_at(&mut self, marker: Marker, at: Instant) {
        self.marks[marker.index()] = Mark::At(at);
    }

    /// Records a marker `offset` after the clock's origin; used by replay and tests.
    pub fn mark_after(&mut self, marker: Marker, offset: Duration) {
        let at = self.base.anchor + offset;
        self.marks[marker.index()] = Mark::At(at);
    }

    /// Records a host timestamp verbatim, with no translation.
    ///
    /// This is the only correct way to mark `Marker::Input`: the sample carries
    /// its own timestamp, and re-stamping it with `Instant::now()` is what makes
    /// `input age` read zero forever.
    pub fn mark_sample(&mut self, marker: Marker, at_ns: Ns) {
        self.marks[marker.index()] = Mark::Host(at_ns);
    }

    /// Current frame id.
    pub fn frame_id(&self) -> u64 {
        self.frame_id
    }

    /// Converts the marks into a validated trace and clears them.
    pub fn finish(&mut self) -> Result<FrameTrace, TraceError> {
        let mut t = [0; MARKER_COUNT];
        for marker in Marker::ALL {
            t[marker.index()] = match self.marks[marker.index()] {
                Mark::Unset => return Err(TraceError::Missing(marker)),
                Mark::At(at) => self.base.host_ns(at),
                Mark::Host(ns) => ns,
            };
        }
        self.marks = [Mark::Unset; MARKER_COUNT];
        FrameTrace::new(self.frame_id, t)
    }
}

impl Default for FrameClock {
    fn default() -> Self {
        Self::new()
    }
}
