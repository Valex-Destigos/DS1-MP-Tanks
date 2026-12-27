//! Authoritative UDP shard server event loop, TCP ShardMesh coordination, and handoffs.

use crate::config::net;
use crate::discovery::ClusterDirectory;
use crate::mesh::{MeshEvent, ShardMeshHandle};
use crate::session::ClientRegistry;
use protocol::{
    ClusterNodeInfo, InputFrame, NodeId, Packet, SectorId, ShardMeshMessage, TankTransferState,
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
    sector: SectorId,
    expires_at: Instant,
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
    owned_sectors: HashSet<SectorId>,
    /// Tracks which sector each authoritative tank currently belongs to (for hysteresis handoff).
    tank_sectors: HashMap<u32, SectorId>,
    /// Tanks imported via TCP handoff awaiting their client's first UDP packet on this shard.
    pending_clients: HashMap<u32, SocketAddr>,
    /// Recently redirected clients so retransmitted UDP frames still receive `RedirectShard`.
    recent_redirects: HashMap<SocketAddr, RedirectRecord>,
    /// Tracks whether we sent a non-empty ghost sync last tick so empty clears are sent once.
    had_ghosts_in_overlap: HashSet<SectorId>,
}

impl ShardServer {
    /// Creates a shard server bound to `udp_bind_addr` wired to its TCP ShardMesh and discovery directory.
    pub async fn bind(
        udp_bind_addr: &str,
        self_info: Arc<RwLock<ClusterNodeInfo>>,
        directory: ClusterDirectory,
        mesh: ShardMeshHandle,
        mesh_rx: mpsc::UnboundedReceiver<MeshEvent>,
    ) -> io::Result<Self> {
        let socket = UdpSocket::bind(udp_bind_addr).await?;
        let info = self_info.read().await.clone();
        println!(
            "Shard node #{} (sector {}) UDP listening on {udp_bind_addr}",
            info.node_id,
            info.sector.as_str()
        );

        let mut owned_sectors = HashSet::new();
        owned_sectors.insert(info.sector);

        Ok(Self {
            socket,
            world: World::for_node(info.node_id),
            clients: ClientRegistry::new(),
            buf: [0u8; net::RECV_BUF_SIZE],
            client_timeout: Duration::from_secs_f32(net::CLIENT_TIMEOUT_SECS),
            self_info,
            directory,
            mesh,
            mesh_rx,
            owned_sectors,
            tank_sectors: HashMap::new(),
            pending_clients: HashMap::new(),
            recent_redirects: HashMap::new(),
            had_ghosts_in_overlap: HashSet::new(),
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
                _ = connect_interval.tick() => {
                    self.connect_discovered_peers().await;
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
            other => eprintln!("Ignoring unexpected packet from {addr}: {other:?}"),
        }
    }

    async fn handle_join(&mut self, addr: SocketAddr, name: String) {
        if self.reply_if_recently_redirected(addr).await {
            return;
        }
        let now = Instant::now();
        let primary_sector = self.primary_sector().await;
        let world = &mut self.world;
        let tank_sectors = &mut self.tank_sectors;
        let (session, joined) = self.clients.get_or_insert_with(addr, now, || {
            let id = world.spawn_tank_in_sector(primary_sector);
            tank_sectors.insert(id, primary_sector);
            id
        });

        let tank_id = session.tank_id;
        world.set_tank_name(tank_id, &name);
        if joined {
            let label = world.tank(tank_id).map_or("?", |t| t.name.as_str());
            println!("Client {addr} joined as {label} (tank #{tank_id})");
        }
        self.send_packet(&Packet::AssignTank(tank_id), addr).await;
    }

    async fn handle_resume_tank(&mut self, addr: SocketAddr, tank_id: u32, name: String) {
        if self.world.tank(tank_id).is_none() {
            return;
        }
        let now = Instant::now();
        self.pending_clients.remove(&tank_id);
        self.recent_redirects.remove(&addr);
        self.clients.insert_transferred(addr, tank_id, now);
        if !name.is_empty() {
            self.world.set_tank_name(tank_id, &name);
        }
        self.send_packet(&Packet::AssignTank(tank_id), addr).await;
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

        let primary_sector = self.primary_sector().await;
        let world = &mut self.world;
        let tank_sectors = &mut self.tank_sectors;
        let (session, joined) = self.clients.get_or_insert_with(addr, now, || {
            let id = world.spawn_tank_in_sector(primary_sector);
            tank_sectors.insert(id, primary_sector);
            id
        });

        let tank_id = session.tank_id;
        if session.accept_seq(frame.seq) {
            world.set_input(tank_id, frame);
        }

        if joined {
            println!("Client {addr} joined as tank #{tank_id}");
            self.send_packet(&Packet::AssignTank(tank_id), addr).await;
        }
    }

    async fn reply_if_recently_redirected(&mut self, addr: SocketAddr) -> bool {
        let now = Instant::now();
        self.recent_redirects.retain(|_, r| r.expires_at > now);
        if let Some(rec) = self.recent_redirects.get(&addr) {
            let redirect = Packet::RedirectShard {
                tank_id: rec.tank_id,
                new_udp_addr: rec.new_udp_addr,
                sector: rec.sector,
            };
            self.send_packet(&redirect, addr).await;
            return true;
        }
        false
    }

    async fn handle_mesh_event(&mut self, event: MeshEvent) {
        match event {
            MeshEvent::PeerConnected(info) => {
                println!(
                    "ShardMesh connected to node #{} (sector {}, udp {})",
                    info.node_id,
                    info.sector.as_str(),
                    info.udp_addr
                );
            }
            MeshEvent::PeerDisconnected(node_id) => {
                println!("ShardMesh disconnected from node #{node_id}");
            }
            MeshEvent::Message { from, msg } => self.handle_mesh_message(from, msg).await,
        }
    }

    async fn handle_mesh_message(&mut self, from: NodeId, msg: ShardMeshMessage) {
        match msg {
            ShardMeshMessage::Hello(_) => {}
            ShardMeshMessage::GhostSync {
                source_sector,
                ghosts,
            } => {
                if !self.owned_sectors.contains(&source_sector) {
                    self.world.sync_ghosts(&ghosts);
                }
            }
            ShardMeshMessage::HandoffTransfer {
                tank,
                client_udp_addr,
                target_sector,
            } => {
                let tank_id = tank.id;
                self.world.import_tank(&tank);
                self.tank_sectors.insert(tank_id, target_sector);
                self.pending_clients.insert(tank_id, client_udp_addr);
                self.recent_redirects.remove(&client_udp_addr);

                let my_udp = self.self_info.read().await.udp_addr;
                let ack = ShardMeshMessage::HandoffAck {
                    tank_id,
                    target_sector,
                    target_udp_addr: my_udp,
                };
                let _ = self.mesh.send_to_node(from, ack).await;
                println!(
                    "Accepted handoff of tank #{tank_id} into sector {}",
                    target_sector.as_str()
                );
            }
            ShardMeshMessage::HandoffAck {
                tank_id,
                target_sector,
                target_udp_addr,
            } => {
                println!(
                    "Handoff acknowledged for tank #{tank_id} -> sector {} ({target_udp_addr})",
                    target_sector.as_str()
                );
            }
            ShardMeshMessage::BulletTransfer(transfer) => {
                self.world.spawn_transferred_bullet(transfer);
            }
        }
    }

    async fn step_and_broadcast(&mut self) {
        let now = Instant::now();
        self.recent_redirects.retain(|_, r| r.expires_at > now);

        for (addr, tank_id) in self.clients.prune_timed_out(now, self.client_timeout) {
            println!("Client {addr} (tank #{tank_id}) timed out");
            self.world.remove_tank(tank_id);
            self.tank_sectors.remove(&tank_id);
        }

        let has_activity = !self.clients.is_empty()
            || !self.pending_clients.is_empty()
            || self.world.tanks().next().is_some()
            || self.world.ghost_tanks().next().is_some()
            || !self.world.bullets.is_empty();

        if !has_activity {
            return;
        }

        self.world.step(net::TICK_DT);

        self.process_overlap_and_handoffs(now).await;
        self.forward_crossing_bullets().await;

        if self.clients.is_empty() {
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

        for (addr, tank_id) in recipients {
            if resend_assignment {
                self.send_packet(&Packet::AssignTank(tank_id), addr).await;
            }
            if let Err(err) = self.socket.send_to(&bytes, addr).await {
                eprintln!("Failed to send snapshot to {addr}: {err}");
            }
        }
    }

    async fn process_overlap_and_handoffs(&mut self, now: Instant) {
        let peers = self.mesh.connected_peers().await;
        let sectors: Vec<SectorId> = self.owned_sectors.iter().copied().collect();

        for owned_sector in sectors {
            let neighbor_sector = owned_sector.other();
            // Skip cross-shard sync if this node already owns both sectors (e.g. post-failover).
            if self.owned_sectors.contains(&neighbor_sector) {
                continue;
            }
            let Some(neighbor) = peers.iter().find(|p| p.sector == neighbor_sector).cloned() else {
                continue;
            };

            let mut ghosts_to_sync: Vec<TankTransferState> = Vec::new();
            let mut handoffs: Vec<u32> = Vec::new();

            let tank_ids: Vec<(u32, f32)> = self.world.tanks().map(|t| (t.id, t.pos.x)).collect();

            for (tank_id, x) in tank_ids {
                let owner = self
                    .tank_sectors
                    .get(&tank_id)
                    .copied()
                    .unwrap_or(owned_sector);
                if owner != owned_sector {
                    continue;
                }

                if sector::should_handoff(owner, x) == Some(neighbor_sector) {
                    handoffs.push(tank_id);
                } else if sector::should_replicate_ghost(owner, x).is_some()
                    && let Some(state) = self.world.export_tank_state(tank_id)
                {
                    ghosts_to_sync.push(state);
                }
            }

            // Send ghost state while any tank is in Z, plus one empty sync to clear removed ghosts.
            let should_send_ghosts =
                !ghosts_to_sync.is_empty() || self.had_ghosts_in_overlap.contains(&owned_sector);
            if should_send_ghosts {
                if ghosts_to_sync.is_empty() {
                    self.had_ghosts_in_overlap.remove(&owned_sector);
                } else {
                    self.had_ghosts_in_overlap.insert(owned_sector);
                }
                let msg = ShardMeshMessage::GhostSync {
                    source_sector: owned_sector,
                    ghosts: ghosts_to_sync,
                };
                let _ = self.mesh.send_to_node(neighbor.node_id, msg).await;
            }

            for tank_id in handoffs {
                self.perform_handoff(tank_id, &neighbor, now).await;
            }
        }
    }

    async fn perform_handoff(&mut self, tank_id: u32, target: &ClusterNodeInfo, now: Instant) {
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
        self.tank_sectors.remove(&tank_id);

        let transfer = ShardMeshMessage::HandoffTransfer {
            tank,
            client_udp_addr: client_addr,
            target_sector: target.sector,
        };
        let _ = self.mesh.send_to_node(target.node_id, transfer).await;

        self.recent_redirects.insert(
            client_addr,
            RedirectRecord {
                tank_id,
                new_udp_addr: target.udp_addr,
                sector: target.sector,
                expires_at: now + self.client_timeout,
            },
        );

        let redirect = Packet::RedirectShard {
            tank_id,
            new_udp_addr: target.udp_addr,
            sector: target.sector,
        };
        self.send_packet(&redirect, client_addr).await;
        println!(
            "Handed off tank #{tank_id} to node #{} (sector {}, {})",
            target.node_id,
            target.sector.as_str(),
            target.udp_addr
        );
    }

    async fn forward_crossing_bullets(&mut self) {
        let forwarded = self
            .world
            .drain_bullets_for_other_sector(&self.owned_sectors);
        if forwarded.is_empty() {
            return;
        }
        let peers = self.mesh.connected_peers().await;
        for bullet in forwarded {
            let target_sector = sector::sector_for_x(bullet.pos.x);
            if let Some(peer) = peers.iter().find(|p| p.sector == target_sector) {
                let _ = self
                    .mesh
                    .send_to_node(peer.node_id, ShardMeshMessage::BulletTransfer(bullet))
                    .await;
            }
        }
    }

    async fn primary_sector(&self) -> SectorId {
        self.self_info.read().await.sector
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
    use protocol::NodeRole;
    use std::net::Ipv4Addr;

    async fn spawn_test_node(node_id: NodeId, sector: SectorId) -> (ShardServer, ClusterNodeInfo) {
        let info = ClusterNodeInfo {
            node_id,
            role: NodeRole::Worker,
            sector,
            udp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            tcp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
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
    async fn overlap_zone_ghost_replication_and_bidirectional_handoff() {
        let (mut srv_a, _info_a) = spawn_test_node(1, SectorId::SectorA).await;
        let (mut srv_b, info_b) = spawn_test_node(2, SectorId::SectorB).await;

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
        srv_a.tank_sectors.insert(tank_id, SectorId::SectorA);
        srv_a
            .clients
            .insert_transferred(client_addr, tank_id, Instant::now());

        srv_a.process_overlap_and_handoffs(Instant::now()).await;
        wait_for(&mut srv_b, |s| s.world.ghost_tank(tank_id).is_some()).await;

        // Tank is still owned by A, replicated as ghost on B, with zero handoff.
        assert!(srv_a.world.tank(tank_id).is_some());
        assert!(srv_b.world.tank(tank_id).is_none());
        assert!(srv_b.world.ghost_tank(tank_id).is_some());

        // 2. Move tank past HANDOFF_MAX_X (x = 1130) -> A hands off to B!
        srv_a.world.tank_mut(tank_id).unwrap().pos.x = 1130.0;
        srv_a.process_overlap_and_handoffs(Instant::now()).await;

        // A deletes authoritative tank and sends RedirectShard to client.
        assert!(srv_a.world.tank(tank_id).is_none());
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
                sector: SectorId::SectorB,
            }
        );

        wait_for(&mut srv_b, |s| {
            s.world.tank(tank_id).is_some() && s.world.ghost_tank(tank_id).is_none()
        })
        .await;
        assert_eq!(srv_b.tank_sectors.get(&tank_id), Some(&SectorId::SectorB));

        // 3. Move tank back into Z (x = 950) -> B keeps authority, A gets ghost!
        srv_b.world.tank_mut(tank_id).unwrap().pos.x = 950.0;
        srv_b.process_overlap_and_handoffs(Instant::now()).await;
        wait_for(&mut srv_a, |s| s.world.ghost_tank(tank_id).is_some()).await;
        assert!(srv_b.world.tank(tank_id).is_some());
        assert!(srv_a.world.tank(tank_id).is_none());

        // 4. Move tank past HANDOFF_MIN_X (x = 870) -> B hands back to A!
        srv_b.world.tank_mut(tank_id).unwrap().pos.x = 870.0;
        srv_b.process_overlap_and_handoffs(Instant::now()).await;
        assert!(srv_b.world.tank(tank_id).is_none());
        wait_for(&mut srv_a, |s| {
            s.world.tank(tank_id).is_some() && s.world.ghost_tank(tank_id).is_none()
        })
        .await;
        assert_eq!(srv_a.tank_sectors.get(&tank_id), Some(&SectorId::SectorA));
    }
}
