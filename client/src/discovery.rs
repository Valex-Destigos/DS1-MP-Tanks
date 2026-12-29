//! Client-side UDP multicast discovery probe for locating active shard workers.

use crate::config::net;
use protocol::{
    ClusterNodeInfo, DEFAULT_REGION_A, DiscoveryPacket, DiscoveryRequester, NodeId, NodeRole,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::thread;
use std::time::{Duration, Instant};

/// Broadcasts discovery probes to `multicast_addr` and collects responding shard workers.
pub fn discover_shards(
    multicast_addr: SocketAddrV4,
    timeout: Duration,
) -> io::Result<Vec<ClusterNodeInfo>> {
    let raw = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    raw.set_reuse_address(true)?;
    raw.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0).into())?;
    raw.set_multicast_loop_v4(true)?;
    raw.set_nonblocking(true)?;

    let socket: UdpSocket = raw.into();
    let probe = protocol::serialize_discovery(&DiscoveryPacket::Probe {
        requester: DiscoveryRequester::Client,
    })
    .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

    let target = SocketAddr::V4(multicast_addr);
    socket.send_to(&probe, target)?;

    let start = Instant::now();
    let retry_at = start + Duration::from_millis(net::DISCOVERY_RETRY_MS);
    let deadline = start + timeout;
    let mut retried = false;
    let mut discovered: BTreeMap<NodeId, ClusterNodeInfo> = BTreeMap::new();
    let mut buf = [0u8; net::RECV_BUF_SIZE];

    while Instant::now() < deadline {
        if !retried && Instant::now() >= retry_at {
            let _ = socket.send_to(&probe, target);
            retried = true;
        }

        match socket.recv_from(&mut buf) {
            Ok((len, _)) => {
                if let Ok(packet) = protocol::deserialize_discovery(&buf[..len]) {
                    collect_nodes(packet, &mut discovered);
                }
            }
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::ConnectionReset =>
            {
                if !discovered.is_empty() && Instant::now() >= retry_at {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(err) => return Err(err),
        }
    }

    Ok(discovered.into_values().collect())
}

/// Chooses the preferred entry shard from discovered nodes:
/// prefers the active Matchmaster so new joins are distributed round-robin across regions,
/// falling back to `DEFAULT_REGION_A`, then any active non-standby shard.
#[must_use]
pub fn select_initial_shard(nodes: &[ClusterNodeInfo]) -> Option<&ClusterNodeInfo> {
    nodes
        .iter()
        .find(|n| n.role == NodeRole::Matchmaster)
        .or_else(|| nodes.iter().find(|n| n.initial_region == DEFAULT_REGION_A))
        .or_else(|| nodes.iter().find(|n| n.initial_region != 0))
        .or_else(|| nodes.first())
}

fn collect_nodes(packet: DiscoveryPacket, out: &mut BTreeMap<NodeId, ClusterNodeInfo>) {
    match packet {
        DiscoveryPacket::Response { nodes } => {
            for node in nodes {
                out.insert(node.node_id, node);
            }
        }
        DiscoveryPacket::Announce(node) => {
            out.insert(node.node_id, node);
        }
        DiscoveryPacket::Probe { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{DEFAULT_REGION_B, NodeRole, RegionId};

    fn node(id: NodeId, initial_region: RegionId, port: u16) -> ClusterNodeInfo {
        ClusterNodeInfo {
            node_id: id,
            role: NodeRole::Worker,
            initial_region,
            udp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            tcp_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, port + 1000)),
            verifying_key: [0u8; 32],
        }
    }

    #[test]
    fn select_initial_shard_prefers_matchmaster_then_default_region_a() {
        let b = node(2, DEFAULT_REGION_B, 25566);
        let a = node(1, DEFAULT_REGION_A, 25565);
        let mut master_b = b.clone();
        master_b.role = NodeRole::Matchmaster;

        assert_eq!(
            select_initial_shard(&[a.clone(), master_b.clone()]),
            Some(&master_b)
        );
        assert_eq!(select_initial_shard(&[b.clone(), a.clone()]), Some(&a));
        assert_eq!(select_initial_shard(std::slice::from_ref(&b)), Some(&b));
        assert_eq!(select_initial_shard(&[]), None);
    }
}
