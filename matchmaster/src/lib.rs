//! Cluster coordination algorithms for DS1 MP Tanks.
//!
//! Contains reusable, transport-agnostic state machines for heartbeat failure
//! detection, cluster topology/failover management, checkpoint storage,
//! Garcia-Molina Bully leader election, sequencer-based total-order multicast,
//! and Ed25519/SHA-256 Byzantine coordinator fault detection.

pub mod bully;
pub mod byzantine;
pub mod checkpoint;
pub mod config;
pub mod health;
pub mod sequencer;
pub mod topology;

pub use bully::{BullyAction, BullyElection};
pub use byzantine::{ByzantineDetector, NodeIdentity};
pub use checkpoint::CheckpointStore;
pub use health::HeartbeatTracker;
pub use sequencer::{EventHoldbackQueue, HoldbackResult, TotalOrderSequencer};
pub use topology::{ClusterMembership, MergePlan, MovePlan, SplitPlan};
