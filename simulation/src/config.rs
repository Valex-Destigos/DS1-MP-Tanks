//! Authoritative simulation constants shared by server and client rendering.

use glam::Vec2;

/// Arena dimensions and static obstacle layout constants.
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
    pub const COLLISION_SOLVER_ITERATIONS: usize = 3;
    pub const INITIAL_TANK_ID: u32 = 1;
}

/// Tank movement, geometry, and tread constants.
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
