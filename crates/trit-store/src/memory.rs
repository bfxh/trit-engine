//! In-memory implementations of the storage contracts. These are the fast
//! reference backend for tests, replay, and the first headless server.

use std::collections::BTreeMap;
use std::sync::Arc;

use trit_kernel::ZoneId;

use crate::{
    AppendResult, JournalStore, Lsn, Record, SnapshotId, SnapshotStore, StoreError, SyncPolicy,
};

#[derive(Debug)]
pub struct MemoryJournal {
    zone: ZoneId,
    next_lsn: Lsn,
    records: Vec<Record>,
}

impl MemoryJournal {
    pub fn new(zone: ZoneId) -> Self {
        Self {
            zone,
            next_lsn: Lsn::new(1),
            records: Vec::new(),
        }
    }

    pub fn truncate_before(&mut self, lsn: Lsn) {
        self.records.retain(|record| record.lsn >= lsn);
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn append(&mut self, payload: &[u8], sync: SyncPolicy) -> Result<AppendResult, StoreError> {
        self.append_batch(&[payload], sync)
    }
}

impl JournalStore for MemoryJournal {
    fn zone(&self) -> ZoneId {
        self.zone
    }

    fn append_batch(
        &mut self,
        payloads: &[&[u8]],
        _sync: SyncPolicy,
    ) -> Result<AppendResult, StoreError> {
        if payloads.is_empty() {
            return Err(StoreError::EmptyBatch);
        }

        let first = self.next_lsn;
        let mut cursor = first;
        let mut last = first;
        for payload in payloads {
            self.records.push(Record {
                zone: self.zone,
                lsn: cursor,
                payload: payload.to_vec(),
            });
            last = cursor;
            cursor = cursor.next()?;
        }
        self.next_lsn = cursor;

        Ok(AppendResult {
            first,
            last,
            count: payloads.len(),
        })
    }

    fn replay(&self, after: Lsn) -> Result<Vec<Record>, StoreError> {
        Ok(self
            .records
            .iter()
            .filter(|record| record.lsn > after)
            .cloned()
            .collect())
    }

    fn latest_lsn(&self) -> Lsn {
        self.next_lsn.saturating_prev()
    }
}

struct StoredSnapshot {
    zone: ZoneId,
    bytes: Arc<Vec<u8>>,
}

pub struct MemorySnapshotStore {
    next_id: u64,
    snapshots: BTreeMap<SnapshotId, StoredSnapshot>,
}

impl Default for MemorySnapshotStore {
    fn default() -> Self {
        Self::new()
    }
}
impl MemorySnapshotStore {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            snapshots: BTreeMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }
}

impl SnapshotStore for MemorySnapshotStore {
    fn put(&mut self, zone: ZoneId, bytes: Vec<u8>) -> Result<SnapshotId, StoreError> {
        let id = SnapshotId::new(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(StoreError::SnapshotIdOverflow)?;
        self.snapshots.insert(
            id,
            StoredSnapshot {
                zone,
                bytes: Arc::new(bytes),
            },
        );
        Ok(id)
    }

    fn get(&self, id: SnapshotId) -> Result<Arc<Vec<u8>>, StoreError> {
        self.snapshots
            .get(&id)
            .map(|snapshot| Arc::clone(&snapshot.bytes))
            .ok_or(StoreError::SnapshotNotFound(id))
    }

    fn list(&self, zone: ZoneId) -> Result<Vec<SnapshotId>, StoreError> {
        Ok(self
            .snapshots
            .iter()
            .filter_map(|(id, snapshot)| (snapshot.zone == zone).then_some(*id))
            .collect())
    }
}
