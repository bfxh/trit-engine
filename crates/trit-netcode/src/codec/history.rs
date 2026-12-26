//! `SnapshotHistory`: bounded history used to pick delta baselines.
//!
//! Split out of `codec.rs` in round 107; same code, own module.

use super::*;

// ---------------------------------------------------------------------------
// Snapshot history
// ---------------------------------------------------------------------------

/// A bounded history of recent snapshots used to choose a delta baseline.
///
/// The authority pushes every snapshot it publishes; when it encodes a newer
/// snapshot for a client it passes the tick the client acknowledged. If that
/// exact snapshot is still in the history, [`SnapshotHistory::encode_for`]
/// emits a delta against it; otherwise (no acknowledgement, or the baseline
/// was evicted) it falls back to a full snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotHistory {
    pub(super) capacity: usize,
    pub(super) snapshots: VecDeque<ReplicationSnapshot>,
    pub(super) last_acked_tick: Option<u64>,
}

impl Default for SnapshotHistory {
    fn default() -> Self {
        Self {
            capacity: DEFAULT_HISTORY_CAPACITY,
            snapshots: VecDeque::new(),
            last_acked_tick: None,
        }
    }
}

impl SnapshotHistory {
    /// Creates an empty history holding at most `capacity` snapshots.
    ///
    /// `capacity` must be in `1..=MAX_HISTORY_CAPACITY`; otherwise
    /// [`NetcodeError::InvalidHistoryCapacity`] is returned.
    pub fn new(capacity: usize) -> Result<Self, NetcodeError> {
        if capacity == 0 || capacity > MAX_HISTORY_CAPACITY {
            return Err(NetcodeError::InvalidHistoryCapacity {
                capacity,
                limit: MAX_HISTORY_CAPACITY,
            });
        }
        Ok(Self {
            capacity,
            snapshots: VecDeque::new(),
            last_acked_tick: None,
        })
    }

    /// Stores a snapshot, replacing any snapshot with the same tick.
    ///
    /// The snapshot is validated first; on error the history is unchanged.
    /// When the history is full the least recently pushed snapshot is evicted.
    pub fn push(&mut self, snapshot: ReplicationSnapshot) -> Result<(), NetcodeError> {
        snapshot.validate()?;
        let tick = snapshot.tick;
        self.snapshots.retain(|existing| existing.tick != tick);
        self.snapshots.push_back(snapshot);
        while self.snapshots.len() > self.capacity {
            self.snapshots.pop_front();
        }
        Ok(())
    }

    /// Returns the stored snapshot for `tick`, if it is still in the history.
    #[must_use]
    pub fn get(&self, tick: u64) -> Option<&ReplicationSnapshot> {
        self.snapshots.iter().rev().find(|entry| entry.tick == tick)
    }

    /// Number of snapshots currently stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    /// Whether the history holds no snapshots.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }

    /// Maximum number of snapshots the history keeps.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Records the highest tick acknowledged by the peer.
    ///
    /// Acknowledgements are monotonic: a lower tick never moves the recorded
    /// value backwards. `encode_for` does not read this field automatically;
    /// callers pass the acknowledgement explicitly.
    pub fn ack(&mut self, tick: u64) {
        self.last_acked_tick = Some(match self.last_acked_tick {
            Some(previous) => previous.max(tick),
            None => tick,
        });
    }

    /// Highest acknowledged tick recorded with [`SnapshotHistory::ack`].
    #[must_use]
    pub fn last_acked_tick(&self) -> Option<u64> {
        self.last_acked_tick
    }

    /// Encodes `current` against the snapshot at `acked_tick`, if available.
    ///
    /// If `acked_tick` names a snapshot still held in the history, the result
    /// is a delta from that snapshot to `current` (`kind == Delta`,
    /// `base_tick == Some(base.tick)`); otherwise it is a full snapshot
    /// (`kind == Full`, `base_tick == None`). `current` is validated first and
    /// is not added to the history automatically — push it separately once it
    /// has been sent so later calls can use it as a baseline.
    pub fn encode_for(
        &self,
        acked_tick: Option<u64>,
        current: &ReplicationSnapshot,
    ) -> Result<EncodedSnapshot, NetcodeError> {
        current.validate()?;
        if let Some(base) = acked_tick.and_then(|tick| self.get(tick)) {
            let delta = compute_delta(base, current)?;
            let bytes = encode_delta(&delta)?;
            let base_tick = delta.base_tick;
            let tick = delta.tick;
            return Ok(EncodedSnapshot {
                bytes,
                kind: SnapshotKind::Delta,
                base_tick: Some(base_tick),
                tick,
            });
        }
        let bytes = encode_full(current)?;
        Ok(EncodedSnapshot {
            bytes,
            kind: SnapshotKind::Full,
            base_tick: None,
            tick: current.tick,
        })
    }
}
