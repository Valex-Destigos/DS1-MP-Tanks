//! Cluster coordination algorithms for DS1 MP Tanks.
//!
//! Contains reusable, transport-agnostic state machines for heartbeat failure
//! detection, cluster topology/failover management, and checkpoint storage.

pub mod checkpoint;
pub mod config;
pub mod health;
pub mod topology;

pub use checkpoint::CheckpointStore;
pub use health::HeartbeatTracker;
pub use topology::{ClusterMembership, SectorAssignment};
