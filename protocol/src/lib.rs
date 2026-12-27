use glam::Vec2;
use postcard::Error;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// Maximum UDP datagram payload buffer size shared by client, debug observer, and server.
pub const MAX_DATAGRAM_BYTES: usize = 8192;

/// Default UDP port for the shard server (matches forwarded UDP port 25565).
pub const DEFAULT_SERVER_PORT: u16 = 25565;

/// Default wildcard UDP bind address so the shard server accepts LAN and forwarded WAN traffic.
pub const DEFAULT_SERVER_BIND_ADDR: &str = "0.0.0.0:25565";

/// Default local shard server UDP endpoint for clients (used as fallback when discovery fails).
pub const DEFAULT_SERVER_ADDR: &str = "127.0.0.1:25565";

/// Default TCP port for inter-server ShardMesh connections.
pub const DEFAULT_TCP_PORT: u16 = 26565;

/// Default wildcard TCP bind address for inter-server ShardMesh traffic.
pub const DEFAULT_TCP_BIND_ADDR: &str = "0.0.0.0:26565";

/// Default IPv4 multicast group used for dynamic server and client discovery.
pub const DEFAULT_MULTICAST_ADDR: &str = "239.255.0.1";

/// Default UDP multicast port for dynamic discovery.
pub const DEFAULT_MULTICAST_PORT: u16 = 9000;

/// Globally unique numeric identifier for a cluster server node (used for Bully priority).
pub type NodeId = u64;

/// Logical spatial partition of the arena owned by a shard worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize)]
pub enum SectorId {
    SectorA,
    SectorB,
}

impl SectorId {
    /// Returns the neighboring sector across the split boundary.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::SectorA => Self::SectorB,
            Self::SectorB => Self::SectorA,
        }
    }

    /// Returns a compact human-readable label for logs and HUD display.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SectorA => "A",
            Self::SectorB => "B",
        }
    }

    /// Maps an X coordinate to the owning sector relative to `split_x`.
    #[must_use]
    pub fn from_x(x: f32, split_x: f32) -> Self {
        if x < split_x {
            Self::SectorA
        } else {
            Self::SectorB
        }
    }
}

/// Active coordination role played by a cluster node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum NodeRole {
    Worker,
    Matchmaster,
}

/// Compact serde wrapper for 64-byte Ed25519 signatures over `postcard`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignatureBytes(pub [u8; 64]);

impl Serialize for SignatureBytes {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for SignatureBytes {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct SigVisitor;

        impl<'de> serde::de::Visitor<'de> for SigVisitor {
            type Value = SignatureBytes;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a 64-byte Ed25519 signature")
            }

            fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                let arr: [u8; 64] = v
                    .try_into()
                    .map_err(|_| E::invalid_length(v.len(), &self))?;
                Ok(SignatureBytes(arr))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut arr = [0u8; 64];
                for (i, byte) in arr.iter_mut().enumerate() {
                    *byte = seq
                        .next_element()?
                        .ok_or_else(|| serde::de::Error::invalid_length(i, &self))?;
                }
                Ok(SignatureBytes(arr))
            }
        }

        deserializer.deserialize_bytes(SigVisitor)
    }
}

/// Advertised endpoint and identity metadata for a discovered cluster server.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ClusterNodeInfo {
    pub node_id: NodeId,
    pub role: NodeRole,
    pub sector: SectorId,
    pub udp_addr: SocketAddr,
    pub tcp_addr: SocketAddr,
    pub verifying_key: [u8; 32],
}

/// Identifies who originated a multicast discovery probe.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum DiscoveryRequester {
    Client,
    Server(ClusterNodeInfo),
}

/// Wire messages exchanged over UDP multicast (or unicast reply) for dynamic discovery.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum DiscoveryPacket {
    Announce(ClusterNodeInfo),
    Probe { requester: DiscoveryRequester },
    Response { nodes: Vec<ClusterNodeInfo> },
}

/// Maximum character length allowed for player name tags.
pub const MAX_PLAYER_NAME_LEN: usize = 20;

/// Sanitizes a player display name, trimming whitespace, keeping printable ASCII/alphanumeric
/// characters, clamping length to [`MAX_PLAYER_NAME_LEN`], and falling back to `Tank-<id>`.
#[must_use]
pub fn sanitize_player_name(raw: &str, fallback_id: u32) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_PLAYER_NAME_LEN)
        .collect();
    if cleaned.is_empty() {
        format!("Tank-{fallback_id}")
    } else {
        cleaned
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub enum Packet {
    Join {
        name: String,
    },
    Input(InputFrame),
    TankSnap(TankSnapshot),
    ServerSnap(ServerSnapshot),
    AssignTank {
        tank_id: u32,
        sector: SectorId,
    },
    RedirectShard {
        tank_id: u32,
        new_udp_addr: SocketAddr,
        sector: SectorId,
    },
    ResumeTank {
        tank_id: u32,
        name: String,
    },
    /// Passive read-only observer heartbeat sent by the `debug` visualizer (never spawns a tank).
    DebugSubscribe,
    /// Full per-shard telemetry snapshot streamed to passive `debug` observers.
    DebugShardSnap(Box<DebugShardSnapshot>),
}

/// Complete read-only shard state and cluster telemetry streamed to the `debug` visualizer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct DebugShardSnapshot {
    pub node_id: NodeId,
    pub role: NodeRole,
    pub owned_sectors: Vec<SectorId>,
    pub leader_id: Option<NodeId>,
    pub assignments: Vec<SectorAssignmentInfo>,
    pub tick: u64,
    pub last_committed_event_seq: u64,
    pub udp_addr: SocketAddr,
    pub tcp_addr: SocketAddr,
    pub connected_client_count: u32,
    pub connected_peer_ids: Vec<NodeId>,
    pub excluded_byzantine_leaders: Vec<NodeId>,
    pub authoritative_tanks: Vec<TankSnapshot>,
    pub ghost_tanks: Vec<TankSnapshot>,
    pub authoritative_bullets: Vec<BulletSnapshot>,
    pub ghost_bullets: Vec<BulletSnapshot>,
    pub impacts: Vec<ImpactSnapshot>,
    pub powerups: Vec<PowerUpSnapshot>,
    pub scores: Vec<(u32, u32)>,
}

/// Complete authoritative state of a tank for ghost replication and shard handoff.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct TankTransferState {
    pub id: u32,
    pub name: String,
    pub color_index: u8,
    pub pos: Vec2,
    pub hull_angle: f32,
    pub aim_angle: f32,
    pub linear_speed: f32,
    pub reversing: bool,
    pub left_tread_phase: f32,
    pub right_tread_phase: f32,
    pub fire_cooldown: f32,
    pub hp: u8,
    pub last_input: Option<InputFrame>,
}

/// Projectile state transferred when a bullet crosses a shard boundary.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct BulletTransfer {
    pub owner_id: u32,
    pub pos: Vec2,
    pub vel: Vec2,
    pub ttl: f32,
}

/// Compact authoritative sector state mirrored to a backup neighbor for crash recovery.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct SectorCheckpoint {
    pub sector: SectorId,
    pub tick: u64,
    pub tanks: Vec<TankTransferState>,
    pub bullets: Vec<BulletTransfer>,
    pub client_routes: Vec<(u32, SocketAddr)>,
    pub last_committed_event_seq: u64,
}

/// Wire representation of a sector's primary and optional backup node assignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SectorAssignmentInfo {
    pub sector: SectorId,
    pub primary: NodeId,
    pub backup: Option<NodeId>,
}

/// Control and replication messages exchanged over length-prefixed TCP ShardMesh streams.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub enum ShardMeshMessage {
    Hello(ClusterNodeInfo),
    GhostSync {
        source_sector: SectorId,
        ghosts: Vec<TankTransferState>,
        ghost_bullets: Vec<BulletTransfer>,
    },
    HandoffTransfer {
        tank: TankTransferState,
        client_udp_addr: SocketAddr,
        target_sector: SectorId,
    },
    HandoffAck {
        tank_id: u32,
        target_sector: SectorId,
        target_udp_addr: SocketAddr,
    },
    BulletTransfer(BulletTransfer),
    HeartbeatPing {
        from: NodeId,
        seq: u64,
    },
    HeartbeatPong {
        from: NodeId,
        seq: u64,
    },
    StateCheckpoint(SectorCheckpoint),
    TopologyUpdate {
        leader_id: NodeId,
        assignments: Vec<SectorAssignmentInfo>,
        powerups: Vec<PowerUpSnapshot>,
    },
    TakeoverSector {
        sector: SectorId,
        crashed_node: NodeId,
    },
    Election {
        candidate_id: NodeId,
    },
    Answer {
        responder_id: NodeId,
    },
    Coordinator {
        leader_id: NodeId,
        tcp_addr: SocketAddr,
        udp_addr: SocketAddr,
    },
    ProposeEvent {
        event_id: EventId,
        event: GameEvent,
    },
    OrderedEvent {
        event: SequencedEvent,
        receipt: SignedEventReceipt,
    },
    EventAck {
        seq: u64,
        worker_id: NodeId,
    },
    EventNack {
        missing_from_seq: u64,
        worker_id: NodeId,
    },
    ReceiptCrossCheck(PeerReceiptCrossCheck),
    ByzantineAccusation {
        accused_leader: NodeId,
        kind: ByzantineFaultKind,
        proof: ByzantineProof,
        accuser_id: NodeId,
        accuser_signature: SignatureBytes,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct InputFrame {
    pub seq: u32,
    pub move_dir: Vec2,
    pub aim_world: Vec2,
    pub shoot: bool,
}

/// Gameplay effect granted by a collectible arena power-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub enum PowerUpKind {
    SpeedBoost,
    RapidFire,
    Repair,
}

/// Compact snapshot of an active power-up pad item on the arena floor.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct PowerUpSnapshot {
    pub id: u32,
    pub position: Vec2,
    pub kind: PowerUpKind,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, Default)]
pub struct TankSnapshot {
    pub id: u32,
    pub name: String,
    pub color_index: u8,
    pub position: Vec2,
    pub rotation: f32,
    pub aim_angle: f32,
    pub hp: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct BulletSnapshot {
    pub position: Vec2,
    pub velocity: Vec2,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct ImpactSnapshot {
    pub position: Vec2,
    pub ttl: f32,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ServerSnapshot {
    pub tick: u64,
    pub tanks: Vec<TankSnapshot>,
    pub bullets: Vec<BulletSnapshot>,
    pub impacts: Vec<ImpactSnapshot>,
    pub powerups: Vec<PowerUpSnapshot>,
    pub scores: Vec<(u32, u32)>,
}

/// Globally unique identifier for a proposed game-critical event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct EventId {
    pub origin_node: NodeId,
    pub local_seq: u64,
}

/// Game-critical events requiring reliable total ordering across all shard workers.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub enum GameEvent {
    TankEliminated {
        victim_id: u32,
        killer_id: u32,
    },
    PowerUpSpawned {
        powerup_id: u32,
        position: Vec2,
        kind: PowerUpKind,
    },
    PowerUpCollected {
        powerup_id: u32,
        tank_id: u32,
        kind: PowerUpKind,
    },
    MatchStateChanged {
        active: bool,
    },
}

/// Totally ordered event stamped by the Matchmaster sequencer with monotonic `seq`.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct SequencedEvent {
    pub seq: u64,
    pub event_id: EventId,
    pub leader_id: NodeId,
    pub event: GameEvent,
}

/// Cryptographically signed receipt committing the Matchmaster to `(seq, event_id, payload_digest)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SignedEventReceipt {
    pub seq: u64,
    pub event_id: EventId,
    pub leader_id: NodeId,
    pub payload_digest: [u8; 32],
    pub leader_signature: SignatureBytes,
}

/// Specific Byzantine anomaly detected on the Matchmaster's coordination log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum ByzantineFaultKind {
    InvalidSignature,
    DigestMismatch,
    Equivocation,
    ContradictorySequence,
}

/// Verifiable cryptographic evidence backing a [`ShardMeshMessage::ByzantineAccusation`].
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub enum ByzantineProof {
    Equivocation {
        receipt_a: SignedEventReceipt,
        receipt_b: SignedEventReceipt,
    },
    InvalidReceipt {
        event: SequencedEvent,
        receipt: SignedEventReceipt,
    },
}

/// Witness-signed copy of a Matchmaster receipt exchanged among workers for cross-validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct PeerReceiptCrossCheck {
    pub receipt: SignedEventReceipt,
    pub witness_id: NodeId,
    pub witness_signature: SignatureBytes,
}

pub fn serialize_packet(packet: &Packet) -> Result<Vec<u8>, Error> {
    postcard::to_allocvec(packet)
}

pub fn deserialize_packet(bytes: &[u8]) -> Result<Packet, Error> {
    postcard::from_bytes(bytes)
}

/// Serializes a [`DiscoveryPacket`] for UDP multicast or unicast transport.
pub fn serialize_discovery(packet: &DiscoveryPacket) -> Result<Vec<u8>, Error> {
    postcard::to_allocvec(packet)
}

/// Deserializes a [`DiscoveryPacket`] received over UDP.
pub fn deserialize_discovery(bytes: &[u8]) -> Result<DiscoveryPacket, Error> {
    postcard::from_bytes(bytes)
}

/// Serializes a [`ShardMeshMessage`] for length-prefixed TCP framing.
pub fn serialize_mesh_message(msg: &ShardMeshMessage) -> Result<Vec<u8>, Error> {
    postcard::to_allocvec(msg)
}

/// Deserializes a [`ShardMeshMessage`] received over TCP.
pub fn deserialize_mesh_message(bytes: &[u8]) -> Result<ShardMeshMessage, Error> {
    postcard::from_bytes(bytes)
}

/// Canonical binary encoding of a [`SequencedEvent`] for SHA-256 digesting.
#[must_use]
pub fn serialize_event_canonical(event: &SequencedEvent) -> Vec<u8> {
    postcard::to_allocvec(event).expect("SequencedEvent serialization cannot fail")
}

/// Canonical binary encoding of a [`ByzantineProof`] for accusation signing.
#[must_use]
pub fn serialize_proof_canonical(proof: &ByzantineProof) -> Vec<u8> {
    postcard::to_allocvec(proof).expect("ByzantineProof serialization cannot fail")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> Vec<Packet> {
        let frame = InputFrame {
            seq: 1,
            move_dir: Vec2::new(1.0, 3.0),
            aim_world: Vec2::new(500.0, 250.0),
            shoot: true,
        };

        let tank1_snap = TankSnapshot {
            id: 420,
            name: "Alpha".to_owned(),
            color_index: 0,
            position: Vec2::new(345.67, 111.222),
            rotation: 0.69,
            aim_angle: 1.25,
            hp: 100,
        };

        let tank2_snap = TankSnapshot {
            id: 69,
            name: "Bravo".to_owned(),
            color_index: 1,
            position: Vec2::new(1340.344, 12.432),
            rotation: 0.333,
            aim_angle: -0.5,
            hp: 66,
        };

        let server_snap = ServerSnapshot {
            tick: 1000,
            tanks: vec![tank1_snap.clone(), tank2_snap.clone()],
            bullets: vec![BulletSnapshot {
                position: Vec2::new(400.0, 200.0),
                velocity: Vec2::new(750.0, 0.0),
            }],
            impacts: vec![ImpactSnapshot {
                position: Vec2::new(510.0, 305.0),
                ttl: 0.15,
            }],
            powerups: vec![PowerUpSnapshot {
                id: 1,
                position: Vec2::new(1000.0, 700.0),
                kind: PowerUpKind::Repair,
            }],
            scores: vec![(420, 2), (69, 1)],
        };

        vec![
            Packet::Join {
                name: "Alpha".to_owned(),
            },
            Packet::Input(frame),
            Packet::TankSnap(tank1_snap),
            Packet::TankSnap(tank2_snap),
            Packet::ServerSnap(server_snap),
            Packet::AssignTank {
                tank_id: 420,
                sector: SectorId::SectorA,
            },
            Packet::DebugSubscribe,
            Packet::DebugShardSnap(Box::new(DebugShardSnapshot {
                node_id: 1,
                role: NodeRole::Matchmaster,
                owned_sectors: vec![SectorId::SectorA],
                leader_id: Some(1),
                assignments: vec![SectorAssignmentInfo {
                    sector: SectorId::SectorA,
                    primary: 1,
                    backup: Some(2),
                }],
                tick: 1000,
                last_committed_event_seq: 12,
                udp_addr: "127.0.0.1:25565".parse().unwrap(),
                tcp_addr: "127.0.0.1:26565".parse().unwrap(),
                connected_client_count: 2,
                connected_peer_ids: vec![2],
                excluded_byzantine_leaders: vec![9],
                authoritative_tanks: vec![],
                ghost_tanks: vec![],
                authoritative_bullets: vec![],
                ghost_bullets: vec![],
                impacts: vec![],
                powerups: vec![],
                scores: vec![(420, 2)],
            })),
        ]
    }

    #[test]
    fn test_serde() {
        let packets = setup();

        for packet in packets {
            let serialized = serialize_packet(&packet)
                .unwrap_or_else(|e| panic!("Serialization failed with following error: {}", e));
            let roundtrip_packet = deserialize_packet(&serialized)
                .unwrap_or_else(|e| panic!("Deserialization failed with following error: {}", e));

            assert_eq!(packet, roundtrip_packet);
        }
    }

    #[test]
    fn test_discovery_serde_and_sector_helpers() {
        let node = ClusterNodeInfo {
            node_id: 7,
            role: NodeRole::Matchmaster,
            sector: SectorId::SectorA,
            udp_addr: "192.168.1.10:25565".parse().unwrap(),
            tcp_addr: "192.168.1.10:26565".parse().unwrap(),
            verifying_key: [1u8; 32],
        };

        let packets = vec![
            DiscoveryPacket::Announce(node.clone()),
            DiscoveryPacket::Probe {
                requester: DiscoveryRequester::Client,
            },
            DiscoveryPacket::Probe {
                requester: DiscoveryRequester::Server(node.clone()),
            },
            DiscoveryPacket::Response {
                nodes: vec![node.clone()],
            },
        ];

        for pkt in packets {
            let bytes = serialize_discovery(&pkt).expect("discovery serialize failed");
            let decoded = deserialize_discovery(&bytes).expect("discovery deserialize failed");
            assert_eq!(pkt, decoded);
        }

        assert_eq!(SectorId::SectorA.other(), SectorId::SectorB);
        assert_eq!(SectorId::SectorB.other(), SectorId::SectorA);
        assert_eq!(SectorId::from_x(999.0, 1000.0), SectorId::SectorA);
        assert_eq!(SectorId::from_x(1000.0, 1000.0), SectorId::SectorB);
    }

    #[test]
    fn sanitize_player_name_trims_clamps_and_falls_back() {
        assert_eq!(sanitize_player_name("  Ace  ", 3), "Ace");
        assert_eq!(sanitize_player_name("   ", 7), "Tank-7");
        assert_eq!(sanitize_player_name("\n\t", 2), "Tank-2");
        let long = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        assert_eq!(sanitize_player_name(long, 1).len(), MAX_PLAYER_NAME_LEN);
    }

    #[test]
    fn test_mesh_message_and_redirect_serde() {
        let addr: SocketAddr = "127.0.0.1:25566".parse().unwrap();
        let redirect = Packet::RedirectShard {
            tank_id: 99,
            new_udp_addr: addr,
            sector: SectorId::SectorB,
        };
        let bytes = serialize_packet(&redirect).unwrap();
        assert_eq!(deserialize_packet(&bytes).unwrap(), redirect);

        let resume = Packet::ResumeTank {
            tank_id: 99,
            name: "Valkyrie".to_owned(),
        };
        let bytes = serialize_packet(&resume).unwrap();
        assert_eq!(deserialize_packet(&bytes).unwrap(), resume);

        let transfer = TankTransferState {
            id: 99,
            name: "Valkyrie".to_owned(),
            color_index: 3,
            pos: Vec2::new(1125.0, 700.0),
            hull_angle: 0.25,
            aim_angle: 0.5,
            linear_speed: 200.0,
            reversing: false,
            left_tread_phase: 1.0,
            right_tread_phase: 2.0,
            fire_cooldown: 0.1,
            hp: 100,
            last_input: Some(InputFrame {
                seq: 12,
                move_dir: Vec2::X,
                aim_world: Vec2::new(1300.0, 700.0),
                shoot: false,
            }),
        };

        let messages = vec![
            ShardMeshMessage::Hello(ClusterNodeInfo {
                node_id: 1,
                role: NodeRole::Worker,
                sector: SectorId::SectorA,
                udp_addr: addr,
                tcp_addr: "127.0.0.1:26566".parse().unwrap(),
                verifying_key: [2u8; 32],
            }),
            ShardMeshMessage::GhostSync {
                source_sector: SectorId::SectorA,
                ghosts: vec![transfer.clone()],
                ghost_bullets: vec![BulletTransfer {
                    owner_id: 99,
                    pos: Vec2::new(980.0, 500.0),
                    vel: Vec2::new(750.0, 0.0),
                    ttl: 1.2,
                }],
            },
            ShardMeshMessage::HandoffTransfer {
                tank: transfer,
                client_udp_addr: "127.0.0.1:41000".parse().unwrap(),
                target_sector: SectorId::SectorB,
            },
            ShardMeshMessage::HandoffAck {
                tank_id: 99,
                target_sector: SectorId::SectorB,
                target_udp_addr: addr,
            },
            ShardMeshMessage::BulletTransfer(BulletTransfer {
                owner_id: 99,
                pos: Vec2::new(1002.0, 500.0),
                vel: Vec2::new(750.0, 0.0),
                ttl: 1.5,
            }),
            ShardMeshMessage::HeartbeatPing { from: 1, seq: 42 },
            ShardMeshMessage::HeartbeatPong { from: 2, seq: 42 },
            ShardMeshMessage::StateCheckpoint(SectorCheckpoint {
                sector: SectorId::SectorA,
                tick: 120,
                tanks: Vec::new(),
                bullets: Vec::new(),
                client_routes: vec![(99, "127.0.0.1:41000".parse().unwrap())],
                last_committed_event_seq: 5,
            }),
            ShardMeshMessage::TopologyUpdate {
                leader_id: 3,
                assignments: vec![SectorAssignmentInfo {
                    sector: SectorId::SectorA,
                    primary: 1,
                    backup: Some(2),
                }],
                powerups: vec![PowerUpSnapshot {
                    id: 1,
                    position: Vec2::new(600.0, 500.0),
                    kind: PowerUpKind::SpeedBoost,
                }],
            },
            ShardMeshMessage::TakeoverSector {
                sector: SectorId::SectorA,
                crashed_node: 1,
            },
            ShardMeshMessage::Election { candidate_id: 2 },
            ShardMeshMessage::Answer { responder_id: 3 },
            ShardMeshMessage::Coordinator {
                leader_id: 3,
                tcp_addr: "127.0.0.1:26565".parse().unwrap(),
                udp_addr: "127.0.0.1:25565".parse().unwrap(),
            },
            ShardMeshMessage::ProposeEvent {
                event_id: EventId {
                    origin_node: 1,
                    local_seq: 4,
                },
                event: GameEvent::TankEliminated {
                    victim_id: 2,
                    killer_id: 1,
                },
            },
            ShardMeshMessage::OrderedEvent {
                event: SequencedEvent {
                    seq: 7,
                    event_id: EventId {
                        origin_node: 1,
                        local_seq: 4,
                    },
                    leader_id: 3,
                    event: GameEvent::PowerUpCollected {
                        powerup_id: 1,
                        tank_id: 2,
                        kind: PowerUpKind::SpeedBoost,
                    },
                },
                receipt: SignedEventReceipt {
                    seq: 7,
                    event_id: EventId {
                        origin_node: 1,
                        local_seq: 4,
                    },
                    leader_id: 3,
                    payload_digest: [9u8; 32],
                    leader_signature: SignatureBytes([7u8; 64]),
                },
            },
            ShardMeshMessage::EventAck {
                seq: 7,
                worker_id: 2,
            },
            ShardMeshMessage::EventNack {
                missing_from_seq: 5,
                worker_id: 2,
            },
            ShardMeshMessage::ReceiptCrossCheck(PeerReceiptCrossCheck {
                receipt: SignedEventReceipt {
                    seq: 7,
                    event_id: EventId {
                        origin_node: 1,
                        local_seq: 4,
                    },
                    leader_id: 3,
                    payload_digest: [9u8; 32],
                    leader_signature: SignatureBytes([7u8; 64]),
                },
                witness_id: 2,
                witness_signature: SignatureBytes([5u8; 64]),
            }),
            ShardMeshMessage::ByzantineAccusation {
                accused_leader: 3,
                kind: ByzantineFaultKind::Equivocation,
                proof: ByzantineProof::Equivocation {
                    receipt_a: SignedEventReceipt {
                        seq: 7,
                        event_id: EventId {
                            origin_node: 1,
                            local_seq: 4,
                        },
                        leader_id: 3,
                        payload_digest: [9u8; 32],
                        leader_signature: SignatureBytes([7u8; 64]),
                    },
                    receipt_b: SignedEventReceipt {
                        seq: 7,
                        event_id: EventId {
                            origin_node: 1,
                            local_seq: 4,
                        },
                        leader_id: 3,
                        payload_digest: [8u8; 32],
                        leader_signature: SignatureBytes([6u8; 64]),
                    },
                },
                accuser_id: 1,
                accuser_signature: SignatureBytes([4u8; 64]),
            },
        ];

        for msg in messages {
            let encoded = serialize_mesh_message(&msg).unwrap();
            let decoded = deserialize_mesh_message(&encoded).unwrap();
            assert_eq!(msg, decoded);
        }
    }
}
