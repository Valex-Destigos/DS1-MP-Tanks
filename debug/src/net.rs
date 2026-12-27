//! Non-blocking Layer 4 UDP multicast discovery and multi-shard debug telemetry receiver.

use crate::config::net;
use crate::state::DebugClusterState;
use protocol::{DiscoveryPacket, DiscoveryRequester, Packet};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::BTreeSet;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::Instant;

/// Passively discovers all shard servers via UDP multicast (plus optional CLI seeds)
/// and subscribes to their `DebugShardSnap` streams without ever spawning a tank.
pub struct DebugNetwork {
    discovery_sock: UdpSocket,
    telemetry_sock: UdpSocket,
    multicast_target: SocketAddr,
    known_endpoints: BTreeSet<SocketAddr>,
    probe_timer: f32,
    subscribe_timer: f32,
    buf: [u8; net::RECV_BUF_SIZE],
}

impl DebugNetwork {
    /// Initializes non-blocking discovery and telemetry UDP sockets and seeds `initial_seeds`.
    pub fn start(multicast_addr: SocketAddrV4, initial_seeds: &[SocketAddr]) -> io::Result<Self> {
        let raw_disc = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        raw_disc.set_reuse_address(true)?;
        raw_disc.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0).into())?;
        raw_disc.set_multicast_loop_v4(true)?;
        raw_disc.set_nonblocking(true)?;
        let discovery_sock: UdpSocket = raw_disc.into();

        let telemetry_sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        telemetry_sock.set_nonblocking(true)?;

        let mut known_endpoints = BTreeSet::new();
        for &addr in initial_seeds {
            known_endpoints.insert(addr);
        }

        let net_client = Self {
            discovery_sock,
            telemetry_sock,
            multicast_target: SocketAddr::V4(multicast_addr),
            known_endpoints,
            probe_timer: 0.0,
            subscribe_timer: 0.0,
            buf: [0u8; net::RECV_BUF_SIZE],
        };
        net_client.send_discovery_probe();
        net_client.send_subscriptions();
        Ok(net_client)
    }

    /// Polls discovery replies and shard debug snapshots, renewing probes/subscriptions on cadence.
    pub fn poll(&mut self, dt: f32, state: &mut DebugClusterState) {
        self.probe_timer += dt;
        if self.probe_timer >= net::PROBE_INTERVAL_SECS {
            self.probe_timer = 0.0;
            self.send_discovery_probe();
        }

        let prev_len = self.known_endpoints.len();
        self.poll_discovery();
        let found_new = self.known_endpoints.len() > prev_len;

        self.subscribe_timer += dt;
        if found_new || self.subscribe_timer >= net::SUBSCRIBE_INTERVAL_SECS {
            self.subscribe_timer = 0.0;
            self.send_subscriptions();
        }

        self.poll_telemetry(state);
    }

    fn send_discovery_probe(&self) {
        if let Ok(bytes) = protocol::serialize_discovery(&DiscoveryPacket::Probe {
            requester: DiscoveryRequester::Client,
        }) {
            let _ = self.discovery_sock.send_to(&bytes, self.multicast_target);
        }
    }

    fn send_subscriptions(&self) {
        let Ok(bytes) = protocol::serialize_packet(&Packet::DebugSubscribe) else {
            return;
        };
        for &endpoint in &self.known_endpoints {
            let _ = self.telemetry_sock.send_to(&bytes, endpoint);
        }
    }

    fn poll_discovery(&mut self) {
        loop {
            match self.discovery_sock.recv_from(&mut self.buf) {
                Ok((len, _)) => {
                    if let Ok(packet) = protocol::deserialize_discovery(&self.buf[..len]) {
                        match packet {
                            DiscoveryPacket::Response { nodes } => {
                                for node in nodes {
                                    self.known_endpoints.insert(node.udp_addr);
                                }
                            }
                            DiscoveryPacket::Announce(node) => {
                                self.known_endpoints.insert(node.udp_addr);
                            }
                            DiscoveryPacket::Probe { .. } => {}
                        }
                    }
                }
                Err(err)
                    if err.kind() == io::ErrorKind::WouldBlock
                        || err.kind() == io::ErrorKind::ConnectionReset =>
                {
                    break;
                }
                Err(err) => {
                    eprintln!("Debug discovery recv error: {err}");
                    break;
                }
            }
        }
    }

    fn poll_telemetry(&mut self, state: &mut DebugClusterState) {
        let now = Instant::now();
        loop {
            match self.telemetry_sock.recv_from(&mut self.buf) {
                Ok((len, src)) => {
                    if let Ok(Packet::DebugShardSnap(snap)) =
                        protocol::deserialize_packet(&self.buf[..len])
                    {
                        self.known_endpoints.insert(src);
                        state.apply_snapshot(*snap, now);
                    }
                }
                Err(err)
                    if err.kind() == io::ErrorKind::WouldBlock
                        || err.kind() == io::ErrorKind::ConnectionReset =>
                {
                    break;
                }
                Err(err) => {
                    eprintln!("Debug telemetry recv error: {err}");
                    break;
                }
            }
        }
    }
}
