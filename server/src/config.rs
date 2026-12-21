//! Centralized network and temporary in-memory movement constants for the shard server.

use glam::Vec2;

/// UDP socket and authoritative tick-loop settings.
pub mod net {
    pub const BIND_ADDR: &str = protocol::DEFAULT_SERVER_ADDR;
    pub const RECV_BUF_SIZE: usize = protocol::MAX_DATAGRAM_BYTES;

    /// Fixed server tick and snapshot broadcast frequency.
    pub const TICK_RATE_HZ: f32 = 30.0;
    pub const TICK_DT: f32 = 1.0 / TICK_RATE_HZ;

    /// Despawn a client's tank if no input packets arrive within this duration.
    pub const CLIENT_TIMEOUT_SECS: f32 = 3.0;

    /// Periodically re-send `AssignTank` every N ticks so UDP loss cannot leave a client unassigned.
    pub const ASSIGN_RESEND_TICKS: u64 = 30;
}

/// Minimal in-memory tank movement constants (replaced by `simulation` crate in Issue #4).
pub mod game {
    use super::*;

    pub const INITIAL_TANK_ID: u32 = 1;
    pub const SPAWN_POS: Vec2 = Vec2::new(250.0, 250.0);
    pub const TANK_SPEED: f32 = 240.0;
    pub const INPUT_DEADZONE_SQ: f32 = 1e-4;
    pub const MIN_AIM_DIST_SQ: f32 = 1.0;
}
