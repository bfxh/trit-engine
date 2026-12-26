//! Wire constants, snapshot kinds and the encoded/decoded snapshot records.
//!
//! Split out of `codec.rs` in round 107; same code, own module.

use super::*;

/// Codec magic bytes at the start of every encoded snapshot or delta.
pub const MAGIC: &[u8; 8] = b"TRITNCD1";

/// Codec format version byte following the kind tag.
pub const FORMAT_VERSION: u8 = 1;

/// Default number of snapshots kept by a [`SnapshotHistory`].
pub const DEFAULT_HISTORY_CAPACITY: usize = 64;

/// Maximum number of snapshots a [`SnapshotHistory`] may keep.
pub const MAX_HISTORY_CAPACITY: usize = 256;

pub(super) const KIND_FULL: u8 = 0;

pub(super) const KIND_DELTA: u8 = 1;

pub(super) const TAG_NULL: u8 = 0;

pub(super) const TAG_BOOL: u8 = 1;

pub(super) const TAG_INT: u8 = 2;

pub(super) const TAG_FLOAT: u8 = 3;

pub(super) const TAG_TEXT: u8 = 4;

pub(super) const TAG_VEC3I: u8 = 5;

pub(super) const TAG_LIST: u8 = 6;

pub(super) const TAG_MAP: u8 = 7;

/// Whether an encoded message carries a full snapshot or a delta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotKind {
    /// A complete [`ReplicationSnapshot`].
    Full,
    /// An incremental [`SnapshotDelta`] against a base tick.
    Delta,
}

impl SnapshotKind {
    pub(super) fn tag(self) -> u8 {
        match self {
            Self::Full => KIND_FULL,
            Self::Delta => KIND_DELTA,
        }
    }

    pub(super) fn from_tag(tag: u8) -> Result<Self, NetcodeError> {
        match tag {
            KIND_FULL => Ok(Self::Full),
            KIND_DELTA => Ok(Self::Delta),
            other => Err(NetcodeError::UnknownKind(other)),
        }
    }
}

/// A self-describing encoded snapshot or delta together with its metadata.
///
/// Built by [`encode_full`], [`encode_delta`] or [`SnapshotHistory::encode_for`].
/// The metadata mirrors the header and payload; [`EncodedSnapshot::decode`]
/// verifies that the metadata still agrees with the bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedSnapshot {
    /// Complete wire bytes (header followed by payload).
    pub bytes: Vec<u8>,
    /// Whether the payload is a full snapshot or a delta.
    pub kind: SnapshotKind,
    /// Base tick of a delta; `None` for a full snapshot.
    pub base_tick: Option<u64>,
    /// Tick of the snapshot or of the snapshot the delta produces.
    pub tick: u64,
}

impl EncodedSnapshot {
    /// Decodes the bytes and checks that the metadata matches the payload.
    ///
    /// Returns [`NetcodeError::MetadataMismatch`] if `kind`, `base_tick` or
    /// `tick` disagrees with the encoded content; the payload itself must
    /// still be a valid message.
    pub fn decode(&self) -> Result<DecodedSnapshot, NetcodeError> {
        let decoded = decode_encoded(&self.bytes)?;
        match &decoded {
            DecodedSnapshot::Full(snapshot) => {
                if self.kind != SnapshotKind::Full {
                    return Err(NetcodeError::MetadataMismatch("kind"));
                }
                if self.base_tick.is_some() {
                    return Err(NetcodeError::MetadataMismatch("base_tick"));
                }
                if self.tick != snapshot.tick {
                    return Err(NetcodeError::MetadataMismatch("tick"));
                }
            }
            DecodedSnapshot::Delta(delta) => {
                if self.kind != SnapshotKind::Delta {
                    return Err(NetcodeError::MetadataMismatch("kind"));
                }
                if self.base_tick != Some(delta.base_tick) {
                    return Err(NetcodeError::MetadataMismatch("base_tick"));
                }
                if self.tick != delta.tick {
                    return Err(NetcodeError::MetadataMismatch("tick"));
                }
            }
        }
        Ok(decoded)
    }
}

/// Result of decoding an arbitrary encoded message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodedSnapshot {
    /// A decoded full snapshot.
    Full(ReplicationSnapshot),
    /// A decoded delta.
    Delta(SnapshotDelta),
}

impl DecodedSnapshot {
    /// Kind of the decoded message.
    #[must_use]
    pub fn kind(&self) -> SnapshotKind {
        match self {
            Self::Full(_) => SnapshotKind::Full,
            Self::Delta(_) => SnapshotKind::Delta,
        }
    }

    /// Tick of the snapshot, or the tick a delta produces.
    #[must_use]
    pub fn tick(&self) -> u64 {
        match self {
            Self::Full(snapshot) => snapshot.tick,
            Self::Delta(delta) => delta.tick,
        }
    }

    /// Base tick of a delta, or `None` for a full snapshot.
    #[must_use]
    pub fn base_tick(&self) -> Option<u64> {
        match self {
            Self::Full(_) => None,
            Self::Delta(delta) => Some(delta.base_tick),
        }
    }
}
