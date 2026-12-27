//! Bidirectional heartbeat tracking and crash failure detection.

use crate::config::health;
use protocol::NodeId;
use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct PeerHealth {
    last_response: Instant,
    missed_pings: u32,
    crashed: bool,
}

/// Tracks periodic ping/pong liveness for cluster workers and the active Matchmaster.
#[derive(Debug)]
pub struct HeartbeatTracker {
    peers: HashMap<NodeId, PeerHealth>,
    leader: Option<(NodeId, PeerHealth)>,
    ping_interval: Duration,
    failure_timeout: Duration,
    next_seq: u64,
}

impl Default for HeartbeatTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl HeartbeatTracker {
    /// Creates a tracker configured with the project's 500 ms ping / 1500 ms crash thresholds.
    #[must_use]
    pub fn new() -> Self {
        Self::with_timings(
            Duration::from_millis(health::HEARTBEAT_INTERVAL_MS),
            Duration::from_millis(health::FAILURE_TIMEOUT_MS),
        )
    }

    /// Creates a tracker with explicit interval and failure timeout durations (useful in tests).
    #[must_use]
    pub fn with_timings(ping_interval: Duration, failure_timeout: Duration) -> Self {
        Self {
            peers: HashMap::new(),
            leader: None,
            ping_interval,
            failure_timeout,
            next_seq: 1,
        }
    }

    /// Allocates the next monotonically increasing heartbeat sequence number.
    pub fn next_ping_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        seq
    }

    /// Begins monitoring a peer node from timestamp `now`.
    pub fn register_peer(&mut self, id: NodeId, now: Instant) {
        self.peers.entry(id).or_insert(PeerHealth {
            last_response: now,
            missed_pings: 0,
            crashed: false,
        });
    }

    /// Stops tracking a peer node (e.g. after clean removal).
    pub fn remove_peer(&mut self, id: NodeId) {
        self.peers.remove(&id);
    }

    /// Marks `id` as alive at `now`, resetting its missed-heartbeat counter.
    pub fn record_response(&mut self, id: NodeId, now: Instant) {
        let entry = self.peers.entry(id).or_insert(PeerHealth {
            last_response: now,
            missed_pings: 0,
            crashed: false,
        });
        entry.last_response = now;
        entry.missed_pings = 0;
        entry.crashed = false;

        if let Some((leader_id, leader_health)) = &mut self.leader
            && *leader_id == id
        {
            leader_health.last_response = now;
            leader_health.missed_pings = 0;
            leader_health.crashed = false;
        }
    }

    /// Sets the active Matchmaster being monitored from the worker perspective.
    pub fn set_leader(&mut self, leader_id: Option<NodeId>, now: Instant) {
        self.leader = leader_id.map(|id| {
            (
                id,
                PeerHealth {
                    last_response: now,
                    missed_pings: 0,
                    crashed: false,
                },
            )
        });
    }

    /// Returns the currently tracked leader ID, if any.
    #[must_use]
    pub fn leader_id(&self) -> Option<NodeId> {
        self.leader.as_ref().map(|(id, _)| *id)
    }

    /// Evaluates all tracked workers on a heartbeat tick and returns newly crashed node IDs.
    pub fn check_crashed_peers(&mut self, now: Instant) -> Vec<NodeId> {
        let mut newly_crashed = Vec::new();
        for (&id, peer) in &mut self.peers {
            if peer.crashed {
                continue;
            }
            let elapsed = now.saturating_duration_since(peer.last_response);
            if elapsed >= self.ping_interval {
                peer.missed_pings =
                    (elapsed.as_millis() / self.ping_interval.as_millis().max(1)) as u32;
            }
            if elapsed >= self.failure_timeout {
                peer.crashed = true;
                newly_crashed.push(id);
            }
        }
        newly_crashed
    }

    /// Returns `Some(leader_id)` the first time the tracked Matchmaster crosses the failure timeout.
    pub fn check_leader_crashed(&mut self, now: Instant) -> Option<NodeId> {
        let (leader_id, health) = self.leader.as_mut()?;
        if health.crashed {
            return None;
        }
        let elapsed = now.saturating_duration_since(health.last_response);
        if elapsed >= self.ping_interval {
            health.missed_pings =
                (elapsed.as_millis() / self.ping_interval.as_millis().max(1)) as u32;
        }
        if elapsed >= self.failure_timeout {
            health.crashed = true;
            return Some(*leader_id);
        }
        None
    }

    /// Returns whether `id` is currently flagged as crashed.
    #[must_use]
    pub fn is_crashed(&self, id: NodeId) -> bool {
        self.peers.get(&id).is_some_and(|p| p.crashed)
    }

    /// Returns the recorded missed-ping count for `id`.
    #[must_use]
    pub fn missed_pings(&self, id: NodeId) -> u32 {
        self.peers.get(&id).map_or(0, |p| p.missed_pings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_flagged_crashed_only_after_three_missed_pings() {
        let start = Instant::now();
        let mut tracker = HeartbeatTracker::new();
        tracker.register_peer(1, start);

        // 2 missed pings (1000 ms) and 1499 ms must still be considered alive.
        assert!(
            tracker
                .check_crashed_peers(start + Duration::from_millis(1000))
                .is_empty()
        );
        assert_eq!(tracker.missed_pings(1), 2);
        assert!(
            tracker
                .check_crashed_peers(start + Duration::from_millis(1499))
                .is_empty()
        );
        assert!(!tracker.is_crashed(1));

        // At 1500 ms (3 missed 500 ms pings) it transitions to crashed once.
        assert_eq!(
            tracker.check_crashed_peers(start + Duration::from_millis(1500)),
            vec![1]
        );
        assert!(tracker.is_crashed(1));
        assert_eq!(tracker.missed_pings(1), 3);

        // Subsequent checks do not re-emit the same crash.
        assert!(
            tracker
                .check_crashed_peers(start + Duration::from_millis(2500))
                .is_empty()
        );

        // A late response revives the peer.
        tracker.record_response(1, start + Duration::from_millis(2600));
        assert!(!tracker.is_crashed(1));
        assert_eq!(tracker.missed_pings(1), 0);
    }

    #[test]
    fn worker_detects_leader_crash_after_timeout() {
        let start = Instant::now();
        let mut tracker = HeartbeatTracker::new();
        tracker.set_leader(Some(9), start);

        assert_eq!(
            tracker.check_leader_crashed(start + Duration::from_millis(1200)),
            None
        );
        tracker.record_response(9, start + Duration::from_millis(1200));
        assert_eq!(
            tracker.check_leader_crashed(start + Duration::from_millis(2699)),
            None
        );
        assert_eq!(
            tracker.check_leader_crashed(start + Duration::from_millis(2700)),
            Some(9)
        );
        assert_eq!(
            tracker.check_leader_crashed(start + Duration::from_millis(3500)),
            None
        );
    }
}
