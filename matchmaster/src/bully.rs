//! Hand-rolled Garcia-Molina (1982) Bully leader election state machine.
//!
//! Uses strictly numeric [`NodeId`] priority and emits explicit [`BullyAction`]s
//! so the TCP transport layer remains decoupled from election state transitions.

use crate::config::election;
use protocol::NodeId;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Side effect requested by [`BullyElection`] to be executed over TCP ShardMesh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BullyAction {
    SendElection { to: NodeId },
    SendAnswer { to: NodeId },
    BroadcastCoordinator { leader_id: NodeId },
    BecomeLeader,
    RecognizeLeader { leader_id: NodeId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ElectionState {
    Idle,
    WaitingForAnswers { deadline: Instant },
    WaitingForCoordinator { deadline: Instant },
}

/// Pure Bully election state machine for a single cluster node.
#[derive(Debug)]
pub struct BullyElection {
    my_id: NodeId,
    state: ElectionState,
    answer_timeout: Duration,
    coordinator_timeout: Duration,
}

impl BullyElection {
    /// Creates a Bully state machine for `my_id` using default timeouts.
    #[must_use]
    pub fn new(my_id: NodeId) -> Self {
        Self::with_timeouts(
            my_id,
            Duration::from_millis(election::ELECTION_ANSWER_TIMEOUT_MS),
            Duration::from_millis(election::COORDINATOR_TIMEOUT_MS),
        )
    }

    /// Creates a Bully state machine with explicit timeout durations (useful in tests).
    #[must_use]
    pub fn with_timeouts(
        my_id: NodeId,
        answer_timeout: Duration,
        coordinator_timeout: Duration,
    ) -> Self {
        Self {
            my_id,
            state: ElectionState::Idle,
            answer_timeout,
            coordinator_timeout,
        }
    }

    /// Returns `true` when an election round is currently in progress.
    #[must_use]
    pub fn is_in_progress(&self) -> bool {
        !matches!(self.state, ElectionState::Idle)
    }

    /// Initiates a Bully election by contacting all alive, non-excluded peers with higher IDs.
    ///
    /// If no higher-priority peer exists, this node immediately promotes itself and
    /// broadcasts `Coordinator`.
    pub fn start_election(
        &mut self,
        alive_peers: &[NodeId],
        excluded: &HashSet<NodeId>,
        now: Instant,
    ) -> Vec<BullyAction> {
        let higher: Vec<NodeId> = alive_peers
            .iter()
            .copied()
            .filter(|&id| id > self.my_id && !excluded.contains(&id))
            .collect();

        if higher.is_empty() {
            self.state = ElectionState::Idle;
            return vec![
                BullyAction::BecomeLeader,
                BullyAction::BroadcastCoordinator {
                    leader_id: self.my_id,
                },
            ];
        }

        self.state = ElectionState::WaitingForAnswers {
            deadline: now + self.answer_timeout,
        };
        higher
            .into_iter()
            .map(|to| BullyAction::SendElection { to })
            .collect()
    }

    /// Handles an incoming `Election` message from `from_id`.
    ///
    /// Per Garcia-Molina (1982), if `my_id > from_id`, reply with `Answer` and start an
    /// election of our own (if not already running one).
    pub fn on_election(
        &mut self,
        from_id: NodeId,
        alive_peers: &[NodeId],
        excluded: &HashSet<NodeId>,
        now: Instant,
    ) -> Vec<BullyAction> {
        if excluded.contains(&from_id) {
            return Vec::new();
        }
        if self.my_id > from_id {
            let mut actions = vec![BullyAction::SendAnswer { to: from_id }];
            if !self.is_in_progress() {
                actions.extend(self.start_election(alive_peers, excluded, now));
            }
            actions
        } else {
            Vec::new()
        }
    }

    /// Handles an incoming `Answer` message from a higher-priority node.
    pub fn on_answer(&mut self, from_id: NodeId, excluded: &HashSet<NodeId>, now: Instant) {
        if excluded.contains(&from_id) || from_id <= self.my_id {
            return;
        }
        if matches!(self.state, ElectionState::WaitingForAnswers { .. }) {
            self.state = ElectionState::WaitingForCoordinator {
                deadline: now + self.coordinator_timeout,
            };
        }
    }

    /// Handles an incoming `Coordinator` announcement.
    ///
    /// - If `leader_id` is excluded (e.g. marked Byzantine), ignores it and triggers election.
    /// - If `my_id > leader_id`, immediately bullies the lower-ID node with a new election.
    /// - Otherwise, recognizes `leader_id` as the active Matchmaster.
    pub fn on_coordinator(
        &mut self,
        leader_id: NodeId,
        alive_peers: &[NodeId],
        excluded: &HashSet<NodeId>,
        now: Instant,
    ) -> Vec<BullyAction> {
        if excluded.contains(&leader_id) || self.my_id > leader_id {
            return self.start_election(alive_peers, excluded, now);
        }
        self.state = ElectionState::Idle;
        vec![BullyAction::RecognizeLeader { leader_id }]
    }

    /// Advances election timers; promotes self if no higher node answered, or restarts
    /// if a higher responder failed to announce `Coordinator` in time.
    pub fn poll_timeout(
        &mut self,
        alive_peers: &[NodeId],
        excluded: &HashSet<NodeId>,
        now: Instant,
    ) -> Vec<BullyAction> {
        match self.state {
            ElectionState::Idle => Vec::new(),
            ElectionState::WaitingForAnswers { deadline } if now >= deadline => {
                self.state = ElectionState::Idle;
                vec![
                    BullyAction::BecomeLeader,
                    BullyAction::BroadcastCoordinator {
                        leader_id: self.my_id,
                    },
                ]
            }
            ElectionState::WaitingForCoordinator { deadline } if now >= deadline => {
                self.start_election(alive_peers, excluded, now)
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_or_highest_node_wins_immediately() {
        let now = Instant::now();
        let excluded = HashSet::new();
        let mut node = BullyElection::new(5);

        let actions = node.start_election(&[1, 2, 3], &excluded, now);
        assert_eq!(
            actions,
            vec![
                BullyAction::BecomeLeader,
                BullyAction::BroadcastCoordinator { leader_id: 5 },
            ]
        );
        assert!(!node.is_in_progress());
    }

    #[test]
    fn lower_node_waits_for_answer_then_restarts_if_coordinator_missing() {
        let now = Instant::now();
        let excluded = HashSet::new();
        let mut node = BullyElection::new(1);

        let actions = node.start_election(&[1, 2, 3], &excluded, now);
        assert_eq!(
            actions,
            vec![
                BullyAction::SendElection { to: 2 },
                BullyAction::SendElection { to: 3 },
            ]
        );
        assert!(node.is_in_progress());

        // Node 2 answers -> transition to WaitingForCoordinator.
        node.on_answer(2, &excluded, now + Duration::from_millis(50));
        assert!(
            node.poll_timeout(&[1, 2, 3], &excluded, now + Duration::from_millis(700))
                .is_empty()
        );

        // No Coordinator arrives before deadline -> restarts election.
        let restart = node.poll_timeout(&[1, 2, 3], &excluded, now + Duration::from_millis(1600));
        assert_eq!(
            restart,
            vec![
                BullyAction::SendElection { to: 2 },
                BullyAction::SendElection { to: 3 },
            ]
        );
    }

    #[test]
    fn higher_node_answers_election_and_bullies_lower_coordinator() {
        let now = Instant::now();
        let excluded = HashSet::new();
        let mut node3 = BullyElection::new(3);

        let actions = node3.on_election(1, &[1, 2, 3], &excluded, now);
        assert_eq!(
            actions,
            vec![
                BullyAction::SendAnswer { to: 1 },
                BullyAction::BecomeLeader,
                BullyAction::BroadcastCoordinator { leader_id: 3 },
            ]
        );

        // Lower-ID coordinator announcement triggers immediate takeover election.
        let bully_actions = node3.on_coordinator(2, &[1, 2, 3], &excluded, now);
        assert_eq!(
            bully_actions,
            vec![
                BullyAction::BecomeLeader,
                BullyAction::BroadcastCoordinator { leader_id: 3 },
            ]
        );
    }

    #[test]
    fn excluded_byzantine_leader_is_ignored_and_replaced() {
        let now = Instant::now();
        let mut excluded = HashSet::new();
        excluded.insert(3);
        let mut node2 = BullyElection::new(2);

        let actions = node2.on_coordinator(3, &[1, 2, 3], &excluded, now);
        assert_eq!(
            actions,
            vec![
                BullyAction::BecomeLeader,
                BullyAction::BroadcastCoordinator { leader_id: 2 },
            ]
        );
    }

    #[test]
    fn answer_timeout_promotes_initiator_when_higher_nodes_are_silent() {
        let now = Instant::now();
        let excluded = HashSet::new();
        let mut node2 = BullyElection::new(2);

        let actions = node2.start_election(&[1, 2, 3], &excluded, now);
        assert_eq!(actions, vec![BullyAction::SendElection { to: 3 }]);

        let win = node2.poll_timeout(&[1, 2, 3], &excluded, now + Duration::from_millis(650));
        assert_eq!(
            win,
            vec![
                BullyAction::BecomeLeader,
                BullyAction::BroadcastCoordinator { leader_id: 2 },
            ]
        );
    }
}
