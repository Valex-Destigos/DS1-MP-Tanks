//! MP Tanks shard worker entry point.

mod config;
mod discovery;
mod session;
mod shard;

use crate::config::{ServerConfig, resolve_advertised_addr};
use crate::discovery::DiscoveryService;
use crate::shard::ShardServer;
use protocol::ClusterNodeInfo;
use std::io;

#[tokio::main]
async fn main() -> io::Result<()> {
    let cfg =
        ServerConfig::from_env().map_err(|msg| io::Error::new(io::ErrorKind::InvalidInput, msg))?;

    let server = ShardServer::bind(&cfg.udp_bind_addr.to_string()).await?;
    let bound_udp = server.local_addr()?;
    let self_info = ClusterNodeInfo {
        node_id: cfg.node_id,
        role: cfg.role,
        sector: cfg.sector,
        udp_addr: resolve_advertised_addr(bound_udp, cfg.advertise_ip),
        tcp_addr: resolve_advertised_addr(cfg.tcp_bind_addr, cfg.advertise_ip),
    };

    let (discovery, _directory, _self_state) =
        DiscoveryService::bind(cfg.multicast_addr, self_info.clone())?;
    println!(
        "Node #{} (sector {}) announcing on multicast {} (udp {}, tcp {})",
        self_info.node_id,
        self_info.sector.as_str(),
        cfg.multicast_addr,
        self_info.udp_addr,
        self_info.tcp_addr,
    );

    tokio::spawn(async move {
        if let Err(err) = discovery.run().await {
            eprintln!("Discovery service stopped with error: {err}");
        }
    });

    let mut server = server;
    server.run().await
}
