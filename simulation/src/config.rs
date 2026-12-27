//! Authoritative simulation constants shared by server and client rendering.

use glam::Vec2;

/// Arena dimensions, sector overlap zone, and symmetric spawn constants.
pub mod arena {
    use super::*;

    /// Sized for balanced 3-4 player engagements across two spatial shards.
    pub const SIZE: Vec2 = Vec2::new(2000.0, 1400.0);
    pub const BORDER_THICKNESS: f32 = 36.0;
    pub const GRID_SPACING: f32 = 100.0;

    /// Logical shard split along the X axis (no physical wall divider).
    pub const SECTOR_SPLIT_X: f32 = 1000.0;
    /// Half-width of the seamless ghost-replication & handover overlap zone `Z`.
    pub const HANDOFF_HALF_WIDTH: f32 = 240.0;
    pub const HANDOFF_MIN_X: f32 = SECTOR_SPLIT_X - HANDOFF_HALF_WIDTH;
    pub const HANDOFF_MAX_X: f32 = SECTOR_SPLIT_X + HANDOFF_HALF_WIDTH;

    /// Outer visibility margin beyond the handoff zone, sized for widescreen/resized
    /// viewports (up to 2000px wide) so tanks and bullets visible to a neighbor-shard
    /// camera replicate symmetrically without changing the inner handoff band.
    pub const GHOST_VISIBILITY_MARGIN: f32 = 1000.0;
    pub const GHOST_MIN_X: f32 = HANDOFF_MIN_X - GHOST_VISIBILITY_MARGIN;
    pub const GHOST_MAX_X: f32 = HANDOFF_MAX_X + GHOST_VISIBILITY_MARGIN;

    /// Extra hull + barrel clearance applied to tank ghost replication so a firing
    /// tank always replicates whenever its newly spawned bullets lie inside the ghost zone.
    pub const TANK_GHOST_PADDING: f32 =
        tank::COLLISION_RADIUS + tank::BARREL_LENGTH + bullet::RADIUS;
    pub const TANK_GHOST_MIN_X: f32 = GHOST_MIN_X - TANK_GHOST_PADDING;
    pub const TANK_GHOST_MAX_X: f32 = GHOST_MAX_X + TANK_GHOST_PADDING;

    /// Four balanced symmetric spawn points (2 in Sector A, 2 in Sector B).
    pub const SPAWN_POINTS: [Vec2; 4] = [
        Vec2::new(180.0, 220.0),
        Vec2::new(180.0, 1180.0),
        Vec2::new(1820.0, 220.0),
        Vec2::new(1820.0, 1180.0),
    ];

    /// Primary fallback spawn point (Sector A upper-left).
    pub const SPAWN_POS: Vec2 = SPAWN_POINTS[0];

    pub const COLLISION_SOLVER_ITERATIONS: usize = 3;
    pub const INITIAL_TANK_ID: u32 = 1;
}

/// Tank movement, geometry, palette, and tread constants.
pub mod tank {
    use super::*;

    pub const COLLISION_RADIUS: f32 = 22.0;
    pub const MAX_FORWARD_SPEED: f32 = 240.0;
    pub const MAX_REVERSE_SPEED: f32 = 180.0;
    pub const ACCELERATION: f32 = 1100.0;
    pub const DECELERATION: f32 = 1500.0;
    pub const HULL_TURN_SPEED: f32 = 6.5; // rad / s
    pub const GEAR_HYSTERESIS: f32 = 0.15;
    pub const INPUT_DEADZONE_SQ: f32 = 1e-4;
    pub const MIN_AIM_DIST_SQ: f32 = 1.0;

    /// Number of distinct visual tank color palettes indexed by `color_index`.
    pub const COLOR_PALETTE_COUNT: u8 = 8;

    /// Combat health, damage, and respawn settings.
    pub const MAX_HP: u8 = 100;
    pub const BULLET_DAMAGE: u8 = 34;
    pub const RESPAWN_DELAY_SECS: f32 = 2.0;

    pub const HULL_SIZE: Vec2 = Vec2::new(42.0, 26.0);
    pub const TREAD_SIZE: Vec2 = Vec2::new(48.0, 10.0);
    pub const TREAD_LATERAL_OFFSET: f32 = 15.0;
    pub const TREAD_CLEAT_SPACING: f32 = 8.0;
    pub const TURRET_RADIUS: f32 = 11.0;
    pub const BARREL_LENGTH: f32 = 34.0;
    pub const BARREL_WIDTH: f32 = 7.0;
}

/// Projectile and impact effect constants.
pub mod bullet {
    pub const RADIUS: f32 = 5.0;
    pub const SPEED: f32 = 750.0;
    pub const LIFETIME: f32 = 2.0;
    pub const FIRE_COOLDOWN: f32 = 0.2;
    pub const IMPACT_LIFETIME: f32 = 0.25;
}

/// Numerical tolerance constants for 2D collision math.
pub mod physics {
    pub const DISTANCE_EPSILON_SQ: f32 = 1e-6;
}

/// Arena power-up spawning, respawn delay, and buff durations.
pub mod powerup {
    use super::*;
    use protocol::PowerUpKind;

    pub const RADIUS: f32 = 18.0;
    pub const DURATION_SECS: f32 = 6.0;
    pub const RESPAWN_DELAY_SECS: f32 = 15.0;
    pub const CLEARANCE_RADIUS: f32 = tank::COLLISION_RADIUS + 8.0;
    pub const MIN_SPAWN_SEPARATION: f32 = 140.0;
    pub const REACHABILITY_GRID_STEP: f32 = 20.0;
    pub const DEFAULT_SEED: u64 = 0x504F_5745_5255_5053;
    pub const SPEED_BOOST_MULTIPLIER: f32 = 1.45;
    pub const RAPID_FIRE_MULTIPLIER: f32 = 0.5;
    pub const REPAIR_AMOUNT: u8 = 50;

    /// Active power-up slot IDs and kinds spawned at random tank-reachable locations.
    pub const SPAWN_KINDS: [(u32, PowerUpKind); 4] = [
        (1, PowerUpKind::SpeedBoost),
        (2, PowerUpKind::SpeedBoost),
        (3, PowerUpKind::Repair),
        (4, PowerUpKind::RapidFire),
    ];
}
