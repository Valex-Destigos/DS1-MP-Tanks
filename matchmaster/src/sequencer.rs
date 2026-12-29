//! Sequencer-based reliable total-order multicast (Coulouris/Aiello, Lecture 10).
//!
//! - [`TotalOrderSequencer`] runs on the Matchmaster, assigning strictly monotonic
//!   sequence numbers (`s_g`), keeping a history buffer for NACK catch-up, and
//!   tracking per-worker TCP acknowledgments with timeout-driven retransmission.
//! - [`EventHoldbackQueue`] runs on every shard worker, buffering out-of-order
//!   events until `seq == r_g + 1` so all workers deliver events deterministically
//!   in identical sequence order without gaps or duplicates.

use protocol::{EventId, GameEvent, NodeId, SequencedEvent};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct PendingAck {
    unacked: HashSet<NodeId>,
    last_sent: Instant,
}

/// Matchmaster-side total-order sequencer with history buffer and reliable ack tracking.
#[derive(Debug)]
pub struct TotalOrderSequencer {
    leader_id: NodeId,
    next_seq: u64,
    seen_event_ids: HashMap<EventId, u64>,
    history: BTreeMap<u64, SequencedEvent>,
    pending_acks: BTreeMap<u64, PendingAck>,
}

impl TotalOrderSequencer {
    /// Creates a sequencer starting at sequence number `1`.
    #[must_use]
    pub fn new(leader_id: NodeId) -> Self {
        Self::with_starting_seq(leader_id, 1)
    }

    /// Creates a sequencer resuming from `starting_seq` (used after Bully failover).
    #[must_use]
    pub fn with_starting_seq(leader_id: NodeId, starting_seq: u64) -> Self {
        Self {
            leader_id,
            next_seq: starting_seq.max(1),
            seen_event_ids: HashMap::new(),
            history: BTreeMap::new(),
            pending_acks: BTreeMap::new(),
        }
    }

    /// Updates the leader ID if this node takes over sequencing after an election.
    pub fn reset_for_leader(&mut self, leader_id: NodeId, min_next_seq: u64) {
        self.leader_id = leader_id;
        self.next_seq = self.next_seq.max(min_next_seq.max(1));
    }

    /// Assigns the next monotonic sequence ID to `(event_id, event)`.
    ///
    /// If `event_id` was already sequenced (e.g. proposal retry), returns the existing
    /// [`SequencedEvent`] without burning a new sequence slot.
    pub fn sequence_event(
        &mut self,
        event_id: EventId,
        event: GameEvent,
        recipients: &[NodeId],
        now: Instant,
    ) -> SequencedEvent {
        if let Some(&existing_seq) = self.seen_event_ids.get(&event_id)
            && let Some(&existing) = self.history.get(&existing_seq)
        {
            return existing;
        }

        let seq = self.next_seq;
        self.next_seq += 1;

        let sequenced = SequencedEvent {
            seq,
            event_id,
            leader_id: self.leader_id,
            event,
        };
        self.seen_event_ids.insert(event_id, seq);
        self.history.insert(seq, sequenced);

        let unacked: HashSet<NodeId> = recipients.iter().copied().collect();
        if !unacked.is_empty() {
            self.pending_acks.insert(
                seq,
                PendingAck {
                    unacked,
                    last_sent: now,
                },
            );
        }

        sequenced
    }

    /// Records a worker's TCP acknowledgment for sequence slot `seq`.
    pub fn record_ack(&mut self, seq: u64, worker_id: NodeId) {
        if let Some(pending) = self.pending_acks.get_mut(&seq) {
            pending.unacked.remove(&worker_id);
            if pending.unacked.is_empty() {
                self.pending_acks.remove(&seq);
            }
        }
    }

    /// Removes a crashed worker from pending ack sets so it cannot stall retransmissions.
    pub fn remove_worker(&mut self, worker_id: NodeId) {
        self.pending_acks.retain(|_, pending| {
            pending.unacked.remove(&worker_id);
            !pending.unacked.is_empty()
        });
    }

    /// Returns all `(worker_id, event)` pairs whose acknowledgment is overdue by `interval`.
    pub fn due_retransmissions(
        &mut self,
        now: Instant,
        interval: Duration,
    ) -> Vec<(NodeId, SequencedEvent)> {
        let mut retries = Vec::new();
        for (&seq, pending) in &mut self.pending_acks {
            if now.saturating_duration_since(pending.last_sent) >= interval
                && let Some(&event) = self.history.get(&seq)
            {
                pending.last_sent = now;
                for &worker_id in &pending.unacked {
                    retries.push((worker_id, event));
                }
            }
        }
        retries
    }

    /// Returns all buffered events with sequence ID `>= from_seq` for NACK catch-up.
    #[must_use]
    pub fn events_from(&self, from_seq: u64) -> Vec<SequencedEvent> {
        self.history.range(from_seq..).map(|(_, &ev)| ev).collect()
    }

    /// Returns the next sequence number that will be assigned.
    #[must_use]
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Returns the count of sequence slots still awaiting at least one worker ack.
    #[must_use]
    pub fn pending_ack_count(&self) -> usize {
        self.pending_acks.len()
    }
}

/// Output produced when a worker processes an incoming [`SequencedEvent`].
#[derive(Clone, Debug, PartialEq)]
pub struct HoldbackResult {
    /// Events ready to be applied immediately in strictly increasing `seq` order.
    pub delivered: Vec<SequencedEvent>,
    /// If a gap was detected, the lowest missing sequence number to NACK.
    pub missing_from: Option<u64>,
}

/// Worker-side hold-back queue ensuring gap-free, duplicate-free total-order delivery.
#[derive(Debug)]
pub struct EventHoldbackQueue {
    next_expected_seq: u64,
    holdback: BTreeMap<u64, SequencedEvent>,
    committed: Vec<SequencedEvent>,
}

impl Default for EventHoldbackQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl EventHoldbackQueue {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_expected_seq: 1,
            holdback: BTreeMap::new(),
            committed: Vec::new(),
        }
    }

    /// Inserts `event` into the hold-back queue and drains any contiguous ready prefix.
    pub fn receive(&mut self, event: SequencedEvent) -> HoldbackResult {
        if event.seq < self.next_expected_seq {
            // Duplicate or already-delivered event.
            return HoldbackResult {
                delivered: Vec::new(),
                missing_from: None,
            };
        }

        if event.seq > self.next_expected_seq {
            self.holdback.entry(event.seq).or_insert(event);
            return HoldbackResult {
                delivered: Vec::new(),
                missing_from: Some(self.next_expected_seq),
            };
        }

        let mut delivered = Vec::new();
        self.holdback.insert(event.seq, event);
        while let Some(ready) = self.holdback.remove(&self.next_expected_seq) {
            self.committed.push(ready);
            delivered.push(ready);
            self.next_expected_seq += 1;
        }

        HoldbackResult {
            delivered,
            missing_from: None,
        }
    }

    /// Advances the delivered watermark to at least `committed_seq` (used when a restarted
    /// node joins an active cluster via `TopologyUpdate` so it never re-issues old `seq` IDs).
    pub fn advance_delivered_to(&mut self, committed_seq: u64) {
        let target_next = committed_seq.saturating_add(1);
        if target_next > self.next_expected_seq {
            self.next_expected_seq = target_next;
            self.holdback
                .retain(|&seq, _| seq >= self.next_expected_seq);
        }
    }

    /// Returns the last contiguous delivered sequence number (`0` before any event).
    #[must_use]
    pub fn last_delivered_seq(&self) -> u64 {
        self.next_expected_seq - 1
    }

    /// Returns committed events strictly after `since_seq` for checkpoint replay.
    #[must_use]
    pub fn committed_after(&self, since_seq: u64) -> Vec<SequencedEvent> {
        self.committed
            .iter()
            .copied()
            .filter(|ev| ev.seq > since_seq)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elim(origin: NodeId, local_seq: u64, victim: u32, killer: u32) -> (EventId, GameEvent) {
        (
            EventId {
                origin_node: origin,
                local_seq,
            },
            GameEvent::TankEliminated {
                victim_id: victim,
                killer_id: killer,
            },
        )
    }

    #[test]
    fn sequencer_assigns_monotonic_ids_and_deduplicates_retries() {
        let now = Instant::now();
        let mut seq = TotalOrderSequencer::new(3);
        let (id1, ev1) = elim(1, 1, 2, 1);
        let (id2, ev2) = elim(2, 1, 1, 2);

        let s1 = seq.sequence_event(id1, ev1, &[1, 2], now);
        let s1_dup = seq.sequence_event(id1, ev1, &[1, 2], now);
        let s2 = seq.sequence_event(id2, ev2, &[1, 2], now);

        assert_eq!(s1.seq, 1);
        assert_eq!(s1_dup.seq, 1);
        assert_eq!(s2.seq, 2);
        assert_eq!(seq.next_seq(), 3);
    }

    #[test]
    fn holdback_queue_buffers_out_of_order_and_drops_duplicates() {
        let now = Instant::now();
        let mut seq = TotalOrderSequencer::new(3);
        let e1 = seq.sequence_event(elim(1, 1, 2, 1).0, elim(1, 1, 2, 1).1, &[1], now);
        let e2 = seq.sequence_event(elim(1, 2, 3, 1).0, elim(1, 2, 3, 1).1, &[1], now);
        let e3 = seq.sequence_event(elim(2, 1, 1, 2).0, elim(2, 1, 1, 2).1, &[1], now);

        let mut q = EventHoldbackQueue::new();

        // Deliver 3, then 2 -> both held back with missing_from = 1.
        let r3 = q.receive(e3);
        assert!(r3.delivered.is_empty());
        assert_eq!(r3.missing_from, Some(1));

        let r2 = q.receive(e2);
        assert!(r2.delivered.is_empty());
        assert_eq!(r2.missing_from, Some(1));

        // Duplicate 3 still held back without error.
        assert!(q.receive(e3).delivered.is_empty());

        // Deliver 1 -> releases 1, 2, 3 in exact monotonic order!
        let r1 = q.receive(e1);
        assert_eq!(r1.missing_from, None);
        let delivered_seqs: Vec<u64> = r1.delivered.iter().map(|e| e.seq).collect();
        assert_eq!(delivered_seqs, vec![1, 2, 3]);
        assert_eq!(q.last_delivered_seq(), 3);

        // Duplicate 1 is ignored.
        assert!(q.receive(e1).delivered.is_empty());
        assert_eq!(q.committed_after(1).len(), 2);
    }

    #[test]
    fn missing_ack_triggers_retransmission_and_nack_catches_up() {
        let start = Instant::now();
        let mut seq = TotalOrderSequencer::new(3);
        let (id1, ev1) = elim(1, 1, 2, 1);
        let s1 = seq.sequence_event(id1, ev1, &[1, 2], start);

        // Worker 1 acks; worker 2 stays silent.
        seq.record_ack(s1.seq, 1);
        assert_eq!(seq.pending_ack_count(), 1);

        // Before interval expires, no retry.
        assert!(
            seq.due_retransmissions(
                start + Duration::from_millis(100),
                Duration::from_millis(200)
            )
            .is_empty()
        );

        // After 200 ms, only worker 2 gets retransmitted.
        let retries = seq.due_retransmissions(
            start + Duration::from_millis(200),
            Duration::from_millis(200),
        );
        assert_eq!(retries, vec![(2, s1)]);

        // Worker 2 finally acks -> pending cleared.
        seq.record_ack(s1.seq, 2);
        assert_eq!(seq.pending_ack_count(), 0);
        assert_eq!(seq.events_from(1), vec![s1]);
    }
}
