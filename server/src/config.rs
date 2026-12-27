//! Centralized network, discovery, and simulation tick constants for the shard server.

use protocol::{DEFAULT_REGION_A, DEFAULT_REGION_B, NodeId, NodeRole, RegionId};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};

/// UDP socket and authoritative tick-loop settings.
pub mod net {
    pub const BIND_ADDR: &str = protocol::DEFAULT_SERVER_BIND_ADDR;
    pub const TCP_BIND_ADDR: &str = protocol::DEFAULT_TCP_BIND_ADDR;
    pub const RECV_BUF_SIZE: usize = protocol::MAX_DATAGRAM_BYTES;

    /// Fixed server simulation and snapshot broadcast frequency.
    pub const TICK_RATE_HZ: f32 = 30.0;
    pub const TICK_DT: f32 = 1.0 / TICK_RATE_HZ;

    /// Despawn a client's tank if no input packets arrive within this duration.
    pub const CLIENT_TIMEOUT_SECS: f32 = 3.0;

    /// Periodically re-send `AssignTank` every N ticks so UDP loss cannot leave a client unassigned.
    pub const ASSIGN_RESEND_TICKS: u64 = 30;

    /// Grace window protecting a freshly handed-off bridge ghost from stale pre-handoff `GhostSync` clears.
    pub const HANDOFF_BRIDGE_GRACE_MS: u64 = 150;
}

/// UDP multicast discovery settings.
pub mod discovery {
    pub const MULTICAST_ADDR: &str = protocol::DEFAULT_MULTICAST_ADDR;
    pub const MULTICAST_PORT: u16 = protocol::DEFAULT_MULTICAST_PORT;
    pub const ANNOUNCE_INTERVAL_MS: u64 = 1000;
}

/// Runtime configuration for a shard server node parsed from CLI flags.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub node_id: NodeId,
    /// Initial region ID (`1`/`2` for classic vertical split, or `0` for Standby).
    pub initial_region: RegionId,
    pub role: NodeRole,
    pub udp_bind_addr: SocketAddr,
    pub tcp_bind_addr: SocketAddr,
    pub multicast_addr: SocketAddrV4,
    pub advertise_ip: Option<IpAddr>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            node_id: 1,
            initial_region: DEFAULT_REGION_A,
            role: NodeRole::Worker,
            udp_bind_addr: net::BIND_ADDR
                .parse()
                .expect("default UDP bind addr must be valid"),
            tcp_bind_addr: net::TCP_BIND_ADDR
                .parse()
                .expect("default TCP bind addr must be valid"),
            multicast_addr: SocketAddrV4::new(
                discovery::MULTICAST_ADDR
                    .parse()
                    .expect("default multicast IP must be valid"),
                discovery::MULTICAST_PORT,
            ),
            advertise_ip: None,
        }
    }
}

impl ServerConfig {
    /// Parses server options from process CLI arguments.
    ///
    /// Supported flags:
    /// `--id <u64>`, `--sector <a|b>`, `--udp <addr>`, `--tcp <addr>`,
    /// `--multicast <ip:port>`, `--advertise-ip <ip>`, `--matchmaster`.
    pub fn from_env() -> Result<Self, String> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        Self::parse_args(&args)
    }

    /// Parses server options from an explicit slice of CLI arguments.
    pub fn parse_args(args: &[String]) -> Result<Self, String> {
        let mut cfg = Self::default();
        let mut i = 0;

        while i < args.len() {
            match args[i].as_str() {
                "--id" => {
                    let val = next_arg(args, &mut i, "--id")?;
                    cfg.node_id = val
                        .parse()
                        .map_err(|e| format!("Invalid --id '{val}': {e}"))?;
                }
                "--sector" | "--region" => {
                    let val = next_arg(args, &mut i, "--sector/--region")?;
                    cfg.initial_region = parse_initial_region(val)?;
                }
                "--standby" => {
                    cfg.initial_region = 0;
                }
                "--udp" => {
                    let val = next_arg(args, &mut i, "--udp")?;
                    cfg.udp_bind_addr = val
                        .parse()
                        .map_err(|e| format!("Invalid --udp '{val}': {e}"))?;
                }
                "--tcp" => {
                    let val = next_arg(args, &mut i, "--tcp")?;
                    cfg.tcp_bind_addr = val
                        .parse()
                        .map_err(|e| format!("Invalid --tcp '{val}': {e}"))?;
                }
                "--multicast" => {
                    let val = next_arg(args, &mut i, "--multicast")?;
                    cfg.multicast_addr = val
                        .parse()
                        .map_err(|e| format!("Invalid --multicast '{val}': {e}"))?;
                }
                "--advertise-ip" => {
                    let val = next_arg(args, &mut i, "--advertise-ip")?;
                    let ip: IpAddr = val
                        .parse()
                        .map_err(|e| format!("Invalid --advertise-ip '{val}': {e}"))?;
                    cfg.advertise_ip = Some(ip);
                }
                "--matchmaster" => {
                    cfg.role = NodeRole::Matchmaster;
                }
                other => return Err(format!("Unknown argument: '{other}'")),
            }
            i += 1;
        }

        Ok(cfg)
    }
}

fn next_arg<'a>(args: &'a [String], index: &mut usize, flag: &str) -> Result<&'a str, String> {
    *index += 1;
    args.get(*index)
        .map(String::as_str)
        .ok_or_else(|| format!("Missing value for {flag}"))
}

fn parse_initial_region(raw: &str) -> Result<RegionId, String> {
    match raw.to_ascii_lowercase().as_str() {
        "a" | "sectora" | "sector_a" | "1" => Ok(DEFAULT_REGION_A),
        "b" | "sectorb" | "sector_b" | "2" => Ok(DEFAULT_REGION_B),
        "standby" | "none" | "0" => Ok(0),
        other => other
            .parse::<RegionId>()
            .map_err(|_| format!("Invalid --sector/--region '{raw}', expected 'a', 'b', 'standby', or numeric region ID")),
    }
}

/// Resolves a wildcard bind address (`0.0.0.0:port`) into a reachable advertised endpoint.
#[must_use]
pub fn resolve_advertised_addr(bound: SocketAddr, override_ip: Option<IpAddr>) -> SocketAddr {
    if let Some(ip) = override_ip {
        return SocketAddr::new(ip, bound.port());
    }
    if !bound.ip().is_unspecified() {
        return bound;
    }
    let ip = detect_local_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
    SocketAddr::new(IpAddr::V4(ip), bound.port())
}

fn detect_local_ipv4() -> Option<Ipv4Addr> {
    // Connecting a UDP socket does not emit traffic; it queries the OS routing table.
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    probe.connect((Ipv4Addr::new(8, 8, 8, 8), 80)).ok()?;
    match probe.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_unspecified() => Some(v4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_args_supports_all_server_flags() {
        let args = [
            "--id",
            "42",
            "--sector",
            "b",
            "--udp",
            "127.0.0.1:9100",
            "--tcp",
            "127.0.0.1:9200",
            "--multicast",
            "239.255.0.1:9300",
            "--advertise-ip",
            "127.0.0.1",
            "--matchmaster",
        ]
        .map(String::from);

        let cfg = ServerConfig::parse_args(&args).expect("args should parse");
        assert_eq!(cfg.node_id, 42);
        assert_eq!(cfg.initial_region, DEFAULT_REGION_B);
        assert_eq!(cfg.role, NodeRole::Matchmaster);
        assert_eq!(cfg.udp_bind_addr, "127.0.0.1:9100".parse().unwrap());
        assert_eq!(cfg.tcp_bind_addr, "127.0.0.1:9200".parse().unwrap());
        assert_eq!(cfg.multicast_addr, "239.255.0.1:9300".parse().unwrap());
        assert_eq!(cfg.advertise_ip, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    }

    #[test]
    fn resolve_advertised_addr_replaces_wildcard_ip() {
        let wildcard: SocketAddr = "0.0.0.0:25565".parse().unwrap();
        let overridden = resolve_advertised_addr(wildcard, Some("192.168.1.50".parse().unwrap()));
        assert_eq!(overridden, "192.168.1.50:25565".parse().unwrap());

        let auto = resolve_advertised_addr(wildcard, None);
        assert!(!auto.ip().is_unspecified());
        assert_eq!(auto.port(), 25565);

        let explicit: SocketAddr = "127.0.0.1:25566".parse().unwrap();
        assert_eq!(resolve_advertised_addr(explicit, None), explicit);
    }
}
