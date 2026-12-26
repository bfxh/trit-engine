//! `Ns`, `Marker`, `Stage` and `TraceError`.
//!
//! Split out of `lib.rs` in round 107; same code, own module.

use super::*;

/// Nanoseconds against an arbitrary monotonic origin.
pub type Ns = u64;

/// Marker points of one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(usize)]
pub enum Marker {
    /// Timestamp of the freshest input sample used to build this frame.
    ///
    /// Taken verbatim from the sample (host clock, nanosecond), never from
    /// "when the loop noticed it" — otherwise the age is always zero.
    Input = 0,
    /// World tick starts.
    SimStart = 1,
    /// World tick ends; camera late-latch may still change.
    SimEnd = 2,
    /// Camera matrices finalized and command recording starts.
    SubmitStart = 3,
    /// Command buffers handed to the queue.
    SubmitEnd = 4,
    /// Queue accepted the frame; GPU work may start.
    PresentStart = 5,
    /// Frame flipped to the display (end of scanout for that frame).
    PresentEnd = 6,
}

/// Number of markers in a [`FrameTrace`].
pub const MARKER_COUNT: usize = 7;

impl Marker {
    /// All markers in pipeline order.
    pub const ALL: [Marker; MARKER_COUNT] = [
        Marker::Input,
        Marker::SimStart,
        Marker::SimEnd,
        Marker::SubmitStart,
        Marker::SubmitEnd,
        Marker::PresentStart,
        Marker::PresentEnd,
    ];

    /// Stable short name used in reports.
    pub fn label(self) -> &'static str {
        match self {
            Marker::Input => "input",
            Marker::SimStart => "sim start",
            Marker::SimEnd => "sim end",
            Marker::SubmitStart => "submit start",
            Marker::SubmitEnd => "submit end",
            Marker::PresentStart => "present start",
            Marker::PresentEnd => "present end",
        }
    }

    /// Index into the marker array.
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// One stage between two markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// How stale the input sample already was when the tick started.
    ///
    /// Zero when the sample arrived after the tick started; that case is a
    /// late-latch lead, not a staleness, and is reported separately.
    InputAge,
    /// World simulation.
    Sim,
    /// Camera update and frame preparation after the tick.
    Prepare,
    /// Late-latch, command recording, hand-off to the queue.
    Submit,
    /// Everything between hand-off and the GPU actually starting.
    Queue,
    /// Flip and scanout.
    Present,
}

impl Stage {
    /// All stages in pipeline order.
    pub const ALL: [Stage; 6] = [
        Stage::InputAge,
        Stage::Sim,
        Stage::Prepare,
        Stage::Submit,
        Stage::Queue,
        Stage::Present,
    ];

    /// The markers bounding this stage.
    pub fn bounds(self) -> (Marker, Marker) {
        match self {
            Stage::InputAge => (Marker::Input, Marker::SimStart),
            Stage::Sim => (Marker::SimStart, Marker::SimEnd),
            Stage::Prepare => (Marker::SimEnd, Marker::SubmitStart),
            Stage::Submit => (Marker::SubmitStart, Marker::SubmitEnd),
            Stage::Queue => (Marker::SubmitEnd, Marker::PresentStart),
            Stage::Present => (Marker::PresentStart, Marker::PresentEnd),
        }
    }

    /// Stable short name used in reports.
    pub fn label(self) -> &'static str {
        match self {
            Stage::InputAge => "input age",
            Stage::Sim => "sim",
            Stage::Prepare => "prepare",
            Stage::Submit => "submit",
            Stage::Queue => "queue",
            Stage::Present => "present",
        }
    }
}

/// Why a trace was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceError {
    /// A marker is earlier than its predecessor.
    OutOfOrder {
        /// The marker that went backwards.
        later: Marker,
        /// The marker it went behind.
        earlier: Marker,
    },
    /// A marker was never recorded.
    Missing(Marker),
    /// The input sample is newer than `submit start`, so this frame cannot
    /// have used it.
    SampleAfterSubmit {
        /// Timestamp of the sample.
        input: Ns,
        /// Timestamp of `submit start`.
        submit: Ns,
    },
}

impl fmt::Display for TraceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TraceError::OutOfOrder { later, earlier } => {
                write!(
                    f,
                    "marker '{}' is earlier than '{}'",
                    later.label(),
                    earlier.label()
                )
            }
            TraceError::Missing(marker) => {
                write!(f, "marker '{}' was never recorded", marker.label())
            }
            TraceError::SampleAfterSubmit { input, submit } => write!(
                f,
                "input sample ({input} ns) is later than submit start ({submit} ns); \
                 it can only belong to a later frame"
            ),
        }
    }
}

impl Error for TraceError {}
