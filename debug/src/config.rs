//! Configuration, CLI parsing, layout, and palette constants for the `debug` cluster visualizer.

use macroquad::prelude::Color;
use std::net::{SocketAddr, SocketAddrV4, ToSocketAddrs};

/// Window, map framing, and telemetry panel layout constants.
pub mod view {
    pub const WINDOW_TITLE: &str = "MP Tanks — Cluster Debug Visualizer";
    pub const WINDOW_WIDTH: i32 = 1520;
    pub const WINDOW_HEIGHT: i32 = 860;
    pub const MSAA_SAMPLES: i32 = 4;
    pub const MAP_MARGIN_PX: f32 = 18.0;
    pub const PANEL_WIDTH_PX: f32 = 360.0;
    pub const PANEL_PAD_PX: f32 = 14.0;
    pub const MAX_DT: f32 = 1.0 / 20.0;
}

/// Network discovery, subscription cadence, and stale-shard timeout settings.
pub mod net {
    use super::*;

    pub const RECV_BUF_SIZE: usize = protocol::MAX_DATAGRAM_BYTES;
    pub const MULTICAST_ADDR: &str = protocol::DEFAULT_MULTICAST_ADDR;
    pub const MULTICAST_PORT: u16 = protocol::DEFAULT_MULTICAST_PORT;
    pub const PROBE_INTERVAL_SECS: f32 = 1.0;
    pub const SUBSCRIBE_INTERVAL_SECS: f32 = 0.5;
    pub const SHARD_STALE_SECS: f32 = 1.5;

    /// Returns the default IPv4 multicast discovery group address.
    #[must_use]
    pub fn default_multicast_addr() -> SocketAddrV4 {
        SocketAddrV4::new(
            MULTICAST_ADDR
                .parse()
                .expect("default multicast IP must be valid"),
            MULTICAST_PORT,
        )
    }

    /// Parsed CLI configuration for the `debug` executable (`debug [addr ...]`).
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct DebugConfig {
        pub seed_addrs: Vec<String>,
    }

    impl DebugConfig {
        /// Parses CLI args from the process environment.
        #[must_use]
        pub fn from_env() -> Self {
            let args: Vec<String> = std::env::args().skip(1).collect();
            Self::parse_args(&args)
        }

        /// Parses optional seed server endpoints from an explicit slice.
        #[must_use]
        pub fn parse_args(args: &[String]) -> Self {
            let mut seed_addrs = Vec::new();
            for arg in args {
                let trimmed = arg.trim();
                if trimmed.is_empty() || trimmed.starts_with('-') {
                    continue;
                }
                seed_addrs.push(normalize_server_addr(trimmed));
            }
            Self { seed_addrs }
        }

        /// Resolves all configured seed strings into concrete socket addresses.
        #[must_use]
        pub fn resolved_seeds(&self) -> Vec<SocketAddr> {
            let mut out = Vec::new();
            for raw in &self.seed_addrs {
                if let Ok(mut iter) = raw.to_socket_addrs()
                    && let Some(addr) = iter.next()
                {
                    out.push(addr);
                }
            }
            out
        }
    }

    /// Appends the default shard UDP port when no explicit port is provided.
    #[must_use]
    pub fn normalize_server_addr(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.contains(':') {
            trimmed.to_owned()
        } else {
            format!("{trimmed}:{}", protocol::DEFAULT_SERVER_PORT)
        }
    }
}

/// Visual colors for arena geometry, shard zones, entities, ghosts, and telemetry UI.
pub mod palette {
    use super::*;

    pub const CANVAS_BG: Color = Color::from_rgba(14, 17, 22, 255);
    pub const ARENA_BG: Color = Color::from_rgba(26, 30, 36, 255);
    pub const GRID_LINE: Color = Color::from_rgba(255, 255, 255, 16);
    pub const WALL_FILL: Color = Color::from_rgba(90, 96, 112, 255);
    pub const WALL_OUTLINE: Color = Color::from_rgba(134, 140, 156, 255);
    pub const ROCK_FILL: Color = Color::from_rgba(110, 100, 85, 255);
    pub const ROCK_OUTLINE: Color = Color::from_rgba(70, 62, 52, 255);

    pub const SECTOR_A_TINT: Color = Color::from_rgba(64, 148, 255, 20);
    pub const SECTOR_B_TINT: Color = Color::from_rgba(255, 138, 64, 20);
    pub const HANDOFF_FILL: Color = Color::from_rgba(120, 210, 255, 28);
    pub const HANDOFF_LINE: Color = Color::from_rgba(120, 210, 255, 150);
    pub const SPLIT_LINE: Color = Color::from_rgba(255, 255, 255, 140);
    pub const BULLET_GHOST_LINE: Color = Color::from_rgba(255, 220, 110, 120);
    pub const TANK_GHOST_LINE: Color = Color::from_rgba(160, 255, 160, 110);

    pub const BULLET_AUTH: Color = Color::from_rgba(255, 224, 120, 255);
    pub const BULLET_GHOST: Color = Color::from_rgba(140, 235, 255, 185);

    pub const PANEL_BG: Color = Color::from_rgba(20, 24, 31, 255);
    pub const PANEL_BORDER: Color = Color::from_rgba(58, 68, 84, 255);
    pub const CARD_BG: Color = Color::from_rgba(30, 36, 46, 255);
    pub const CARD_ONLINE: Color = Color::from_rgba(82, 214, 124, 255);
    pub const CARD_STALE: Color = Color::from_rgba(232, 82, 74, 255);
    pub const CARD_MASTER: Color = Color::from_rgba(255, 212, 92, 255);
    pub const TEXT_PRIMARY: Color = Color::from_rgba(238, 242, 248, 255);
    pub const TEXT_MUTED: Color = Color::from_rgba(156, 168, 186, 255);

    /// Distinct tank hull colors indexed by `tank.color_index`.
    pub const TANK_COLORS: [Color; 8] = [
        Color::from_rgba(74, 168, 92, 255),
        Color::from_rgba(72, 132, 220, 255),
        Color::from_rgba(204, 76, 76, 255),
        Color::from_rgba(220, 158, 52, 255),
        Color::from_rgba(152, 96, 210, 255),
        Color::from_rgba(52, 178, 178, 255),
        Color::from_rgba(226, 118, 156, 255),
        Color::from_rgba(150, 164, 180, 255),
    ];

    /// Distinct shard badge colors indexed by `node_id`.
    pub const SHARD_ACCENTS: [Color; 6] = [
        Color::from_rgba(92, 180, 255, 255),
        Color::from_rgba(255, 162, 82, 255),
        Color::from_rgba(116, 226, 146, 255),
        Color::from_rgba(204, 138, 255, 255),
        Color::from_rgba(255, 118, 152, 255),
        Color::from_rgba(250, 224, 108, 255),
    ];

    #[must_use]
    pub const fn tank_color(color_index: u8) -> Color {
        TANK_COLORS[(color_index as usize) % TANK_COLORS.len()]
    }

    #[must_use]
    pub const fn shard_accent(node_id: u64) -> Color {
        SHARD_ACCENTS[(node_id as usize) % SHARD_ACCENTS.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::net;

    #[test]
    fn debug_config_parses_optional_seed_addresses() {
        let args = ["127.0.0.1:25565", "192.168.1.20", "--ignored"].map(String::from);
        let cfg = net::DebugConfig::parse_args(&args);
        assert_eq!(
            cfg.seed_addrs,
            vec![
                "127.0.0.1:25565".to_owned(),
                "192.168.1.20:25565".to_owned()
            ]
        );
    }
}
