//! Backup storage for compact per-region state checkpoints.

use protocol::{RegionCheckpoint, RegionId};
use std::collections::BTreeMap;

/// Stores the latest replicated [`RegionCheckpoint`] per spatial region.
#[derive(Clone, Debug, Default)]
pub struct CheckpointStore {
    latest: BTreeMap<RegionId, RegionCheckpoint>,
}

impl CheckpointStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Saves `checkpoint`, replacing any older checkpoint for the same region.
    pub fn store(&mut self, checkpoint: RegionCheckpoint) {
        self.latest.insert(checkpoint.region_id, checkpoint);
    }

    /// Retrieves and removes the latest checkpoint for `region_id` during crash recovery.
    pub fn take(&mut self, region_id: RegionId) -> Option<RegionCheckpoint> {
        self.latest.remove(&region_id)
    }

    /// Peeks at the latest checkpoint stored for `region_id`.
    #[must_use]
    pub fn get(&self, region_id: RegionId) -> Option<&RegionCheckpoint> {
        self.latest.get(&region_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::DEFAULT_REGION_A;

    #[test]
    fn store_replaces_and_take_consumes_checkpoint() {
        let mut store = CheckpointStore::new();
        let cp1 = RegionCheckpoint {
            region_id: DEFAULT_REGION_A,
            tick: 10,
            tanks: Vec::new(),
            bullets: Vec::new(),
            client_routes: Vec::new(),
            last_committed_event_seq: 3,
        };
        let cp2 = RegionCheckpoint {
            tick: 25,
            ..cp1.clone()
        };

        store.store(cp1);
        store.store(cp2);
        assert_eq!(store.get(DEFAULT_REGION_A).unwrap().tick, 25);

        let taken = store.take(DEFAULT_REGION_A).unwrap();
        assert_eq!(taken.tick, 25);
        assert_eq!(taken.last_committed_event_seq, 3);
        assert!(store.get(DEFAULT_REGION_A).is_none());
    }
}
