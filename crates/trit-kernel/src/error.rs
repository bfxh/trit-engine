//! Kernel errors. The important property is that unknown/overflow states are
//! explicit; they are never silently folded into a valid result.

use std::fmt;

use crate::id::{FrameId, ZoneId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KernelError {
    FrameNotFound(FrameId),
    ParentFrameNotFound(FrameId),
    FrameCycle,
    FrameHasChildren(FrameId),
    ZoneNotFound,
    ParentZoneNotFound(ZoneId),
    ZoneCycle,
    InvalidBounds,
    InvalidTransform,
    Overflow,
    IdSpaceExhausted,
    ZeroTickRate,
}

impl fmt::Display for KernelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameNotFound(id) => write!(f, "frame not found: {id}"),
            Self::ParentFrameNotFound(id) => write!(f, "parent frame not found: {id}"),
            Self::FrameCycle => write!(f, "frame parent cycle detected"),
            Self::FrameHasChildren(id) => write!(f, "frame still has children: {id}"),
            Self::ZoneNotFound => write!(f, "zone not found"),
            Self::ParentZoneNotFound(id) => write!(f, "parent zone not found: {id}"),
            Self::ZoneCycle => write!(f, "zone parent cycle detected"),
            Self::InvalidBounds => write!(f, "invalid zone bounds"),
            Self::InvalidTransform => write!(f, "invalid transform"),
            Self::Overflow => write!(f, "coordinate/id overflow"),
            Self::IdSpaceExhausted => write!(f, "id space exhausted"),
            Self::ZeroTickRate => write!(f, "tick rate must be > 0"),
        }
    }
}

impl std::error::Error for KernelError {}
