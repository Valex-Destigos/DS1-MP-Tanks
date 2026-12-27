//! Centralized timing constants for cluster health monitoring and checkpointing.

/// Bidirectional TCP heartbeat cadence and crash-detection thresholds.
pub mod health {
    /// Period between consecutive ping/pong heartbeats over TCP.
    pub const HEARTBEAT_INTERVAL_MS: u64 = 500;
    /// Consecutive missed pings required before flagging a node as crashed.
    pub const MISSED_HEARTBEATS_LIMIT: u32 = 3;
    /// Total elapsed silence triggering failure suspicion (`3 * 500 ms = 1500 ms`).
    pub const FAILURE_TIMEOUT_MS: u64 = HEARTBEAT_INTERVAL_MS * MISSED_HEARTBEATS_LIMIT as u64;
}

/// Periodic sector state checkpoint mirroring interval.
pub mod checkpoint {
    pub const CHECKPOINT_INTERVAL_MS: u64 = 1000;
}

/// Garcia-Molina Bully leader election timeout constants.
pub mod election {
    pub const ELECTION_ANSWER_TIMEOUT_MS: u64 = 600;
    pub const COORDINATOR_TIMEOUT_MS: u64 = 1500;
    pub const INITIAL_ELECTION_DELAY_MS: u64 = 800;
    pub const ELECTION_POLL_INTERVAL_MS: u64 = 100;
}

/// Reliable total-order sequencer retransmission settings.
pub mod sequencer {
    pub const ACK_RETRANSMIT_INTERVAL_MS: u64 = 200;
}
