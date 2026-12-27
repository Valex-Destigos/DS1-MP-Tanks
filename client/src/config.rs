//! Client-only display, network, HUD, and visual palette constants.
//!
//! Gameplay/arena constants live in `simulation::config`.

use macroquad::prelude::Color;

/// Window, camera smoothing, and entity interpolation constants.
pub mod view {
    pub const WINDOW_TITLE: &str = "MP Tanks";
    pub const WINDOW_WIDTH: i32 = 1280;
    pub const WINDOW_HEIGHT: i32 = 720;
    /// Fixed logical world-space viewport dimensions so every client sees the same FOV
    /// regardless of window size or monitor resolution.
    pub const VIEW_WORLD_WIDTH: f32 = 1280.0;
    pub const VIEW_WORLD_HEIGHT: f32 = 720.0;
    pub const MSAA_SAMPLES: i32 = 4;
    pub const FOLLOW_SHARPNESS: f32 = 8.0;
    pub const MAX_DT: f32 = 1.0 / 20.0;

    /// Expected server tick period used to pace tank interpolation between snapshots.
    pub const SERVER_TICK_DT: f32 = 1.0 / 30.0;
    /// Upper bound on snapshot interpolation duration when packets arrive late or drop.
    pub const MAX_INTERP_DURATION: f32 = 0.15;
    /// Maximum time a bullet extrapolates along its velocity between snapshots.
    pub const MAX_BULLET_EXTRAP_SECS: f32 = 0.06;
    /// Maximum time a tank extrapolates along its velocity while awaiting the first snapshot
    /// from a new shard right after `RedirectShard`.
    pub const MAX_TANK_EXTRAP_SECS: f32 = 0.08;
    /// Squared distance threshold above which a tank snaps immediately (e.g. respawn).
    pub const TELEPORT_SNAP_DIST_SQ: f32 = 200.0 * 200.0;
}

/// UDP client socket, discovery, and input transmission settings.
pub mod net {
    use std::net::SocketAddrV4;

    pub const BIND_ADDR: &str = "0.0.0.0:0";
    pub const BIND_ADDR_V6: &str = "[::]:0";
    pub const SERVER_ADDR: &str = protocol::DEFAULT_SERVER_ADDR;
    pub const RECV_BUF_SIZE: usize = protocol::MAX_DATAGRAM_BYTES;

    pub const MULTICAST_ADDR: &str = protocol::DEFAULT_MULTICAST_ADDR;
    pub const MULTICAST_PORT: u16 = protocol::DEFAULT_MULTICAST_PORT;
    pub const DISCOVERY_TIMEOUT_MS: u64 = 1200;
    pub const DISCOVERY_RETRY_MS: u64 = 300;

    /// Rate at which player input packets are sent to the server.
    pub const PACKET_RATE_HZ: f32 = 30.0;
    pub const PACKET_INTERVAL: f32 = 1.0 / PACKET_RATE_HZ;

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

    /// Parsed client CLI options: optional server endpoint and player display name.
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct ClientConfig {
        pub server_addr: Option<String>,
        pub player_name: String,
    }

    impl ClientConfig {
        /// Parses CLI args from the process environment (`[addr] [--name <NAME>]`).
        #[must_use]
        pub fn from_env() -> Self {
            let args: Vec<String> = std::env::args().skip(1).collect();
            Self::parse_args(&args)
        }

        /// Parses client CLI args from an explicit slice.
        #[must_use]
        pub fn parse_args(args: &[String]) -> Self {
            let mut cfg = Self::default();
            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "--name" | "-n" => {
                        if let Some(name) = args.get(i + 1) {
                            cfg.player_name = protocol::sanitize_player_name(name, 1);
                            i += 1;
                        }
                    }
                    other if !other.starts_with('-') && cfg.server_addr.is_none() => {
                        cfg.server_addr = Some(normalize_server_addr(other));
                    }
                    _ => {}
                }
                i += 1;
            }
            cfg
        }
    }

    pub fn normalize_server_addr(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.contains(':') {
            trimmed.to_owned()
        } else {
            format!("{trimmed}:{}", protocol::DEFAULT_SERVER_PORT)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::net;

    #[test]
    fn normalize_server_addr_appends_default_port_when_missing() {
        assert_eq!(
            net::normalize_server_addr("203.0.113.10"),
            "203.0.113.10:25565"
        );
        assert_eq!(
            net::normalize_server_addr("play.example.com"),
            "play.example.com:25565"
        );
        assert_eq!(
            net::normalize_server_addr("203.0.113.10:25565"),
            "203.0.113.10:25565"
        );
    }

    #[test]
    fn client_config_parses_optional_addr_and_name() {
        let args = ["192.168.1.5", "--name", "Valkyrie"].map(String::from);
        let cfg = net::ClientConfig::parse_args(&args);
        assert_eq!(cfg.server_addr.as_deref(), Some("192.168.1.5:25565"));
        assert_eq!(cfg.player_name, "Valkyrie");

        let only_name = ["--name", "Ghost"].map(String::from);
        let cfg2 = net::ClientConfig::parse_args(&only_name);
        assert_eq!(cfg2.server_addr, None);
        assert_eq!(cfg2.player_name, "Ghost");
    }
}

/// World-space stroke widths, markers, and crosshair geometry.
pub mod render {
    pub const GRID_LINE_WIDTH: f32 = 1.0;
    pub const OBSTACLE_OUTLINE_WIDTH: f32 = 2.0;
    pub const TREAD_CLEAT_WIDTH: f32 = 2.0;
    pub const TREAD_CLEAT_INSET: f32 = 1.0;

    pub const HULL_STRIPE_WIDTH: f32 = 5.0;
    pub const HULL_STRIPE_HEIGHT_INSET: f32 = 6.0;
    pub const HULL_STRIPE_OFFSET_RATIO: f32 = 0.36;

    pub const CROSSHAIR_RADIUS: f32 = 10.0;
    pub const CROSSHAIR_INNER_GAP: f32 = 5.0;
    pub const CROSSHAIR_OUTER_LEN: f32 = 15.0;
    pub const CROSSHAIR_LINE_WIDTH: f32 = 1.5;

    pub const IMPACT_BASE_RADIUS: f32 = 6.0;
    pub const IMPACT_EXPAND_RADIUS: f32 = 14.0;
    pub const IMPACT_MAX_ALPHA: f32 = 0.8;
    pub const IMPACT_COLOR_R: f32 = 1.0;
    pub const IMPACT_COLOR_G: f32 = 0.6;
    pub const IMPACT_COLOR_B: f32 = 0.2;

    pub const NAME_TAG_OFFSET_Y: f32 = 40.0;
    pub const NAME_TAG_FONT_SIZE: f32 = 16.0;
    pub const NAME_TAG_PAD_X: f32 = 6.0;
    pub const NAME_TAG_HEIGHT: f32 = 18.0;
    pub const NAME_TAG_BORDER_WIDTH: f32 = 1.5;

    pub const OVERLAP_DASH_LEN: f32 = 18.0;
    pub const OVERLAP_DASH_GAP: f32 = 14.0;
    pub const OVERLAP_LINE_WIDTH: f32 = 2.0;
}

/// Screen-space HUD box and typography layout.
pub mod hud {
    pub const ORIGIN_X: f32 = 8.0;
    pub const ORIGIN_Y: f32 = 8.0;
    pub const WIDTH: f32 = 620.0;
    pub const LINE_HEIGHT: f32 = 22.0;
    pub const PADDING_Y: f32 = 10.0;
    pub const TEXT_X: f32 = 16.0;
    pub const TEXT_BASE_Y: f32 = 30.0;
    pub const FONT_SIZE: f32 = 22.0;
}

/// Color palette for world and HUD rendering.
pub mod palette {
    use super::*;

    pub const LETTERBOX_BG: Color = Color::from_rgba(12, 14, 18, 255);
    pub const BACKGROUND: Color = Color::from_rgba(28, 32, 38, 255);
    pub const GRID_LINE: Color = Color::from_rgba(255, 255, 255, 18);

    pub const WALL_FILL: Color = Color::from_rgba(90, 95, 110, 255);
    pub const WALL_OUTLINE: Color = Color::from_rgba(130, 135, 150, 255);

    pub const ROCK_FILL: Color = Color::from_rgba(110, 100, 85, 255);
    pub const ROCK_OUTLINE: Color = Color::from_rgba(70, 62, 52, 255);

    pub const TREAD_BASE: Color = Color::from_rgba(30, 38, 30, 255);
    pub const TREAD_CLEAT: Color = Color::from_rgba(58, 70, 58, 255);

    pub const BULLET: Color = Color::from_rgba(255, 220, 120, 255);
    pub const CROSSHAIR: Color = Color::from_rgba(255, 255, 255, 180);
    pub const HUD_BG: Color = Color::from_rgba(0, 0, 0, 140);

    pub const NAME_TAG_BG: Color = Color::from_rgba(12, 16, 22, 195);
    pub const NAME_TAG_TEXT: Color = Color::from_rgba(240, 244, 248, 255);
    pub const NAME_TAG_SELF_BORDER: Color = Color::from_rgba(255, 224, 110, 230);

    pub const OVERLAP_ZONE_FILL: Color = Color::from_rgba(90, 175, 255, 22);
    pub const OVERLAP_EDGE_LINE: Color = Color::from_rgba(110, 190, 255, 95);
    pub const SECTOR_CENTER_LINE: Color = Color::from_rgba(255, 255, 255, 60);

    /// Distinct color set for a single tank's hull, accent stripe, barrel, and turret.
    #[derive(Clone, Copy, Debug)]
    pub struct TankPalette {
        pub hull: Color,
        pub stripe: Color,
        pub barrel: Color,
        pub turret: Color,
    }

    /// Eight high-contrast palettes indexed by `tank.color_index`.
    pub const TANK_PALETTES: [TankPalette; 8] = [
        // 0: Emerald
        TankPalette {
            hull: Color::from_rgba(68, 138, 78, 255),
            stripe: Color::from_rgba(130, 210, 132, 255),
            barrel: Color::from_rgba(40, 82, 46, 255),
            turret: Color::from_rgba(98, 172, 104, 255),
        },
        // 1: Cobalt
        TankPalette {
            hull: Color::from_rgba(58, 108, 185, 255),
            stripe: Color::from_rgba(132, 185, 245, 255),
            barrel: Color::from_rgba(34, 62, 112, 255),
            turret: Color::from_rgba(88, 142, 215, 255),
        },
        // 2: Crimson
        TankPalette {
            hull: Color::from_rgba(176, 62, 62, 255),
            stripe: Color::from_rgba(240, 135, 128, 255),
            barrel: Color::from_rgba(104, 34, 34, 255),
            turret: Color::from_rgba(208, 88, 82, 255),
        },
        // 3: Amber
        TankPalette {
            hull: Color::from_rgba(196, 136, 40, 255),
            stripe: Color::from_rgba(248, 206, 112, 255),
            barrel: Color::from_rgba(116, 78, 20, 255),
            turret: Color::from_rgba(224, 166, 64, 255),
        },
        // 4: Amethyst
        TankPalette {
            hull: Color::from_rgba(128, 76, 178, 255),
            stripe: Color::from_rgba(194, 150, 236, 255),
            barrel: Color::from_rgba(74, 42, 108, 255),
            turret: Color::from_rgba(158, 106, 208, 255),
        },
        // 5: Teal
        TankPalette {
            hull: Color::from_rgba(44, 148, 148, 255),
            stripe: Color::from_rgba(118, 222, 218, 255),
            barrel: Color::from_rgba(26, 88, 88, 255),
            turret: Color::from_rgba(72, 180, 178, 255),
        },
        // 6: Coral
        TankPalette {
            hull: Color::from_rgba(204, 98, 136, 255),
            stripe: Color::from_rgba(248, 168, 198, 255),
            barrel: Color::from_rgba(124, 52, 80, 255),
            turret: Color::from_rgba(228, 128, 164, 255),
        },
        // 7: Slate Gold
        TankPalette {
            hull: Color::from_rgba(124, 136, 150, 255),
            stripe: Color::from_rgba(228, 210, 120, 255),
            barrel: Color::from_rgba(74, 82, 92, 255),
            turret: Color::from_rgba(160, 172, 184, 255),
        },
    ];

    /// Returns the color palette for a tank's `color_index` (wrapping cleanly).
    #[must_use]
    pub const fn tank_palette(color_index: u8) -> TankPalette {
        TANK_PALETTES[(color_index as usize) % TANK_PALETTES.len()]
    }
}
