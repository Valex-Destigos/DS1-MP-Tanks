//! Aggregated cluster state, stale-node tracking, and view toggles for the `debug` visualizer.

use crate::config::net;
use protocol::{
    BulletSnapshot, DebugShardSnapshot, ImpactSnapshot, NodeId, NodeRole, PowerUpSnapshot, Region,
    TankSnapshot,
};
use simulation::WorldMap;
use simulation::config::arena;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// Live telemetry record for a single observed shard server node.
#[derive(Clone, Debug)]
pub struct ObservedShard {
    pub snapshot: DebugShardSnapshot,
    pub last_seen: Instant,
}

impl ObservedShard {
    /// Returns `true` when no telemetry snapshot has arrived within the staleness window.
    #[must_use]
    pub fn is_stale(&self, now: Instant) -> bool {
        now.duration_since(self.last_seen) > Duration::from_secs_f32(net::SHARD_STALE_SECS)
    }
}

/// Interactive visibility toggles controlled via keyboard shortcuts.
#[derive(Clone, Copy, Debug)]
pub struct ViewOptions {
    pub show_ghosts: bool,
    pub show_zones: bool,
    pub show_panel: bool,
    pub focus_node: Option<NodeId>,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            show_ghosts: true,
            show_zones: true,
            show_panel: true,
            focus_node: None,
        }
    }
}

/// Aggregated god-view state collected from all discovered shard servers.
pub struct DebugClusterState {
    pub map: WorldMap,
    pub shards: BTreeMap<NodeId, ObservedShard>,
    pub options: ViewOptions,
}

impl Default for DebugClusterState {
    fn default() -> Self {
        Self::new()
    }
}

impl DebugClusterState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            map: WorldMap::generate(arena::SPAWN_POS),
            shards: BTreeMap::new(),
            options: ViewOptions::default(),
        }
    }

    /// Incorporates a freshly received [`DebugShardSnapshot`] at timestamp `now`.
    pub fn apply_snapshot(&mut self, snapshot: DebugShardSnapshot, now: Instant) {
        self.shards.insert(
            snapshot.node_id,
            ObservedShard {
                snapshot,
                last_seen: now,
            },
        );
    }

    /// Returns the currently observed shards filtered by `options.focus_node`.
    pub fn visible_shards(&self) -> Vec<&ObservedShard> {
        self.shards
            .values()
            .filter(|obs| {
                self.options
                    .focus_node
                    .is_none_or(|id| obs.snapshot.node_id == id)
            })
            .collect()
    }

    /// Returns the sorted list of all discovered shard node IDs.
    #[must_use]
    pub fn node_ids(&self) -> Vec<NodeId> {
        self.shards.keys().copied().collect()
    }

    /// Returns the currently recognized Matchmaster node ID from live shards, if any.
    #[must_use]
    pub fn active_leader(&self, now: Instant) -> Option<NodeId> {
        self.shards
            .values()
            .filter(|obs| !obs.is_stale(now))
            .find_map(|obs| {
                if obs.snapshot.role == NodeRole::Matchmaster {
                    Some(obs.snapshot.node_id)
                } else {
                    obs.snapshot.leader_id
                }
            })
    }

    /// Returns the highest committed global event sequence number seen across online shards.
    #[must_use]
    pub fn max_committed_seq(&self, now: Instant) -> u64 {
        self.shards
            .values()
            .filter(|obs| !obs.is_stale(now))
            .map(|obs| obs.snapshot.last_committed_event_seq)
            .max()
            .unwrap_or(0)
    }

    /// Returns the deduplicated sorted list of excluded Byzantine leaders reported by online shards.
    #[must_use]
    pub fn excluded_byzantine_leaders(&self, now: Instant) -> Vec<NodeId> {
        let mut set = BTreeSet::new();
        for obs in self.shards.values().filter(|o| !o.is_stale(now)) {
            for &id in &obs.snapshot.excluded_byzantine_leaders {
                set.insert(id);
            }
        }
        set.into_iter().collect()
    }

    /// Returns deduplicated power-ups from live shards (preferring the Matchmaster's view).
    #[must_use]
    pub fn powerups(&self, now: Instant) -> Vec<PowerUpSnapshot> {
        let preferred = self
            .visible_shards()
            .into_iter()
            .filter(|o| !o.is_stale(now))
            .find(|o| o.snapshot.role == NodeRole::Matchmaster)
            .or_else(|| self.visible_shards().into_iter().find(|o| !o.is_stale(now)));
        preferred
            .map(|o| o.snapshot.powerups.clone())
            .unwrap_or_default()
    }

    /// Returns merged global scores `(tank_id, score)` sorted descending by score.
    #[must_use]
    pub fn merged_scores(&self, now: Instant) -> Vec<(u32, u32)> {
        let mut best: BTreeMap<u32, u32> = BTreeMap::new();
        for obs in self.shards.values().filter(|o| !o.is_stale(now)) {
            for &(id, score) in &obs.snapshot.scores {
                best.entry(id)
                    .and_modify(|cur| *cur = (*cur).max(score))
                    .or_insert(score);
            }
        }
        let mut entries: Vec<(u32, u32)> = best.into_iter().collect();
        entries.sort_by_key(|&(_, score)| std::cmp::Reverse(score));
        entries
    }

    /// Collects all authoritative tanks from visible online shards tagged with owning `NodeId`.
    #[must_use]
    pub fn authoritative_tanks(&self, now: Instant) -> Vec<(NodeId, &TankSnapshot)> {
        let mut out = Vec::new();
        for obs in self.visible_shards() {
            if obs.is_stale(now) {
                continue;
            }
            for tank in &obs.snapshot.authoritative_tanks {
                out.push((obs.snapshot.node_id, tank));
            }
        }
        out
    }

    /// Collects all ghost tanks from visible online shards tagged with observing `NodeId`.
    #[must_use]
    pub fn ghost_tanks(&self, now: Instant) -> Vec<(NodeId, &TankSnapshot)> {
        let mut out = Vec::new();
        for obs in self.visible_shards() {
            if obs.is_stale(now) {
                continue;
            }
            for tank in &obs.snapshot.ghost_tanks {
                out.push((obs.snapshot.node_id, tank));
            }
        }
        out
    }

    /// Collects all authoritative bullets from visible online shards tagged with owning `NodeId`.
    #[must_use]
    pub fn authoritative_bullets(&self, now: Instant) -> Vec<(NodeId, BulletSnapshot)> {
        let mut out = Vec::new();
        for obs in self.visible_shards() {
            if obs.is_stale(now) {
                continue;
            }
            for &b in &obs.snapshot.authoritative_bullets {
                out.push((obs.snapshot.node_id, b));
            }
        }
        out
    }

    /// Collects all ghost bullets from visible online shards tagged with observing `NodeId`.
    #[must_use]
    pub fn ghost_bullets(&self, now: Instant) -> Vec<(NodeId, BulletSnapshot)> {
        let mut out = Vec::new();
        for obs in self.visible_shards() {
            if obs.is_stale(now) {
                continue;
            }
            for &b in &obs.snapshot.ghost_bullets {
                out.push((obs.snapshot.node_id, b));
            }
        }
        out
    }

    /// Collects impact flashes from visible online shards.
    #[must_use]
    pub fn impacts(&self, now: Instant) -> Vec<ImpactSnapshot> {
        let mut out = Vec::new();
        for obs in self.visible_shards() {
            if obs.is_stale(now) {
                continue;
            }
            out.extend(obs.snapshot.impacts.iter().copied());
        }
        out
    }

    /// Returns the highest committed topology epoch observed across online shards.
    #[must_use]
    pub fn max_topology_epoch(&self, now: Instant) -> u64 {
        self.shards
            .values()
            .filter(|obs| !obs.is_stale(now))
            .map(|obs| obs.snapshot.topology_epoch)
            .max()
            .unwrap_or(0)
    }

    /// Returns all active regions across online shards paired with their owning node ID,
    /// preferring committed assignments from the highest-epoch online shard so momentarily
    /// restarting nodes cannot shadow the true owner.
    #[must_use]
    pub fn online_regions(&self, now: Instant) -> Vec<(NodeId, Region)> {
        let mut by_region: BTreeMap<protocol::RegionId, (NodeId, Region)> = BTreeMap::new();
        let best_with_assignments = self
            .shards
            .values()
            .filter(|o| !o.is_stale(now) && !o.snapshot.assignments.is_empty())
            .max_by_key(|o| {
                (
                    o.snapshot.topology_epoch,
                    o.snapshot.role == NodeRole::Matchmaster,
                    o.snapshot.node_id,
                )
            });

        if let Some(source) = best_with_assignments {
            for a in &source.snapshot.assignments {
                let owner_online = self
                    .shards
                    .get(&a.primary)
                    .is_some_and(|o| !o.is_stale(now));
                if owner_online {
                    by_region.insert(a.region.id, (a.primary, a.region));
                }
            }
        }

        if by_region.is_empty() {
            for obs in self.shards.values().filter(|o| !o.is_stale(now)) {
                for &region in &obs.snapshot.owned_regions {
                    by_region.insert(region.id, (obs.snapshot.node_id, region));
                }
            }
        }
        by_region.into_values().collect()
    }

    /// Returns sorted IDs of online Standby nodes currently owning zero regions.
    #[must_use]
    pub fn standby_node_ids(&self, now: Instant) -> Vec<NodeId> {
        self.shards
            .values()
            .filter(|obs| !obs.is_stale(now) && obs.snapshot.owned_regions.is_empty())
            .map(|obs| obs.snapshot.node_id)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec2;
    use protocol::{DEFAULT_REGION_A, DEFAULT_REGION_B, Rect, RegionId};

    fn sample_snap(
        node_id: NodeId,
        role: NodeRole,
        region_id: RegionId,
        tank_id: u32,
        seq: u64,
    ) -> DebugShardSnapshot {
        let bounds = if region_id == DEFAULT_REGION_A {
            Rect::new(0.0, 0.0, 1000.0, 1400.0)
        } else {
            Rect::new(1000.0, 0.0, 1000.0, 1400.0)
        };
        DebugShardSnapshot {
            node_id,
            role,
            owned_regions: vec![Region::new(region_id, bounds)],
            leader_id: Some(1),
            topology_epoch: 1,
            assignments: Vec::new(),
            tick: 100,
            last_committed_event_seq: seq,
            udp_addr: format!("127.0.0.1:{}", 25560 + node_id).parse().unwrap(),
            tcp_addr: format!("127.0.0.1:{}", 26560 + node_id).parse().unwrap(),
            connected_client_count: 1,
            connected_peer_ids: vec![if node_id == 1 { 2 } else { 1 }],
            excluded_byzantine_leaders: Vec::new(),
            authoritative_tanks: vec![TankSnapshot {
                id: tank_id,
                name: format!("P{tank_id}"),
                color_index: 0,
                position: Vec2::new(500.0, 500.0),
                rotation: 0.0,
                aim_angle: 0.0,
                hp: 100,
            }],
            ghost_tanks: Vec::new(),
            authoritative_bullets: Vec::new(),
            ghost_bullets: Vec::new(),
            impacts: Vec::new(),
            powerups: Vec::new(),
            scores: vec![(tank_id, node_id as u32)],
        }
    }

    #[test]
    fn aggregates_multiple_shards_tracks_staleness_and_focus_filters() {
        let mut state = DebugClusterState::new();
        let t0 = Instant::now();

        state.apply_snapshot(
            sample_snap(1, NodeRole::Matchmaster, DEFAULT_REGION_A, 10, 5),
            t0,
        );
        state.apply_snapshot(
            sample_snap(2, NodeRole::Worker, DEFAULT_REGION_B, 20, 7),
            t0,
        );

        assert_eq!(state.active_leader(t0), Some(1));
        assert_eq!(state.max_committed_seq(t0), 7);
        assert_eq!(state.authoritative_tanks(t0).len(), 2);
        assert_eq!(state.online_regions(t0).len(), 2);
        assert!(state.standby_node_ids(t0).is_empty());
        assert_eq!(state.merged_scores(t0), vec![(20, 2), (10, 1)]);

        // Standby node with 0 owned regions appears in standby_node_ids.
        let mut standby_snap = sample_snap(3, NodeRole::Worker, DEFAULT_REGION_B, 30, 7);
        standby_snap.owned_regions.clear();
        standby_snap.authoritative_tanks.clear();
        standby_snap.scores.clear();
        state.apply_snapshot(standby_snap, t0);
        assert_eq!(state.standby_node_ids(t0), vec![3]);

        // Focus filter narrows to a single shard.
        state.options.focus_node = Some(2);
        let focused = state.authoritative_tanks(t0);
        assert_eq!(focused.len(), 1);
        assert_eq!(focused[0].0, 2);

        // Stale node excluded from live entities after timeout.
        state.options.focus_node = None;
        let t_later = t0 + Duration::from_secs_f32(net::SHARD_STALE_SECS + 0.2);
        state.apply_snapshot(
            sample_snap(1, NodeRole::Matchmaster, DEFAULT_REGION_A, 10, 8),
            t_later,
        );
        assert!(!state.shards[&1].is_stale(t_later));
        assert!(state.shards[&2].is_stale(t_later));
        assert_eq!(state.authoritative_tanks(t_later).len(), 1);
        assert_eq!(state.online_regions(t_later).len(), 1);
    }
}
