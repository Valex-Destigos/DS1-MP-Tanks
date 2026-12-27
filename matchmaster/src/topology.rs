//! Cluster membership table, sector ownership, and backup failover assignment.

use protocol::{ClusterNodeInfo, NodeId, SectorAssignmentInfo, SectorId};
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

/// Live membership entry tracked by the Matchmaster and workers.
#[derive(Clone, Debug)]
pub struct MemberRecord {
    pub info: ClusterNodeInfo,
    pub alive: bool,
}

/// Primary and optional backup owner for a spatial arena sector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SectorAssignment {
    pub sector: SectorId,
    pub primary: NodeId,
    pub backup: Option<NodeId>,
}

impl SectorAssignment {
    #[must_use]
    pub fn to_info(self) -> SectorAssignmentInfo {
        SectorAssignmentInfo {
            sector: self.sector,
            primary: self.primary,
            backup: self.backup,
        }
    }
}

/// Authoritative cluster topology and sector-to-node assignment map.
#[derive(Clone, Debug, Default)]
pub struct ClusterMembership {
    pub leader_id: Option<NodeId>,
    members: BTreeMap<NodeId, MemberRecord>,
    assignments: BTreeMap<SectorId, SectorAssignment>,
}

impl ClusterMembership {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or refreshes a cluster member and marks it alive.
    /// Assigns its intended sector if no alive primary currently owns it.
    pub fn upsert_member(&mut self, info: ClusterNodeInfo) {
        let node_id = info.node_id;
        let sector = info.sector;
        self.members
            .insert(node_id, MemberRecord { info, alive: true });

        let needs_primary = self
            .assignments
            .get(&sector)
            .is_none_or(|a| !self.is_alive(a.primary));
        if needs_primary {
            self.assignments.insert(
                sector,
                SectorAssignment {
                    sector,
                    primary: node_id,
                    backup: None,
                },
            );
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

    /// Returns the current sector assignment table as wire DTOs.
    #[must_use]
    pub fn assignment_infos(&self) -> Vec<SectorAssignmentInfo> {
        self.assignments
            .values()
            .copied()
            .map(SectorAssignment::to_info)
            .collect()
    }

    /// Returns the backup node assigned to mirror `sector`, if any.
    #[must_use]
    pub fn backup_for(&self, sector: SectorId) -> Option<NodeId> {
        self.assignments.get(&sector).and_then(|a| a.backup)
    }

    /// Returns the primary node assigned to `sector`, if any.
    #[must_use]
    pub fn primary_for(&self, sector: SectorId) -> Option<NodeId> {
        self.assignments.get(&sector).map(|a| a.primary)
    }

    /// Replaces the local sector assignment map from a Matchmaster `TopologyUpdate`.
    pub fn apply_topology_update(
        &mut self,
        leader_id: NodeId,
        assignments: &[SectorAssignmentInfo],
    ) {
        self.leader_id = Some(leader_id);
        self.assignments.clear();
        for info in assignments {
            self.assignments.insert(
                info.sector,
                SectorAssignment {
                    sector: info.sector,
                    primary: info.primary,
                    backup: info.backup,
                },
            );
        }
    }

    /// Returns the sorted IDs of crashed nodes that are still listed as primary
    /// for at least one sector (e.g. a former Matchmaster that just crashed).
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

    /// Returns an active `(sector, udp_addr)` owned by an alive primary node,
    /// preferring Sector A first so standby redirects choose a deterministic target.
    #[must_use]
    pub fn any_active_sector_endpoint(&self) -> Option<(SectorId, SocketAddr)> {
        if let Some(a) = self.assignments.get(&SectorId::SectorA)
            && self.is_alive(a.primary)
            && let Some(member) = self.member(a.primary)
        {
            return Some((a.sector, member.udp_addr));
        }
        for assignment in self.assignments.values() {
            if self.is_alive(assignment.primary)
                && let Some(member) = self.member(assignment.primary)
            {
                return Some((assignment.sector, member.udp_addr));
            }
        }
        None
    }

    /// Picks a distinct alive backup neighbor for every assigned sector.
    pub fn recompute_backups(&mut self) {
        let alive: Vec<NodeId> = self.alive_member_ids();
        for assignment in self.assignments.values_mut() {
            // Prefer the alive member currently owning the opposite sector, else any other alive node.
            let neighbor_primary = alive.iter().copied().find(|&id| {
                id != assignment.primary
                    && self
                        .members
                        .get(&id)
                        .is_some_and(|m| m.info.sector == assignment.sector.other())
            });
            assignment.backup = neighbor_primary
                .or_else(|| alive.iter().copied().find(|&id| id != assignment.primary));
        }
    }

    /// Marks `crashed_id` crashed and promotes its backup neighbor to primary for any orphaned sectors.
    ///
    /// Returns the list of sectors that were reassigned along with their new primary node.
    pub fn reassign_failed_node(&mut self, crashed_id: NodeId) -> Vec<SectorAssignment> {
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

        self.recompute_backups();
        reassigned
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::NodeRole;
    use std::net::{Ipv4Addr, SocketAddr};

    fn info(node_id: NodeId, sector: SectorId) -> ClusterNodeInfo {
        ClusterNodeInfo {
            node_id,
            role: NodeRole::Worker,
            sector,
            udp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 25000 + node_id as u16)),
            tcp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 26000 + node_id as u16)),
            verifying_key: [0u8; 32],
        }
    }

    #[test]
    fn recomputes_backups_and_reassigns_orphaned_sector_on_crash() {
        let mut membership = ClusterMembership::new();
        membership.upsert_member(info(1, SectorId::SectorA));
        membership.upsert_member(info(2, SectorId::SectorB));

        assert_eq!(membership.primary_for(SectorId::SectorA), Some(1));
        assert_eq!(membership.backup_for(SectorId::SectorA), Some(2));
        assert_eq!(membership.primary_for(SectorId::SectorB), Some(2));
        assert_eq!(membership.backup_for(SectorId::SectorB), Some(1));

        let reassigned = membership.reassign_failed_node(1);
        assert_eq!(reassigned.len(), 1);
        assert_eq!(reassigned[0].sector, SectorId::SectorA);
        assert_eq!(reassigned[0].primary, 2);
        assert!(!membership.is_alive(1));
        assert_eq!(membership.primary_for(SectorId::SectorA), Some(2));
        assert_eq!(membership.backup_for(SectorId::SectorA), None);
    }

    #[test]
    fn crashed_primary_nodes_and_active_endpoint_helpers_work() {
        let mut membership = ClusterMembership::new();
        membership.upsert_member(info(1, SectorId::SectorA));
        membership.upsert_member(info(2, SectorId::SectorB));

        assert!(membership.crashed_primary_nodes().is_empty());
        assert_eq!(
            membership.any_active_sector_endpoint(),
            Some((
                SectorId::SectorA,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 25001))
            ))
        );

        membership.mark_crashed(1);
        assert_eq!(membership.crashed_primary_nodes(), vec![1]);
        assert_eq!(
            membership.any_active_sector_endpoint(),
            Some((
                SectorId::SectorB,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 25002))
            ))
        );
    }
}
