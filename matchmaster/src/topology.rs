//! Cluster membership table, dynamic 2D region ownership, epoch tracking, and backup failover.

use protocol::{
    ClusterNodeInfo, DEFAULT_REGION_A, DEFAULT_REGION_B, NodeId, Rect, Region, RegionAssignment,
    RegionId,
};
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

/// Live membership entry tracked by the Matchmaster and workers.
#[derive(Clone, Debug)]
pub struct MemberRecord {
    pub info: ClusterNodeInfo,
    pub alive: bool,
}

/// Authoritative cluster topology, monotonic epoch, and 2D region-to-node assignment map.
#[derive(Clone, Debug, Default)]
pub struct ClusterMembership {
    pub leader_id: Option<NodeId>,
    pub topology_epoch: u64,
    members: BTreeMap<NodeId, MemberRecord>,
    assignments: BTreeMap<RegionId, RegionAssignment>,
}

impl ClusterMembership {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or refreshes a cluster member and marks it alive.
    /// Assigns its initial region (if valid and no alive primary owns it yet).
    pub fn upsert_member(&mut self, info: ClusterNodeInfo) {
        let node_id = info.node_id;
        let region_id = info.initial_region;
        self.members
            .insert(node_id, MemberRecord { info, alive: true });

        if region_id != 0 {
            let needs_primary = self
                .assignments
                .get(&region_id)
                .is_none_or(|a| !self.is_alive(a.primary));
            if needs_primary {
                let region = self
                    .assignments
                    .get(&region_id)
                    .map(|a| a.region)
                    .unwrap_or_else(|| default_region_bounds(region_id));
                self.assignments.insert(
                    region_id,
                    RegionAssignment {
                        region,
                        primary: node_id,
                        backup: None,
                    },
                );
            }
        }
        self.recompute_backups();
    }

    /// Marks `node_id` as crashed without removing its record.
    pub fn mark_crashed(&mut self, node_id: NodeId) {
        if let Some(member) = self.members.get_mut(&node_id) {
            member.alive = false;
        }
    }

    /// Returns whether `node_id` is present and currently marked alive.
    #[must_use]
    pub fn is_alive(&self, node_id: NodeId) -> bool {
        self.members.get(&node_id).is_some_and(|m| m.alive)
    }

    /// Returns the IDs of all alive members.
    #[must_use]
    pub fn alive_member_ids(&self) -> Vec<NodeId> {
        self.members
            .iter()
            .filter(|(_, m)| m.alive)
            .map(|(&id, _)| id)
            .collect()
    }

    /// Returns the metadata for a member by ID.
    #[must_use]
    pub fn member(&self, node_id: NodeId) -> Option<&ClusterNodeInfo> {
        self.members.get(&node_id).map(|m| &m.info)
    }

    /// Returns all active [`Region`] definitions currently tracked in the cluster topology.
    #[must_use]
    pub fn regions(&self) -> Vec<Region> {
        self.assignments.values().map(|a| a.region).collect()
    }

    /// Looks up a [`Region`] by its [`RegionId`].
    #[must_use]
    pub fn region(&self, region_id: RegionId) -> Option<Region> {
        self.assignments.get(&region_id).map(|a| a.region)
    }

    /// Returns the current region assignment table as wire DTOs.
    #[must_use]
    pub fn assignment_infos(&self) -> Vec<RegionAssignment> {
        self.assignments.values().copied().collect()
    }

    /// Returns the backup node assigned to mirror `region_id`, if any.
    #[must_use]
    pub fn backup_for(&self, region_id: RegionId) -> Option<NodeId> {
        self.assignments.get(&region_id).and_then(|a| a.backup)
    }

    /// Returns the primary node assigned to `region_id`, if any.
    #[must_use]
    pub fn primary_for(&self, region_id: RegionId) -> Option<NodeId> {
        self.assignments.get(&region_id).map(|a| a.primary)
    }

    /// Replaces the local region assignment map from a Matchmaster `TopologyUpdate`.
    /// Ignores updates with a strictly older `topology_epoch` (unless `topology_epoch == 0`).
    pub fn apply_topology_update(
        &mut self,
        leader_id: NodeId,
        topology_epoch: u64,
        assignments: &[RegionAssignment],
    ) {
        if topology_epoch < self.topology_epoch && topology_epoch != 0 {
            return;
        }
        self.leader_id = Some(leader_id);
        self.topology_epoch = topology_epoch;
        self.assignments.clear();
        for &info in assignments {
            self.assignments.insert(info.region.id, info);
        }
    }

    /// Returns the sorted IDs of crashed nodes that are still listed as primary
    /// for at least one region (e.g. a former Matchmaster that just crashed).
    #[must_use]
    pub fn crashed_primary_nodes(&self) -> Vec<NodeId> {
        let mut crashed = BTreeSet::new();
        for assignment in self.assignments.values() {
            if !self.is_alive(assignment.primary) {
                crashed.insert(assignment.primary);
            }
        }
        crashed.into_iter().collect()
    }

    /// Returns an active `(region_id, udp_addr)` owned by an alive primary node,
    /// picking the lowest [`RegionId`] deterministically for standby redirects.
    #[must_use]
    pub fn any_active_region_endpoint(&self) -> Option<(RegionId, SocketAddr)> {
        for assignment in self.assignments.values() {
            if self.is_alive(assignment.primary)
                && let Some(member) = self.member(assignment.primary)
            {
                return Some((assignment.region.id, member.udp_addr));
            }
        }
        None
    }

    /// Picks a distinct alive backup node for every assigned region.
    pub fn recompute_backups(&mut self) {
        let alive: Vec<NodeId> = self.alive_member_ids();
        let region_primaries: Vec<(RegionId, NodeId, Rect)> = self
            .assignments
            .values()
            .map(|a| (a.region.id, a.primary, a.region.bounds))
            .collect();

        for assignment in self.assignments.values_mut() {
            // Prefer an alive neighbor node owning an adjacent region, else any other alive node.
            let adjacent_primary = region_primaries.iter().find_map(|&(rid, primary, bounds)| {
                if rid != assignment.region.id
                    && primary != assignment.primary
                    && alive.contains(&primary)
                    && assignment.region.bounds.overlaps_inclusive(bounds)
                {
                    Some(primary)
                } else {
                    None
                }
            });
            assignment.backup = adjacent_primary
                .or_else(|| alive.iter().copied().find(|&id| id != assignment.primary));
        }
    }

    /// Marks `crashed_id` crashed and promotes its backup neighbor to primary for any orphaned regions.
    ///
    /// Returns the list of regions that were reassigned along with their new primary node.
    pub fn reassign_failed_node(&mut self, crashed_id: NodeId) -> Vec<RegionAssignment> {
        self.mark_crashed(crashed_id);
        let alive: Vec<NodeId> = self.alive_member_ids();
        let mut reassigned = Vec::new();

        for assignment in self.assignments.values_mut() {
            if assignment.primary == crashed_id {
                let replacement = assignment
                    .backup
                    .filter(|&id| id != crashed_id && alive.contains(&id))
                    .or_else(|| alive.first().copied());
                if let Some(new_primary) = replacement {
                    assignment.primary = new_primary;
                    assignment.backup = None;
                    reassigned.push(*assignment);
                }
            } else if assignment.backup == Some(crashed_id) {
                assignment.backup = None;
            }
        }

        if !reassigned.is_empty() {
            self.topology_epoch += 1;
        }
        self.recompute_backups();
        reassigned
    }
}

fn default_region_bounds(region_id: RegionId) -> Region {
    match region_id {
        DEFAULT_REGION_A => Region::new(DEFAULT_REGION_A, Rect::new(0.0, 0.0, 1000.0, 1400.0)),
        DEFAULT_REGION_B => Region::new(DEFAULT_REGION_B, Rect::new(1000.0, 0.0, 1000.0, 1400.0)),
        other => Region::new(other, Rect::new(0.0, 0.0, 2000.0, 1400.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::NodeRole;
    use std::net::{Ipv4Addr, SocketAddr};

    fn info(node_id: NodeId, initial_region: RegionId) -> ClusterNodeInfo {
        ClusterNodeInfo {
            node_id,
            role: NodeRole::Worker,
            initial_region,
            udp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 25000 + node_id as u16)),
            tcp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 26000 + node_id as u16)),
            verifying_key: [0u8; 32],
        }
    }

    #[test]
    fn recomputes_backups_and_reassigns_orphaned_region_on_crash() {
        let mut membership = ClusterMembership::new();
        membership.upsert_member(info(1, DEFAULT_REGION_A));
        membership.upsert_member(info(2, DEFAULT_REGION_B));

        assert_eq!(membership.primary_for(DEFAULT_REGION_A), Some(1));
        assert_eq!(membership.backup_for(DEFAULT_REGION_A), Some(2));
        assert_eq!(membership.primary_for(DEFAULT_REGION_B), Some(2));
        assert_eq!(membership.backup_for(DEFAULT_REGION_B), Some(1));

        let reassigned = membership.reassign_failed_node(1);
        assert_eq!(reassigned.len(), 1);
        assert_eq!(reassigned[0].region.id, DEFAULT_REGION_A);
        assert_eq!(reassigned[0].primary, 2);
        assert!(!membership.is_alive(1));
        assert_eq!(membership.primary_for(DEFAULT_REGION_A), Some(2));
        assert_eq!(membership.backup_for(DEFAULT_REGION_A), None);
        assert_eq!(membership.topology_epoch, 1);
    }

    #[test]
    fn crashed_primary_nodes_and_active_endpoint_helpers_work() {
        let mut membership = ClusterMembership::new();
        membership.upsert_member(info(1, DEFAULT_REGION_A));
        membership.upsert_member(info(2, DEFAULT_REGION_B));

        assert!(membership.crashed_primary_nodes().is_empty());
        assert_eq!(
            membership.any_active_region_endpoint(),
            Some((
                DEFAULT_REGION_A,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 25001))
            ))
        );

        membership.mark_crashed(1);
        assert_eq!(membership.crashed_primary_nodes(), vec![1]);
        assert_eq!(
            membership.any_active_region_endpoint(),
            Some((
                DEFAULT_REGION_B,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 25002))
            ))
        );
    }
}
