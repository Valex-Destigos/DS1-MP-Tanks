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

/// Numeric identifier for a dynamic 2D rectangular spatial region of the arena.
pub type RegionId = u32;

/// Default startup Region IDs when initializing the classic 2-shard vertical split.
pub const DEFAULT_REGION_A: RegionId = 1;
pub const DEFAULT_REGION_B: RegionId = 2;

/// Axis along which a 2D rectangular region can be split.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub enum SplitAxis {
    X,
    Y,
}

/// Live region migration directive issued by the Matchmaster to a source shard primary.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub enum RegionMigrationOp {
    Split {
        kept_region: Region,
        new_region: Region,
        target_node: NodeId,
    },
    Merge {
        absorbed_region: RegionId,
        survivor_region: Region,
        survivor_node: NodeId,
    },
    Move {
        region: Region,
        target_node: NodeId,
    },
}

/// Axis-aligned 2D rectangle representing a spatial region's authoritative bounds.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    /// Creates a new axis-aligned rectangle from top-left `(x, y)` and extent `(w, h)`.
    #[must_use]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    #[must_use]
    pub const fn min_x(self) -> f32 {
        self.x
    }

    #[must_use]
    pub fn max_x(self) -> f32 {
        self.x + self.w
    }

    #[must_use]
    pub const fn min_y(self) -> f32 {
        self.y
    }

    #[must_use]
    pub fn max_y(self) -> f32 {
        self.y + self.h
    }

    #[must_use]
    pub fn center(self) -> Vec2 {
        Vec2::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    /// Inclusive containment check used for inflated visibility/handoff bands and clamping.
    #[must_use]
    pub fn contains_inclusive(self, pos: Vec2) -> bool {
        pos.x >= self.x && pos.x <= self.max_x() && pos.y >= self.y && pos.y <= self.max_y()
    }

    /// Half-open containment `[min_x, max_x) x [min_y, max_y)` (inclusive on arena outer edges
    /// when caller passes `arena_size`) so adjacent regions partition 2D space without overlap.
    #[must_use]
    pub fn contains_partition(self, pos: Vec2, arena_size: Vec2) -> bool {
        let eps = 1e-3;
        let x_ok = pos.x >= self.x
            && (pos.x < self.max_x()
                || (self.max_x() >= arena_size.x - eps && pos.x <= self.max_x()));
        let y_ok = pos.y >= self.y
            && (pos.y < self.max_y()
                || (self.max_y() >= arena_size.y - eps && pos.y <= self.max_y()));
        x_ok && y_ok
    }

    /// Returns this rectangle expanded uniformly on all 4 sides by `margin`.
    #[must_use]
    pub fn inflated(self, margin: f32) -> Self {
        Self {
            x: self.x - margin,
            y: self.y - margin,
            w: self.w + 2.0 * margin,
            h: self.h + 2.0 * margin,
        }
    }

    /// Returns `true` if two rectangles overlap with positive area (or touch on an edge).
    #[must_use]
    pub fn overlaps_inclusive(self, other: Self) -> bool {
        self.x <= other.max_x()
            && self.max_x() >= other.x
            && self.y <= other.max_y()
            && self.max_y() >= other.y
    }

    /// Splits this rectangle along `axis` at `coord`, returning `(first_half, second_half)` if
    /// both halves have extent at least `min_extent` along `axis`.
    #[must_use]
    pub fn split_along(self, axis: SplitAxis, coord: f32, min_extent: f32) -> Option<(Self, Self)> {
        match axis {
            SplitAxis::X => {
                let left_w = coord - self.x;
                let right_w = self.max_x() - coord;
                if left_w < min_extent || right_w < min_extent {
                    return None;
                }
                Some((
                    Self::new(self.x, self.y, left_w, self.h),
                    Self::new(coord, self.y, right_w, self.h),
                ))
            }
            SplitAxis::Y => {
                let top_h = coord - self.y;
                let bot_h = self.max_y() - coord;
                if top_h < min_extent || bot_h < min_extent {
                    return None;
                }
                Some((
                    Self::new(self.x, self.y, self.w, top_h),
                    Self::new(self.x, coord, self.w, bot_h),
                ))
            }
        }
    }

    /// Returns the merged bounding rectangle if `self` and `other` share a complete matching
    /// horizontal or vertical edge (so their union is an exact rectangle with no gaps).
    #[must_use]
    pub fn merge_with(self, other: Self) -> Option<Self> {
        const EPS: f32 = 1e-3;
        // Shared vertical edge: identical Y span, touching X boundary.
        if (self.y - other.y).abs() <= EPS && (self.h - other.h).abs() <= EPS {
            if (self.max_x() - other.x).abs() <= EPS {
                return Some(Self::new(self.x, self.y, self.w + other.w, self.h));
            }
            if (other.max_x() - self.x).abs() <= EPS {
                return Some(Self::new(other.x, self.y, self.w + other.w, self.h));
            }
        }
        // Shared horizontal edge: identical X span, touching Y boundary.
        if (self.x - other.x).abs() <= EPS && (self.w - other.w).abs() <= EPS {
            if (self.max_y() - other.y).abs() <= EPS {
                return Some(Self::new(self.x, self.y, self.w, self.h + other.h));
            }
            if (other.max_y() - self.y).abs() <= EPS {
                return Some(Self::new(self.x, other.y, self.w, self.h + other.h));
            }
        }
        None
    }
}

/// Dynamic 2D rectangular spatial partition of the arena owned by a shard worker.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct Region {
    pub id: RegionId,
    pub bounds: Rect,
}

impl Region {
    #[must_use]
    pub const fn new(id: RegionId, bounds: Rect) -> Self {
        Self { id, bounds }
    }
}

/// Wire representation of a region's primary and optional backup node assignment.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct RegionAssignment {
    pub region: Region,
    pub primary: NodeId,
    pub backup: Option<NodeId>,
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
    pub initial_region: RegionId,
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
        region_id: RegionId,
    },
    RedirectShard {
        tank_id: u32,
        new_udp_addr: SocketAddr,
        region_id: RegionId,
    },
    ResumeTank {
        tank_id: u32,
        name: String,
    },
    /// Authoritative N-region 2D tiling broadcast to clients whenever cluster topology changes.
    RegionLayout {
        epoch: u64,
        regions: Vec<Region>,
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
    pub owned_regions: Vec<Region>,
    pub leader_id: Option<NodeId>,
    pub topology_epoch: u64,
    pub assignments: Vec<RegionAssignment>,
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

/// Compact authoritative region state mirrored to a backup neighbor for crash recovery.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct RegionCheckpoint {
    pub region_id: RegionId,
    pub tick: u64,
    pub tanks: Vec<TankTransferState>,
    pub bullets: Vec<BulletTransfer>,
    pub client_routes: Vec<(u32, SocketAddr)>,
    pub last_committed_event_seq: u64,
}

/// Control and replication messages exchanged over length-prefixed TCP ShardMesh streams.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub enum ShardMeshMessage {
    Hello(ClusterNodeInfo),
    GhostSync {
        source_region: RegionId,
        ghosts: Vec<TankTransferState>,
        ghost_bullets: Vec<BulletTransfer>,
    },
    HandoffTransfer {
        tank: TankTransferState,
        client_udp_addr: SocketAddr,
        target_region: RegionId,
    },
    HandoffAck {
        tank_id: u32,
        target_region: RegionId,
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
    StateCheckpoint(RegionCheckpoint),
    TopologyUpdate {
        leader_id: NodeId,
        topology_epoch: u64,
        last_committed_event_seq: u64,
        assignments: Vec<RegionAssignment>,
        powerups: Vec<PowerUpSnapshot>,
    },
    TakeoverRegion {
        region: Region,
        crashed_node: NodeId,
    },
    RegionMigrationOrder {
        op: RegionMigrationOp,
        epoch: u64,
    },
    RegionTransfer {
        region: Region,
        tanks: Vec<TankTransferState>,
        bullets: Vec<BulletTransfer>,
        client_routes: Vec<(u32, SocketAddr)>,
        epoch: u64,
    },
    RegionTransferAck {
        region_id: RegionId,
        new_owner: NodeId,
        epoch: u64,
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
                region_id: DEFAULT_REGION_A,
            },
            Packet::RegionLayout {
                epoch: 3,
                regions: vec![
                    Region::new(1, Rect::new(0.0, 0.0, 1000.0, 1400.0)),
                    Region::new(2, Rect::new(1000.0, 0.0, 1000.0, 700.0)),
                    Region::new(3, Rect::new(1000.0, 700.0, 1000.0, 700.0)),
                ],
            },
            Packet::DebugSubscribe,
            Packet::DebugShardSnap(Box::new(DebugShardSnapshot {
                node_id: 1,
                role: NodeRole::Matchmaster,
                owned_regions: vec![Region::new(
                    DEFAULT_REGION_A,
                    Rect::new(0.0, 0.0, 1000.0, 1400.0),
                )],
                leader_id: Some(1),
                topology_epoch: 1,
                assignments: vec![RegionAssignment {
                    region: Region::new(DEFAULT_REGION_A, Rect::new(0.0, 0.0, 1000.0, 1400.0)),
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
    fn test_discovery_serde_and_region_rect_helpers() {
        let node = ClusterNodeInfo {
            node_id: 7,
            role: NodeRole::Matchmaster,
            initial_region: DEFAULT_REGION_A,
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

        let arena = Rect::new(0.0, 0.0, 2000.0, 1400.0);
        let (left, right) = arena.split_along(SplitAxis::X, 1000.0, 480.0).unwrap();
        assert_eq!(left, Rect::new(0.0, 0.0, 1000.0, 1400.0));
        assert_eq!(right, Rect::new(1000.0, 0.0, 1000.0, 1400.0));
        assert_eq!(left.merge_with(right), Some(arena));
        assert!(arena.split_along(SplitAxis::X, 200.0, 480.0).is_none());

        // 2D BSP split/merge invariants: recursive X then Y splits preserve exact total area
        // and only edge-matching siblings can re-merge.
        let (r2_top, r2_bot) = right.split_along(SplitAxis::Y, 700.0, 480.0).unwrap();
        let total_area = left.w * left.h + r2_top.w * r2_top.h + r2_bot.w * r2_bot.h;
        assert!((total_area - arena.w * arena.h).abs() < 1e-2);
        assert!(left.merge_with(r2_top).is_none());
        assert!(left.merge_with(r2_bot).is_none());
        assert_eq!(r2_top.merge_with(r2_bot), Some(right));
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
            region_id: DEFAULT_REGION_B,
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

        let region_a = Region::new(DEFAULT_REGION_A, Rect::new(0.0, 0.0, 1000.0, 1400.0));
        let messages = vec![
            ShardMeshMessage::Hello(ClusterNodeInfo {
                node_id: 1,
                role: NodeRole::Worker,
                initial_region: DEFAULT_REGION_A,
                udp_addr: addr,
                tcp_addr: "127.0.0.1:26566".parse().unwrap(),
                verifying_key: [2u8; 32],
            }),
            ShardMeshMessage::GhostSync {
                source_region: DEFAULT_REGION_A,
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
                target_region: DEFAULT_REGION_B,
            },
            ShardMeshMessage::HandoffAck {
                tank_id: 99,
                target_region: DEFAULT_REGION_B,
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
            ShardMeshMessage::StateCheckpoint(RegionCheckpoint {
                region_id: DEFAULT_REGION_A,
                tick: 120,
                tanks: Vec::new(),
                bullets: Vec::new(),
                client_routes: vec![(99, "127.0.0.1:41000".parse().unwrap())],
                last_committed_event_seq: 5,
            }),
            ShardMeshMessage::TopologyUpdate {
                leader_id: 3,
                topology_epoch: 2,
                last_committed_event_seq: 5,
                assignments: vec![RegionAssignment {
                    region: region_a,
                    primary: 1,
                    backup: Some(2),
                }],
                powerups: vec![PowerUpSnapshot {
                    id: 1,
                    position: Vec2::new(600.0, 500.0),
                    kind: PowerUpKind::SpeedBoost,
                }],
            },
            ShardMeshMessage::TakeoverRegion {
                region: region_a,
                crashed_node: 1,
            },
            ShardMeshMessage::RegionMigrationOrder {
                op: RegionMigrationOp::Split {
                    kept_region: Region::new(1, Rect::new(0.0, 0.0, 1000.0, 700.0)),
                    new_region: Region::new(3, Rect::new(0.0, 700.0, 1000.0, 700.0)),
                    target_node: 4,
                },
                epoch: 3,
            },
            ShardMeshMessage::RegionTransfer {
                region: Region::new(3, Rect::new(0.0, 700.0, 1000.0, 700.0)),
                tanks: Vec::new(),
                bullets: Vec::new(),
                client_routes: vec![(99, "127.0.0.1:41000".parse().unwrap())],
                epoch: 3,
            },
            ShardMeshMessage::RegionTransferAck {
                region_id: 3,
                new_owner: 4,
                epoch: 3,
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
