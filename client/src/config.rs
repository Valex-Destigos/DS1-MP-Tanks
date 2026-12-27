//! Client-only display, network, HUD, and visual palette constants.
//!
//! Gameplay/arena constants live in `simulation::config`.

use macroquad::prelude::Color;

/// Window and camera smoothing constants.
pub mod view {
    pub const WINDOW_TITLE: &str = "MP Tanks";
    pub const WINDOW_WIDTH: i32 = 1280;
    pub const WINDOW_HEIGHT: i32 = 720;
    pub const MSAA_SAMPLES: i32 = 4;
    pub const FOLLOW_SHARPNESS: f32 = 8.0;
    pub const MAX_DT: f32 = 1.0 / 20.0;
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

    /// Resolves an explicit target shard server address from CLI arg #1, if provided.
    ///
    /// A bare host or IPv4 address (e.g. `"203.0.113.10"`) defaults to `protocol::DEFAULT_SERVER_PORT`.
    #[must_use]
    pub fn explicit_server_addr() -> Option<String> {
        std::env::args()
            .nth(1)
            .map(|raw| normalize_server_addr(&raw))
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

    pub const BACKGROUND: Color = Color::from_rgba(28, 32, 38, 255);
    pub const GRID_LINE: Color = Color::from_rgba(255, 255, 255, 18);

    pub const WALL_FILL: Color = Color::from_rgba(90, 95, 110, 255);
    pub const WALL_OUTLINE: Color = Color::from_rgba(130, 135, 150, 255);

    pub const ROCK_FILL: Color = Color::from_rgba(110, 100, 85, 255);
    pub const ROCK_OUTLINE: Color = Color::from_rgba(70, 62, 52, 255);

    pub const TREAD_BASE: Color = Color::from_rgba(30, 38, 30, 255);
    pub const TREAD_CLEAT: Color = Color::from_rgba(58, 70, 58, 255);
    pub const HULL_FILL: Color = Color::from_rgba(70, 120, 60, 255);
    pub const HULL_FRONT_STRIPE: Color = Color::from_rgba(115, 175, 95, 255);
    pub const BARREL: Color = Color::from_rgba(40, 70, 35, 255);
    pub const TURRET: Color = Color::from_rgba(95, 150, 80, 255);

    pub const BULLET: Color = Color::from_rgba(255, 220, 120, 255);
    pub const CROSSHAIR: Color = Color::from_rgba(255, 255, 255, 180);
    pub const HUD_BG: Color = Color::from_rgba(0, 0, 0, 140);
}
