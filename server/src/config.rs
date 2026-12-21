//! Centralized network and simulation tick constants for the shard server.

/// UDP socket and authoritative tick-loop settings.
pub mod net {
    pub const BIND_ADDR: &str = protocol::DEFAULT_SERVER_BIND_ADDR;
    pub const RECV_BUF_SIZE: usize = protocol::MAX_DATAGRAM_BYTES;

    /// Fixed server simulation and snapshot broadcast frequency.
    pub const TICK_RATE_HZ: f32 = 30.0;
    pub const TICK_DT: f32 = 1.0 / TICK_RATE_HZ;

    /// Despawn a client's tank if no input packets arrive within this duration.
    pub const CLIENT_TIMEOUT_SECS: f32 = 3.0;

    /// Periodically re-send `AssignTank` every N ticks so UDP loss cannot leave a client unassigned.
    pub const ASSIGN_RESEND_TICKS: u64 = 30;
}
