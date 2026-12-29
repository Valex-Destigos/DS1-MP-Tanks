//! Authoritative UDP shard server event loop, TCP ShardMesh coordination, and handoffs.

use crate::admin::{self, AdminCommand};
use crate::config::net;
use crate::discovery::ClusterDirectory;
use crate::mesh::{MeshEvent, ShardMeshHandle};
use crate::session::ClientRegistry;
use matchmaster::byzantine;
use matchmaster::config::{
    checkpoint as cp_cfg, election as election_cfg, health as health_cfg, sequencer as seq_cfg,
};
use matchmaster::{
    BullyAction, BullyElection, ByzantineDetector, CheckpointStore, ClusterMembership,
    EventHoldbackQueue, HeartbeatTracker, MergePlan, MovePlan, NodeIdentity, SplitPlan,
    TotalOrderSequencer,
};
use protocol::{
    ByzantineFaultKind, ByzantineProof, ClusterNodeInfo, DEFAULT_REGION_A, DebugShardSnapshot,
    EventId, GameEvent, InputFrame, NodeId, NodeRole, Packet, PeerReceiptCrossCheck, Region,
    RegionCheckpoint, RegionId, RegionMigrationOp, SequencedEvent, ShardMeshMessage,
    SignedEventReceipt, SplitAxis, TankTransferState,
};
use simulation::{World, sector};
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::{RwLock, mpsc};
use tokio::time::{self, MissedTickBehavior};

/// Recently handed-off client redirect retained briefly to survive UDP packet loss.
struct RedirectRecord {
    tank_id: u32,
    new_udp_addr: SocketAddr,
    region_id: RegionId,
    expires_at: Instant,
}

/// In-flight region migration orchestrated by the Matchmaster awaiting `RegionTransferAck`.
#[derive(Clone, Copy, Debug)]
enum PendingMigration {
    Split(SplitPlan),
    Merge(MergePlan),
    Move(MovePlan),
}

impl PendingMigration {
    fn matches_ack(&self, region_id: RegionId, new_owner: NodeId, epoch: u64) -> bool {
        match self {
            Self::Split(p) => {
                p.new_region.id == region_id && p.target_node == new_owner && p.next_epoch == epoch
            }
            Self::Merge(p) => {
                p.survivor_region.id == region_id
                    && p.survivor_node == new_owner
                    && p.next_epoch == epoch
            }
            Self::Move(p) => {
                p.region.id == region_id && p.target_node == new_owner && p.next_epoch == epoch
            }
        }
    }

    fn involves(&self, node_id: NodeId) -> bool {
        match self {
            Self::Split(p) => p.source_node == node_id || p.target_node == node_id,
            Self::Merge(p) => p.absorbed_node == node_id || p.survivor_node == node_id,
            Self::Move(p) => p.source_node == node_id || p.target_node == node_id,
        }
    }
}

/// Optional fault-injection mode for testing Byzantine coordinator detection.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ByzantineFaultMode {
    None,
    EquivocateOnSeq(u64),
}

/// Multi-shard-capable authoritative UDP game server node.
pub struct ShardServer {
    socket: UdpSocket,
    world: World,
    clients: ClientRegistry,
    buf: [u8; net::RECV_BUF_SIZE],
    client_timeout: Duration,
    self_info: Arc<RwLock<ClusterNodeInfo>>,
    directory: ClusterDirectory,
    mesh: ShardMeshHandle,
    mesh_rx: mpsc::UnboundedReceiver<MeshEvent>,
    owned_regions: HashSet<RegionId>,
    /// Tracks which region each authoritative tank currently belongs to (for hysteresis handoff).
    tank_regions: HashMap<u32, RegionId>,
    /// Tanks imported via TCP handoff awaiting their client's first UDP packet on this shard.
    pending_clients: HashMap<u32, SocketAddr>,
    /// Recently redirected clients so retransmitted UDP frames still receive `RedirectShard`.
    recent_redirects: HashMap<SocketAddr, RedirectRecord>,
    /// Recently handed-off tank IDs protected as bridge ghosts until expiry or neighbor sync.
    bridge_ghosts: HashMap<u32, Instant>,
    /// Buffered `ResumeTank` packets arriving before the matching TCP `HandoffTransfer`.
    early_resumes: HashMap<u32, (SocketAddr, String, Instant)>,
    /// Passive read-only `debug` visualizer subscribers receiving full shard telemetry snapshots.
    debug_subscribers: HashMap<SocketAddr, Instant>,
    /// Tracks `(owned_region, neighbor_region)` pairs that sent non-empty ghosts last tick so clears are sent once.
    had_ghosts_in_overlap: HashSet<(RegionId, RegionId)>,
    /// Cluster membership table, primary/backup assignments, and known leader.
    membership: ClusterMembership,
    /// Bidirectional TCP heartbeat failure detector (500 ms ping / 1500 ms crash threshold).
    health: HeartbeatTracker,
    /// Latest state checkpoints mirrored from neighbor sectors for failover recovery.
    checkpoints: CheckpointStore,
    /// Tracks whether the worker currently suspects its Matchmaster has crashed.
    leader_suspected: Option<NodeId>,
    /// Latest committed event sequence number included in checkpoints.
    last_committed_event_seq: u64,
    /// Garcia-Molina Bully leader election state machine.
    bully: BullyElection,
    /// Nodes excluded from leadership (e.g. detected Byzantine coordinators).
    excluded_leaders: HashSet<NodeId>,
    /// Earliest time to trigger an initial election if no leader has been discovered yet.
    initial_election_at: Option<Instant>,
    /// Matchmaster-side total-order event sequencer with history buffer and ack tracking.
    sequencer: TotalOrderSequencer,
    /// Worker-side hold-back queue ensuring gap-free sequential event delivery.
    holdback: EventHoldbackQueue,
    /// Monotonic local sequence counter for minting globally unique [`EventId`]s.
    next_local_event_seq: u64,
    /// Ed25519 identity used to sign event receipts, cross-checks, and accusations.
    identity: NodeIdentity,
    /// Known Ed25519 public verifying keys indexed by [`NodeId`].
    peer_keys: HashMap<NodeId, [u8; 32]>,
    /// Dual-layer Byzantine coordinator fault detector.
    byzantine: ByzantineDetector,
    /// Sequenced events awaiting peer receipt cross-check confirmation before applying.
    pending_cross_checks: HashMap<(NodeId, u64), (SequencedEvent, SignedEventReceipt)>,
    /// Live split/merge/move migration awaiting `RegionTransferAck` on the Matchmaster.
    pending_migration: Option<PendingMigration>,
    /// Whether the Matchmaster should continue automatic even-load rebalancing after topology changes.
    rebalance_needed: bool,
    /// Round-robin cursor used to spread newly joining clients evenly across active regions/shards.
    next_join_region_cursor: usize,
    /// Fault-injection hook (compiled only in unit/integration tests).
    #[cfg(test)]
    fault_mode: ByzantineFaultMode,
}

impl ShardServer {
    /// Creates a shard server bound to `udp_bind_addr` wired to its TCP ShardMesh and discovery directory.
    pub async fn bind(
        udp_bind_addr: &str,
        self_info: Arc<RwLock<ClusterNodeInfo>>,
        directory: ClusterDirectory,
        mesh: ShardMeshHandle,
        mesh_rx: mpsc::UnboundedReceiver<MeshEvent>,
        identity: NodeIdentity,
    ) -> io::Result<Self> {
        let socket = UdpSocket::bind(udp_bind_addr).await?;
        let info = self_info.read().await.clone();
        println!(
            "Shard node #{} (region #{}) UDP listening on {udp_bind_addr}",
            info.node_id, info.initial_region
        );

        let mut owned_regions = HashSet::new();
        if info.initial_region != 0 {
            owned_regions.insert(info.initial_region);
        }

        let mut membership = ClusterMembership::new();
        membership.upsert_member(info.clone());
        let health = HeartbeatTracker::new();
        if info.role == NodeRole::Matchmaster {
            membership.leader_id = Some(info.node_id);
        }

        let initial_election_at = if info.role == NodeRole::Matchmaster {
            None
        } else {
            Some(Instant::now() + Duration::from_millis(election_cfg::INITIAL_ELECTION_DELAY_MS))
        };

        let mut peer_keys = HashMap::new();
        peer_keys.insert(info.node_id, identity.verifying_key_bytes());

        let time_seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let key_bytes = identity.verifying_key_bytes();
        let key_seed = u64::from_le_bytes(key_bytes[..8].try_into().unwrap_or([0u8; 8]));
        let powerup_seed = time_seed ^ key_seed ^ info.node_id;

        Ok(Self {
            socket,
            world: World::for_node_with_seed(info.node_id, powerup_seed),
            clients: ClientRegistry::new(),
            buf: [0u8; net::RECV_BUF_SIZE],
            client_timeout: Duration::from_secs_f32(net::CLIENT_TIMEOUT_SECS),
            self_info,
            directory,
            mesh,
            mesh_rx,
            owned_regions,
            tank_regions: HashMap::new(),
            pending_clients: HashMap::new(),
            recent_redirects: HashMap::new(),
            bridge_ghosts: HashMap::new(),
            early_resumes: HashMap::new(),
            debug_subscribers: HashMap::new(),
            had_ghosts_in_overlap: HashSet::new(),
            membership,
            health,
            checkpoints: CheckpointStore::new(),
            leader_suspected: None,
            last_committed_event_seq: 0,
            bully: BullyElection::new(info.node_id),
            excluded_leaders: HashSet::new(),
            initial_election_at,
            sequencer: TotalOrderSequencer::new(info.node_id),
            holdback: EventHoldbackQueue::new(),
            next_local_event_seq: 1,
            identity,
            peer_keys,
            byzantine: ByzantineDetector::new(),
            pending_cross_checks: HashMap::new(),
            pending_migration: None,
            rebalance_needed: false,
            next_join_region_cursor: 0,
            #[cfg(test)]
            fault_mode: ByzantineFaultMode::None,
        })
    }

    /// Returns the local UDP socket address this shard server is bound to.
    #[cfg(test)]
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Runs the combined UDP receive, TCP ShardMesh receive, and fixed-rate tick loop.
    pub async fn run(&mut self) -> io::Result<()> {
        let mut tick_interval = time::interval(Duration::from_secs_f32(net::TICK_DT));
        tick_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let mut connect_interval = time::interval(Duration::from_millis(500));
        connect_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let mut heartbeat_interval =
            time::interval(Duration::from_millis(health_cfg::HEARTBEAT_INTERVAL_MS));
        heartbeat_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let mut checkpoint_interval =
            time::interval(Duration::from_millis(cp_cfg::CHECKPOINT_INTERVAL_MS));
        checkpoint_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let mut election_interval = time::interval(Duration::from_millis(
            election_cfg::ELECTION_POLL_INTERVAL_MS,
        ));
        election_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let mut retransmit_interval =
            time::interval(Duration::from_millis(seq_cfg::ACK_RETRANSMIT_INTERVAL_MS));
        retransmit_interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let mut admin_rx = admin::spawn_stdin_reader();

        loop {
            tokio::select! {
                recv = self.socket.recv_from(&mut self.buf) => {
                    match recv {
                        Ok((len, addr)) => self.handle_datagram(len, addr).await,
                        Err(err) if err.kind() == io::ErrorKind::ConnectionReset => {}
                        Err(err) => eprintln!("UDP recv error: {err}"),
                    }
                }
                Some(event) = self.mesh_rx.recv() => {
                    self.handle_mesh_event(event).await;
                }
                Some(line) = admin_rx.recv() => {
                    let reply = self.handle_admin_line(&line).await;
                    if !reply.is_empty() {
                        println!("{reply}");
                    }
                }
                _ = connect_interval.tick() => {
                    self.connect_discovered_peers().await;
                }
                _ = heartbeat_interval.tick() => {
                    self.on_heartbeat_tick(Instant::now()).await;
                }
                _ = checkpoint_interval.tick() => {
                    self.replicate_checkpoints().await;
                }
                _ = election_interval.tick() => {
                    self.poll_election(Instant::now()).await;
                }
                _ = retransmit_interval.tick() => {
                    self.retransmit_unacked_events(Instant::now()).await;
                }
                _ = tick_interval.tick() => {
                    self.step_and_broadcast().await;
                }
            }
        }
    }

    async fn connect_discovered_peers(&self) {
        let peers: Vec<ClusterNodeInfo> = self.directory.read().await.values().cloned().collect();
        for peer in peers {
            self.mesh.ensure_connected(peer).await;
        }
    }

    async fn handle_datagram(&mut self, len: usize, addr: SocketAddr) {
        let Ok(packet) = protocol::deserialize_packet(&self.buf[..len]) else {
            eprintln!("Dropping malformed packet ({len} bytes) from {addr}");
            return;
        };

        match packet {
            Packet::Join { name } => self.handle_join(addr, name).await,
            Packet::Input(frame) => self.handle_input(addr, frame).await,
            Packet::ResumeTank { tank_id, name } => {
                self.handle_resume_tank(addr, tank_id, name).await
            }
            Packet::DebugSubscribe => self.handle_debug_subscribe(addr).await,
            other => eprintln!("Ignoring unexpected packet from {addr}: {other:?}"),
        }
    }

    async fn handle_debug_subscribe(&mut self, addr: SocketAddr) {
        self.debug_subscribers.insert(addr, Instant::now());
        let snap = Packet::DebugShardSnap(Box::new(self.build_debug_snapshot().await));
        self.send_packet(&snap, addr).await;
    }

    async fn build_debug_snapshot(&self) -> DebugShardSnapshot {
        let info = self.self_info.read().await.clone();
        let mut owned_ids: Vec<RegionId> = self.owned_regions.iter().copied().collect();
        owned_ids.sort_unstable();
        let owned_regions: Vec<Region> = owned_ids
            .into_iter()
            .map(|id| {
                self.membership
                    .region(id)
                    .unwrap_or_else(|| sector::default_region_for_id(id))
            })
            .collect();
        let mut connected_peer_ids: Vec<NodeId> = self
            .mesh
            .connected_peers()
            .await
            .into_iter()
            .map(|p| p.node_id)
            .collect();
        connected_peer_ids.sort_unstable();
        let mut excluded_byzantine_leaders: Vec<NodeId> =
            self.excluded_leaders.iter().copied().collect();
        excluded_byzantine_leaders.sort_unstable();

        let snap = self.world.snapshot();
        DebugShardSnapshot {
            node_id: info.node_id,
            role: info.role,
            owned_regions,
            leader_id: self.membership.leader_id,
            topology_epoch: self.membership.topology_epoch,
            assignments: self.membership.assignment_infos(),
            tick: self.world.tick,
            last_committed_event_seq: self.last_committed_event_seq,
            udp_addr: info.udp_addr,
            tcp_addr: info.tcp_addr,
            connected_client_count: self.clients.iter().count() as u32,
            connected_peer_ids,
            excluded_byzantine_leaders,
            authoritative_tanks: self.world.tanks().map(|t| t.to_snapshot()).collect(),
            ghost_tanks: self.world.ghost_tanks().map(|t| t.to_snapshot()).collect(),
            authoritative_bullets: self.world.bullets.iter().map(|b| b.to_snapshot()).collect(),
            ghost_bullets: self
                .world
                .ghost_bullets()
                .map(|b| b.to_snapshot())
                .collect(),
            impacts: snap.impacts,
            powerups: snap.powerups,
            scores: snap.scores,
        }
    }

    async fn handle_join(&mut self, addr: SocketAddr, name: String) {
        if self.reply_if_recently_redirected(addr).await {
            return;
        }
        let now = Instant::now();
        let Some(spawn_region) = self.route_new_client_round_robin(addr, now).await else {
            return;
        };
        let world = &mut self.world;
        let tank_regions = &mut self.tank_regions;
        let (session, joined) = self.clients.get_or_insert_with(addr, now, || {
            let id = world.spawn_tank_in_region(&spawn_region);
            tank_regions.insert(id, spawn_region.id);
            id
        });

        let tank_id = session.tank_id;
        world.set_tank_name(tank_id, &name);
        if joined {
            let label = world.tank(tank_id).map_or("?", |t| t.name.as_str());
            println!("Client {addr} joined as {label} (tank #{tank_id})");
        }
        let region_id = self
            .tank_regions
            .get(&tank_id)
            .copied()
            .unwrap_or(spawn_region.id);
        self.send_packet(&Packet::AssignTank { tank_id, region_id }, addr)
            .await;
        self.send_region_layout_to(addr).await;
    }

    async fn handle_resume_tank(&mut self, addr: SocketAddr, tank_id: u32, name: String) {
        let now = Instant::now();
        if self.world.tank(tank_id).is_none() {
            // Buffer early UDP ResumeTank packets that beat the TCP HandoffTransfer.
            self.early_resumes.insert(tank_id, (addr, name, now));
            return;
        }
        self.pending_clients.remove(&tank_id);
        self.early_resumes.remove(&tank_id);
        self.recent_redirects.remove(&addr);
        self.clients.ensure_transferred(addr, tank_id, now);
        if !name.is_empty() {
            self.world.set_tank_name(tank_id, &name);
        }
        let primary_region_id = self.primary_region_id().await;
        let region_id = self
            .tank_regions
            .get(&tank_id)
            .copied()
            .unwrap_or(primary_region_id);
        self.send_packet(&Packet::AssignTank { tank_id, region_id }, addr)
            .await;
        self.send_region_layout_to(addr).await;
        let snapshot = Packet::ServerSnap(self.world.snapshot());
        self.send_packet(&snapshot, addr).await;
    }

    async fn handle_input(&mut self, addr: SocketAddr, frame: InputFrame) {
        if self.reply_if_recently_redirected(addr).await {
            return;
        }

        let now = Instant::now();
        // If a handed-off client sends Input before ResumeTank arrives, bind to its imported tank.
        if let Some((&tank_id, _)) = self.pending_clients.iter().find(|(_, a)| **a == addr) {
            self.pending_clients.remove(&tank_id);
            self.clients.insert_transferred(addr, tank_id, now);
        }

        let Some(spawn_region) = self.route_new_client_round_robin(addr, now).await else {
            return;
        };
        let world = &mut self.world;
        let tank_regions = &mut self.tank_regions;
        let (session, joined) = self.clients.get_or_insert_with(addr, now, || {
            let id = world.spawn_tank_in_region(&spawn_region);
            tank_regions.insert(id, spawn_region.id);
            id
        });

        let tank_id = session.tank_id;
        if session.accept_seq(frame.seq) {
            world.set_input(tank_id, frame);
        }

        if joined {
            println!("Client {addr} joined as tank #{tank_id}");
            let region_id = self
                .tank_regions
                .get(&tank_id)
                .copied()
                .unwrap_or(spawn_region.id);
            self.send_packet(&Packet::AssignTank { tank_id, region_id }, addr)
                .await;
            self.send_region_layout_to(addr).await;
        }
    }

    /// Routes a newly arriving client round-robin across active regions/shards when this node
    /// is the Matchmaster (redirecting remote assignments via `RedirectShard`), or across local
    /// owned regions on workers. Returns `Some(region)` to spawn locally or `None` if redirected.
    async fn route_new_client_round_robin(
        &mut self,
        addr: SocketAddr,
        now: Instant,
    ) -> Option<Region> {
        if self.clients.contains(&addr) || self.pending_clients.values().any(|a| *a == addr) {
            return Some(self.primary_region_obj().await);
        }

        let my_info = self.self_info.read().await.clone();
        if my_info.role == NodeRole::Matchmaster {
            let endpoints = self.membership.active_region_endpoints();
            if !endpoints.is_empty() {
                let idx = self.next_join_region_cursor % endpoints.len();
                self.next_join_region_cursor = self.next_join_region_cursor.wrapping_add(1);
                let (region_id, target_node_id, target_udp_addr) = endpoints[idx];

                if target_node_id == my_info.node_id && self.owned_regions.contains(&region_id) {
                    return Some(
                        self.membership
                            .region(region_id)
                            .unwrap_or_else(|| sector::default_region_for_id(region_id)),
                    );
                }

                self.recent_redirects.insert(
                    addr,
                    RedirectRecord {
                        tank_id: 0,
                        new_udp_addr: target_udp_addr,
                        region_id,
                        expires_at: now + self.client_timeout,
                    },
                );
                let redirect = Packet::RedirectShard {
                    tank_id: 0,
                    new_udp_addr: target_udp_addr,
                    region_id,
                };
                self.send_packet(&redirect, addr).await;
                self.send_region_layout_to(addr).await;
                return None;
            }
        }

        if self.redirect_if_standby(addr).await {
            return None;
        }

        let mut owned: Vec<RegionId> = self.owned_regions.iter().copied().collect();
        owned.sort_unstable();
        if owned.is_empty() {
            return Some(self.primary_region_obj().await);
        }
        let region_id = owned[self.next_join_region_cursor % owned.len()];
        self.next_join_region_cursor = self.next_join_region_cursor.wrapping_add(1);
        Some(
            self.membership
                .region(region_id)
                .unwrap_or_else(|| sector::default_region_for_id(region_id)),
        )
    }

    async fn reply_if_recently_redirected(&mut self, addr: SocketAddr) -> bool {
        let now = Instant::now();
        self.recent_redirects.retain(|_, r| r.expires_at > now);
        self.bridge_ghosts.retain(|_, exp| *exp > now);
        self.early_resumes
            .retain(|_, (_, _, at)| now.duration_since(*at) <= self.client_timeout);
        if let Some(rec) = self.recent_redirects.get(&addr) {
            let redirect = Packet::RedirectShard {
                tank_id: rec.tank_id,
                new_udp_addr: rec.new_udp_addr,
                region_id: rec.region_id,
            };
            self.send_packet(&redirect, addr).await;
            return true;
        }
        false
    }

    /// If this server owns zero regions (standby node), redirect incoming UDP clients to
    /// an active primary shard instead of spawning a local tank.
    async fn redirect_if_standby(&self, addr: SocketAddr) -> bool {
        if !self.owned_regions.is_empty() {
            return false;
        }
        let target = match self.membership.any_active_region_endpoint() {
            Some(ep) => Some(ep),
            None => {
                let peers = self.mesh.connected_peers().await;
                peers
                    .iter()
                    .find(|p| p.initial_region == DEFAULT_REGION_A)
                    .or_else(|| peers.iter().find(|p| p.initial_region != 0))
                    .or_else(|| peers.first())
                    .map(|p| (p.initial_region, p.udp_addr))
            }
        };
        if let Some((region_id, new_udp_addr)) = target {
            let redirect = Packet::RedirectShard {
                tank_id: 0,
                new_udp_addr,
                region_id,
            };
            self.send_packet(&redirect, addr).await;
        }
        true
    }

    async fn handle_mesh_event(&mut self, event: MeshEvent) {
        let now = Instant::now();
        match event {
            MeshEvent::PeerConnected(info) => {
                println!(
                    "ShardMesh connected to node #{} (region #{}, udp {})",
                    info.node_id, info.initial_region, info.udp_addr
                );
                let peer_id = info.node_id;
                let peer_role = info.role;
                if self.excluded_leaders.contains(&peer_id) {
                    return;
                }
                self.peer_keys.insert(peer_id, info.verifying_key);
                self.membership.upsert_member(info);
                self.health.register_peer(peer_id, now);
                self.health.record_response(peer_id, now);

                let my_info = self.self_info.read().await.clone();
                if my_info.role == NodeRole::Matchmaster {
                    self.broadcast_topology().await;
                    // Only rebalance immediately if the joining peer will not bully us out of
                    // leadership; higher-ID nodes rebalance right after reclaiming Matchmaster.
                    if peer_id < my_info.node_id {
                        self.rebalance_needed = true;
                        self.maybe_auto_rebalance().await;
                    }
                } else if peer_role == NodeRole::Matchmaster {
                    self.membership.leader_id = Some(peer_id);
                    self.health.set_leader(Some(peer_id), now);
                    self.leader_suspected = None;
                }
            }
            MeshEvent::PeerDisconnected(node_id) => {
                println!("ShardMesh disconnected from node #{node_id}");
                self.directory.write().await.remove(&node_id);
            }
            MeshEvent::Message { from, msg } => self.handle_mesh_message(from, *msg).await,
        }
    }

    async fn on_heartbeat_tick(&mut self, now: Instant) {
        let my_info = self.self_info.read().await.clone();
        let seq = self.health.next_ping_seq();
        let ping = ShardMeshMessage::HeartbeatPing {
            from: my_info.node_id,
            seq,
        };

        if my_info.role == NodeRole::Matchmaster {
            for peer_id in self.membership.alive_member_ids() {
                if peer_id != my_info.node_id {
                    let _ = self.mesh.send_to_node(peer_id, ping.clone()).await;
                }
            }
            let crashed = self.health.check_crashed_peers(now);
            for crashed_id in crashed {
                if crashed_id != my_info.node_id {
                    self.handle_worker_crash(crashed_id).await;
                }
            }
        } else if let Some(leader_id) = self.membership.leader_id
            && leader_id != my_info.node_id
        {
            let _ = self.mesh.send_to_node(leader_id, ping).await;
            if let Some(suspected_id) = self.health.check_leader_crashed(now) {
                eprintln!(
                    "Worker #{} suspects Matchmaster #{suspected_id} crashed (missed heartbeats >= {} ms)",
                    my_info.node_id,
                    health_cfg::FAILURE_TIMEOUT_MS
                );
                self.leader_suspected = Some(suspected_id);
                self.membership.mark_crashed(suspected_id);
                self.directory.write().await.remove(&suspected_id);
                self.start_bully_election(now).await;
            }
        }
    }

    async fn poll_election(&mut self, now: Instant) {
        if let Some(start_at) = self.initial_election_at
            && now >= start_at
        {
            self.initial_election_at = None;
            if self.membership.leader_id.is_none() && !self.bully.is_in_progress() {
                self.start_bully_election(now).await;
                return;
            }
        }
        let alive = self.membership.alive_member_ids();
        let actions = self.bully.poll_timeout(&alive, &self.excluded_leaders, now);
        self.apply_bully_actions(actions, now).await;
    }

    async fn start_bully_election(&mut self, now: Instant) {
        let alive = self.membership.alive_member_ids();
        let actions = self
            .bully
            .start_election(&alive, &self.excluded_leaders, now);
        self.apply_bully_actions(actions, now).await;
    }

    async fn apply_bully_actions(&mut self, actions: Vec<BullyAction>, now: Instant) {
        let my_info = self.self_info.read().await.clone();
        for action in actions {
            match action {
                BullyAction::SendElection { to } => {
                    let msg = ShardMeshMessage::Election {
                        candidate_id: my_info.node_id,
                    };
                    let _ = self.mesh.send_to_node(to, msg).await;
                }
                BullyAction::SendAnswer { to } => {
                    let msg = ShardMeshMessage::Answer {
                        responder_id: my_info.node_id,
                    };
                    let _ = self.mesh.send_to_node(to, msg).await;
                }
                BullyAction::BecomeLeader => {
                    println!(
                        "Node #{} won Bully election -> Matchmaster",
                        my_info.node_id
                    );
                    self.self_info.write().await.role = NodeRole::Matchmaster;
                    self.membership.leader_id = Some(my_info.node_id);
                    self.health.set_leader(None, now);
                    self.leader_suspected = None;
                    self.initial_election_at = None;
                    self.sequencer
                        .reset_for_leader(my_info.node_id, self.holdback.last_delivered_seq() + 1);
                    let crashed_primaries = self.membership.crashed_primary_nodes();
                    if crashed_primaries.is_empty() {
                        self.membership.recompute_backups();
                        self.broadcast_topology().await;
                    } else {
                        for crashed_id in crashed_primaries {
                            self.handle_worker_crash(crashed_id).await;
                        }
                    }
                    self.rebalance_needed = true;
                    self.maybe_auto_rebalance().await;
                }
                BullyAction::BroadcastCoordinator { leader_id } => {
                    let latest = self.self_info.read().await.clone();
                    let msg = ShardMeshMessage::Coordinator {
                        leader_id,
                        tcp_addr: latest.tcp_addr,
                        udp_addr: latest.udp_addr,
                    };
                    self.broadcast_to_non_excluded(&msg).await;
                }
                BullyAction::RecognizeLeader { leader_id } => {
                    if leader_id != my_info.node_id {
                        self.self_info.write().await.role = NodeRole::Worker;
                        self.pending_migration = None;
                        self.rebalance_needed = false;
                    }
                    self.membership.leader_id = Some(leader_id);
                    self.health.set_leader(Some(leader_id), now);
                    self.leader_suspected = None;
                    self.initial_election_at = None;
                    println!(
                        "Node #{} recognizes node #{leader_id} as Matchmaster",
                        my_info.node_id
                    );
                }
            }
        }
    }

    async fn handle_worker_crash(&mut self, crashed_id: NodeId) {
        eprintln!(
            "Matchmaster detected crash of worker #{crashed_id} (timeout {} ms)",
            health_cfg::FAILURE_TIMEOUT_MS
        );
        self.sequencer.remove_worker(crashed_id);
        self.directory.write().await.remove(&crashed_id);
        if self
            .pending_migration
            .is_some_and(|pending| pending.involves(crashed_id))
        {
            self.pending_migration = None;
        }
        let my_id = self.self_info.read().await.node_id;
        let reassigned = self.membership.reassign_failed_node(crashed_id);
        for assignment in &reassigned {
            println!(
                "Reassigning orphaned region #{} to backup node #{}",
                assignment.region.id, assignment.primary
            );
            if assignment.primary == my_id {
                self.handle_region_takeover(assignment.region, crashed_id)
                    .await;
            } else {
                let msg = ShardMeshMessage::TakeoverRegion {
                    region: assignment.region,
                    crashed_node: crashed_id,
                };
                let _ = self.mesh.send_to_node(assignment.primary, msg).await;
            }
        }
        self.broadcast_topology().await;
        self.rebalance_needed = true;
        self.maybe_auto_rebalance().await;
    }

    async fn broadcast_to_non_excluded(&self, msg: &ShardMeshMessage) {
        let peers = self.mesh.connected_peers().await;
        for peer in peers {
            if !self.excluded_leaders.contains(&peer.node_id) {
                let _ = self.mesh.send_to_node(peer.node_id, msg.clone()).await;
            }
        }
    }

    async fn broadcast_topology(&self) {
        let leader_id = self.self_info.read().await.node_id;
        let msg = ShardMeshMessage::TopologyUpdate {
            leader_id,
            topology_epoch: self.membership.topology_epoch,
            last_committed_event_seq: self.last_committed_event_seq,
            assignments: self.membership.assignment_infos(),
            powerups: self.world.snapshot().powerups,
        };
        self.broadcast_to_non_excluded(&msg).await;
        self.broadcast_region_layout_to_clients().await;
    }

    async fn send_region_layout_to(&self, addr: SocketAddr) {
        let regions = self.effective_regions().await;
        if regions.is_empty() {
            return;
        }
        let pkt = Packet::RegionLayout {
            epoch: self.membership.topology_epoch,
            regions,
        };
        self.send_packet(&pkt, addr).await;
    }

    async fn broadcast_region_layout_to_clients(&self) {
        if self.clients.is_empty() {
            return;
        }
        let regions = self.effective_regions().await;
        if regions.is_empty() {
            return;
        }
        let pkt = Packet::RegionLayout {
            epoch: self.membership.topology_epoch,
            regions,
        };
        let Ok(bytes) = protocol::serialize_packet(&pkt) else {
            return;
        };
        for (addr, _) in self.clients.iter() {
            let _ = self.socket.send_to(&bytes, addr).await;
        }
    }

    async fn replicate_checkpoints(&self) {
        let my_id = self.self_info.read().await.node_id;
        for &region_id in &self.owned_regions {
            let Some(backup_id) = self.membership.backup_for(region_id) else {
                continue;
            };
            if backup_id == my_id {
                continue;
            }
            let checkpoint = self.build_region_checkpoint(region_id);
            let _ = self
                .mesh
                .send_to_node(backup_id, ShardMeshMessage::StateCheckpoint(checkpoint))
                .await;
        }
    }

    fn build_region_checkpoint(&self, region_id: RegionId) -> RegionCheckpoint {
        let tanks: Vec<TankTransferState> = self
            .world
            .tanks()
            .filter(|t| self.tank_regions.get(&t.id).copied().unwrap_or(region_id) == region_id)
            .filter_map(|t| self.world.export_tank_state(t.id))
            .collect();

        let client_routes: Vec<(u32, SocketAddr)> = tanks
            .iter()
            .filter_map(|t| self.clients.addr_for_tank(t.id).map(|addr| (t.id, addr)))
            .collect();

        RegionCheckpoint {
            region_id,
            tick: self.world.tick,
            tanks,
            bullets: self.world.export_bullets(),
            client_routes,
            last_committed_event_seq: self.last_committed_event_seq,
        }
    }

    async fn handle_region_takeover(&mut self, region: Region, crashed_node: NodeId) {
        let my_udp = self.self_info.read().await.udp_addr;
        println!(
            "Taking over orphaned region #{} from crashed node #{crashed_node}",
            region.id
        );
        self.owned_regions.insert(region.id);
        self.world.clear_ghosts_from_region(region.id);

        let Some(cp) = self.checkpoints.take(region.id) else {
            return;
        };
        for tank in &cp.tanks {
            self.world.import_tank(tank);
            self.tank_regions.insert(tank.id, region.id);
        }
        for bullet in cp.bullets {
            self.world.spawn_transferred_bullet(bullet);
        }
        for (tank_id, addr) in cp.client_routes {
            self.pending_clients.insert(tank_id, addr);
            let redirect = Packet::RedirectShard {
                tank_id,
                new_udp_addr: my_udp,
                region_id: region.id,
            };
            self.send_packet(&redirect, addr).await;
        }
        for missed in self.holdback.committed_after(cp.last_committed_event_seq) {
            self.world.apply_game_event(&missed.event);
        }
        println!(
            "Recovered region #{} from checkpoint tick {} ({} tank(s))",
            region.id,
            cp.tick,
            cp.tanks.len()
        );
    }

    async fn handle_mesh_message(&mut self, from: NodeId, msg: ShardMeshMessage) {
        match msg {
            ShardMeshMessage::Hello(_) => {}
            ShardMeshMessage::GhostSync {
                source_region,
                ghosts,
                ghost_bullets,
            } => {
                if !self.owned_regions.contains(&source_region) {
                    let now = Instant::now();
                    self.bridge_ghosts.retain(|_, exp| *exp > now);
                    for g in &ghosts {
                        self.bridge_ghosts.remove(&g.id);
                    }
                    let preserve: HashSet<u32> = self.bridge_ghosts.keys().copied().collect();
                    self.world
                        .sync_ghosts_preserving(source_region, &ghosts, &preserve);
                    self.world.sync_ghost_bullets(source_region, &ghost_bullets);
                }
            }
            ShardMeshMessage::HandoffTransfer {
                tank,
                client_udp_addr,
                target_region,
            } => {
                let now = Instant::now();
                let tank_id = tank.id;
                self.world.import_tank(&tank);
                self.tank_regions.insert(tank_id, target_region);
                self.pending_clients.remove(&tank_id);
                self.bridge_ghosts.remove(&tank_id);

                let (resolved_addr, early_name) = match self.early_resumes.remove(&tank_id) {
                    Some((addr, name, _)) => (addr, Some(name)),
                    None => (client_udp_addr, None),
                };
                if let Some(name) = early_name
                    && !name.is_empty()
                {
                    self.world.set_tank_name(tank_id, &name);
                }

                self.clients.ensure_transferred(resolved_addr, tank_id, now);
                self.recent_redirects.remove(&resolved_addr);

                self.send_packet(
                    &Packet::AssignTank {
                        tank_id,
                        region_id: target_region,
                    },
                    resolved_addr,
                )
                .await;
                let snapshot = Packet::ServerSnap(self.world.snapshot());
                self.send_packet(&snapshot, resolved_addr).await;

                // Immediately push updated ghosts back to the previous owner to confirm its bridge ghost.
                let all_regions = self.effective_regions().await;
                let from_regions: Vec<Region> = all_regions
                    .iter()
                    .copied()
                    .filter(|r| {
                        r.id != target_region
                            && self.primary_node_for_region_sync(r.id) == Some(from)
                    })
                    .collect();
                for neighbor_region in from_regions {
                    let ghosts: Vec<TankTransferState> = self
                        .world
                        .tanks()
                        .filter(|t| {
                            self.tank_regions.get(&t.id).copied() == Some(target_region)
                                && sector::is_in_tank_ghost_zone_for_region(&neighbor_region, t.pos)
                        })
                        .filter_map(|t| self.world.export_tank_state(t.id))
                        .collect();
                    let ghost_bullets = self.world.bullets_for_neighbor_region(&neighbor_region);
                    if !ghosts.is_empty() || !ghost_bullets.is_empty() {
                        self.had_ghosts_in_overlap
                            .insert((target_region, neighbor_region.id));
                    }
                    let sync = ShardMeshMessage::GhostSync {
                        source_region: target_region,
                        ghosts,
                        ghost_bullets,
                    };
                    let _ = self.mesh.send_to_node(from, sync).await;
                }

                let my_udp = self.self_info.read().await.udp_addr;
                let ack = ShardMeshMessage::HandoffAck {
                    tank_id,
                    target_region,
                    target_udp_addr: my_udp,
                };
                let _ = self.mesh.send_to_node(from, ack).await;
                println!("Accepted handoff of tank #{tank_id} into region #{target_region}");
            }
            ShardMeshMessage::HandoffAck {
                tank_id,
                target_region,
                target_udp_addr,
            } => {
                println!(
                    "Handoff acknowledged for tank #{tank_id} -> region #{target_region} ({target_udp_addr})"
                );
            }
            ShardMeshMessage::BulletTransfer(transfer) => {
                self.world.spawn_transferred_bullet(transfer);
            }
            ShardMeshMessage::HeartbeatPing { from: sender, seq } => {
                let now = Instant::now();
                self.health.record_response(sender, now);
                let my_id = self.self_info.read().await.node_id;
                let pong = ShardMeshMessage::HeartbeatPong { from: my_id, seq };
                let _ = self.mesh.send_to_node(from, pong).await;
            }
            ShardMeshMessage::HeartbeatPong { from: sender, .. } => {
                self.health.record_response(sender, Instant::now());
            }
            ShardMeshMessage::StateCheckpoint(checkpoint) => {
                self.checkpoints.store(checkpoint);
            }
            ShardMeshMessage::TopologyUpdate {
                leader_id,
                topology_epoch,
                last_committed_event_seq,
                assignments,
                powerups,
            } => {
                if self.excluded_leaders.contains(&leader_id) {
                    return;
                }
                let prev_epoch = self.membership.topology_epoch;
                let applied =
                    self.membership
                        .apply_topology_update(leader_id, topology_epoch, &assignments);
                if !applied {
                    return;
                }
                if self.last_committed_event_seq == 0 && !powerups.is_empty() {
                    self.world.sync_initial_powerups(&powerups);
                }
                // Sync global event sequence watermark so a restarted node never reuses old seq IDs.
                self.holdback.advance_delivered_to(last_committed_event_seq);
                self.last_committed_event_seq =
                    self.last_committed_event_seq.max(last_committed_event_seq);

                if self.health.leader_id() != Some(leader_id) {
                    self.health.set_leader(Some(leader_id), Instant::now());
                }
                self.leader_suspected = None;

                // Reconcile local owned_regions with the committed cluster topology so a restarted
                // node relinquishes any former region that was already taken over by a standby.
                let my_id = self.self_info.read().await.node_id;
                if leader_id > my_id {
                    self.self_info.write().await.role = NodeRole::Worker;
                }
                let assigned_to_me: HashSet<RegionId> = assignments
                    .iter()
                    .filter(|a| a.primary == my_id)
                    .map(|a| a.region.id)
                    .collect();
                let relinquished: Vec<RegionId> = self
                    .owned_regions
                    .difference(&assigned_to_me)
                    .copied()
                    .collect();
                for rid in relinquished {
                    self.owned_regions.remove(&rid);
                    self.tank_regions.retain(|_, r| *r != rid);
                }

                if self.membership.topology_epoch > prev_epoch {
                    self.broadcast_region_layout_to_clients().await;
                }

                if leader_id < my_id
                    && !self.excluded_leaders.contains(&leader_id)
                    && !self.bully.is_in_progress()
                {
                    self.start_bully_election(Instant::now()).await;
                }
            }
            ShardMeshMessage::TakeoverRegion {
                region,
                crashed_node,
            } => {
                self.handle_region_takeover(region, crashed_node).await;
            }
            ShardMeshMessage::RegionMigrationOrder { op, epoch } => {
                self.execute_migration_op(op, epoch).await;
            }
            ShardMeshMessage::RegionTransfer {
                region,
                tanks,
                bullets,
                client_routes,
                epoch,
            } => {
                self.handle_region_transfer(region, tanks, bullets, client_routes, epoch)
                    .await;
                self.maybe_auto_rebalance().await;
            }
            ShardMeshMessage::RegionTransferAck {
                region_id,
                new_owner,
                epoch,
            } => {
                self.handle_region_transfer_ack(region_id, new_owner, epoch)
                    .await;
                self.maybe_auto_rebalance().await;
            }
            ShardMeshMessage::Election { candidate_id } => {
                let now = Instant::now();
                let alive = self.membership.alive_member_ids();
                let actions =
                    self.bully
                        .on_election(candidate_id, &alive, &self.excluded_leaders, now);
                self.apply_bully_actions(actions, now).await;
            }
            ShardMeshMessage::Answer { responder_id } => {
                self.bully
                    .on_answer(responder_id, &self.excluded_leaders, Instant::now());
            }
            ShardMeshMessage::Coordinator {
                leader_id,
                tcp_addr,
                udp_addr,
            } => {
                let now = Instant::now();
                // If an already-excluded Byzantine node keeps announcing Coordinator while we are
                // already the active Matchmaster, ignore it so we never ping-pong elections.
                if self.excluded_leaders.contains(&leader_id) {
                    if self.self_info.read().await.role == NodeRole::Matchmaster
                        || self.bully.is_in_progress()
                    {
                        return;
                    }
                    self.start_bully_election(now).await;
                    return;
                }
                // Ensure newly announced leader is known in our membership table.
                if self.membership.member(leader_id).is_none() {
                    let key = self.peer_keys.get(&leader_id).copied().unwrap_or([0u8; 32]);
                    self.membership.upsert_member(ClusterNodeInfo {
                        node_id: leader_id,
                        role: NodeRole::Matchmaster,
                        initial_region: DEFAULT_REGION_A,
                        udp_addr,
                        tcp_addr,
                        verifying_key: key,
                    });
                }
                let alive = self.membership.alive_member_ids();
                let actions =
                    self.bully
                        .on_coordinator(leader_id, &alive, &self.excluded_leaders, now);
                self.apply_bully_actions(actions, now).await;
            }
            ShardMeshMessage::ProposeEvent { event_id, event } => {
                if self.self_info.read().await.role == NodeRole::Matchmaster {
                    self.sequence_and_broadcast(event_id, event, Instant::now())
                        .await;
                }
            }
            ShardMeshMessage::OrderedEvent { event, receipt } => {
                self.handle_ordered_event(from, event, receipt).await;
            }
            ShardMeshMessage::EventAck { seq, worker_id } => {
                self.sequencer.record_ack(seq, worker_id);
            }
            ShardMeshMessage::EventNack {
                missing_from_seq,
                worker_id,
            } => {
                if self.self_info.read().await.role == NodeRole::Matchmaster {
                    for event in self.sequencer.events_from(missing_from_seq) {
                        let receipt = byzantine::sign_event_receipt(&self.identity, &event);
                        let _ = self
                            .mesh
                            .send_to_node(
                                worker_id,
                                ShardMeshMessage::OrderedEvent { event, receipt },
                            )
                            .await;
                    }
                }
            }
            ShardMeshMessage::ReceiptCrossCheck(check) => {
                self.handle_receipt_cross_check(check).await;
            }
            ShardMeshMessage::ByzantineAccusation {
                accused_leader,
                kind,
                proof,
                accuser_id,
                accuser_signature,
            } => {
                self.handle_byzantine_accusation(
                    accused_leader,
                    kind,
                    proof,
                    accuser_id,
                    accuser_signature,
                )
                .await;
            }
        }
    }

    async fn propose_pending_events(&mut self) {
        let events = self.world.take_pending_events();
        if events.is_empty() {
            return;
        }
        let my_info = self.self_info.read().await.clone();
        for event in events {
            let event_id = EventId {
                origin_node: my_info.node_id,
                local_seq: self.next_local_event_seq,
            };
            self.next_local_event_seq += 1;

            if my_info.role == NodeRole::Matchmaster {
                self.sequence_and_broadcast(event_id, event, Instant::now())
                    .await;
            } else if let Some(leader_id) = self.membership.leader_id {
                let msg = ShardMeshMessage::ProposeEvent { event_id, event };
                let _ = self.mesh.send_to_node(leader_id, msg).await;
            } else {
                // Standalone single-node fallback before a cluster leader exists.
                self.world.apply_game_event(&event);
            }
        }
    }

    async fn sequence_and_broadcast(&mut self, event_id: EventId, event: GameEvent, now: Instant) {
        let my_id = self.self_info.read().await.node_id;
        let recipients: Vec<NodeId> = self
            .mesh
            .connected_peers()
            .await
            .into_iter()
            .map(|p| p.node_id)
            .filter(|&id| id != my_id)
            .collect();

        let sequenced = self
            .sequencer
            .sequence_event(event_id, event, &recipients, now);

        #[cfg(test)]
        if self.fault_mode == ByzantineFaultMode::EquivocateOnSeq(sequenced.seq)
            && recipients.len() >= 2
        {
            let mut sorted = recipients.clone();
            sorted.sort_unstable();
            let fake_event = SequencedEvent {
                event: GameEvent::TankEliminated {
                    victim_id: 999,
                    killer_id: 888,
                },
                ..sequenced
            };
            let receipt_real = byzantine::sign_event_receipt(&self.identity, &sequenced);
            let receipt_fake = byzantine::sign_event_receipt(&self.identity, &fake_event);

            let _ = self
                .mesh
                .send_to_node(
                    sorted[0],
                    ShardMeshMessage::OrderedEvent {
                        event: sequenced,
                        receipt: receipt_real,
                    },
                )
                .await;
            let _ = self
                .mesh
                .send_to_node(
                    sorted[1],
                    ShardMeshMessage::OrderedEvent {
                        event: fake_event,
                        receipt: receipt_fake,
                    },
                )
                .await;
            return;
        }

        self.apply_delivered_event(sequenced);

        let receipt = byzantine::sign_event_receipt(&self.identity, &sequenced);
        let msg = ShardMeshMessage::OrderedEvent {
            event: sequenced,
            receipt,
        };
        for worker_id in recipients {
            let _ = self.mesh.send_to_node(worker_id, msg.clone()).await;
        }
    }

    async fn handle_ordered_event(
        &mut self,
        from: NodeId,
        event: SequencedEvent,
        receipt: SignedEventReceipt,
    ) {
        if self.byzantine.is_excluded(event.leader_id) {
            return;
        }

        let Some(leader_key) = self.peer_keys.get(&event.leader_id).copied() else {
            return;
        };

        if let Err(err) = self
            .byzantine
            .check_ordered_event(&leader_key, &event, &receipt)
        {
            let (kind, proof) = *err;
            self.trigger_byzantine_replacement(event.leader_id, kind, proof)
                .await;
            return;
        }

        let my_id = self.self_info.read().await.node_id;
        let ack = ShardMeshMessage::EventAck {
            seq: event.seq,
            worker_id: my_id,
        };
        let _ = self.mesh.send_to_node(from, ack).await;

        let peer_workers: Vec<NodeId> = self
            .mesh
            .connected_peers()
            .await
            .into_iter()
            .map(|p| p.node_id)
            .filter(|&id| id != my_id && id != event.leader_id && !self.byzantine.is_excluded(id))
            .collect();

        if peer_workers.is_empty() {
            // Single-worker mode: no peer witness available to cross-check against.
            self.apply_delivered_event(event);
        } else {
            let check = byzantine::sign_cross_check(&self.identity, my_id, receipt);
            let msg = ShardMeshMessage::ReceiptCrossCheck(check);
            for witness in peer_workers {
                let _ = self.mesh.send_to_node(witness, msg.clone()).await;
            }
            self.pending_cross_checks
                .insert((event.leader_id, event.seq), (event, receipt));
        }

        if let Some(missing_from_seq) = self.last_missing_seq(event.seq) {
            let nack = ShardMeshMessage::EventNack {
                missing_from_seq,
                worker_id: my_id,
            };
            let _ = self.mesh.send_to_node(from, nack).await;
        }
    }

    async fn handle_receipt_cross_check(&mut self, check: PeerReceiptCrossCheck) {
        let leader_id = check.receipt.leader_id;
        if self.byzantine.is_excluded(leader_id) {
            return;
        }
        let Some(leader_key) = self.peer_keys.get(&leader_id).copied() else {
            return;
        };
        let Some(witness_key) = self.peer_keys.get(&check.witness_id).copied() else {
            return;
        };

        if let Err(err) = self
            .byzantine
            .check_peer_cross_check(&leader_key, &witness_key, &check)
        {
            let (kind, proof) = *err;
            self.pending_cross_checks
                .remove(&(leader_id, check.receipt.seq));
            self.trigger_byzantine_replacement(leader_id, kind, proof)
                .await;
            return;
        }

        // Release the buffered event once at least one peer witness confirms the exact digest.
        if let Some((event, local_receipt)) = self
            .pending_cross_checks
            .remove(&(leader_id, check.receipt.seq))
            && local_receipt.payload_digest == check.receipt.payload_digest
        {
            self.apply_delivered_event(event);
        }
    }

    async fn handle_byzantine_accusation(
        &mut self,
        accused_leader: NodeId,
        kind: ByzantineFaultKind,
        proof: ByzantineProof,
        accuser_id: NodeId,
        accuser_signature: protocol::SignatureBytes,
    ) {
        if self.byzantine.is_excluded(accused_leader) {
            return;
        }
        if !byzantine::verify_accusation(
            &self.peer_keys,
            accused_leader,
            kind,
            &proof,
            accuser_id,
            &accuser_signature,
        ) {
            eprintln!("Ignoring unverified Byzantine accusation against node #{accused_leader}");
            return;
        }

        self.byzantine.mark_byzantine(accused_leader);
        self.excluded_leaders.insert(accused_leader);
        self.pending_cross_checks
            .retain(|(leader_id, _), _| *leader_id != accused_leader);
        self.membership.mark_crashed(accused_leader);
        if self.membership.leader_id == Some(accused_leader) {
            self.membership.leader_id = None;
            self.start_bully_election(Instant::now()).await;
        }
    }

    async fn trigger_byzantine_replacement(
        &mut self,
        accused_leader: NodeId,
        kind: ByzantineFaultKind,
        proof: ByzantineProof,
    ) {
        let my_id = self.self_info.read().await.node_id;
        eprintln!(
            "Node #{my_id} detected Byzantine fault ({kind:?}) from Matchmaster #{accused_leader}; forcing Bully election"
        );
        self.byzantine.mark_byzantine(accused_leader);
        self.excluded_leaders.insert(accused_leader);
        self.pending_cross_checks
            .retain(|(leader_id, _), _| *leader_id != accused_leader);
        self.membership.mark_crashed(accused_leader);

        let accuser_signature =
            byzantine::sign_accusation(&self.identity, accused_leader, kind, &proof, my_id);
        let msg = ShardMeshMessage::ByzantineAccusation {
            accused_leader,
            kind,
            proof,
            accuser_id: my_id,
            accuser_signature,
        };
        self.mesh.broadcast(&msg).await;

        if self.membership.leader_id == Some(accused_leader) || self.membership.leader_id.is_none()
        {
            self.membership.leader_id = None;
            self.start_bully_election(Instant::now()).await;
        }
    }

    fn apply_delivered_event(&mut self, ev: SequencedEvent) {
        let result = self.holdback.receive(ev);
        for ready in result.delivered {
            self.world.apply_game_event(&ready.event);
            self.last_committed_event_seq = ready.seq;
        }
    }

    fn last_missing_seq(&self, received_seq: u64) -> Option<u64> {
        let expected = self.holdback.last_delivered_seq() + 1;
        if received_seq > expected {
            Some(expected)
        } else {
            None
        }
    }

    async fn retransmit_unacked_events(&mut self, now: Instant) {
        if self.self_info.read().await.role != NodeRole::Matchmaster {
            return;
        }
        let interval = Duration::from_millis(seq_cfg::ACK_RETRANSMIT_INTERVAL_MS);
        for (worker_id, event) in self.sequencer.due_retransmissions(now, interval) {
            let receipt = byzantine::sign_event_receipt(&self.identity, &event);
            let _ = self
                .mesh
                .send_to_node(worker_id, ShardMeshMessage::OrderedEvent { event, receipt })
                .await;
        }
    }

    async fn step_and_broadcast(&mut self) {
        let now = Instant::now();
        self.recent_redirects.retain(|_, r| r.expires_at > now);
        self.bridge_ghosts.retain(|_, exp| *exp > now);
        self.early_resumes
            .retain(|_, (_, _, at)| now.duration_since(*at) <= self.client_timeout);
        self.debug_subscribers
            .retain(|_, last_seen| now.duration_since(*last_seen) <= self.client_timeout);

        for (addr, tank_id) in self.clients.prune_timed_out(now, self.client_timeout) {
            println!("Client {addr} (tank #{tank_id}) timed out");
            self.world.remove_tank(tank_id);
            self.tank_regions.remove(&tank_id);
        }

        let has_activity = !self.clients.is_empty()
            || !self.pending_clients.is_empty()
            || self.world.tanks().next().is_some()
            || self.world.ghost_tanks().next().is_some()
            || !self.world.bullets.is_empty()
            || self.world.has_ghost_bullets()
            || self.world.has_pending_powerup_respawns();

        if has_activity {
            let can_emit_respawns = self.self_info.read().await.role == NodeRole::Matchmaster
                || self.membership.leader_id.is_none();
            self.world
                .step_with_spawner(net::TICK_DT, can_emit_respawns);

            self.propose_pending_events().await;
            self.forward_crossing_bullets().await;
            self.process_overlap_and_handoffs(now).await;
        }

        if !self.debug_subscribers.is_empty() {
            let debug_pkt = Packet::DebugShardSnap(Box::new(self.build_debug_snapshot().await));
            if let Ok(bytes) = protocol::serialize_packet(&debug_pkt) {
                let subs: Vec<SocketAddr> = self.debug_subscribers.keys().copied().collect();
                for addr in subs {
                    let _ = self.socket.send_to(&bytes, addr).await;
                }
            }
        }

        if !has_activity || self.clients.is_empty() {
            return;
        }

        let snapshot = Packet::ServerSnap(self.world.snapshot());
        let Ok(bytes) = protocol::serialize_packet(&snapshot) else {
            eprintln!("Failed to serialize ServerSnapshot");
            return;
        };

        let resend_assignment = self.world.tick.is_multiple_of(net::ASSIGN_RESEND_TICKS);
        let recipients: Vec<(SocketAddr, u32)> = self
            .clients
            .iter()
            .map(|(addr, session)| (addr, session.tank_id))
            .collect();

        let primary_region_id = self.primary_region_id().await;
        for (addr, tank_id) in recipients {
            if resend_assignment {
                let region_id = self
                    .tank_regions
                    .get(&tank_id)
                    .copied()
                    .unwrap_or(primary_region_id);
                self.send_packet(&Packet::AssignTank { tank_id, region_id }, addr)
                    .await;
                self.send_region_layout_to(addr).await;
            }
            if let Err(err) = self.socket.send_to(&bytes, addr).await {
                eprintln!("Failed to send snapshot to {addr}: {err}");
            }
        }
    }

    async fn effective_regions(&self) -> Vec<Region> {
        let mut by_id: std::collections::BTreeMap<RegionId, Region> = self
            .membership
            .regions()
            .into_iter()
            .map(|r| (r.id, r))
            .collect();
        for &rid in &self.owned_regions {
            by_id
                .entry(rid)
                .or_insert_with(|| sector::default_region_for_id(rid));
        }
        for peer in self.mesh.connected_peers().await {
            if peer.initial_region != 0 {
                by_id
                    .entry(peer.initial_region)
                    .or_insert_with(|| sector::default_region_for_id(peer.initial_region));
            }
        }
        by_id.into_values().collect()
    }

    fn primary_node_for_region_sync(&self, region_id: RegionId) -> Option<NodeId> {
        self.membership.primary_for(region_id)
    }

    fn resolve_peer_for_region(
        &self,
        region_id: RegionId,
        peers: &[ClusterNodeInfo],
    ) -> Option<ClusterNodeInfo> {
        if let Some(primary_id) = self.membership.primary_for(region_id)
            && let Some(peer) = peers.iter().find(|p| p.node_id == primary_id)
        {
            return Some(peer.clone());
        }
        peers
            .iter()
            .find(|p| p.initial_region == region_id)
            .cloned()
    }

    async fn process_overlap_and_handoffs(&mut self, now: Instant) {
        let peers = self.mesh.connected_peers().await;
        let all_regions = self.effective_regions().await;
        let owned_ids: Vec<RegionId> = self.owned_regions.iter().copied().collect();

        for owned_id in owned_ids {
            let Some(owner_region) = all_regions.iter().copied().find(|r| r.id == owned_id) else {
                continue;
            };
            let mut ghosts_by_neighbor: HashMap<RegionId, Vec<TankTransferState>> = HashMap::new();
            let mut handoffs: Vec<(u32, RegionId)> = Vec::new();

            let tank_positions: Vec<_> = self.world.tanks().map(|t| (t.id, t.pos)).collect();

            for (tank_id, pos) in tank_positions {
                let owner = self.tank_regions.get(&tank_id).copied().unwrap_or(owned_id);
                if owner != owned_id {
                    continue;
                }

                if let Some(target_region_id) = sector::should_handoff(owner, pos, &all_regions) {
                    if self.owned_regions.contains(&target_region_id) {
                        self.tank_regions.insert(tank_id, target_region_id);
                    } else {
                        handoffs.push((tank_id, target_region_id));
                    }
                } else {
                    let targets = sector::ghost_target_regions_for_tank(owner, pos, &all_regions);
                    if !targets.is_empty()
                        && let Some(state) = self.world.export_tank_state(tank_id)
                    {
                        for target_region_id in targets {
                            if !self.owned_regions.contains(&target_region_id) {
                                ghosts_by_neighbor
                                    .entry(target_region_id)
                                    .or_default()
                                    .push(state.clone());
                            }
                        }
                    }
                }
            }

            // Send per-neighbor GhostSync (for all non-owned regions in the topology).
            for neighbor_region in &all_regions {
                if self.owned_regions.contains(&neighbor_region.id) {
                    continue;
                }
                let Some(neighbor_peer) = self.resolve_peer_for_region(neighbor_region.id, &peers)
                else {
                    continue;
                };
                let ghosts = ghosts_by_neighbor
                    .remove(&neighbor_region.id)
                    .unwrap_or_default();
                let ghost_bullets = self.world.bullets_for_neighbor_region(neighbor_region);

                let pair = (owned_id, neighbor_region.id);
                let has_overlap_entities = !ghosts.is_empty() || !ghost_bullets.is_empty();
                let should_send =
                    has_overlap_entities || self.had_ghosts_in_overlap.contains(&pair);
                if should_send {
                    if !has_overlap_entities {
                        self.had_ghosts_in_overlap.remove(&pair);
                    } else {
                        self.had_ghosts_in_overlap.insert(pair);
                    }
                    let msg = ShardMeshMessage::GhostSync {
                        source_region: owned_id,
                        ghosts,
                        ghost_bullets,
                    };
                    let _ = self.mesh.send_to_node(neighbor_peer.node_id, msg).await;
                }
            }

            for (tank_id, target_region_id) in handoffs {
                if let Some(neighbor_peer) = self.resolve_peer_for_region(target_region_id, &peers)
                {
                    self.perform_handoff(
                        tank_id,
                        &owner_region,
                        target_region_id,
                        &neighbor_peer,
                        now,
                    )
                    .await;
                }
            }
        }
    }

    async fn perform_handoff(
        &mut self,
        tank_id: u32,
        owner_region: &Region,
        target_region_id: RegionId,
        target: &ClusterNodeInfo,
        now: Instant,
    ) {
        let Some(client_addr) = self
            .clients
            .remove_by_tank_id(tank_id)
            .or_else(|| self.pending_clients.remove(&tank_id))
        else {
            return;
        };
        let Some(tank) = self.world.export_tank(tank_id) else {
            return;
        };
        self.tank_regions.remove(&tank_id);

        // Keep a bridge ghost immediately so local clients never see the tank vanish mid-handoff.
        if sector::is_in_tank_ghost_zone_for_region(owner_region, tank.pos) {
            self.world.add_ghost_tank(target_region_id, &tank);
            self.bridge_ghosts.insert(
                tank_id,
                now + Duration::from_millis(net::HANDOFF_BRIDGE_GRACE_MS),
            );
        }

        let transfer = ShardMeshMessage::HandoffTransfer {
            tank,
            client_udp_addr: client_addr,
            target_region: target_region_id,
        };
        let _ = self.mesh.send_to_node(target.node_id, transfer).await;

        self.recent_redirects.insert(
            client_addr,
            RedirectRecord {
                tank_id,
                new_udp_addr: target.udp_addr,
                region_id: target_region_id,
                expires_at: now + self.client_timeout,
            },
        );

        let redirect = Packet::RedirectShard {
            tank_id,
            new_udp_addr: target.udp_addr,
            region_id: target_region_id,
        };
        self.send_packet(&redirect, client_addr).await;
        self.send_region_layout_to(client_addr).await;
        println!(
            "Handed off tank #{tank_id} to node #{} (region #{target_region_id}, {})",
            target.node_id, target.udp_addr
        );
    }

    async fn forward_crossing_bullets(&mut self) {
        let all_regions = self.effective_regions().await;
        let forwarded = self
            .world
            .drain_bullets_for_other_regions(&self.owned_regions, &all_regions);
        if forwarded.is_empty() {
            return;
        }
        let peers = self.mesh.connected_peers().await;
        let owned_regions: Vec<Region> = all_regions
            .iter()
            .copied()
            .filter(|r| self.owned_regions.contains(&r.id))
            .collect();

        for (target_region_id, bullet) in forwarded {
            if owned_regions
                .iter()
                .any(|r| sector::is_in_ghost_zone_for_region(r, bullet.pos))
            {
                self.world.add_ghost_bullet(target_region_id, bullet);
            }
            if let Some(peer) = self.resolve_peer_for_region(target_region_id, &peers) {
                let _ = self
                    .mesh
                    .send_to_node(peer.node_id, ShardMeshMessage::BulletTransfer(bullet))
                    .await;
            }
        }
    }

    /// Parses and executes a single Matchmaster admin console line, returning human-readable output.
    pub async fn handle_admin_line(&mut self, line: &str) -> String {
        let cmd = match admin::parse_admin_command(line) {
            Ok(Some(cmd)) => cmd,
            Ok(None) => return String::new(),
            Err(err) => return format!("Error: {err}"),
        };

        match cmd {
            AdminCommand::Help => admin::help_text().to_owned(),
            AdminCommand::Status => self.format_cluster_status().await,
            AdminCommand::Split {
                region_id,
                axis,
                coord,
                target_node,
            } => match self
                .request_split_region(region_id, axis, coord, target_node)
                .await
            {
                Ok(plan) => format!(
                    "Initiated live split of Region #{}: kept #{} ({:.0}..{:.0}, {:.0}..{:.0}) on node #{}, \
                     new #{} ({:.0}..{:.0}, {:.0}..{:.0}) -> node #{} (epoch {})",
                    region_id,
                    plan.kept_region.id,
                    plan.kept_region.bounds.min_x(),
                    plan.kept_region.bounds.max_x(),
                    plan.kept_region.bounds.min_y(),
                    plan.kept_region.bounds.max_y(),
                    plan.source_node,
                    plan.new_region.id,
                    plan.new_region.bounds.min_x(),
                    plan.new_region.bounds.max_x(),
                    plan.new_region.bounds.min_y(),
                    plan.new_region.bounds.max_y(),
                    plan.target_node,
                    plan.next_epoch,
                ),
                Err(err) => format!("Error: {err}"),
            },
            AdminCommand::Merge {
                survivor_id,
                absorbed_id,
            } => match self.request_merge_regions(survivor_id, absorbed_id).await {
                Ok(plan) => format!(
                    "Initiated live merge: Region #{} (node #{}) -> Region #{} (node #{}, bounds {:.0}..{:.0}, {:.0}..{:.0}, epoch {})",
                    plan.absorbed_region,
                    plan.absorbed_node,
                    plan.survivor_region.id,
                    plan.survivor_node,
                    plan.survivor_region.bounds.min_x(),
                    plan.survivor_region.bounds.max_x(),
                    plan.survivor_region.bounds.min_y(),
                    plan.survivor_region.bounds.max_y(),
                    plan.next_epoch,
                ),
                Err(err) => format!("Error: {err}"),
            },
            AdminCommand::Move {
                region_id,
                target_node,
            } => match self.request_move_region(region_id, target_node).await {
                Ok(plan) => format!(
                    "Initiated live move: Region #{} from node #{} -> node #{} (epoch {})",
                    plan.region.id, plan.source_node, plan.target_node, plan.next_epoch
                ),
                Err(err) => format!("Error: {err}"),
            },
        }
    }

    async fn format_cluster_status(&self) -> String {
        let info = self.self_info.read().await.clone();
        let leader = self
            .membership
            .leader_id
            .map_or_else(|| "none".to_owned(), |id| format!("Node #{id}"));
        let mut lines = vec![format!(
            "Cluster Status | Self: Node #{} ({:?}) | Matchmaster: {leader} | Epoch: {}",
            info.node_id, info.role, self.membership.topology_epoch
        )];

        let assignments = self.membership.assignment_infos();
        if assignments.is_empty() {
            lines.push("  Active regions: none".to_owned());
        } else {
            lines.push("  Active regions:".to_owned());
            for a in assignments {
                let backup = a
                    .backup
                    .map_or_else(|| "none".to_owned(), |id| format!("Node #{id}"));
                let tank_summary = if self.owned_regions.contains(&a.region.id) {
                    let count = self
                        .world
                        .tanks()
                        .filter(|t| {
                            self.tank_regions.get(&t.id).copied().unwrap_or(a.region.id)
                                == a.region.id
                        })
                        .count();
                    format!("{count}")
                } else if let Some(cp) = self.checkpoints.get(a.region.id) {
                    format!("{} (checkpoint)", cp.tanks.len())
                } else {
                    "remote".to_owned()
                };
                lines.push(format!(
                    "    Region #{}: x=[{:.0}..{:.0}] y=[{:.0}..{:.0}] | primary=Node #{} | backup={backup} | tanks={tank_summary}",
                    a.region.id,
                    a.region.bounds.min_x(),
                    a.region.bounds.max_x(),
                    a.region.bounds.min_y(),
                    a.region.bounds.max_y(),
                    a.primary,
                ));
            }
        }

        let standbys = self.membership.standby_nodes();
        if standbys.is_empty() {
            lines.push("  Standby nodes (0 regions): none".to_owned());
        } else {
            let formatted: Vec<String> = standbys.iter().map(|id| format!("Node #{id}")).collect();
            lines.push(format!(
                "  Standby nodes (0 regions): {}",
                formatted.join(", ")
            ));
        }

        lines.join("\n")
    }

    /// Matchmaster API: validates and initiates a live 2D split of `region_id` along `axis`.
    pub async fn request_split_region(
        &mut self,
        region_id: RegionId,
        axis: SplitAxis,
        coord: Option<f32>,
        target_node: Option<NodeId>,
    ) -> Result<SplitPlan, String> {
        self.ensure_matchmaster_for_migration().await?;
        let min_extent = 2.0 * simulation::config::arena::HANDOFF_HALF_WIDTH;
        let plan = self
            .membership
            .plan_split(region_id, axis, coord, target_node, min_extent)?;
        self.pending_migration = Some(PendingMigration::Split(plan));

        let op = RegionMigrationOp::Split {
            kept_region: plan.kept_region,
            new_region: plan.new_region,
            target_node: plan.target_node,
        };
        let my_id = self.self_info.read().await.node_id;
        if plan.source_node == my_id {
            self.execute_migration_op(op, plan.next_epoch).await;
        } else {
            let _ = self
                .mesh
                .send_to_node(
                    plan.source_node,
                    ShardMeshMessage::RegionMigrationOrder {
                        op,
                        epoch: plan.next_epoch,
                    },
                )
                .await;
        }
        Ok(plan)
    }

    /// Matchmaster API: validates and initiates a live merge of two edge-adjacent regions.
    pub async fn request_merge_regions(
        &mut self,
        survivor_id: RegionId,
        absorbed_id: RegionId,
    ) -> Result<MergePlan, String> {
        self.ensure_matchmaster_for_migration().await?;
        let plan = self.membership.plan_merge(survivor_id, absorbed_id)?;
        self.pending_migration = Some(PendingMigration::Merge(plan));

        let op = RegionMigrationOp::Merge {
            absorbed_region: plan.absorbed_region,
            survivor_region: plan.survivor_region,
            survivor_node: plan.survivor_node,
        };
        let my_id = self.self_info.read().await.node_id;
        if plan.absorbed_node == my_id {
            self.execute_migration_op(op, plan.next_epoch).await;
        } else {
            let _ = self
                .mesh
                .send_to_node(
                    plan.absorbed_node,
                    ShardMeshMessage::RegionMigrationOrder {
                        op,
                        epoch: plan.next_epoch,
                    },
                )
                .await;
        }
        Ok(plan)
    }

    /// Matchmaster API: validates and initiates a live wholesale move of `region_id` to `target_node`.
    pub async fn request_move_region(
        &mut self,
        region_id: RegionId,
        target_node: NodeId,
    ) -> Result<MovePlan, String> {
        self.ensure_matchmaster_for_migration().await?;
        let plan = self.membership.plan_move(region_id, target_node)?;
        self.pending_migration = Some(PendingMigration::Move(plan));

        let op = RegionMigrationOp::Move {
            region: plan.region,
            target_node: plan.target_node,
        };
        let my_id = self.self_info.read().await.node_id;
        if plan.source_node == my_id {
            self.execute_migration_op(op, plan.next_epoch).await;
        } else {
            let _ = self
                .mesh
                .send_to_node(
                    plan.source_node,
                    ShardMeshMessage::RegionMigrationOrder {
                        op,
                        epoch: plan.next_epoch,
                    },
                )
                .await;
        }
        Ok(plan)
    }

    /// Automatically initiates a live region `move` on the Matchmaster whenever automatic
    /// rebalancing is active and alive server region counts differ by 2 or more (`max - min >= 2`).
    async fn maybe_auto_rebalance(&mut self) {
        if !self.rebalance_needed {
            return;
        }
        let my_info = self.self_info.read().await.clone();
        if my_info.role != NodeRole::Matchmaster
            || self.pending_migration.is_some()
            || self.bully.is_in_progress()
        {
            return;
        }
        let Some(plan) = self.membership.next_rebalance_move() else {
            self.rebalance_needed = false;
            return;
        };
        let peers = self.mesh.connected_peers().await;
        let is_reachable =
            |id: NodeId| id == my_info.node_id || peers.iter().any(|p| p.node_id == id);
        if !is_reachable(plan.source_node) || !is_reachable(plan.target_node) {
            return;
        }
        println!(
            "Auto-rebalancing Region #{} from node #{} -> node #{} (epoch {})",
            plan.region.id, plan.source_node, plan.target_node, plan.next_epoch
        );
        let _ = self
            .request_move_region(plan.region.id, plan.target_node)
            .await;
    }

    async fn ensure_matchmaster_for_migration(&self) -> Result<(), String> {
        let info = self.self_info.read().await.clone();
        if info.role != NodeRole::Matchmaster {
            let leader = self
                .membership
                .leader_id
                .map_or_else(|| "unknown".to_owned(), |id| format!("Node #{id}"));
            return Err(format!(
                "Node #{} is not the current Matchmaster (leader: {leader})",
                info.node_id
            ));
        }
        if self.pending_migration.is_some() {
            return Err("Another region migration is already in progress".to_owned());
        }
        Ok(())
    }

    async fn resolve_node_udp(&self, node_id: NodeId) -> Option<SocketAddr> {
        if let Some(m) = self.membership.member(node_id) {
            return Some(m.udp_addr);
        }
        let info = self.self_info.read().await;
        if info.node_id == node_id {
            return Some(info.udp_addr);
        }
        drop(info);
        self.mesh
            .connected_peers()
            .await
            .into_iter()
            .find(|p| p.node_id == node_id)
            .map(|p| p.udp_addr)
    }

    async fn execute_migration_op(&mut self, op: RegionMigrationOp, epoch: u64) {
        let now = Instant::now();
        let my_id = self.self_info.read().await.node_id;

        match op {
            RegionMigrationOp::Split {
                kept_region,
                new_region,
                target_node,
            } => {
                let tank_ids: Vec<u32> = self
                    .world
                    .tanks()
                    .filter(|t| {
                        self.tank_regions
                            .get(&t.id)
                            .copied()
                            .unwrap_or(kept_region.id)
                            == kept_region.id
                            && new_region
                                .bounds
                                .contains_partition(t.pos, simulation::config::arena::SIZE)
                    })
                    .map(|t| t.id)
                    .collect();

                if target_node == my_id {
                    self.owned_regions.insert(new_region.id);
                    for tid in tank_ids {
                        self.tank_regions.insert(tid, new_region.id);
                        if let Some(addr) = self.clients.addr_for_tank(tid) {
                            self.send_packet(
                                &Packet::AssignTank {
                                    tank_id: tid,
                                    region_id: new_region.id,
                                },
                                addr,
                            )
                            .await;
                        }
                    }
                    self.send_transfer_ack(new_region.id, my_id, epoch).await;
                    return;
                }

                let bullets = self.world.drain_bullets_in_rect(new_region.bounds);
                let (tanks, client_routes) = self
                    .extract_and_redirect_tanks(&tank_ids, new_region.id, target_node, now)
                    .await;
                self.dispatch_region_transfer(
                    target_node,
                    new_region,
                    tanks,
                    bullets,
                    client_routes,
                    epoch,
                )
                .await;
            }
            RegionMigrationOp::Merge {
                absorbed_region,
                survivor_region,
                survivor_node,
            } => {
                if survivor_node == my_id {
                    let affected: Vec<u32> = self
                        .tank_regions
                        .iter()
                        .filter_map(|(&tid, &rid)| (rid == absorbed_region).then_some(tid))
                        .collect();
                    for tid in affected {
                        self.tank_regions.insert(tid, survivor_region.id);
                        if let Some(addr) = self.clients.addr_for_tank(tid) {
                            self.send_packet(
                                &Packet::AssignTank {
                                    tank_id: tid,
                                    region_id: survivor_region.id,
                                },
                                addr,
                            )
                            .await;
                        }
                    }
                    self.owned_regions.remove(&absorbed_region);
                    self.world.clear_ghosts_from_region(absorbed_region);
                    self.send_transfer_ack(survivor_region.id, my_id, epoch)
                        .await;
                    return;
                }

                let tank_ids: Vec<u32> = self
                    .world
                    .tanks()
                    .filter(|t| {
                        self.tank_regions
                            .get(&t.id)
                            .copied()
                            .unwrap_or(absorbed_region)
                            == absorbed_region
                    })
                    .map(|t| t.id)
                    .collect();
                let absorbed_bounds = self
                    .membership
                    .region(absorbed_region)
                    .map(|r| r.bounds)
                    .unwrap_or(survivor_region.bounds);
                let bullets = self.world.drain_bullets_in_rect(absorbed_bounds);
                self.owned_regions.remove(&absorbed_region);
                self.world.clear_ghosts_from_region(absorbed_region);
                let (tanks, client_routes) = self
                    .extract_and_redirect_tanks(&tank_ids, survivor_region.id, survivor_node, now)
                    .await;
                self.dispatch_region_transfer(
                    survivor_node,
                    survivor_region,
                    tanks,
                    bullets,
                    client_routes,
                    epoch,
                )
                .await;
            }
            RegionMigrationOp::Move {
                region,
                target_node,
            } => {
                let tank_ids: Vec<u32> = self
                    .world
                    .tanks()
                    .filter(|t| {
                        self.tank_regions.get(&t.id).copied().unwrap_or(region.id) == region.id
                    })
                    .map(|t| t.id)
                    .collect();
                let bullets = self.world.drain_bullets_in_rect(region.bounds);
                self.owned_regions.remove(&region.id);
                let (tanks, client_routes) = self
                    .extract_and_redirect_tanks(&tank_ids, region.id, target_node, now)
                    .await;
                self.dispatch_region_transfer(
                    target_node,
                    region,
                    tanks,
                    bullets,
                    client_routes,
                    epoch,
                )
                .await;
            }
        }
    }

    async fn extract_and_redirect_tanks(
        &mut self,
        tank_ids: &[u32],
        target_region_id: RegionId,
        target_node: NodeId,
        now: Instant,
    ) -> (Vec<TankTransferState>, Vec<(u32, SocketAddr)>) {
        let target_udp = self.resolve_node_udp(target_node).await;
        let mut tanks = Vec::with_capacity(tank_ids.len());
        let mut client_routes = Vec::new();

        for &tank_id in tank_ids {
            if let Some(state) = self.world.export_tank(tank_id) {
                tanks.push(state);
            }
            self.tank_regions.remove(&tank_id);
            if let Some(addr) = self
                .clients
                .remove_by_tank_id(tank_id)
                .or_else(|| self.pending_clients.remove(&tank_id))
            {
                client_routes.push((tank_id, addr));
                if let Some(new_udp_addr) = target_udp {
                    self.recent_redirects.insert(
                        addr,
                        RedirectRecord {
                            tank_id,
                            new_udp_addr,
                            region_id: target_region_id,
                            expires_at: now + self.client_timeout,
                        },
                    );
                    self.send_packet(
                        &Packet::RedirectShard {
                            tank_id,
                            new_udp_addr,
                            region_id: target_region_id,
                        },
                        addr,
                    )
                    .await;
                    self.send_region_layout_to(addr).await;
                }
            }
        }
        (tanks, client_routes)
    }

    async fn dispatch_region_transfer(
        &mut self,
        target_node: NodeId,
        region: Region,
        tanks: Vec<TankTransferState>,
        bullets: Vec<protocol::BulletTransfer>,
        client_routes: Vec<(u32, SocketAddr)>,
        epoch: u64,
    ) {
        let my_id = self.self_info.read().await.node_id;
        if target_node == my_id {
            self.handle_region_transfer(region, tanks, bullets, client_routes, epoch)
                .await;
        } else {
            let msg = ShardMeshMessage::RegionTransfer {
                region,
                tanks,
                bullets,
                client_routes,
                epoch,
            };
            let _ = self.mesh.send_to_node(target_node, msg).await;
        }
    }

    async fn handle_region_transfer(
        &mut self,
        region: Region,
        tanks: Vec<TankTransferState>,
        bullets: Vec<protocol::BulletTransfer>,
        client_routes: Vec<(u32, SocketAddr)>,
        epoch: u64,
    ) {
        let now = Instant::now();
        let my_id = self.self_info.read().await.node_id;
        self.owned_regions.insert(region.id);
        self.world.clear_ghosts_from_region(region.id);

        for tank in &tanks {
            self.world.import_tank(tank);
            self.tank_regions.insert(tank.id, region.id);
        }
        for bullet in bullets {
            self.world.spawn_transferred_bullet(bullet);
        }
        for (tank_id, addr) in client_routes {
            self.pending_clients.remove(&tank_id);
            self.early_resumes.remove(&tank_id);
            self.recent_redirects.remove(&addr);
            self.clients.ensure_transferred(addr, tank_id, now);
            self.send_packet(
                &Packet::AssignTank {
                    tank_id,
                    region_id: region.id,
                },
                addr,
            )
            .await;
            let snap = Packet::ServerSnap(self.world.snapshot());
            self.send_packet(&snap, addr).await;
        }

        println!(
            "Node #{my_id} imported region #{} (epoch {epoch}, {} tank(s))",
            region.id,
            tanks.len()
        );
        self.send_transfer_ack(region.id, my_id, epoch).await;
    }

    async fn send_transfer_ack(&mut self, region_id: RegionId, new_owner: NodeId, epoch: u64) {
        if self.self_info.read().await.role == NodeRole::Matchmaster {
            self.handle_region_transfer_ack(region_id, new_owner, epoch)
                .await;
        } else if let Some(leader_id) = self.membership.leader_id {
            let _ = self
                .mesh
                .send_to_node(
                    leader_id,
                    ShardMeshMessage::RegionTransferAck {
                        region_id,
                        new_owner,
                        epoch,
                    },
                )
                .await;
        }
    }

    async fn handle_region_transfer_ack(
        &mut self,
        region_id: RegionId,
        new_owner: NodeId,
        epoch: u64,
    ) {
        let Some(pending) = self.pending_migration else {
            return;
        };
        if !pending.matches_ack(region_id, new_owner, epoch) {
            return;
        }
        self.pending_migration = None;
        match pending {
            PendingMigration::Split(plan) => {
                self.membership.commit_split(&plan);
                println!(
                    "Committed live split -> Region #{} (node #{}) + Region #{} (node #{}) at epoch {}",
                    plan.kept_region.id,
                    plan.source_node,
                    plan.new_region.id,
                    plan.target_node,
                    self.membership.topology_epoch
                );
            }
            PendingMigration::Merge(plan) => {
                self.membership.commit_merge(&plan);
                println!(
                    "Committed live merge -> Region #{} absorbed into Region #{} (node #{}) at epoch {}",
                    plan.absorbed_region,
                    plan.survivor_region.id,
                    plan.survivor_node,
                    self.membership.topology_epoch
                );
            }
            PendingMigration::Move(plan) => {
                self.membership.commit_move(&plan);
                println!(
                    "Committed live move -> Region #{} moved to node #{} at epoch {}",
                    plan.region.id, plan.target_node, self.membership.topology_epoch
                );
            }
        }
        self.broadcast_topology().await;
    }

    async fn primary_region_id(&self) -> RegionId {
        if let Some(&id) = self.owned_regions.iter().min() {
            id
        } else {
            self.self_info.read().await.initial_region
        }
    }

    async fn primary_region_obj(&self) -> Region {
        let id = self.primary_region_id().await;
        self.membership
            .region(id)
            .unwrap_or_else(|| sector::default_region_for_id(id))
    }

    async fn send_packet(&self, packet: &Packet, addr: SocketAddr) {
        let Ok(bytes) = protocol::serialize_packet(packet) else {
            eprintln!("Failed to serialize packet for {addr}");
            return;
        };
        if let Err(err) = self.socket.send_to(&bytes, addr).await {
            eprintln!("Failed to send packet to {addr}: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec2;
    use protocol::{DEFAULT_REGION_A, DEFAULT_REGION_B, NodeRole};
    use std::net::Ipv4Addr;

    async fn spawn_test_node(
        node_id: NodeId,
        initial_region: RegionId,
    ) -> (ShardServer, ClusterNodeInfo) {
        spawn_test_node_with_role(node_id, initial_region, NodeRole::Worker).await
    }

    #[tokio::test]
    async fn overlap_zone_ghost_replication_and_bidirectional_handoff() {
        let (mut srv_a, _info_a) = spawn_test_node(1, DEFAULT_REGION_A).await;
        let (mut srv_b, info_b) = spawn_test_node(2, DEFAULT_REGION_B).await;

        // Connect A and B directly over TCP ShardMesh.
        srv_a.mesh.ensure_connected(info_b.clone()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while srv_a.mesh.connected_peers().await.is_empty()
            || srv_b.mesh.connected_peers().await.is_empty()
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "mesh failed to connect"
            );
            time::sleep(Duration::from_millis(20)).await;
        }

        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client_sock.local_addr().unwrap();

        async fn wait_for<F>(server: &mut ShardServer, predicate: F)
        where
            F: Fn(&ShardServer) -> bool,
        {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            while !predicate(server) {
                let ev = time::timeout_at(deadline, server.mesh_rx.recv())
                    .await
                    .expect("timed out waiting for expected shard state")
                    .expect("mesh channel closed");
                server.handle_mesh_event(ev).await;
            }
        }

        // 1. Place tank in A's overlap zone Z (x = 950).
        let tank_id = srv_a.world.spawn_tank_at(100, Vec2::new(950.0, 700.0)).id;
        srv_a.tank_regions.insert(tank_id, DEFAULT_REGION_A);
        srv_a
            .clients
            .insert_transferred(client_addr, tank_id, Instant::now());

        srv_a.process_overlap_and_handoffs(Instant::now()).await;
        wait_for(&mut srv_b, |s| s.world.ghost_tank(tank_id).is_some()).await;

        // Tank is still owned by A, replicated as ghost on B, with zero handoff.
        assert!(srv_a.world.tank(tank_id).is_some());
        assert!(srv_b.world.tank(tank_id).is_none());
        assert!(srv_b.world.ghost_tank(tank_id).is_some());

        // 2. Move tank past HANDOFF_MAX_X -> A hands off to B!
        srv_a.world.tank_mut(tank_id).unwrap().pos.x =
            simulation::config::arena::HANDOFF_MAX_X + 10.0;
        srv_a.process_overlap_and_handoffs(Instant::now()).await;

        // A deletes authoritative tank, keeps a bridge ghost, and sends RedirectShard to client.
        assert!(srv_a.world.tank(tank_id).is_none());
        assert!(srv_a.world.ghost_tank(tank_id).is_some());
        let mut buf = [0u8; 512];
        let (len, _) = time::timeout(Duration::from_secs(1), client_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let pkt = protocol::deserialize_packet(&buf[..len]).unwrap();
        assert_eq!(
            pkt,
            Packet::RedirectShard {
                tank_id,
                new_udp_addr: info_b.udp_addr,
                region_id: DEFAULT_REGION_B,
            }
        );

        wait_for(&mut srv_b, |s| {
            s.world.tank(tank_id).is_some() && s.world.ghost_tank(tank_id).is_none()
        })
        .await;
        assert_eq!(srv_b.tank_regions.get(&tank_id), Some(&DEFAULT_REGION_B));

        // 3. Move tank back into Z (x = 950) -> B keeps authority, A gets ghost!
        srv_b.world.tank_mut(tank_id).unwrap().pos.x = 950.0;
        srv_b.process_overlap_and_handoffs(Instant::now()).await;
        wait_for(&mut srv_a, |s| s.world.ghost_tank(tank_id).is_some()).await;
        assert!(srv_b.world.tank(tank_id).is_some());
        assert!(srv_a.world.tank(tank_id).is_none());

        // 4. Move tank past HANDOFF_MIN_X -> B hands back to A!
        srv_b.world.tank_mut(tank_id).unwrap().pos.x =
            simulation::config::arena::HANDOFF_MIN_X - 10.0;
        srv_b.process_overlap_and_handoffs(Instant::now()).await;
        assert!(srv_b.world.tank(tank_id).is_none());
        assert!(srv_b.world.ghost_tank(tank_id).is_some());
        wait_for(&mut srv_a, |s| {
            s.world.tank(tank_id).is_some() && s.world.ghost_tank(tank_id).is_none()
        })
        .await;
        assert_eq!(srv_a.tank_regions.get(&tank_id), Some(&DEFAULT_REGION_A));
    }

    #[tokio::test]
    async fn handoff_early_resume_and_bridge_ghost_survive_race() {
        let (mut srv_a, _info_a) = spawn_test_node(1, DEFAULT_REGION_A).await;
        let (mut srv_b, info_b) = spawn_test_node(2, DEFAULT_REGION_B).await;

        srv_a.mesh.ensure_connected(info_b.clone()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while srv_a.mesh.connected_peers().await.is_empty()
            || srv_b.mesh.connected_peers().await.is_empty()
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        drain_mesh(&mut srv_a).await;
        drain_mesh(&mut srv_b).await;

        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client_sock.local_addr().unwrap();

        // Client's UDP ResumeTank reaches B BEFORE TCP HandoffTransfer arrives.
        let tank_id = 303;
        srv_b
            .handle_resume_tank(client_addr, tank_id, "Speedy".to_owned())
            .await;
        assert!(srv_b.early_resumes.contains_key(&tank_id));

        // A hands off tank #303 across HANDOFF_MAX_X and keeps a bridge ghost.
        srv_a.world.spawn_tank_at(
            tank_id,
            Vec2::new(simulation::config::arena::HANDOFF_MAX_X + 15.0, 700.0),
        );
        srv_a.tank_regions.insert(tank_id, DEFAULT_REGION_A);
        srv_a
            .clients
            .insert_transferred(client_addr, tank_id, Instant::now());
        srv_a.process_overlap_and_handoffs(Instant::now()).await;
        assert!(srv_a.world.ghost_tank(tank_id).is_some());

        // Stale empty GhostSync arriving on A before B confirms must NOT erase the bridge ghost.
        srv_a
            .handle_mesh_message(
                info_b.node_id,
                ShardMeshMessage::GhostSync {
                    source_region: DEFAULT_REGION_B,
                    ghosts: Vec::new(),
                    ghost_bullets: Vec::new(),
                },
            )
            .await;
        assert!(srv_a.world.ghost_tank(tank_id).is_some());

        // Once B processes HandoffTransfer, it binds the early ResumeTank immediately and pushes
        // AssignTank + an immediate ServerSnapshot to the client without waiting for a tick.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while srv_b.world.tank(tank_id).is_none() {
            drain_mesh(&mut srv_b).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(srv_b.early_resumes.is_empty());
        assert_eq!(srv_b.world.tank(tank_id).unwrap().name, "Speedy");
        assert_eq!(srv_b.clients.addr_for_tank(tank_id), Some(client_addr));

        // Client receives AssignTank + immediate ServerSnap (plus RedirectShard from A).
        let mut saw_assign = false;
        let mut saw_snap = false;
        let mut buf = [0u8; net::RECV_BUF_SIZE];
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !saw_assign || !saw_snap {
            let (len, src) = time::timeout_at(deadline, client_sock.recv_from(&mut buf))
                .await
                .expect("timed out waiting for immediate assign + snapshot")
                .unwrap();
            let pkt = protocol::deserialize_packet(&buf[..len]).unwrap();
            if src == info_b.udp_addr {
                match pkt {
                    Packet::AssignTank {
                        tank_id: id,
                        region_id,
                    } if id == tank_id && region_id == DEFAULT_REGION_B => saw_assign = true,
                    Packet::ServerSnap(snap) if snap.tanks.iter().any(|t| t.id == tank_id) => {
                        saw_snap = true
                    }
                    _ => {}
                }
            }
        }

        // B's immediate GhostSync clears bridge protection and confirms the ghost on A.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while srv_a.bridge_ghosts.contains_key(&tank_id) {
            drain_mesh(&mut srv_a).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(srv_a.world.ghost_tank(tank_id).is_some());
    }

    async fn spawn_test_node_with_role(
        node_id: NodeId,
        initial_region: RegionId,
        role: NodeRole,
    ) -> (ShardServer, ClusterNodeInfo) {
        let identity = NodeIdentity::generate();
        let info = ClusterNodeInfo {
            node_id,
            role,
            initial_region,
            udp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            tcp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            verifying_key: identity.verifying_key_bytes(),
        };
        let self_state = Arc::new(RwLock::new(info));
        let directory = Arc::new(RwLock::new(std::collections::BTreeMap::new()));
        let (mesh, tcp_addr, mesh_rx) = ShardMeshHandle::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Arc::clone(&self_state),
        )
        .await
        .unwrap();

        let server = ShardServer::bind(
            "127.0.0.1:0",
            Arc::clone(&self_state),
            directory,
            mesh,
            mesh_rx,
            identity,
        )
        .await
        .unwrap();
        let udp_addr = server.local_addr().unwrap();
        {
            let mut guard = self_state.write().await;
            guard.udp_addr = udp_addr;
            guard.tcp_addr = tcp_addr;
        }
        let advertised = self_state.read().await.clone();
        (server, advertised)
    }

    #[tokio::test]
    async fn heartbeat_crash_detection_reassigns_sector_and_recovers_checkpoint() {
        let (mut master, info_m) =
            spawn_test_node_with_role(3, DEFAULT_REGION_B, NodeRole::Matchmaster).await;
        let (mut worker_a, info_a) =
            spawn_test_node_with_role(1, DEFAULT_REGION_A, NodeRole::Worker).await;
        let (mut worker_b, info_b) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;

        worker_a.mesh.ensure_connected(info_m.clone()).await;
        worker_a.mesh.ensure_connected(info_b.clone()).await;
        worker_b.mesh.ensure_connected(info_m.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.mesh.connected_peers().await.len() < 2
            || worker_a.mesh.connected_peers().await.len() < 2
            || worker_b.mesh.connected_peers().await.len() < 2
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "mesh failed to connect"
            );
            time::sleep(Duration::from_millis(20)).await;
        }

        while let Ok(ev) = master.mesh_rx.try_recv() {
            master.handle_mesh_event(ev).await;
        }
        while let Ok(ev) = worker_a.mesh_rx.try_recv() {
            worker_a.handle_mesh_event(ev).await;
        }
        while let Ok(ev) = worker_b.mesh_rx.try_recv() {
            worker_b.handle_mesh_event(ev).await;
        }

        // Wait until worker_a learns the Matchmaster's topology update.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while worker_a.membership.backup_for(DEFAULT_REGION_A).is_none() {
            let ev = time::timeout_at(deadline, worker_a.mesh_rx.recv())
                .await
                .expect("worker_a timed out waiting for topology")
                .unwrap();
            worker_a.handle_mesh_event(ev).await;
        }

        let backup_a = master.membership.backup_for(DEFAULT_REGION_A).unwrap();
        assert_ne!(backup_a, info_a.node_id);

        // Spawn a tank on worker_a and replicate a checkpoint to its backup.
        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client_sock.local_addr().unwrap();
        let tank_id = worker_a.world.spawn_tank_at(77, Vec2::new(300.0, 500.0)).id;
        worker_a.tank_regions.insert(tank_id, DEFAULT_REGION_A);
        worker_a
            .clients
            .insert_transferred(client_addr, tank_id, Instant::now());
        worker_a.replicate_checkpoints().await;

        let backup_server = if backup_a == info_b.node_id {
            &mut worker_b
        } else {
            &mut master
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while backup_server.checkpoints.get(DEFAULT_REGION_A).is_none() {
            let ev = time::timeout_at(deadline, backup_server.mesh_rx.recv())
                .await
                .expect("timed out waiting for checkpoint")
                .unwrap();
            backup_server.handle_mesh_event(ev).await;
        }

        // Simulate worker_a silence beyond FAILURE_TIMEOUT_MS (1500 ms) while worker_b stays alive.
        let future = Instant::now() + Duration::from_millis(health_cfg::FAILURE_TIMEOUT_MS + 50);
        master.health.record_response(info_b.node_id, future);
        master.on_heartbeat_tick(future).await;
        assert!(!master.membership.is_alive(info_a.node_id));
        assert_eq!(
            master.membership.primary_for(DEFAULT_REGION_A),
            Some(backup_a)
        );

        let expected_udp = if backup_a == info_b.node_id {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            while !worker_b.owned_regions.contains(&DEFAULT_REGION_A) {
                let ev = time::timeout_at(deadline, worker_b.mesh_rx.recv())
                    .await
                    .expect("timed out waiting for takeover")
                    .unwrap();
                worker_b.handle_mesh_event(ev).await;
            }
            assert!(worker_b.world.tank(tank_id).is_some());
            info_b.udp_addr
        } else {
            assert!(master.owned_regions.contains(&DEFAULT_REGION_A));
            assert!(master.world.tank(tank_id).is_some());
            info_m.udp_addr
        };

        let mut buf = [0u8; 512];
        let (len, _) = time::timeout(Duration::from_secs(1), client_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let pkt = protocol::deserialize_packet(&buf[..len]).unwrap();
        assert_eq!(
            pkt,
            Packet::RedirectShard {
                tank_id,
                new_udp_addr: expected_udp,
                region_id: DEFAULT_REGION_A,
            }
        );
    }

    async fn drain_mesh(server: &mut ShardServer) {
        while let Ok(ev) = server.mesh_rx.try_recv() {
            server.handle_mesh_event(ev).await;
        }
    }

    #[tokio::test]
    async fn bully_election_elects_highest_handles_crash_and_rejoin() {
        let (mut n1, _info1) =
            spawn_test_node_with_role(1, DEFAULT_REGION_A, NodeRole::Worker).await;
        let (mut n2, info2) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;
        let (mut n3, info3) =
            spawn_test_node_with_role(3, DEFAULT_REGION_B, NodeRole::Worker).await;

        n1.mesh.ensure_connected(info2.clone()).await;
        n1.mesh.ensure_connected(info3.clone()).await;
        n2.mesh.ensure_connected(info3.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while n1.mesh.connected_peers().await.len() < 2
            || n2.mesh.connected_peers().await.len() < 2
            || n3.mesh.connected_peers().await.len() < 2
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }

        drain_mesh(&mut n1).await;
        drain_mesh(&mut n2).await;
        drain_mesh(&mut n3).await;

        // 1. Lowest node initiates election -> Node 3 wins and all recognize Node 3.
        let now = Instant::now();
        n1.start_bully_election(now).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while n1.membership.leader_id != Some(3)
            || n2.membership.leader_id != Some(3)
            || n3.membership.leader_id != Some(3)
        {
            drain_mesh(&mut n1).await;
            drain_mesh(&mut n2).await;
            drain_mesh(&mut n3).await;
            assert!(
                tokio::time::Instant::now() < deadline,
                "Node 3 was not elected"
            );
            time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(n3.self_info.read().await.role, NodeRole::Matchmaster);

        // Drain any duplicate Coordinator(3) sent concurrently during round 1 before simulating crash.
        time::sleep(Duration::from_millis(40)).await;
        drain_mesh(&mut n1).await;
        drain_mesh(&mut n2).await;
        drain_mesh(&mut n3).await;

        // 2. Node 3 crashes (missed heartbeats >= 1500 ms) -> Node 2 promotes itself & Node 1 updates.
        let after_crash =
            Instant::now() + Duration::from_millis(health_cfg::FAILURE_TIMEOUT_MS + 50);
        n2.on_heartbeat_tick(after_crash).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while n1.membership.leader_id != Some(2) || n2.membership.leader_id != Some(2) {
            drain_mesh(&mut n1).await;
            drain_mesh(&mut n2).await;
            assert!(
                tokio::time::Instant::now() < deadline,
                "Node 2 failed to win after crash"
            );
            time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(n2.self_info.read().await.role, NodeRole::Matchmaster);

        // 3. Node 3 rejoins and receives Node 2's Coordinator -> bullies Node 2 out!
        n3.handle_mesh_message(
            2,
            ShardMeshMessage::Coordinator {
                leader_id: 2,
                tcp_addr: info2.tcp_addr,
                udp_addr: info2.udp_addr,
            },
        )
        .await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while n1.membership.leader_id != Some(3) || n2.membership.leader_id != Some(3) {
            drain_mesh(&mut n1).await;
            drain_mesh(&mut n2).await;
            drain_mesh(&mut n3).await;
            assert!(
                tokio::time::Instant::now() < deadline,
                "Node 3 failed to reclaim leadership"
            );
            time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(n3.self_info.read().await.role, NodeRole::Matchmaster);
        assert_eq!(n2.self_info.read().await.role, NodeRole::Worker);
    }

    #[tokio::test]
    async fn total_order_sequencer_orders_concurrent_events_and_retransmits() {
        let (mut master, info_m) =
            spawn_test_node_with_role(3, DEFAULT_REGION_B, NodeRole::Matchmaster).await;
        let (mut w1, info_w1) =
            spawn_test_node_with_role(1, DEFAULT_REGION_A, NodeRole::Worker).await;
        let (mut w2, info_w2) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;

        w1.mesh.ensure_connected(info_m.clone()).await;
        w2.mesh.ensure_connected(info_m.clone()).await;
        w1.mesh.ensure_connected(info_w2.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.mesh.connected_peers().await.len() < 2
            || w1.mesh.connected_peers().await.len() < 2
            || w2.mesh.connected_peers().await.len() < 2
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        drain_mesh(&mut master).await;
        drain_mesh(&mut w1).await;
        drain_mesh(&mut w2).await;

        // Both workers propose concurrent events (eliminations for different killers).
        let id_a = EventId {
            origin_node: info_w1.node_id,
            local_seq: 1,
        };
        let id_b = EventId {
            origin_node: info_w2.node_id,
            local_seq: 1,
        };
        w1.mesh
            .send_to_node(
                info_m.node_id,
                ShardMeshMessage::ProposeEvent {
                    event_id: id_a,
                    event: GameEvent::TankEliminated {
                        victim_id: 20,
                        killer_id: 10,
                    },
                },
            )
            .await;
        w2.mesh
            .send_to_node(
                info_m.node_id,
                ShardMeshMessage::ProposeEvent {
                    event_id: id_b,
                    event: GameEvent::TankEliminated {
                        victim_id: 10,
                        killer_id: 20,
                    },
                },
            )
            .await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while w1.last_committed_event_seq < 2
            || w2.last_committed_event_seq < 2
            || master.sequencer.pending_ack_count() > 0
        {
            drain_mesh(&mut master).await;
            drain_mesh(&mut w1).await;
            drain_mesh(&mut w2).await;
            assert!(
                tokio::time::Instant::now() < deadline,
                "sequencer did not converge (w1={}, w2={}, pending={})",
                w1.last_committed_event_seq,
                w2.last_committed_event_seq,
                master.sequencer.pending_ack_count()
            );
            time::sleep(Duration::from_millis(15)).await;
        }

        // All 3 nodes have identical committed sequence & scores.
        assert_eq!(master.holdback.last_delivered_seq(), 2);
        assert_eq!(w1.world.scores, master.world.scores);
        assert_eq!(w2.world.scores, master.world.scores);
        assert_eq!(w1.world.scores.get(&10), Some(&1));
        assert_eq!(w1.world.scores.get(&20), Some(&1));

        // Verify missing ack triggers retransmission over TCP.
        let id_c = EventId {
            origin_node: info_m.node_id,
            local_seq: 99,
        };
        let t0 = Instant::now();
        master
            .sequence_and_broadcast(id_c, GameEvent::MatchStateChanged { active: false }, t0)
            .await;
        assert_eq!(master.sequencer.pending_ack_count(), 1);
        master
            .retransmit_unacked_events(
                t0 + Duration::from_millis(seq_cfg::ACK_RETRANSMIT_INTERVAL_MS + 10),
            )
            .await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while w1.last_committed_event_seq < 3 || w2.last_committed_event_seq < 3 {
            drain_mesh(&mut w1).await;
            drain_mesh(&mut w2).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(!w1.world.match_active);
        assert!(!w2.world.match_active);
    }

    #[tokio::test]
    async fn byzantine_equivocating_matchmaster_is_caught_and_replaced() {
        let (mut evil_master, info_m) =
            spawn_test_node_with_role(3, DEFAULT_REGION_B, NodeRole::Matchmaster).await;
        evil_master.fault_mode = ByzantineFaultMode::EquivocateOnSeq(1);
        let (mut w1, info_w1) =
            spawn_test_node_with_role(1, DEFAULT_REGION_A, NodeRole::Worker).await;
        let (mut w2, info_w2) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;

        w1.mesh.ensure_connected(info_m.clone()).await;
        w2.mesh.ensure_connected(info_m.clone()).await;
        w1.mesh.ensure_connected(info_w2.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while evil_master.mesh.connected_peers().await.len() < 2
            || w1.mesh.connected_peers().await.len() < 2
            || w2.mesh.connected_peers().await.len() < 2
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        drain_mesh(&mut evil_master).await;
        drain_mesh(&mut w1).await;
        drain_mesh(&mut w2).await;

        // Equivocating Matchmaster signs conflicting events for seq = 1 and sends them to w1 vs w2!
        let ev_id = EventId {
            origin_node: info_w1.node_id,
            local_seq: 1,
        };
        evil_master
            .sequence_and_broadcast(
                ev_id,
                GameEvent::TankEliminated {
                    victim_id: 20,
                    killer_id: 10,
                },
                Instant::now(),
            )
            .await;

        // Workers cross-check over TCP, detect equivocation, mark node #3 Byzantine,
        // broadcast ByzantineAccusation, and elect node #2 as the new honest Matchmaster!
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !w1.byzantine.is_excluded(3)
            || !w2.byzantine.is_excluded(3)
            || w1.membership.leader_id != Some(2)
            || w2.membership.leader_id != Some(2)
        {
            drain_mesh(&mut w1).await;
            drain_mesh(&mut w2).await;
            drain_mesh(&mut evil_master).await;
            assert!(
                tokio::time::Instant::now() < deadline,
                "failed to replace Byzantine leader (w1_excl={}, w2_excl={}, w1_lead={:?}, w2_lead={:?})",
                w1.byzantine.is_excluded(3),
                w2.byzantine.is_excluded(3),
                w1.membership.leader_id,
                w2.membership.leader_id,
            );
            time::sleep(Duration::from_millis(15)).await;
        }

        // Neither fraudulent proposal mutated simulation scores!
        assert!(w1.world.scores.is_empty());
        assert!(w2.world.scores.is_empty());
        assert_eq!(w2.self_info.read().await.role, NodeRole::Matchmaster);

        // New honest Matchmaster (#2) sequences a legitimate event; #1 verifies & applies cleanly!
        let clean_id = EventId {
            origin_node: info_w2.node_id,
            local_seq: 1,
        };
        w2.sequence_and_broadcast(
            clean_id,
            GameEvent::TankEliminated {
                victim_id: 20,
                killer_id: 10,
            },
            Instant::now(),
        )
        .await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while w1.world.scores.get(&10) != Some(&1) {
            drain_mesh(&mut w1).await;
            drain_mesh(&mut w2).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(w2.world.scores.get(&10), Some(&1));
    }

    #[tokio::test]
    async fn powerup_initial_sync_and_15s_respawn_converge_across_workers() {
        let (mut master, info_m) =
            spawn_test_node_with_role(3, DEFAULT_REGION_B, NodeRole::Matchmaster).await;
        let (mut w1, info_w1) =
            spawn_test_node_with_role(1, DEFAULT_REGION_A, NodeRole::Worker).await;
        let (mut w2, info_w2) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;

        w1.mesh.ensure_connected(info_m.clone()).await;
        w2.mesh.ensure_connected(info_m.clone()).await;
        w1.mesh.ensure_connected(info_w2.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.mesh.connected_peers().await.len() < 2
            || w1.mesh.connected_peers().await.len() < 2
            || w2.mesh.connected_peers().await.len() < 2
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let expected_powerups = master.world.snapshot().powerups;
        while w1.world.snapshot().powerups != expected_powerups
            || w2.world.snapshot().powerups != expected_powerups
        {
            drain_mesh(&mut master).await;
            drain_mesh(&mut w1).await;
            drain_mesh(&mut w2).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // Collect powerup #1 via sequencer.
        let kind = master.world.powerups[&1].1;
        master
            .sequence_and_broadcast(
                EventId {
                    origin_node: info_w1.node_id,
                    local_seq: 1,
                },
                GameEvent::PowerUpCollected {
                    powerup_id: 1,
                    tank_id: 10,
                    kind,
                },
                Instant::now(),
            )
            .await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while w1.world.powerups.contains_key(&1) || w2.world.powerups.contains_key(&1) {
            drain_mesh(&mut master).await;
            drain_mesh(&mut w1).await;
            drain_mesh(&mut w2).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(master.world.has_pending_powerup_respawns());

        // Advance Matchmaster past 15s (460 ticks at 30 Hz) -> emits & broadcasts PowerUpSpawned.
        for _ in 0..460 {
            master.world.step_with_spawner(net::TICK_DT, true);
        }
        master.propose_pending_events().await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !w1.world.powerups.contains_key(&1) || !w2.world.powerups.contains_key(&1) {
            drain_mesh(&mut master).await;
            drain_mesh(&mut w1).await;
            drain_mesh(&mut w2).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(w1.world.powerups.get(&1), master.world.powerups.get(&1));
        assert_eq!(w2.world.powerups.get(&1), master.world.powerups.get(&1));
        let respawned_pos = w1.world.powerups[&1].0;
        assert!(w1.world.map.is_tank_reachable(respawned_pos));
    }

    #[tokio::test]
    async fn bullet_replicates_as_ghost_across_crossover_zone_and_transfers() {
        let (mut srv_a, _info_a) = spawn_test_node(1, DEFAULT_REGION_A).await;
        let (mut srv_b, info_b) = spawn_test_node(2, DEFAULT_REGION_B).await;

        srv_a.mesh.ensure_connected(info_b.clone()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while srv_a.mesh.connected_peers().await.is_empty()
            || srv_b.mesh.connected_peers().await.is_empty()
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        drain_mesh(&mut srv_a).await;
        drain_mesh(&mut srv_b).await;

        // 1. Bullet in Sector A inside crossover zone Z (x = 950) replicates as ghost to Sector B.
        srv_a
            .world
            .spawn_transferred_bullet(protocol::BulletTransfer {
                owner_id: 1,
                pos: Vec2::new(950.0, 700.0),
                vel: Vec2::new(750.0, 0.0),
                ttl: 2.0,
            });
        srv_a.forward_crossing_bullets().await;
        srv_a.process_overlap_and_handoffs(Instant::now()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !srv_b.world.has_ghost_bullets() {
            drain_mesh(&mut srv_b).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(srv_b.world.snapshot().bullets.len(), 1);

        // 2. Bullet crosses split line (x = 1010) -> transfers to B and stays visible on A as ghost!
        srv_a.world.bullets[0].pos.x = 1010.0;
        srv_a.forward_crossing_bullets().await;
        srv_a.process_overlap_and_handoffs(Instant::now()).await;
        assert!(srv_a.world.bullets.is_empty());
        assert_eq!(srv_a.world.ghost_bullets().count(), 1);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while srv_b.world.bullets.is_empty() {
            drain_mesh(&mut srv_b).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        srv_b.process_overlap_and_handoffs(Instant::now()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !srv_a.world.has_ghost_bullets() {
            drain_mesh(&mut srv_a).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(srv_a.world.snapshot().bullets.len(), 1);

        // 3. Bullet past HANDOFF_MAX_X but inside GHOST_VISIBILITY_MARGIN stays ghosted on A.
        srv_b.world.bullets[0].pos.x = simulation::config::arena::HANDOFF_MAX_X + 20.0;
        srv_b.process_overlap_and_handoffs(Instant::now()).await;
        time::sleep(Duration::from_millis(30)).await;
        drain_mesh(&mut srv_a).await;
        assert_eq!(srv_a.world.ghost_bullets().count(), 1);

        // 4. Bullet exits outer ghost-visibility margin (x > GHOST_MAX_X) -> ghost cleared on A!
        srv_b.world.bullets[0].pos.x = simulation::config::arena::GHOST_MAX_X + 20.0;
        srv_b.process_overlap_and_handoffs(Instant::now()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while srv_a.world.has_ghost_bullets() {
            drain_mesh(&mut srv_a).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(srv_a.world.snapshot().bullets.is_empty());
    }

    #[tokio::test]
    async fn leader_crash_triggers_bully_promotion_and_orphaned_sector_takeover() {
        let (mut master, info_m) =
            spawn_test_node_with_role(3, DEFAULT_REGION_A, NodeRole::Matchmaster).await;
        let (mut worker, info_w) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;

        worker.mesh.ensure_connected(info_m.clone()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.mesh.connected_peers().await.is_empty()
            || worker.mesh.connected_peers().await.is_empty()
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        drain_mesh(&mut master).await;
        drain_mesh(&mut worker).await;

        // Wait until worker receives topology and a SectorA checkpoint from the Matchmaster.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while worker.membership.primary_for(DEFAULT_REGION_A) != Some(info_m.node_id) {
            drain_mesh(&mut worker).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client_sock.local_addr().unwrap();
        let tank_id = master.world.spawn_tank_at(55, Vec2::new(250.0, 400.0)).id;
        master.tank_regions.insert(tank_id, DEFAULT_REGION_A);
        master
            .clients
            .insert_transferred(client_addr, tank_id, Instant::now());
        master.replicate_checkpoints().await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while worker.checkpoints.get(DEFAULT_REGION_A).is_none() {
            drain_mesh(&mut worker).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // Simulate Matchmaster #3 crashing: worker detects timeout, wins Bully election,
        // promotes to Matchmaster, and immediately recovers SectorA from checkpoint!
        let future = Instant::now() + Duration::from_millis(health_cfg::FAILURE_TIMEOUT_MS + 50);
        worker.on_heartbeat_tick(future).await;

        assert_eq!(worker.self_info.read().await.role, NodeRole::Matchmaster);
        assert_eq!(worker.membership.leader_id, Some(info_w.node_id));
        assert!(worker.owned_regions.contains(&DEFAULT_REGION_A));
        assert!(worker.world.tank(tank_id).is_some());

        let mut buf = [0u8; 512];
        let (len, _) = time::timeout(Duration::from_secs(1), client_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let pkt = protocol::deserialize_packet(&buf[..len]).unwrap();
        assert_eq!(
            pkt,
            Packet::RedirectShard {
                tank_id,
                new_udp_addr: info_w.udp_addr,
                region_id: DEFAULT_REGION_A,
            }
        );
    }

    #[tokio::test]
    async fn higher_id_rejoin_reclaims_matchmaster_on_topology_update() {
        let (mut low_leader, info_low) =
            spawn_test_node_with_role(2, DEFAULT_REGION_A, NodeRole::Matchmaster).await;
        let (mut high_rejoin, info_high) =
            spawn_test_node_with_role(5, DEFAULT_REGION_B, NodeRole::Worker).await;

        high_rejoin.mesh.ensure_connected(info_low.clone()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while low_leader.mesh.connected_peers().await.is_empty()
            || high_rejoin.mesh.connected_peers().await.is_empty()
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }

        // low_leader accepts PeerConnected and broadcasts TopologyUpdate (leader_id = 2 < 5).
        // high_rejoin receives TopologyUpdate and immediately triggers Bully election to reclaim.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while high_rejoin.self_info.read().await.role != NodeRole::Matchmaster
            || low_leader.membership.leader_id != Some(info_high.node_id)
        {
            drain_mesh(&mut low_leader).await;
            drain_mesh(&mut high_rejoin).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        assert_eq!(
            high_rejoin.self_info.read().await.role,
            NodeRole::Matchmaster
        );
        assert_eq!(low_leader.self_info.read().await.role, NodeRole::Worker);
        assert_eq!(low_leader.membership.leader_id, Some(info_high.node_id));
    }

    #[tokio::test]
    async fn standby_node_redirects_udp_join_and_input_without_spawning_tank() {
        let (mut active, info_active) =
            spawn_test_node_with_role(1, DEFAULT_REGION_A, NodeRole::Matchmaster).await;
        let (mut standby, _info_standby) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;
        // Put node #2 into Standby (0 owned sectors).
        standby.owned_regions.clear();

        standby.mesh.ensure_connected(info_active.clone()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while active.mesh.connected_peers().await.is_empty()
            || standby.mesh.connected_peers().await.is_empty()
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while standby.membership.primary_for(DEFAULT_REGION_A) != Some(info_active.node_id) {
            drain_mesh(&mut active).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_addr = client_sock.local_addr().unwrap();

        // UDP Join to standby -> RedirectShard to active SectorA, zero local tanks spawned.
        standby.handle_join(client_addr, "Pilot".to_owned()).await;
        assert!(standby.world.tanks().next().is_none());

        let mut buf = [0u8; 512];
        let (len, _) = time::timeout(Duration::from_secs(1), client_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            protocol::deserialize_packet(&buf[..len]).unwrap(),
            Packet::RedirectShard {
                tank_id: 0,
                new_udp_addr: info_active.udp_addr,
                region_id: DEFAULT_REGION_A,
            }
        );

        // UDP Input to standby -> also RedirectShard, still zero local tanks spawned.
        standby
            .handle_input(
                client_addr,
                InputFrame {
                    seq: 1,
                    move_dir: Vec2::X,
                    aim_world: Vec2::ZERO,
                    shoot: false,
                },
            )
            .await;
        assert!(standby.world.tanks().next().is_none());
        let (len, _) = time::timeout(Duration::from_secs(1), client_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            protocol::deserialize_packet(&buf[..len]).unwrap(),
            Packet::RedirectShard {
                tank_id: 0,
                new_udp_addr: info_active.udp_addr,
                region_id: DEFAULT_REGION_A,
            }
        );
    }

    #[tokio::test]
    async fn debug_subscriber_receives_telemetry_without_spawning_tank_and_times_out() {
        let (mut srv, _info) =
            spawn_test_node_with_role(7, DEFAULT_REGION_A, NodeRole::Matchmaster).await;
        srv.client_timeout = Duration::from_millis(80);
        srv.world.spawn_tank_at(10, Vec2::new(300.0, 400.0));

        let observer_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let observer_addr = observer_sock.local_addr().unwrap();

        srv.handle_debug_subscribe(observer_addr).await;

        // Passive subscription must NEVER spawn a tank or register a gameplay client.
        assert_eq!(srv.world.tanks().count(), 1);
        assert!(srv.clients.is_empty());
        assert!(srv.debug_subscribers.contains_key(&observer_addr));

        let mut buf = [0u8; net::RECV_BUF_SIZE];
        let (len, _) = time::timeout(Duration::from_secs(1), observer_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        match protocol::deserialize_packet(&buf[..len]).unwrap() {
            Packet::DebugShardSnap(snap) => {
                assert_eq!(snap.node_id, 7);
                assert_eq!(snap.role, NodeRole::Matchmaster);
                assert_eq!(
                    snap.owned_regions.iter().map(|r| r.id).collect::<Vec<_>>(),
                    vec![DEFAULT_REGION_A]
                );
                assert_eq!(snap.authoritative_tanks.len(), 1);
                assert_eq!(snap.connected_client_count, 0);
            }
            other => panic!("expected DebugShardSnap, got {other:?}"),
        }

        // After client_timeout elapses without renewal, subscriber is pruned cleanly.
        time::sleep(Duration::from_millis(100)).await;
        srv.step_and_broadcast().await;
        assert!(!srv.debug_subscribers.contains_key(&observer_addr));
    }

    #[tokio::test]
    async fn live_region_split_merge_and_move_transfer_entities_and_standby_state() {
        let (mut master, info_m) =
            spawn_test_node_with_role(10, DEFAULT_REGION_A, NodeRole::Matchmaster).await;
        let (mut worker_b, info_b) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;
        let (mut standby, info_s) = spawn_test_node_with_role(3, 0, NodeRole::Worker).await;

        worker_b.mesh.ensure_connected(info_m.clone()).await;
        standby.mesh.ensure_connected(info_m.clone()).await;
        standby.mesh.ensure_connected(info_b.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.mesh.connected_peers().await.len() < 2
            || worker_b.mesh.connected_peers().await.len() < 2
            || standby.mesh.connected_peers().await.len() < 2
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while master.membership.standby_nodes() != vec![info_s.node_id]
            || worker_b.membership.leader_id != Some(info_m.node_id)
            || standby.membership.leader_id != Some(info_m.node_id)
        {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker_b).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // Spawn two tanks in Region #2 (owned by worker_b): one top half, one bottom half.
        let c_top = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let c_bot = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let t_top = worker_b
            .world
            .spawn_tank_at(201, Vec2::new(1500.0, 300.0))
            .id;
        let t_bot = worker_b
            .world
            .spawn_tank_at(202, Vec2::new(1500.0, 1050.0))
            .id;
        worker_b.tank_regions.insert(t_top, DEFAULT_REGION_B);
        worker_b.tank_regions.insert(t_bot, DEFAULT_REGION_B);
        worker_b
            .clients
            .insert_transferred(c_top.local_addr().unwrap(), t_top, Instant::now());
        worker_b
            .clients
            .insert_transferred(c_bot.local_addr().unwrap(), t_bot, Instant::now());
        worker_b
            .world
            .spawn_transferred_bullet(protocol::BulletTransfer {
                owner_id: t_bot,
                pos: Vec2::new(1520.0, 1050.0),
                vel: Vec2::new(750.0, 0.0),
                ttl: 1.5,
            });

        // 1. Live SPLIT Region #2 along Y midpoint (700.0) onto Standby node #3!
        let split = master
            .request_split_region(DEFAULT_REGION_B, SplitAxis::Y, None, None)
            .await
            .expect("split should succeed");
        assert_eq!(split.new_region.id, 3);
        assert_eq!(split.target_node, info_s.node_id);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.membership.topology_epoch < split.next_epoch {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker_b).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // Top tank stays on worker_b; bottom tank + bullet migrated cleanly to node #3!
        assert!(worker_b.world.tank(t_top).is_some());
        assert!(worker_b.world.tank(t_bot).is_none());
        assert!(standby.world.tank(t_bot).is_some());
        assert_eq!(standby.world.bullets.len(), 1);
        assert!(standby.owned_regions.contains(&3));
        assert!(master.membership.standby_nodes().is_empty());

        // Bottom client received RedirectShard to standby node #3.
        let mut buf = [0u8; net::RECV_BUF_SIZE];
        let mut saw_redirect = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !saw_redirect {
            let (len, _) = time::timeout_at(deadline, c_bot.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
            if let Ok(Packet::RedirectShard {
                tank_id,
                new_udp_addr,
                region_id,
            }) = protocol::deserialize_packet(&buf[..len])
                && tank_id == t_bot
                && new_udp_addr == info_s.udp_addr
                && region_id == 3
            {
                saw_redirect = true;
            }
        }

        // 2. Live MERGE Region #3 back into Region #2 -> tank & bullet return, node #3 -> Standby!
        let merge = master
            .request_merge_regions(DEFAULT_REGION_B, 3)
            .await
            .expect("merge should succeed");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.membership.topology_epoch < merge.next_epoch {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker_b).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(worker_b.world.tank(t_top).is_some());
        assert!(worker_b.world.tank(t_bot).is_some());
        assert!(standby.world.tank(t_bot).is_none());
        assert!(standby.owned_regions.is_empty());
        assert_eq!(master.membership.standby_nodes(), vec![info_s.node_id]);

        // 3. Live MOVE Region #2 wholesale from worker_b -> standby node #3!
        let mv = master
            .request_move_region(DEFAULT_REGION_B, info_s.node_id)
            .await
            .expect("move should succeed");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.membership.topology_epoch < mv.next_epoch {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker_b).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(standby.world.tank(t_top).is_some());
        assert!(standby.world.tank(t_bot).is_some());
        assert!(worker_b.owned_regions.is_empty());
        assert_eq!(master.membership.standby_nodes(), vec![info_b.node_id]);
    }

    #[tokio::test]
    async fn admin_console_reports_status_rejects_workers_and_triggers_migrations() {
        let (mut master, info_m) =
            spawn_test_node_with_role(10, DEFAULT_REGION_A, NodeRole::Matchmaster).await;
        let (mut worker, info_w) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;
        let (mut standby, info_s) = spawn_test_node_with_role(3, 0, NodeRole::Worker).await;

        worker.mesh.ensure_connected(info_m.clone()).await;
        standby.mesh.ensure_connected(info_m.clone()).await;
        standby.mesh.ensure_connected(info_w.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.mesh.connected_peers().await.len() < 2
            || worker.mesh.connected_peers().await.len() < 2
            || standby.mesh.connected_peers().await.len() < 2
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while master.membership.standby_nodes() != vec![info_s.node_id]
            || worker.membership.leader_id != Some(info_m.node_id)
            || standby.membership.leader_id != Some(info_m.node_id)
        {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // Non-Matchmaster rejects migration commands and reports current leader ID.
        let worker_reply = worker.handle_admin_line("split 1 y").await;
        assert!(worker_reply.contains("not the current Matchmaster"));
        assert!(worker_reply.contains(&format!("Node #{}", info_m.node_id)));

        // Status prints active regions + standby nodes.
        let status = master.handle_admin_line("status").await;
        assert!(status.contains("Region #1"));
        assert!(status.contains("Region #2"));
        assert!(status.contains(&format!("Node #{}", info_s.node_id)));

        // Split via CLI command succeeds and commits topology epoch 1.
        let split_reply = master.handle_admin_line("split 2 y").await;
        assert!(split_reply.contains("Initiated live split"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.membership.topology_epoch < 1 {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(master.membership.region(3).is_some());

        // Merge via CLI command returns node #3 to Standby.
        let merge_reply = master.handle_admin_line("merge 2 3").await;
        assert!(merge_reply.contains("Initiated live merge"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.membership.topology_epoch < 2 {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(master.membership.standby_nodes(), vec![info_s.node_id]);

        // Move via CLI command migrates Region #2 to standby node #3.
        let move_reply = master
            .handle_admin_line(&format!("move 2 {}", info_s.node_id))
            .await;
        assert!(move_reply.contains("Initiated live move"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.membership.topology_epoch < 3 {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(master.membership.primary_for(2), Some(info_s.node_id));
    }

    #[tokio::test]
    async fn end_to_end_multi_region_split_corner_ghosts_layout_and_merge() {
        let (mut master, info_m) =
            spawn_test_node_with_role(10, DEFAULT_REGION_A, NodeRole::Matchmaster).await;
        let (mut worker_b, info_b) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;
        let (mut standby, info_s) = spawn_test_node_with_role(3, 0, NodeRole::Worker).await;

        worker_b.mesh.ensure_connected(info_m.clone()).await;
        standby.mesh.ensure_connected(info_m.clone()).await;
        standby.mesh.ensure_connected(info_b.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.mesh.connected_peers().await.len() < 2
            || worker_b.mesh.connected_peers().await.len() < 2
            || standby.mesh.connected_peers().await.len() < 2
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while master.membership.standby_nodes() != vec![info_s.node_id]
            || worker_b.membership.leader_id != Some(info_m.node_id)
            || standby.membership.leader_id != Some(info_m.node_id)
        {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker_b).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // Attach a client in Region #1 near the 3-way T-junction (950, 700) and a client
        // in Region #2 bottom half (1500, 1050) that will be migrated during the split.
        let c_left = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let c_bot = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let t_corner = master.world.spawn_tank_at(501, Vec2::new(950.0, 700.0)).id;
        master.tank_regions.insert(t_corner, DEFAULT_REGION_A);
        master
            .clients
            .insert_transferred(c_left.local_addr().unwrap(), t_corner, Instant::now());

        let t_bot = worker_b
            .world
            .spawn_tank_at(502, Vec2::new(1500.0, 1050.0))
            .id;
        worker_b.tank_regions.insert(t_bot, DEFAULT_REGION_B);
        worker_b
            .clients
            .insert_transferred(c_bot.local_addr().unwrap(), t_bot, Instant::now());

        // (1) Live 2 -> 3 shard split of Region #2 along Y midpoint onto standby node #3.
        let split = master
            .request_split_region(DEFAULT_REGION_B, SplitAxis::Y, None, None)
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.membership.topology_epoch < split.next_epoch
            || worker_b.membership.topology_epoch < split.next_epoch
            || standby.membership.topology_epoch < split.next_epoch
        {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker_b).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(master.membership.regions().len(), 3);
        assert!(master.membership.standby_nodes().is_empty());

        // (2) Verify seamless RedirectShard to migrated client AND 3-region RegionLayout to client #1.
        let mut buf = [0u8; net::RECV_BUF_SIZE];
        let mut got_redirect = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !got_redirect {
            let (len, _) = time::timeout_at(deadline, c_bot.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
            if let Ok(Packet::RedirectShard {
                tank_id,
                new_udp_addr,
                region_id,
            }) = protocol::deserialize_packet(&buf[..len])
                && tank_id == t_bot
                && new_udp_addr == info_s.udp_addr
                && region_id == 3
            {
                got_redirect = true;
            }
        }

        let mut got_3_layout = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !got_3_layout {
            let (len, _) = time::timeout_at(deadline, c_left.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
            if let Ok(Packet::RegionLayout { epoch, regions }) =
                protocol::deserialize_packet(&buf[..len])
                && epoch == split.next_epoch
                && regions.len() == 3
            {
                got_3_layout = true;
            }
        }

        // (3) 3-way corner ghost visibility: tank #501 at (950, 700) in Region #1 replicates
        // simultaneously as a ghost to BOTH Region #2 (worker_b) AND Region #3 (standby)!
        master.process_overlap_and_handoffs(Instant::now()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while worker_b.world.ghost_tank(t_corner).is_none()
            || standby.world.ghost_tank(t_corner).is_none()
        {
            drain_mesh(&mut worker_b).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(worker_b.world.ghost_tank(t_corner).is_some());
        assert!(standby.world.ghost_tank(t_corner).is_some());

        // (4) Live 3 -> 2 merge returning node #3 to Standby and pushing 2-region RegionLayout.
        let merge = master
            .request_merge_regions(DEFAULT_REGION_B, 3)
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.membership.topology_epoch < merge.next_epoch
            || worker_b.membership.topology_epoch < merge.next_epoch
            || standby.membership.topology_epoch < merge.next_epoch
        {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker_b).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(master.membership.regions().len(), 2);
        assert_eq!(master.membership.standby_nodes(), vec![info_s.node_id]);
        assert!(standby.owned_regions.is_empty());

        let mut got_2_layout = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !got_2_layout {
            let (len, _) = time::timeout_at(deadline, c_left.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
            if let Ok(Packet::RegionLayout { epoch, regions }) =
                protocol::deserialize_packet(&buf[..len])
                && epoch == merge.next_epoch
                && regions.len() == 2
            {
                got_2_layout = true;
            }
        }
    }

    #[tokio::test]
    async fn single_worker_crash_activates_standby_and_restarted_worker_relinquishes_old_region() {
        let (mut master, info_m) =
            spawn_test_node_with_role(10, DEFAULT_REGION_A, NodeRole::Matchmaster).await;
        let (mut worker_b, info_b) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;
        let (mut standby, info_s) = spawn_test_node_with_role(3, 0, NodeRole::Worker).await;

        worker_b.mesh.ensure_connected(info_m.clone()).await;
        standby.mesh.ensure_connected(info_m.clone()).await;
        standby.mesh.ensure_connected(info_b.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while master.mesh.connected_peers().await.len() < 2
            || worker_b.mesh.connected_peers().await.len() < 2
            || standby.mesh.connected_peers().await.len() < 2
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while master.membership.backup_for(DEFAULT_REGION_B) != Some(info_s.node_id)
            || worker_b.membership.backup_for(DEFAULT_REGION_B) != Some(info_s.node_id)
        {
            drain_mesh(&mut master).await;
            drain_mesh(&mut worker_b).await;
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // Replicate a tank checkpoint from worker_b to Standby #3.
        let tank_id = worker_b
            .world
            .spawn_tank_at(88, Vec2::new(1500.0, 600.0))
            .id;
        worker_b.tank_regions.insert(tank_id, DEFAULT_REGION_B);
        worker_b.replicate_checkpoints().await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while standby.checkpoints.get(DEFAULT_REGION_B).is_none() {
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // 1. Only worker_b crashes -> Standby #3 takes over Region #2 (NOT active Matchmaster #10!),
        // and the crashed worker is evicted from the discovery directory so reconnects stop.
        master
            .directory
            .write()
            .await
            .insert(info_b.node_id, info_b.clone());
        let future = Instant::now() + Duration::from_millis(health_cfg::FAILURE_TIMEOUT_MS + 50);
        master.health.record_response(info_s.node_id, future);
        master.on_heartbeat_tick(future).await;
        assert!(!master.directory.read().await.contains_key(&info_b.node_id));

        assert_eq!(
            master.membership.primary_for(DEFAULT_REGION_B),
            Some(info_s.node_id)
        );
        assert_eq!(master.owned_regions.len(), 1);
        assert!(master.owned_regions.contains(&DEFAULT_REGION_A));

        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !standby.owned_regions.contains(&DEFAULT_REGION_B) {
            drain_mesh(&mut standby).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(standby.world.tank(tank_id).is_some());

        // 2. Crashed worker #2 restarts with its old `--sector b` flag (initial_region = 2).
        // After receiving TopologyUpdate from Matchmaster, it must relinquish Region #2 and
        // report 0 owned regions (Standby) instead of falsely claiming Region #2!
        drop(worker_b);
        let (mut restarted_b, _info_b2) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;
        assert!(restarted_b.owned_regions.contains(&DEFAULT_REGION_B));

        restarted_b.mesh.ensure_connected(info_m.clone()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !restarted_b.owned_regions.is_empty()
            || master.membership.backup_for(DEFAULT_REGION_B) != Some(2)
        {
            drain_mesh(&mut master).await;
            drain_mesh(&mut restarted_b).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        assert!(restarted_b.owned_regions.is_empty());
        assert_eq!(
            restarted_b.membership.primary_for(DEFAULT_REGION_B),
            Some(info_s.node_id)
        );
        assert_eq!(master.membership.standby_nodes(), vec![2]);
        let debug_snap = restarted_b.build_debug_snapshot().await;
        assert!(debug_snap.owned_regions.is_empty());
    }

    #[tokio::test]
    async fn restarted_master_reclaims_cleanly_without_byzantine_false_positive_or_bully_loop() {
        let (mut n1, info1) =
            spawn_test_node_with_role(1, DEFAULT_REGION_A, NodeRole::Worker).await;
        let (mut n2, info2) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Matchmaster).await;

        n1.mesh.ensure_connected(info2.clone()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while n1.mesh.connected_peers().await.is_empty()
            || n2.mesh.connected_peers().await.is_empty()
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while n1.membership.leader_id != Some(2) {
            drain_mesh(&mut n1).await;
            drain_mesh(&mut n2).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // Node #2 sequences event seq=1 while it is Matchmaster; Node #1 records its receipt.
        n2.sequence_and_broadcast(
            EventId {
                origin_node: 2,
                local_seq: 1,
            },
            GameEvent::TankEliminated {
                victim_id: 10,
                killer_id: 20,
            },
            Instant::now(),
        )
        .await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while n1.last_committed_event_seq < 1 {
            drain_mesh(&mut n1).await;
            drain_mesh(&mut n2).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // Shut down Node #2 -> Node #1 detects crash, promotes to Matchmaster, takes over Region #2.
        drop(n2);
        let future = Instant::now() + Duration::from_millis(health_cfg::FAILURE_TIMEOUT_MS + 50);
        n1.on_heartbeat_tick(future).await;
        assert_eq!(n1.self_info.read().await.role, NodeRole::Matchmaster);
        assert!(n1.owned_regions.contains(&DEFAULT_REGION_B));

        // Restart Node #2 fresh -> reconnects to Node #1, syncs seq=1, reclaims Matchmaster cleanly.
        let (mut n2_restarted, _info2_new) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;
        n2_restarted.mesh.ensure_connected(info1.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while n2_restarted.self_info.read().await.role != NodeRole::Matchmaster
            || n1.self_info.read().await.role != NodeRole::Worker
            || n1.membership.leader_id != Some(2)
        {
            drain_mesh(&mut n1).await;
            drain_mesh(&mut n2_restarted).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // Drain briefly and verify NO oscillation/spam, NO Byzantine exclusion, and automatic
        // rebalancing restores Region #2 back to restarted Node #2 ([2, 0] -> [1, 1])!
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !n2_restarted.owned_regions.contains(&DEFAULT_REGION_B)
            || n1.owned_regions.contains(&DEFAULT_REGION_B)
        {
            drain_mesh(&mut n1).await;
            drain_mesh(&mut n2_restarted).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        time::sleep(Duration::from_millis(40)).await;
        drain_mesh(&mut n1).await;
        drain_mesh(&mut n2_restarted).await;
        assert!(n1.excluded_leaders.is_empty());
        assert!(n2_restarted.excluded_leaders.is_empty());
        assert_eq!(n2_restarted.last_committed_event_seq, 1);
        assert_eq!(n1.owned_regions.len(), 1);
        assert!(n1.owned_regions.contains(&DEFAULT_REGION_A));
        assert_eq!(n2_restarted.owned_regions.len(), 1);
        assert!(n2_restarted.owned_regions.contains(&DEFAULT_REGION_B));

        // Next event sequenced by restarted Node #2 must get seq=2 (NOT seq=1!) and NOT trigger Byzantine!
        n2_restarted
            .sequence_and_broadcast(
                EventId {
                    origin_node: 2,
                    local_seq: 1,
                },
                GameEvent::TankEliminated {
                    victim_id: 11,
                    killer_id: 21,
                },
                Instant::now(),
            )
            .await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while n1.last_committed_event_seq < 2 {
            drain_mesh(&mut n1).await;
            drain_mesh(&mut n2_restarted).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert!(n1.excluded_leaders.is_empty());
        assert_eq!(n1.membership.leader_id, Some(2));
        assert_eq!(
            n2_restarted.self_info.read().await.role,
            NodeRole::Matchmaster
        );

        // Even if Node #1 explicitly excludes Node #2 as Byzantine, receiving Coordinator(2) while
        // Node #1 is already Matchmaster must NOT trigger a ping-pong election loop.
        n1.self_info.write().await.role = NodeRole::Matchmaster;
        n1.membership.leader_id = Some(1);
        n1.excluded_leaders.insert(2);
        n1.handle_mesh_message(
            2,
            ShardMeshMessage::Coordinator {
                leader_id: 2,
                tcp_addr: info1.tcp_addr,
                udp_addr: info1.udp_addr,
            },
        )
        .await;
        assert_eq!(n1.self_info.read().await.role, NodeRole::Matchmaster);
        assert!(!n1.bully.is_in_progress());
    }

    #[tokio::test]
    async fn auto_rebalance_claims_region_for_new_server_and_redistributes_on_crash_and_rejoin() {
        // Start with 3 servers (#10 Master/R1, #2 Worker/R2, #3 Standby).
        let (mut m, info_m) =
            spawn_test_node_with_role(10, DEFAULT_REGION_A, NodeRole::Matchmaster).await;
        let (mut n2, info2) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Worker).await;
        let (mut n3, info3) = spawn_test_node_with_role(3, 0, NodeRole::Worker).await;

        n2.mesh.ensure_connected(info_m.clone()).await;
        n3.mesh.ensure_connected(info_m.clone()).await;
        n3.mesh.ensure_connected(info2.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while m.mesh.connected_peers().await.len() < 2
            || n2.mesh.connected_peers().await.len() < 2
            || n3.mesh.connected_peers().await.len() < 2
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while m.membership.standby_nodes() != vec![3]
            || n2.membership.leader_id != Some(10)
            || n3.membership.leader_id != Some(10)
        {
            drain_mesh(&mut m).await;
            drain_mesh(&mut n2).await;
            drain_mesh(&mut n3).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        // 1. Slice 2 -> 4 regions across 3 servers:
        //    First split uses Standby #3; second split has no Standby left so it picks
        //    the least-loaded alive server -> loads become [2, 1, 1].
        let s1 = m
            .request_split_region(DEFAULT_REGION_A, SplitAxis::Y, None, None)
            .await
            .unwrap();
        assert_eq!(s1.target_node, 3);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while m.membership.topology_epoch < s1.next_epoch {
            drain_mesh(&mut m).await;
            drain_mesh(&mut n2).await;
            drain_mesh(&mut n3).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        let s2 = m
            .request_split_region(DEFAULT_REGION_B, SplitAxis::Y, None, None)
            .await
            .unwrap();
        let overloaded_id = s2.target_node;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while m.membership.topology_epoch < s2.next_epoch {
            drain_mesh(&mut m).await;
            drain_mesh(&mut n2).await;
            drain_mesh(&mut n3).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(m.membership.regions().len(), 4);
        assert_eq!(m.membership.owned_region_count(overloaded_id), 2);

        // 2. Add a 4th server (#4): auto-rebalance automatically moves 1 region from the
        //    2-region server onto #4 so every server owns exactly 1 region ([1, 1, 1, 1])!
        let (mut n4, info4) = spawn_test_node_with_role(4, 0, NodeRole::Worker).await;
        n4.mesh.ensure_connected(info_m.clone()).await;
        n4.mesh.ensure_connected(info2.clone()).await;
        n4.mesh.ensure_connected(info3.clone()).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while m.membership.owned_region_count(4) != 1
            || m.membership.owned_region_count(overloaded_id) != 1
            || n4.owned_regions.len() != 1
        {
            drain_mesh(&mut m).await;
            drain_mesh(&mut n2).await;
            drain_mesh(&mut n3).await;
            drain_mesh(&mut n4).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        for id in [10, 2, 3, 4] {
            assert_eq!(m.membership.owned_region_count(id), 1);
        }

        // 3. Add a 5th server (#5) when servers > regions (5 > 4) -> stays in Standby (0 regions).
        let (mut n5, _info5) = spawn_test_node_with_role(5, 0, NodeRole::Worker).await;
        n5.mesh.ensure_connected(info_m.clone()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while m.membership.member(5).is_none() || n5.membership.leader_id != Some(10) {
            drain_mesh(&mut m).await;
            drain_mesh(&mut n5).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(m.membership.standby_nodes(), vec![5]);
        assert!(n5.owned_regions.is_empty());

        // 4. Crash #5 (standby) and #4 (active) -> 4 regions across 3 servers -> evenly [2, 1, 1].
        drop(n5);
        drop(n4);
        let future = Instant::now() + Duration::from_millis(health_cfg::FAILURE_TIMEOUT_MS + 50);
        m.health.record_response(info2.node_id, future);
        m.health.record_response(info3.node_id, future);
        m.on_heartbeat_tick(future).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while m.membership.next_rebalance_move().is_some() {
            drain_mesh(&mut m).await;
            drain_mesh(&mut n2).await;
            drain_mesh(&mut n3).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }
        let mut loads: Vec<usize> = [10, 2, 3]
            .into_iter()
            .map(|id| m.membership.owned_region_count(id))
            .collect();
        loads.sort_unstable();
        assert_eq!(loads, vec![1, 1, 2]);
        let _ = info4;
    }

    #[tokio::test]
    async fn matchmaster_assigns_joining_clients_round_robin_across_regions() {
        let (mut worker_a, info_a) =
            spawn_test_node_with_role(1, DEFAULT_REGION_A, NodeRole::Worker).await;
        let (mut master_b, info_b) =
            spawn_test_node_with_role(2, DEFAULT_REGION_B, NodeRole::Matchmaster).await;

        worker_a.mesh.ensure_connected(info_b.clone()).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while worker_a.mesh.connected_peers().await.is_empty()
            || master_b.mesh.connected_peers().await.is_empty()
        {
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(20)).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while master_b.membership.active_region_endpoints().len() < 2
            || worker_a.membership.leader_id != Some(2)
        {
            drain_mesh(&mut master_b).await;
            drain_mesh(&mut worker_a).await;
            assert!(tokio::time::Instant::now() < deadline);
            time::sleep(Duration::from_millis(15)).await;
        }

        let c1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let c2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let c3 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let c4 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut buf = [0u8; net::RECV_BUF_SIZE];

        // Client 1 -> Matchmaster assigns Region #1 (redirects to worker_a).
        master_b
            .handle_join(c1.local_addr().unwrap(), "P1".to_owned())
            .await;
        let (len, _) = time::timeout(Duration::from_secs(1), c1.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            protocol::deserialize_packet(&buf[..len]).unwrap(),
            Packet::RedirectShard {
                tank_id: 0,
                new_udp_addr: info_a.udp_addr,
                region_id: DEFAULT_REGION_A,
            }
        );
        // Retransmitted Join from Client 1 gets the same redirect without advancing cursor!
        master_b
            .handle_join(c1.local_addr().unwrap(), "P1".to_owned())
            .await;
        // Client 1 follows redirect to worker_a -> spawns in Region #1 (left side).
        worker_a
            .handle_join(c1.local_addr().unwrap(), "P1".to_owned())
            .await;

        // Client 2 -> Matchmaster assigns Region #2 locally (spawns on master_b, right side).
        master_b
            .handle_join(c2.local_addr().unwrap(), "P2".to_owned())
            .await;
        let (len, _) = time::timeout(Duration::from_secs(1), c2.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            protocol::deserialize_packet(&buf[..len]).unwrap(),
            Packet::AssignTank {
                region_id: DEFAULT_REGION_B,
                ..
            }
        ));

        // Client 3 -> redirects to worker_a (Region #1, second left corner).
        master_b
            .handle_join(c3.local_addr().unwrap(), "P3".to_owned())
            .await;
        let (len, _) = time::timeout(Duration::from_secs(1), c3.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            protocol::deserialize_packet(&buf[..len]).unwrap(),
            Packet::RedirectShard {
                tank_id: 0,
                new_udp_addr: info_a.udp_addr,
                region_id: DEFAULT_REGION_A,
            }
        );
        worker_a
            .handle_join(c3.local_addr().unwrap(), "P3".to_owned())
            .await;

        // Client 4 -> spawns locally on master_b (Region #2, second right corner).
        master_b
            .handle_join(c4.local_addr().unwrap(), "P4".to_owned())
            .await;

        assert_eq!(worker_a.world.tanks().count(), 2);
        assert_eq!(master_b.world.tanks().count(), 2);
        let mut all_spawns: Vec<(i32, i32)> = worker_a
            .world
            .tanks()
            .chain(master_b.world.tanks())
            .map(|t| (t.pos.x.round() as i32, t.pos.y.round() as i32))
            .collect();
        all_spawns.sort_unstable();
        assert_eq!(
            all_spawns,
            vec![(180, 220), (180, 1180), (1820, 220), (1820, 1180)]
        );
    }
}
