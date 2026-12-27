//! MP Tanks shard worker entry point.

mod admin;
mod config;
mod discovery;
mod mesh;
mod session;
mod shard;

use crate::config::{ServerConfig, resolve_advertised_addr};
use crate::discovery::DiscoveryService;
use crate::mesh::ShardMeshHandle;
use crate::shard::ShardServer;
use matchmaster::NodeIdentity;
use protocol::ClusterNodeInfo;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::UdpSocket;
use tokio::sync::RwLock;

#[tokio::main]
async fn main() -> io::Result<()> {
    let cfg =
        ServerConfig::from_env().map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;

    let identity = NodeIdentity::generate();

    // Probe the actual bound UDP address early so Discovery and ShardMesh advertise exact ports.
    let placeholder = ClusterNodeInfo {
        node_id: cfg.node_id,
        role: cfg.role,
        initial_region: cfg.initial_region,
        udp_addr: resolve_advertised_addr(cfg.udp_bind_addr, cfg.advertise_ip),
        tcp_addr: resolve_advertised_addr(cfg.tcp_bind_addr, cfg.advertise_ip),
        verifying_key: identity.verifying_key_bytes(),
    };
    let self_state = Arc::new(RwLock::new(placeholder));

    let (mesh, bound_tcp, mesh_rx) =
        ShardMeshHandle::bind(cfg.tcp_bind_addr, Arc::clone(&self_state)).await?;
    let advertised_tcp = resolve_advertised_addr(bound_tcp, cfg.advertise_ip);

    // Pre-resolve UDP port (supports port 0 for dynamic OS allocation).
    let udp_probe = UdpSocket::bind(cfg.udp_bind_addr).await?;
    let bound_udp: SocketAddr = udp_probe.local_addr()?;
    drop(udp_probe);
    let advertised_udp = resolve_advertised_addr(bound_udp, cfg.advertise_ip);

    {
        let mut info = self_state.write().await;
        info.udp_addr = advertised_udp;
        info.tcp_addr = advertised_tcp;
    }

    let self_info = self_state.read().await.clone();
    let (discovery, directory) =
        DiscoveryService::bind_shared(cfg.multicast_addr, Arc::clone(&self_state))?;

    let mut server = ShardServer::bind(
        &bound_udp.to_string(),
        Arc::clone(&self_state),
        directory,
        mesh,
        mesh_rx,
        identity,
    )
    .await?;

    println!(
        "Node #{} (region #{}) announcing on multicast {} (udp {}, tcp {})",
        self_info.node_id,
        self_info.initial_region,
        cfg.multicast_addr,
        self_info.udp_addr,
        self_info.tcp_addr,
    );

    tokio::spawn(async move {
        if let Err(err) = discovery.run().await {
            eprintln!("Discovery service stopped with error: {err}");
        }
    });

    server.run().await
}
