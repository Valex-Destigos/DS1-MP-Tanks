//! Centralized tuning constants, network settings, and visual palette for the client.

use macroquad::prelude::{Color, Vec2};

/// Arena dimensions and layout constants.
pub mod arena {
    use super::*;

    pub const SIZE: Vec2 = Vec2::new(3000.0, 2000.0);
    pub const BORDER_THICKNESS: f32 = 40.0;
    pub const GRID_SPACING: f32 = 100.0;
    pub const SPAWN_POS: Vec2 = Vec2::new(250.0, 250.0);
    pub const SPAWN_SAFE_RADIUS: f32 = 200.0;
    pub const ROCK_COUNT: usize = 45;
    pub const ROCK_RADIUS_RANGE: (f32, f32) = (18.0, 45.0);
    pub const ROCK_PLACEMENT_ATTEMPTS: usize = 2000;
    pub const RNG_SEED: u64 = 42;
}

/// Tank geometry and tread constants.
pub mod tank {
    use super::*;

    pub const COLLISION_RADIUS: f32 = 22.0;
    pub const MIN_AIM_DIST_SQ: f32 = 1.0;

    pub const HULL_SIZE: Vec2 = Vec2::new(42.0, 26.0);
    pub const TREAD_SIZE: Vec2 = Vec2::new(48.0, 10.0);
    pub const TREAD_LATERAL_OFFSET: f32 = 15.0;
    pub const TREAD_CLEAT_SPACING: f32 = 8.0;
    pub const TURRET_RADIUS: f32 = 11.0;
    pub const BARREL_LENGTH: f32 = 34.0;
    pub const BARREL_WIDTH: f32 = 7.0;
}

/// Window and camera smoothing constants.
pub mod view {
    pub const WINDOW_TITLE: &str = "MP Tanks";
    pub const WINDOW_WIDTH: i32 = 1280;
    pub const WINDOW_HEIGHT: i32 = 720;
    pub const MSAA_SAMPLES: i32 = 4;
    pub const FOLLOW_SHARPNESS: f32 = 8.0;
    pub const MAX_DT: f32 = 1.0 / 20.0;
}

/// UDP client socket and input transmission settings.
pub mod net {
    pub const BIND_ADDR: &str = "127.0.0.1:0";
    pub const SERVER_ADDR: &str = protocol::DEFAULT_SERVER_ADDR;
    pub const RECV_BUF_SIZE: usize = protocol::MAX_DATAGRAM_BYTES;

    /// Rate at which player input packets are sent to the server.
    pub const PACKET_RATE_HZ: f32 = 30.0;
    pub const PACKET_INTERVAL: f32 = 1.0 / PACKET_RATE_HZ;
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

    pub const CROSSHAIR: Color = Color::from_rgba(255, 255, 255, 180);
    pub const HUD_BG: Color = Color::from_rgba(0, 0, 0, 140);
}
