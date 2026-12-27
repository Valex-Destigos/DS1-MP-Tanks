//! Layer 4 UDP multicast discovery for shard workers and clients.

use crate::config::{discovery, net};
use protocol::{ClusterNodeInfo, DiscoveryPacket, DiscoveryRequester, NodeId, NodeRole};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::RwLock;
use tokio::time::{self, MissedTickBehavior};

/// Thread-safe snapshot directory of discovered peer servers keyed by [`NodeId`].
pub type ClusterDirectory = Arc<RwLock<BTreeMap<NodeId, ClusterNodeInfo>>>;

/// Creates a cross-platform IPv4 UDP socket joined to `multicast_addr`.
///
/// Binds to `0.0.0.0:<port>` with `SO_REUSEADDR` enabled before joining the group so
/// multiple server instances on the same host (including Windows) can share the port.
pub fn bind_multicast_socket(multicast_addr: SocketAddrV4) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;

    #[cfg(all(unix, not(target_os = "solaris"), not(target_os = "illumos")))]
    socket.set_reuse_port(true)?;

    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, multicast_addr.port());
    socket.bind(&bind_addr.into())?;
    socket.join_multicast_v4(multicast_addr.ip(), &Ipv4Addr::UNSPECIFIED)?;
    socket.set_multicast_loop_v4(true)?;
    socket.set_nonblocking(true)?;

    UdpSocket::from_std(socket.into())
}

/// Runs periodic multicast announcements and responds to client/server discovery probes.
pub struct DiscoveryService {
    socket: UdpSocket,
    multicast_addr: SocketAddrV4,
    self_info: Arc<RwLock<ClusterNodeInfo>>,
    directory: ClusterDirectory,
    announce_interval: Duration,
    buf: [u8; net::RECV_BUF_SIZE],
}

impl DiscoveryService {
    /// Joins `multicast_addr` and returns the service alongside shared directory and role handles.
    #[allow(dead_code)]
    pub fn bind(
        multicast_addr: SocketAddrV4,
        self_info: ClusterNodeInfo,
    ) -> io::Result<(Self, ClusterDirectory, Arc<RwLock<ClusterNodeInfo>>)> {
        let self_state = Arc::new(RwLock::new(self_info));
        let (service, directory) = Self::bind_shared(multicast_addr, Arc::clone(&self_state))?;
        Ok((service, directory, self_state))
    }

    /// Joins `multicast_addr` using an existing shared `self_state` handle so role updates
    /// from leader elections immediately propagate to multicast announcements.
    pub fn bind_shared(
        multicast_addr: SocketAddrV4,
        self_state: Arc<RwLock<ClusterNodeInfo>>,
    ) -> io::Result<(Self, ClusterDirectory)> {
        let socket = bind_multicast_socket(multicast_addr)?;
        let directory = Arc::new(RwLock::new(BTreeMap::new()));

        let service = Self {
            socket,
            multicast_addr,
            self_info: self_state,
            directory: Arc::clone(&directory),
            announce_interval: Duration::from_millis(discovery::ANNOUNCE_INTERVAL_MS),
            buf: [0u8; net::RECV_BUF_SIZE],
        };

        Ok((service, directory))
    }

    /// Updates the advertised role of a local node handle (used after leader election).
    #[allow(dead_code)]
    pub async fn set_role(self_info: &Arc<RwLock<ClusterNodeInfo>>, role: NodeRole) {
        self_info.write().await.role = role;
    }

    /// Runs the discovery announcement and probe-response loop indefinitely.
    pub async fn run(mut self) -> io::Result<()> {
        let target = SocketAddr::V4(self.multicast_addr);
        self.send_initial_probe(target).await;
        self.send_announce(target).await;

        let mut interval = time::interval(self.announce_interval);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                recv = self.socket.recv_from(&mut self.buf) => {
                    match recv {
                        Ok((len, src)) => self.handle_datagram(len, src).await,
                        Err(err) if err.kind() == io::ErrorKind::ConnectionReset => {}
                        Err(err) => eprintln!("Discovery recv error: {err}"),
                    }
                }
                _ = interval.tick() => {
                    self.send_announce(target).await;
                }
            }
        }
    }

    async fn send_initial_probe(&self, target: SocketAddr) {
        let info = self.self_info.read().await.clone();
        let probe = DiscoveryPacket::Probe {
            requester: DiscoveryRequester::Server(info),
        };
        self.send_packet(&probe, target).await;
    }

    async fn send_announce(&self, target: SocketAddr) {
        let info = self.self_info.read().await.clone();
        self.send_packet(&DiscoveryPacket::Announce(info), target)
            .await;
    }

    async fn handle_datagram(&self, len: usize, src: SocketAddr) {
        let Ok(packet) = protocol::deserialize_discovery(&self.buf[..len]) else {
            return;
        };

        let my_id = self.self_info.read().await.node_id;
        match packet {
            DiscoveryPacket::Announce(info) => {
                if info.node_id != my_id {
                    self.record_peer(info).await;
                }
            }
            DiscoveryPacket::Probe { requester } => {
                if let DiscoveryRequester::Server(info) = requester {
                    if info.node_id == my_id {
                        return;
                    }
                    self.record_peer(info).await;
                }
                self.reply_with_known_nodes(src).await;
            }
            DiscoveryPacket::Response { nodes } => {
                for info in nodes {
                    if info.node_id != my_id {
                        self.record_peer(info).await;
                    }
                }
            }
        }
    }

    async fn record_peer(&self, info: ClusterNodeInfo) {
        let mut dir = self.directory.write().await;
        let is_new = !dir.contains_key(&info.node_id);
        let node_id = info.node_id;
        let region_id = info.initial_region;
        let udp_addr = info.udp_addr;
        dir.insert(node_id, info);
        if is_new {
            println!("Discovered peer node #{node_id} (region #{region_id}, udp {udp_addr})");
        }
    }

    async fn reply_with_known_nodes(&self, src: SocketAddr) {
        let self_info = self.self_info.read().await.clone();
        let mut nodes = vec![self_info];
        nodes.extend(self.directory.read().await.values().cloned());
        self.send_packet(&DiscoveryPacket::Response { nodes }, src)
            .await;
    }

    async fn send_packet(&self, packet: &DiscoveryPacket, addr: SocketAddr) {
        let Ok(bytes) = protocol::serialize_discovery(packet) else {
            eprintln!("Failed to serialize discovery packet for {addr}");
            return;
        };
        if let Err(err) = self.socket.send_to(&bytes, addr).await {
            eprintln!("Discovery send error to {addr}: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{DEFAULT_REGION_A, DEFAULT_REGION_B, RegionId};
    use std::net::Ipv4Addr;

    fn sample_node(node_id: NodeId, initial_region: RegionId, udp_port: u16) -> ClusterNodeInfo {
        ClusterNodeInfo {
            node_id,
            role: NodeRole::Worker,
            initial_region,
            udp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, udp_port)),
            tcp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, udp_port + 1000)),
            verifying_key: [0u8; 32],
        }
    }

    #[tokio::test]
    async fn dual_bind_same_multicast_port_succeeds() {
        let mcast: SocketAddrV4 = "239.255.0.1:19501".parse().unwrap();
        let s1 = bind_multicast_socket(mcast);
        let s2 = bind_multicast_socket(mcast);
        assert!(s1.is_ok(), "first bind failed: {:?}", s1.err());
        assert!(s2.is_ok(), "second bind failed: {:?}", s2.err());
    }

    #[tokio::test]
    async fn two_servers_discover_each_other_via_multicast() {
        let mcast: SocketAddrV4 = "239.255.0.1:19502".parse().unwrap();
        let (svc_a, dir_a, _) =
            DiscoveryService::bind(mcast, sample_node(1, DEFAULT_REGION_A, 21001)).unwrap();
        let (svc_b, dir_b, _) =
            DiscoveryService::bind(mcast, sample_node(2, DEFAULT_REGION_B, 21002)).unwrap();

        let task_a = tokio::spawn(svc_a.run());
        let task_b = tokio::spawn(svc_b.run());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let a_sees_b = dir_a.read().await.contains_key(&2);
            let b_sees_a = dir_b.read().await.contains_key(&1);
            if a_sees_b && b_sees_a {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "servers failed to discover each other (a_sees_b={a_sees_b}, b_sees_a={b_sees_a})"
            );
            time::sleep(Duration::from_millis(50)).await;
        }

        task_a.abort();
        task_b.abort();
    }

    #[tokio::test]
    async fn client_probe_discovers_active_server_endpoint() {
        let mcast: SocketAddrV4 = "239.255.0.1:19503".parse().unwrap();
        let expected = sample_node(10, DEFAULT_REGION_A, 21010);
        let (svc, _, _) = DiscoveryService::bind(mcast, expected.clone()).unwrap();
        let server_task = tokio::spawn(svc.run());

        time::sleep(Duration::from_millis(100)).await;

        let client_sock = UdpSocket::bind("0.0.0.0:0").await.unwrap();
        let probe = DiscoveryPacket::Probe {
            requester: DiscoveryRequester::Client,
        };
        let bytes = protocol::serialize_discovery(&probe).unwrap();
        client_sock
            .send_to(&bytes, SocketAddr::V4(mcast))
            .await
            .unwrap();

        let mut buf = [0u8; net::RECV_BUF_SIZE];
        let (len, _) = time::timeout(Duration::from_secs(2), client_sock.recv_from(&mut buf))
            .await
            .expect("client timed out waiting for discovery response")
            .unwrap();
        let reply = protocol::deserialize_discovery(&buf[..len]).unwrap();

        match reply {
            DiscoveryPacket::Response { nodes } => {
                assert!(nodes.contains(&expected));
            }
            other => panic!("unexpected discovery reply: {other:?}"),
        }

        server_task.abort();
    }
}
