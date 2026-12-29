//! Dual-layer Byzantine coordinator fault detection using Ed25519 signatures,
//! SHA-256 payload digests, and peer receipt cross-validation across the TCP ShardMesh.

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use protocol::{
    ByzantineFaultKind, ByzantineProof, EventId, NodeId, PeerReceiptCrossCheck, SequencedEvent,
    SignatureBytes, SignedEventReceipt,
};
use rand_core::OsRng;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Node cryptographic identity backed by an Ed25519 signing keypair.
#[derive(Clone)]
pub struct NodeIdentity {
    signing_key: SigningKey,
}

impl NodeIdentity {
    /// Generates a fresh random Ed25519 keypair from the OS CSPRNG.
    #[must_use]
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        Self { signing_key }
    }

    /// Creates a deterministic identity from a 32-byte seed (useful in unit tests).
    #[must_use]
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self {
            signing_key: SigningKey::from_bytes(&seed),
        }
    }

    /// Returns the raw 32-byte Ed25519 public verifying key advertised to peers.
    #[must_use]
    pub fn verifying_key_bytes(&self) -> [u8; 32] {
        self.signing_key.verifying_key().to_bytes()
    }

    /// Signs arbitrary canonical message bytes with this node's Ed25519 key.
    #[must_use]
    pub fn sign(&self, message: &[u8]) -> SignatureBytes {
        SignatureBytes(self.signing_key.sign(message).to_bytes())
    }
}

/// Computes the canonical SHA-256 digest of a [`SequencedEvent`].
#[must_use]
pub fn compute_event_digest(event: &SequencedEvent) -> [u8; 32] {
    let bytes = protocol::serialize_event_canonical(event);
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    hasher.finalize().into()
}

/// Produces an Ed25519-signed [`SignedEventReceipt`] for a sequenced event.
#[must_use]
pub fn sign_event_receipt(identity: &NodeIdentity, event: &SequencedEvent) -> SignedEventReceipt {
    let payload_digest = compute_event_digest(event);
    let signing_bytes =
        receipt_signing_bytes(event.seq, event.event_id, event.leader_id, &payload_digest);
    SignedEventReceipt {
        seq: event.seq,
        event_id: event.event_id,
        leader_id: event.leader_id,
        payload_digest,
        leader_signature: identity.sign(&signing_bytes),
    }
}

/// Verifies a leader's Ed25519 receipt signature and SHA-256 event digest.
pub fn verify_event_receipt(
    leader_key: &[u8; 32],
    event: &SequencedEvent,
    receipt: &SignedEventReceipt,
) -> Result<(), ByzantineFaultKind> {
    if receipt.seq != event.seq
        || receipt.event_id != event.event_id
        || receipt.leader_id != event.leader_id
    {
        return Err(ByzantineFaultKind::DigestMismatch);
    }

    let expected_digest = compute_event_digest(event);
    if receipt.payload_digest != expected_digest {
        return Err(ByzantineFaultKind::DigestMismatch);
    }

    verify_leader_receipt_signature(leader_key, receipt)
}

/// Signs a peer cross-check endorsement of a received Matchmaster receipt.
#[must_use]
pub fn sign_cross_check(
    identity: &NodeIdentity,
    witness_id: NodeId,
    receipt: SignedEventReceipt,
) -> PeerReceiptCrossCheck {
    let msg = cross_check_signing_bytes(witness_id, &receipt);
    PeerReceiptCrossCheck {
        receipt,
        witness_id,
        witness_signature: identity.sign(&msg),
    }
}

/// Verifies both the witness signature and the embedded leader receipt signature.
pub fn verify_cross_check(
    leader_key: &[u8; 32],
    witness_key: &[u8; 32],
    check: &PeerReceiptCrossCheck,
) -> Result<(), ByzantineFaultKind> {
    let msg = cross_check_signing_bytes(check.witness_id, &check.receipt);
    if !verify_raw_signature(witness_key, &msg, &check.witness_signature) {
        return Err(ByzantineFaultKind::InvalidSignature);
    }
    verify_leader_receipt_signature(leader_key, &check.receipt)
}

/// Signs a Byzantine accusation over `(accused_leader, kind, accuser_id)`.
#[must_use]
pub fn sign_accusation(
    identity: &NodeIdentity,
    accused_leader: NodeId,
    kind: ByzantineFaultKind,
    proof: &ByzantineProof,
    accuser_id: NodeId,
) -> SignatureBytes {
    let msg = accusation_signing_bytes(accused_leader, kind, proof, accuser_id);
    identity.sign(&msg)
}

/// Verifies an accusation's accuser signature AND its embedded cryptographic proof.
#[must_use]
pub fn verify_accusation(
    keys: &HashMap<NodeId, [u8; 32]>,
    accused_leader: NodeId,
    kind: ByzantineFaultKind,
    proof: &ByzantineProof,
    accuser_id: NodeId,
    accuser_signature: &SignatureBytes,
) -> bool {
    let Some(accuser_key) = keys.get(&accuser_id) else {
        return false;
    };
    let Some(leader_key) = keys.get(&accused_leader) else {
        return false;
    };

    let msg = accusation_signing_bytes(accused_leader, kind, proof, accuser_id);
    if !verify_raw_signature(accuser_key, &msg, accuser_signature) {
        return false;
    }

    match proof {
        ByzantineProof::Equivocation {
            receipt_a,
            receipt_b,
        } => {
            if receipt_a.leader_id != accused_leader || receipt_b.leader_id != accused_leader {
                return false;
            }
            if verify_leader_receipt_signature(leader_key, receipt_a).is_err()
                || verify_leader_receipt_signature(leader_key, receipt_b).is_err()
            {
                return false;
            }
            let same_seq_diff_digest = receipt_a.seq == receipt_b.seq
                && receipt_a.payload_digest != receipt_b.payload_digest;
            let same_event_diff_seq =
                receipt_a.event_id == receipt_b.event_id && receipt_a.seq != receipt_b.seq;
            same_seq_diff_digest || same_event_diff_seq
        }
        ByzantineProof::InvalidReceipt { event, receipt } => {
            event.leader_id == accused_leader
                && verify_event_receipt(leader_key, event, receipt).is_err()
        }
    }
}

/// Tracks signed receipts seen from Matchmasters and detects equivocation or tampering.
///
/// Receipts are keyed by `(leader_id, leader_public_key, ...)` so an honest node restarting
/// with a fresh Ed25519 identity cannot collide with pre-restart receipts, while equivocation
/// under the same keypair is still caught and cryptographically proven.
#[derive(Debug, Default)]
pub struct ByzantineDetector {
    receipts_by_seq: BTreeMap<(NodeId, [u8; 32], u64), SignedEventReceipt>,
    seq_by_event_id: HashMap<(NodeId, [u8; 32], EventId), u64>,
    excluded_leaders: HashSet<NodeId>,
}

impl ByzantineDetector {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the set of leader IDs marked as Byzantine and excluded from elections.
    #[must_use]
    pub fn excluded_leaders(&self) -> &HashSet<NodeId> {
        &self.excluded_leaders
    }

    /// Marks `leader_id` as Byzantine.
    pub fn mark_byzantine(&mut self, leader_id: NodeId) {
        self.excluded_leaders.insert(leader_id);
    }

    /// Returns `true` if `leader_id` has been flagged Byzantine.
    #[must_use]
    pub fn is_excluded(&self, leader_id: NodeId) -> bool {
        self.excluded_leaders.contains(&leader_id)
    }

    /// Validates an incoming `OrderedEvent` and its receipt against signature, digest,
    /// and previously observed receipts for the same `(leader_id, seq)` or `(leader_id, event_id)`.
    pub fn check_ordered_event(
        &mut self,
        leader_key: &[u8; 32],
        event: &SequencedEvent,
        receipt: &SignedEventReceipt,
    ) -> Result<(), Box<(ByzantineFaultKind, ByzantineProof)>> {
        if let Err(kind) = verify_event_receipt(leader_key, event, receipt) {
            return Err(Box::new((
                kind,
                ByzantineProof::InvalidReceipt {
                    event: *event,
                    receipt: *receipt,
                },
            )));
        }

        self.check_and_record_receipt(*leader_key, *receipt)
    }

    /// Validates a peer worker's cross-check receipt and checks for equivocation against
    /// locally recorded receipts from the same leader.
    pub fn check_peer_cross_check(
        &mut self,
        leader_key: &[u8; 32],
        witness_key: &[u8; 32],
        check: &PeerReceiptCrossCheck,
    ) -> Result<(), Box<(ByzantineFaultKind, ByzantineProof)>> {
        if let Err(kind) = verify_cross_check(leader_key, witness_key, check) {
            return Err(Box::new((
                kind,
                ByzantineProof::Equivocation {
                    receipt_a: check.receipt,
                    receipt_b: check.receipt,
                },
            )));
        }

        self.check_and_record_receipt(*leader_key, check.receipt)
    }

    fn check_and_record_receipt(
        &mut self,
        leader_key: [u8; 32],
        receipt: SignedEventReceipt,
    ) -> Result<(), Box<(ByzantineFaultKind, ByzantineProof)>> {
        let seq_key = (receipt.leader_id, leader_key, receipt.seq);
        if let Some(&existing) = self.receipts_by_seq.get(&seq_key)
            && existing.payload_digest != receipt.payload_digest
        {
            return Err(Box::new((
                ByzantineFaultKind::Equivocation,
                ByzantineProof::Equivocation {
                    receipt_a: existing,
                    receipt_b: receipt,
                },
            )));
        }

        let ev_key = (receipt.leader_id, leader_key, receipt.event_id);
        if let Some(&existing_seq) = self.seq_by_event_id.get(&ev_key)
            && existing_seq != receipt.seq
            && let Some(&existing) =
                self.receipts_by_seq
                    .get(&(receipt.leader_id, leader_key, existing_seq))
        {
            return Err(Box::new((
                ByzantineFaultKind::ContradictorySequence,
                ByzantineProof::Equivocation {
                    receipt_a: existing,
                    receipt_b: receipt,
                },
            )));
        }

        self.receipts_by_seq.entry(seq_key).or_insert(receipt);
        self.seq_by_event_id.entry(ev_key).or_insert(receipt.seq);
        Ok(())
    }
}

fn verify_leader_receipt_signature(
    leader_key: &[u8; 32],
    receipt: &SignedEventReceipt,
) -> Result<(), ByzantineFaultKind> {
    let msg = receipt_signing_bytes(
        receipt.seq,
        receipt.event_id,
        receipt.leader_id,
        &receipt.payload_digest,
    );
    if verify_raw_signature(leader_key, &msg, &receipt.leader_signature) {
        Ok(())
    } else {
        Err(ByzantineFaultKind::InvalidSignature)
    }
}

fn verify_raw_signature(public_key: &[u8; 32], message: &[u8], sig: &SignatureBytes) -> bool {
    let Ok(verifying) = VerifyingKey::from_bytes(public_key) else {
        return false;
    };
    let signature = Signature::from_bytes(&sig.0);
    verifying.verify(message, &signature).is_ok()
}

fn receipt_signing_bytes(
    seq: u64,
    event_id: EventId,
    leader_id: NodeId,
    digest: &[u8; 32],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(b"DS1-RECEIPT-V1");
    buf.extend_from_slice(&seq.to_le_bytes());
    buf.extend_from_slice(&event_id.origin_node.to_le_bytes());
    buf.extend_from_slice(&event_id.local_seq.to_le_bytes());
    buf.extend_from_slice(&leader_id.to_le_bytes());
    buf.extend_from_slice(digest);
    buf
}

fn cross_check_signing_bytes(witness_id: NodeId, receipt: &SignedEventReceipt) -> Vec<u8> {
    let mut buf = Vec::with_capacity(136);
    buf.extend_from_slice(b"DS1-XCHECK-V1");
    buf.extend_from_slice(&witness_id.to_le_bytes());
    buf.extend_from_slice(&receipt.seq.to_le_bytes());
    buf.extend_from_slice(&receipt.leader_id.to_le_bytes());
    buf.extend_from_slice(&receipt.payload_digest);
    buf.extend_from_slice(&receipt.leader_signature.0);
    buf
}

fn accusation_signing_bytes(
    accused_leader: NodeId,
    kind: ByzantineFaultKind,
    proof: &ByzantineProof,
    accuser_id: NodeId,
) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"DS1-ACCUSE-V1");
    buf.extend_from_slice(&accused_leader.to_le_bytes());
    buf.push(kind as u8);
    buf.extend_from_slice(&accuser_id.to_le_bytes());
    buf.extend_from_slice(&protocol::serialize_proof_canonical(proof));
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::GameEvent;

    fn sample_event(seq: u64, leader_id: NodeId, killer_id: u32, local_seq: u64) -> SequencedEvent {
        SequencedEvent {
            seq,
            event_id: EventId {
                origin_node: 1,
                local_seq,
            },
            leader_id,
            event: GameEvent::TankEliminated {
                victim_id: 9,
                killer_id,
            },
        }
    }

    #[test]
    fn valid_receipt_and_cross_check_verify_cleanly() {
        let leader = NodeIdentity::from_seed([3u8; 32]);
        let witness = NodeIdentity::from_seed([2u8; 32]);
        let ev = sample_event(1, 3, 1, 1);

        let receipt = sign_event_receipt(&leader, &ev);
        let check = sign_cross_check(&witness, 2, receipt);

        let mut det = ByzantineDetector::new();
        assert!(
            det.check_ordered_event(&leader.verifying_key_bytes(), &ev, &receipt)
                .is_ok()
        );
        assert!(
            det.check_peer_cross_check(
                &leader.verifying_key_bytes(),
                &witness.verifying_key_bytes(),
                &check
            )
            .is_ok()
        );
    }

    #[test]
    fn tampered_payload_and_forged_signature_are_rejected() {
        let leader = NodeIdentity::from_seed([3u8; 32]);
        let impostor = NodeIdentity::from_seed([9u8; 32]);
        let ev = sample_event(1, 3, 1, 1);
        let tampered = sample_event(1, 3, 2, 1);

        let receipt = sign_event_receipt(&leader, &ev);
        let forged = sign_event_receipt(&impostor, &ev);

        assert_eq!(
            verify_event_receipt(&leader.verifying_key_bytes(), &tampered, &receipt),
            Err(ByzantineFaultKind::DigestMismatch)
        );
        assert_eq!(
            verify_event_receipt(&leader.verifying_key_bytes(), &ev, &forged),
            Err(ByzantineFaultKind::InvalidSignature)
        );
    }

    #[test]
    fn equivocation_on_same_seq_and_contradictory_seq_are_detected() {
        let leader = NodeIdentity::from_seed([3u8; 32]);
        let witness = NodeIdentity::from_seed([2u8; 32]);
        let lkey = leader.verifying_key_bytes();
        let wkey = witness.verifying_key_bytes();

        let ev_a = sample_event(1, 3, 1, 1);
        let ev_b = sample_event(1, 3, 2, 2); // Different payload for same seq = 1!
        let r_a = sign_event_receipt(&leader, &ev_a);
        let r_b = sign_event_receipt(&leader, &ev_b);

        let mut det = ByzantineDetector::new();
        assert!(det.check_ordered_event(&lkey, &ev_a, &r_a).is_ok());

        let check_b = sign_cross_check(&witness, 2, r_b);
        let err = det
            .check_peer_cross_check(&lkey, &wkey, &check_b)
            .unwrap_err();
        assert_eq!(err.0, ByzantineFaultKind::Equivocation);

        let mut keys = HashMap::new();
        keys.insert(3, lkey);
        keys.insert(2, wkey);
        let sig = sign_accusation(&witness, 3, err.0, &err.1, 2);
        assert!(verify_accusation(&keys, 3, err.0, &err.1, 2, &sig));

        // Forged accusation by an attacker claiming leader equivocated with identical receipts fails.
        let fake_proof = ByzantineProof::Equivocation {
            receipt_a: r_a,
            receipt_b: r_a,
        };
        let fake_sig = sign_accusation(
            &witness,
            3,
            ByzantineFaultKind::Equivocation,
            &fake_proof,
            2,
        );
        assert!(!verify_accusation(
            &keys,
            3,
            ByzantineFaultKind::Equivocation,
            &fake_proof,
            2,
            &fake_sig
        ));

        // Contradictory sequence number for the same EventId is also caught.
        let ev_dup_slot = sample_event(2, 3, 1, 1); // Same event_id (1,1), different seq = 2!
        let r_dup = sign_event_receipt(&leader, &ev_dup_slot);
        let err2 = det
            .check_ordered_event(&lkey, &ev_dup_slot, &r_dup)
            .unwrap_err();
        assert_eq!(err2.0, ByzantineFaultKind::ContradictorySequence);

        // A cleanly restarted node with a brand-new Ed25519 key does not falsely collide
        // with pre-restart receipts stored under its old key.
        let restarted = NodeIdentity::from_seed([77u8; 32]);
        let r_restarted = sign_event_receipt(&restarted, &ev_b);
        assert!(
            det.check_ordered_event(&restarted.verifying_key_bytes(), &ev_b, &r_restarted)
                .is_ok()
        );
    }
}
