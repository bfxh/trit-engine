//! Error type shared by clip validation, sampling, playback, application and
//! text decoding.

use std::fmt;

use trit_scene::SceneError;

use crate::clip::TrackTarget;

/// Everything that can go wrong in this crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnimError {
    /// A clip name or marker name is empty, too long, or contains control characters.
    InvalidName {
        /// What was being validated (`clip name`, `marker name`).
        what: &'static str,
        /// Description of the violation.
        reason: String,
    },
    /// A clip duration is zero or larger than [`crate::MAX_DURATION_NS`].
    InvalidDuration {
        /// The rejected duration.
        duration_ns: u64,
        /// The largest accepted duration.
        limit_ns: u64,
    },
    /// A count or byte-size limit was exceeded.
    LimitExceeded {
        /// What was being limited.
        what: &'static str,
        /// The configured limit.
        limit: usize,
        /// The rejected size.
        actual: usize,
    },
    /// A component track references an invalid component name or the reserved
    /// `transform` component.
    InvalidComponent(String),
    /// A track target uses the invalid zero entity identifier.
    InvalidEntity,
    /// Two tracks in one clip share the same target.
    DuplicateTrack(TrackTarget),
    /// A track contains no keyframes.
    EmptyTrack(TrackTarget),
    /// A keyframe time is beyond the clip duration or not strictly later than
    /// the previous keyframe.
    InvalidKeyTime {
        /// The track being validated.
        target: TrackTarget,
        /// Keyframe index within the track.
        index: usize,
        /// The rejected time.
        time_ns: u64,
        /// Description of the violation.
        reason: &'static str,
    },
    /// A keyframe value is malformed or does not match its track property.
    InvalidValue {
        /// The track being validated.
        target: TrackTarget,
        /// Keyframe index within the track.
        index: usize,
        /// Description of the violation.
        reason: String,
    },
    /// Keyframes within one track must all have the same value type.
    MixedValueTypes {
        /// The track being validated.
        target: TrackTarget,
        /// Index of the first keyframe whose type differs from the first key.
        index: usize,
    },
    /// A marker is malformed, beyond the clip duration, or out of order.
    InvalidMarker {
        /// Index of the offending marker.
        index: usize,
        /// Description of the violation.
        reason: String,
    },
    /// Clip text is larger than [`crate::MAX_CLIP_TEXT_BYTES`].
    TextTooLarge {
        /// Actual byte size.
        bytes: usize,
        /// Maximum byte size.
        limit: usize,
    },
    /// Strict clip-text parsing failed.
    Parse {
        /// 1-based line number, or 0 for a document-wide failure.
        line: usize,
        /// Description of the problem.
        message: String,
    },
    /// A scene operation failed (for example a component-limit violation while
    /// applying a pose).
    Scene(SceneError),
    /// An operation referenced a clip name that is not registered in the player.
    UnknownClip(String),
    /// A playback speed must be strictly positive.
    InvalidSpeed(i32),
    /// [`crate::AnimationPlayer::seek`] requires an active clip.
    NoActiveClip,
    /// A pose value is incompatible with the property of its target.
    PoseMismatch {
        /// The offending target.
        target: TrackTarget,
        /// Description of the violation.
        reason: String,
    },
    /// An internal consistency check failed while sampling or blending.
    Invariant(String),
    /// Reading or writing a clip file failed.
    Io(String),
    /// A state machine operation referenced a state that is not registered.
    UnknownState(String),
    /// A state machine state name is already registered.
    DuplicateState(String),
    /// A transition definition is invalid (self transition, empty conditions,
    /// non-finite constant, malformed range or exit-time threshold).
    InvalidTransition(String),
    /// A parameter operation failed (non-finite float, type mismatch).
    InvalidParameter {
        /// The parameter name.
        name: String,
        /// Description of the violation.
        reason: String,
    },
    /// A blend tree definition is malformed (wrong arity, negative weight,
    /// duplicate or unordered points, non-finite point values).
    InvalidBlendTree(String),
    /// A blend-tree sample referenced a parameter that is not set.
    UnknownParameter(String),
    /// A layer operation referenced a layer that is not registered.
    UnknownLayer(String),
    /// A layer definition or update is invalid.
    InvalidLayer {
        /// The layer name.
        name: String,
        /// Description of the violation.
        reason: String,
    },
    /// An event binding is invalid (for example a payload that fails
    /// validation).
    InvalidBinding(String),
    /// A root-motion configuration, sample or write is invalid (for example a
    /// zero root entity or a non-unit delta rotation).
    InvalidRootMotion(String),
    /// IK metadata is invalid (malformed chain, bad weight, bad iterations,
    /// duplicate entities or a scene mismatch).
    InvalidIk(String),
    /// A state machine definition is internally inconsistent (for example
    /// transition identifiers that are out of order or a missing initial
    /// state).
    InvalidStateMachine(String),
    /// An animation graph definition is invalid (for example a duplicate state
    /// machine name or a machine referenced by more than one layer).
    InvalidGraph(String),
    /// A graph operation referenced a state machine name that is not
    /// registered in the graph.
    UnknownStateMachine(String),
}

impl fmt::Display for AnimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName { what, reason } => write!(f, "invalid {what}: {reason}"),
            Self::InvalidDuration {
                duration_ns,
                limit_ns,
            } => write!(f, "duration {duration_ns} ns must be in 1..={limit_ns} ns"),
            Self::LimitExceeded {
                what,
                limit,
                actual,
            } => write!(f, "{what} count {actual} exceeds the limit of {limit}"),
            Self::InvalidComponent(name) => write!(f, "invalid component track {name:?}"),
            Self::InvalidEntity => write!(f, "track target entity must be non-zero"),
            Self::DuplicateTrack(target) => write!(f, "duplicate track for {target}"),
            Self::EmptyTrack(target) => write!(f, "track for {target} has no keyframes"),
            Self::InvalidKeyTime {
                target,
                index,
                time_ns,
                reason,
            } => write!(
                f,
                "invalid time {time_ns} ns on {target} keyframe {index}: {reason}"
            ),
            Self::InvalidValue {
                target,
                index,
                reason,
            } => write!(f, "invalid value on {target} keyframe {index}: {reason}"),
            Self::MixedValueTypes { target, index } => write!(
                f,
                "{target} keyframe {index} uses a different value type than the first keyframe"
            ),
            Self::InvalidMarker { index, reason } => {
                write!(f, "invalid marker {index}: {reason}")
            }
            Self::TextTooLarge { bytes, limit } => {
                write!(f, "clip text of {bytes} bytes exceeds {limit} bytes")
            }
            Self::Parse { line, message } => write!(f, "line {line}: {message}"),
            Self::Scene(error) => write!(f, "scene error: {error}"),
            Self::UnknownClip(name) => write!(f, "unknown clip {name:?}"),
            Self::InvalidSpeed(speed) => write!(f, "speed_q16 must be positive, got {speed}"),
            Self::NoActiveClip => write!(f, "no active clip"),
            Self::PoseMismatch { target, reason } => {
                write!(f, "pose value for {target} is invalid: {reason}")
            }
            Self::Invariant(message) => write!(f, "animation invariant violated: {message}"),
            Self::Io(message) => write!(f, "clip I/O error: {message}"),
            Self::UnknownState(name) => write!(f, "unknown state {name:?}"),
            Self::DuplicateState(name) => write!(f, "state {name:?} is already registered"),
            Self::InvalidTransition(reason) => write!(f, "invalid transition: {reason}"),
            Self::InvalidParameter { name, reason } => {
                write!(f, "invalid parameter {name:?}: {reason}")
            }
            Self::InvalidBlendTree(reason) => write!(f, "invalid blend tree: {reason}"),
            Self::UnknownParameter(name) => write!(f, "unknown parameter {name:?}"),
            Self::UnknownLayer(name) => write!(f, "unknown layer {name:?}"),
            Self::InvalidLayer { name, reason } => {
                write!(f, "invalid layer {name:?}: {reason}")
            }
            Self::InvalidBinding(reason) => write!(f, "invalid event binding: {reason}"),
            Self::InvalidRootMotion(reason) => write!(f, "invalid root motion: {reason}"),
            Self::InvalidIk(reason) => write!(f, "invalid IK metadata: {reason}"),
            Self::InvalidStateMachine(reason) => {
                write!(f, "invalid state machine definition: {reason}")
            }
            Self::InvalidGraph(reason) => write!(f, "invalid animation graph: {reason}"),
            Self::UnknownStateMachine(name) => write!(f, "unknown state machine {name:?}"),
        }
    }
}

impl std::error::Error for AnimError {}

impl From<SceneError> for AnimError {
    fn from(error: SceneError) -> Self {
        Self::Scene(error)
    }
}
