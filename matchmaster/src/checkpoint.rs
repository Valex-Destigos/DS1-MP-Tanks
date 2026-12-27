//! Backup storage for compact per-sector state checkpoints.

use protocol::{SectorCheckpoint, SectorId};
use std::collections::BTreeMap;

/// Stores the latest replicated [`SectorCheckpoint`] per spatial sector.
#[derive(Clone, Debug, Default)]
pub struct CheckpointStore {
    latest: BTreeMap<SectorId, SectorCheckpoint>,
}

impl CheckpointStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Saves `checkpoint`, replacing any older checkpoint for the same sector.
    pub fn store(&mut self, checkpoint: SectorCheckpoint) {
        self.latest.insert(checkpoint.sector, checkpoint);
    }

    /// Retrieves and removes the latest checkpoint for `sector` during crash recovery.
    pub fn take(&mut self, sector: SectorId) -> Option<SectorCheckpoint> {
        self.latest.remove(&sector)
    }

    /// Peeks at the latest checkpoint stored for `sector`.
    #[must_use]
    pub fn get(&self, sector: SectorId) -> Option<&SectorCheckpoint> {
        self.latest.get(&sector)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_replaces_and_take_consumes_checkpoint() {
        let mut store = CheckpointStore::new();
        let cp1 = SectorCheckpoint {
            sector: SectorId::SectorA,
            tick: 10,
            tanks: Vec::new(),
            bullets: Vec::new(),
            client_routes: Vec::new(),
            last_committed_event_seq: 3,
        };
        let cp2 = SectorCheckpoint {
            tick: 25,
            ..cp1.clone()
        };

        store.store(cp1);
        store.store(cp2);
        assert_eq!(store.get(SectorId::SectorA).unwrap().tick, 25);

        let taken = store.take(SectorId::SectorA).unwrap();
        assert_eq!(taken.tick, 25);
        assert_eq!(taken.last_committed_event_seq, 3);
        assert!(store.get(SectorId::SectorA).is_none());
    }
}
