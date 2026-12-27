//! Cluster membership table, dynamic 2D region ownership, epoch tracking, and backup failover.

use protocol::{
    ClusterNodeInfo, DEFAULT_REGION_A, DEFAULT_REGION_B, NodeId, Rect, Region, RegionAssignment,
    RegionId, SplitAxis,
};
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

/// Live membership entry tracked by the Matchmaster and workers.
#[derive(Clone, Debug)]
pub struct MemberRecord {
    pub info: ClusterNodeInfo,
    pub alive: bool,
}

/// Validated plan for splitting one existing region into two regions across two nodes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitPlan {
    pub source_node: NodeId,
    pub target_node: NodeId,
    pub kept_region: Region,
    pub new_region: Region,
    pub next_epoch: u64,
}

/// Validated plan for merging two edge-adjacent regions into a single surviving region.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MergePlan {
    pub absorbed_region: RegionId,
    pub absorbed_node: NodeId,
    pub survivor_region: Region,
    pub survivor_node: NodeId,
    pub next_epoch: u64,
}

/// Validated plan for moving a region wholesale from its current primary to another alive node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MovePlan {
    pub region: Region,
    pub source_node: NodeId,
    pub target_node: NodeId,
    pub next_epoch: u64,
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

    /// Returns all regions currently owned by `node_id` as primary.
    #[must_use]
    pub fn regions_owned_by(&self, node_id: NodeId) -> Vec<Region> {
        self.assignments
            .values()
            .filter(|a| a.primary == node_id)
            .map(|a| a.region)
            .collect()
    }

    /// Returns `true` if `node_id` is alive and currently owns zero regions (Standby).
    #[must_use]
    pub fn is_standby(&self, node_id: NodeId) -> bool {
        self.is_alive(node_id) && !self.assignments.values().any(|a| a.primary == node_id)
    }

    /// Returns the sorted IDs of all alive Standby nodes (owning 0 regions).
    #[must_use]
    pub fn standby_nodes(&self) -> Vec<NodeId> {
        self.alive_member_ids()
            .into_iter()
            .filter(|&id| self.is_standby(id))
            .collect()
    }

    /// Allocates the next unused [`RegionId`].
    #[must_use]
    pub fn next_region_id(&self) -> RegionId {
        self.assignments
            .keys()
            .copied()
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// Validates and constructs a [`SplitPlan`] for `region_id` along `axis`.
    ///
    /// Defaults `coord` to the region's midpoint along `axis` and `target_node` to the first
    /// available idle Standby node. Rejects splits where either half is smaller than `min_extent`.
    pub fn plan_split(
        &self,
        region_id: RegionId,
        axis: SplitAxis,
        coord: Option<f32>,
        target_node: Option<NodeId>,
        min_extent: f32,
    ) -> Result<SplitPlan, String> {
        let assignment = self
            .assignments
            .get(&region_id)
            .copied()
            .ok_or_else(|| format!("Region #{region_id} does not exist"))?;
        if !self.is_alive(assignment.primary) {
            return Err(format!(
                "Primary node #{} for region #{region_id} is not alive",
                assignment.primary
            ));
        }

        let split_coord = coord.unwrap_or_else(|| match axis {
            SplitAxis::X => assignment.region.bounds.center().x,
            SplitAxis::Y => assignment.region.bounds.center().y,
        });
        let (kept_bounds, new_bounds) = assignment
            .region
            .bounds
            .split_along(axis, split_coord, min_extent)
            .ok_or_else(|| {
                format!(
                    "Cannot split region #{region_id} at {split_coord:.1} along {axis:?}: \
                     both halves must be at least {min_extent:.1} units wide"
                )
            })?;

        let chosen_target = match target_node {
            Some(id) => {
                if !self.is_alive(id) {
                    return Err(format!("Target node #{id} is not alive"));
                }
                if id == assignment.primary {
                    return Err(format!(
                        "Target node #{id} already owns region #{region_id}; choose a different node"
                    ));
                }
                id
            }
            None => self
                .standby_nodes()
                .into_iter()
                .find(|&id| id != assignment.primary)
                .ok_or_else(|| {
                    "No idle standby node available for split (specify a target node_id explicitly)"
                        .to_owned()
                })?,
        };

        let new_id = self.next_region_id();
        Ok(SplitPlan {
            source_node: assignment.primary,
            target_node: chosen_target,
            kept_region: Region::new(region_id, kept_bounds),
            new_region: Region::new(new_id, new_bounds),
            next_epoch: self.topology_epoch + 1,
        })
    }

    /// Commits a completed [`SplitPlan`], advancing `topology_epoch` and recomputing backups.
    pub fn commit_split(&mut self, plan: &SplitPlan) {
        self.assignments.insert(
            plan.kept_region.id,
            RegionAssignment {
                region: plan.kept_region,
                primary: plan.source_node,
                backup: None,
            },
        );
        self.assignments.insert(
            plan.new_region.id,
            RegionAssignment {
                region: plan.new_region,
                primary: plan.target_node,
                backup: None,
            },
        );
        self.topology_epoch = self.topology_epoch.max(plan.next_epoch);
        self.recompute_backups();
    }

    /// Validates and constructs a [`MergePlan`] combining `survivor_id` and `absorbed_id`.
    ///
    /// Both regions must exist, have alive primaries, and share a complete matching edge whose
    /// union is a valid rectangle.
    pub fn plan_merge(
        &self,
        survivor_id: RegionId,
        absorbed_id: RegionId,
    ) -> Result<MergePlan, String> {
        if survivor_id == absorbed_id {
            return Err("Cannot merge a region with itself".to_owned());
        }
        let survivor = self
            .assignments
            .get(&survivor_id)
            .copied()
            .ok_or_else(|| format!("Region #{survivor_id} does not exist"))?;
        let absorbed = self
            .assignments
            .get(&absorbed_id)
            .copied()
            .ok_or_else(|| format!("Region #{absorbed_id} does not exist"))?;
        if !self.is_alive(survivor.primary) {
            return Err(format!(
                "Primary node #{} for region #{survivor_id} is not alive",
                survivor.primary
            ));
        }
        if !self.is_alive(absorbed.primary) {
            return Err(format!(
                "Primary node #{} for region #{absorbed_id} is not alive",
                absorbed.primary
            ));
        }

        let merged_bounds = survivor
            .region
            .bounds
            .merge_with(absorbed.region.bounds)
            .ok_or_else(|| {
                format!(
                    "Regions #{survivor_id} and #{absorbed_id} do not share a complete matching edge"
                )
            })?;

        Ok(MergePlan {
            absorbed_region: absorbed_id,
            absorbed_node: absorbed.primary,
            survivor_region: Region::new(survivor_id, merged_bounds),
            survivor_node: survivor.primary,
            next_epoch: self.topology_epoch + 1,
        })
    }

    /// Commits a completed [`MergePlan`], removing the absorbed region and advancing `topology_epoch`.
    pub fn commit_merge(&mut self, plan: &MergePlan) {
        self.assignments.remove(&plan.absorbed_region);
        self.assignments.insert(
            plan.survivor_region.id,
            RegionAssignment {
                region: plan.survivor_region,
                primary: plan.survivor_node,
                backup: None,
            },
        );
        self.topology_epoch = self.topology_epoch.max(plan.next_epoch);
        self.recompute_backups();
    }

    /// Validates and constructs a [`MovePlan`] migrating `region_id` wholesale to `target_node`.
    pub fn plan_move(&self, region_id: RegionId, target_node: NodeId) -> Result<MovePlan, String> {
        let assignment = self
            .assignments
            .get(&region_id)
            .copied()
            .ok_or_else(|| format!("Region #{region_id} does not exist"))?;
        if !self.is_alive(assignment.primary) {
            return Err(format!(
                "Current primary node #{} for region #{region_id} is not alive",
                assignment.primary
            ));
        }
        if !self.is_alive(target_node) {
            return Err(format!("Target node #{target_node} is not alive"));
        }
        if assignment.primary == target_node {
            return Err(format!(
                "Node #{target_node} already owns region #{region_id}"
            ));
        }
        Ok(MovePlan {
            region: assignment.region,
            source_node: assignment.primary,
            target_node,
            next_epoch: self.topology_epoch + 1,
        })
    }

    /// Commits a completed [`MovePlan`], updating primary ownership and advancing `topology_epoch`.
    pub fn commit_move(&mut self, plan: &MovePlan) {
        self.assignments.insert(
            plan.region.id,
            RegionAssignment {
                region: plan.region,
                primary: plan.target_node,
                backup: None,
            },
        );
        self.topology_epoch = self.topology_epoch.max(plan.next_epoch);
        self.recompute_backups();
    }

    /// Replaces the local region assignment map from a Matchmaster `TopologyUpdate`.
    ///
    /// Ignores updates with a strictly older `topology_epoch` so a restarted node at epoch `0`
    /// cannot overwrite a live post-failover cluster topology. Returns `true` if applied.
    pub fn apply_topology_update(
        &mut self,
        leader_id: NodeId,
        topology_epoch: u64,
        assignments: &[RegionAssignment],
    ) -> bool {
        if topology_epoch < self.topology_epoch {
            return false;
        }
        self.leader_id = Some(leader_id);
        self.topology_epoch = topology_epoch;
        self.assignments.clear();
        for &info in assignments {
            self.assignments.insert(info.region.id, info);
        }
        true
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
    ///
    /// Always prefers idle Standby nodes (0 owned regions) first so standby servers receive
    /// live checkpoints and take over immediately when any single active shard crashes;
    /// falls back to the least-loaded alive node (breaking ties toward adjacent neighbors).
    pub fn recompute_backups(&mut self) {
        let alive: Vec<NodeId> = self.alive_member_ids();
        let region_primaries: Vec<(RegionId, NodeId, Rect)> = self
            .assignments
            .values()
            .map(|a| (a.region.id, a.primary, a.region.bounds))
            .collect();

        let owned_count = |node_id: NodeId| -> usize {
            region_primaries
                .iter()
                .filter(|&&(_, primary, _)| primary == node_id)
                .count()
        };

        for assignment in self.assignments.values_mut() {
            let primary = assignment.primary;
            let bounds = assignment.region.bounds;
            let best_backup = alive
                .iter()
                .copied()
                .filter(|&id| id != primary)
                .min_by_key(|&id| {
                    let load = owned_count(id);
                    let is_adjacent = region_primaries.iter().any(|&(rid, p, b)| {
                        rid != assignment.region.id && p == id && bounds.overlaps_inclusive(b)
                    });
                    // Sort order: lowest region load first (0 = standby!), then adjacent neighbor, then ID.
                    (load, !is_adjacent, id)
                });
            assignment.backup = best_backup;
        }
    }

    /// Marks `crashed_id` crashed and promotes its hot-standby/backup node to primary for any orphaned regions.
    ///
    /// Returns the list of regions that were reassigned along with their new primary node.
    pub fn reassign_failed_node(&mut self, crashed_id: NodeId) -> Vec<RegionAssignment> {
        self.mark_crashed(crashed_id);
        let alive: Vec<NodeId> = self.alive_member_ids();
        let mut reassigned = Vec::new();

        // Track region loads dynamically as orphaned regions are reassigned so multiple
        // standby nodes share takeovers evenly.
        let mut load_map: BTreeMap<NodeId, usize> =
            alive.iter().copied().map(|id| (id, 0usize)).collect();
        for a in self.assignments.values() {
            if a.primary != crashed_id
                && let Some(cnt) = load_map.get_mut(&a.primary)
            {
                *cnt += 1;
            }
        }

        for assignment in self.assignments.values_mut() {
            if assignment.primary == crashed_id {
                let valid_backup = assignment
                    .backup
                    .filter(|&id| id != crashed_id && alive.contains(&id));
                let standby_candidate = alive
                    .iter()
                    .copied()
                    .min_by_key(|&id| (load_map.get(&id).copied().unwrap_or(usize::MAX), id));

                // Prefer the designated backup if it is at least as lightly loaded as the best standby;
                // otherwise prefer an idle standby node so active workers aren't overloaded.
                let replacement = match (valid_backup, standby_candidate) {
                    (Some(b), Some(s)) => {
                        let b_load = load_map.get(&b).copied().unwrap_or(usize::MAX);
                        let s_load = load_map.get(&s).copied().unwrap_or(usize::MAX);
                        if s_load < b_load { Some(s) } else { Some(b) }
                    }
                    (Some(b), None) => Some(b),
                    (None, Some(s)) => Some(s),
                    (None, None) => None,
                };

                if let Some(new_primary) = replacement {
                    assignment.primary = new_primary;
                    assignment.backup = None;
                    *load_map.entry(new_primary).or_insert(0) += 1;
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

    #[test]
    fn split_merge_and_move_planners_enforce_geometry_and_standby_tracking() {
        let mut membership = ClusterMembership::new();
        membership.upsert_member(info(1, DEFAULT_REGION_A));
        membership.upsert_member(info(2, DEFAULT_REGION_B));
        membership.upsert_member(info(3, 0)); // Standby node

        assert_eq!(membership.standby_nodes(), vec![3]);
        assert!(membership.is_standby(3));
        assert!(!membership.is_standby(1));

        // Reject split that violates minimum extent (2 * 240 = 480).
        assert!(
            membership
                .plan_split(DEFAULT_REGION_A, SplitAxis::X, Some(300.0), None, 480.0)
                .is_err()
        );

        // Valid Y-axis split of Region #1 defaults to midpoint (y=700) and standby node #3.
        let split = membership
            .plan_split(DEFAULT_REGION_A, SplitAxis::Y, None, None, 480.0)
            .unwrap();
        assert_eq!(split.source_node, 1);
        assert_eq!(split.target_node, 3);
        assert_eq!(split.kept_region.bounds, Rect::new(0.0, 0.0, 1000.0, 700.0));
        assert_eq!(split.new_region.id, 3);
        assert_eq!(
            split.new_region.bounds,
            Rect::new(0.0, 700.0, 1000.0, 700.0)
        );
        membership.commit_split(&split);
        assert!(membership.standby_nodes().is_empty());
        assert_eq!(membership.topology_epoch, 1);

        // Reject merging mismatched-edge regions (#1 [0..1000,0..700] and #2 [1000..2000,0..1400]).
        assert!(membership.plan_merge(1, 2).is_err());

        // Valid merge of #1 and #3 restores full left half and returns node #3 to Standby!
        let merge = membership.plan_merge(1, 3).unwrap();
        assert_eq!(merge.absorbed_node, 3);
        assert_eq!(merge.survivor_node, 1);
        assert_eq!(
            merge.survivor_region.bounds,
            Rect::new(0.0, 0.0, 1000.0, 1400.0)
        );
        membership.commit_merge(&merge);
        assert_eq!(membership.standby_nodes(), vec![3]);
        assert_eq!(membership.topology_epoch, 2);

        // Move Region #2 from node #2 -> standby node #3 -> node #2 becomes Standby.
        let mv = membership.plan_move(2, 3).unwrap();
        membership.commit_move(&mv);
        assert_eq!(membership.primary_for(2), Some(3));
        assert_eq!(membership.standby_nodes(), vec![2]);
        assert_eq!(membership.topology_epoch, 3);
    }

    #[test]
    fn standby_node_is_chosen_as_backup_and_takes_over_when_single_worker_crashes() {
        let mut membership = ClusterMembership::new();
        membership.upsert_member(info(10, DEFAULT_REGION_A));
        membership.upsert_member(info(2, DEFAULT_REGION_B));
        membership.upsert_member(info(3, 0)); // Standby

        // Standby node #3 must be selected as hot backup for BOTH active regions!
        assert_eq!(membership.backup_for(DEFAULT_REGION_A), Some(3));
        assert_eq!(membership.backup_for(DEFAULT_REGION_B), Some(3));

        // When only active worker #2 crashes, Standby #3 takes over Region #2 (NOT active #10!).
        let reassigned = membership.reassign_failed_node(2);
        assert_eq!(reassigned.len(), 1);
        assert_eq!(reassigned[0].region.id, DEFAULT_REGION_B);
        assert_eq!(reassigned[0].primary, 3);
        assert_eq!(membership.primary_for(DEFAULT_REGION_A), Some(10));
        assert_eq!(membership.primary_for(DEFAULT_REGION_B), Some(3));
        assert!(membership.standby_nodes().is_empty());

        // Stale epoch-0 TopologyUpdate from a restarted node must be rejected.
        assert!(!membership.apply_topology_update(2, 0, &[]));
        assert_eq!(membership.topology_epoch, 1);
        assert_eq!(membership.primary_for(DEFAULT_REGION_B), Some(3));
    }
}
