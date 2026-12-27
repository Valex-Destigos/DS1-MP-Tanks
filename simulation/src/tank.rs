//! Authoritative tank kinematics and cannon firing logic.

use crate::config::{bullet, powerup, tank};
use crate::map::WorldMap;
use crate::physics::shortest_angle_diff;
use crate::world::Bullet;
use glam::Vec2;
use protocol::{InputFrame, PowerUpKind, TankSnapshot, TankTransferState};
use std::f32::consts::TAU;

/// Authoritative tank entity using non-holonomic bidirectional tread kinematics.
///
/// Treads never scrub sideways: linear velocity is always strictly aligned with
/// `hull_angle`, and opposing inputs engage reverse gear rather than spinning 180°.
#[derive(Clone, Debug)]
pub struct Tank {
    pub id: u32,
    pub name: String,
    pub color_index: u8,
    pub pos: Vec2,
    pub hull_angle: f32,
    pub aim_angle: f32,
    pub linear_speed: f32,
    pub reversing: bool,
    pub left_tread_phase: f32,
    pub right_tread_phase: f32,
    pub hp: u8,
    pub respawn_timer: f32,
    speed_boost_timer: f32,
    rapid_fire_timer: f32,
    fire_cooldown: f32,
}

impl Tank {
    #[must_use]
    pub fn new(id: u32, spawn: Vec2) -> Self {
        Self {
            id,
            name: format!("Tank-{id}"),
            color_index: (id.saturating_sub(1) as u8) % tank::COLOR_PALETTE_COUNT,
            pos: spawn,
            hull_angle: 0.0,
            aim_angle: 0.0,
            linear_speed: 0.0,
            reversing: false,
            left_tread_phase: 0.0,
            right_tread_phase: 0.0,
            hp: tank::MAX_HP,
            respawn_timer: 0.0,
            speed_boost_timer: 0.0,
            rapid_fire_timer: 0.0,
            fire_cooldown: 0.0,
        }
    }

    /// Returns `true` when the tank has HP remaining and is active in the arena.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.hp > 0
    }

    /// Applies damage to the tank. Returns `true` if this hit eliminated it.
    pub fn apply_damage(&mut self, amount: u8) -> bool {
        if !self.is_alive() {
            return false;
        }
        self.hp = self.hp.saturating_sub(amount);
        if self.hp == 0 {
            self.linear_speed = 0.0;
            self.respawn_timer = tank::RESPAWN_DELAY_SECS;
            return true;
        }
        false
    }

    /// Restores the tank to full health at `spawn`.
    pub fn respawn_at(&mut self, spawn: Vec2) {
        self.pos = spawn;
        self.hp = tank::MAX_HP;
        self.respawn_timer = 0.0;
        self.linear_speed = 0.0;
        self.speed_boost_timer = 0.0;
        self.rapid_fire_timer = 0.0;
    }

    /// Applies a collected power-up buff to this tank.
    pub fn apply_powerup(&mut self, kind: PowerUpKind) {
        match kind {
            PowerUpKind::SpeedBoost => self.speed_boost_timer = powerup::DURATION_SECS,
            PowerUpKind::RapidFire => self.rapid_fire_timer = powerup::DURATION_SECS,
            PowerUpKind::Repair => {
                self.hp = self
                    .hp
                    .saturating_add(powerup::REPAIR_AMOUNT)
                    .min(tank::MAX_HP);
            }
        }
    }

    /// Updates tank steering, tread-aligned movement, collisions, and turret aim.
    pub fn update(&mut self, move_dir: Vec2, aim_world: Option<Vec2>, map: &WorldMap, dt: f32) {
        self.speed_boost_timer = (self.speed_boost_timer - dt).max(0.0);
        self.rapid_fire_timer = (self.rapid_fire_timer - dt).max(0.0);
        if !self.is_alive() {
            return;
        }

        let (target_speed, turn_step) = self.steer_and_target_speed(move_dir, dt);
        self.accelerate_toward(target_speed, dt);

        // Displace strictly along the hull's forward vector (zero lateral slip).
        let forward = Vec2::from_angle(self.hull_angle);
        let prev_pos = self.pos;
        self.pos += forward * self.linear_speed * dt;
        map.resolve_circle_collisions(&mut self.pos, tank::COLLISION_RADIUS);

        self.advance_treads(prev_pos, forward, turn_step);
        self.update_aim(aim_world);
        self.fire_cooldown = (self.fire_cooldown - dt).max(0.0);
    }

    /// Attempts to spawn a projectile if the cannon cooldown has elapsed.
    pub fn try_fire(&mut self) -> Option<Bullet> {
        if !self.is_alive() || self.fire_cooldown > 0.0 {
            return None;
        }
        let cooldown_scale = if self.rapid_fire_timer > 0.0 {
            powerup::RAPID_FIRE_MULTIPLIER
        } else {
            1.0
        };
        self.fire_cooldown = bullet::FIRE_COOLDOWN * cooldown_scale;
        let dir = Vec2::from_angle(self.aim_angle);
        Some(Bullet {
            owner_id: self.id,
            pos: self.pos + dir * (tank::BARREL_LENGTH + bullet::RADIUS),
            vel: dir * bullet::SPEED,
            ttl: bullet::LIFETIME,
        })
    }

    /// Projects this authoritative tank into the compact wire snapshot representation.
    #[must_use]
    pub fn to_snapshot(&self) -> TankSnapshot {
        TankSnapshot {
            id: self.id,
            name: self.name.clone(),
            color_index: self.color_index,
            position: self.pos,
            rotation: self.hull_angle,
            aim_angle: self.aim_angle,
            hp: self.hp,
        }
    }

    /// Exports the full kinematic and firing state for ghost replication or shard handoff.
    #[must_use]
    pub fn to_transfer_state(&self, last_input: Option<InputFrame>) -> TankTransferState {
        TankTransferState {
            id: self.id,
            name: self.name.clone(),
            color_index: self.color_index,
            pos: self.pos,
            hull_angle: self.hull_angle,
            aim_angle: self.aim_angle,
            linear_speed: self.linear_speed,
            reversing: self.reversing,
            left_tread_phase: self.left_tread_phase,
            right_tread_phase: self.right_tread_phase,
            fire_cooldown: self.fire_cooldown,
            hp: self.hp,
            last_input,
        }
    }

    /// Reconstructs a [`Tank`] from a replicated or handed-off [`TankTransferState`].
    #[must_use]
    pub fn from_transfer_state(state: &TankTransferState) -> Self {
        Self {
            id: state.id,
            name: state.name.clone(),
            color_index: state.color_index,
            pos: state.pos,
            hull_angle: state.hull_angle,
            aim_angle: state.aim_angle,
            linear_speed: state.linear_speed,
            reversing: state.reversing,
            left_tread_phase: state.left_tread_phase,
            right_tread_phase: state.right_tread_phase,
            hp: state.hp,
            respawn_timer: 0.0,
            speed_boost_timer: 0.0,
            rapid_fire_timer: 0.0,
            fire_cooldown: state.fire_cooldown,
        }
    }

    fn steer_and_target_speed(&mut self, move_dir: Vec2, dt: f32) -> (f32, f32) {
        if move_dir.length_squared() <= tank::INPUT_DEADZONE_SQ {
            return (0.0, 0.0);
        }

        let dir = move_dir.normalize();
        let forward_dot = Vec2::from_angle(self.hull_angle).dot(dir);

        // Hysteresis prevents rapid gear toggling when steering near 90 degrees.
        let reverse_threshold = if self.reversing {
            tank::GEAR_HYSTERESIS
        } else {
            -tank::GEAR_HYSTERESIS
        };
        self.reversing = forward_dot < reverse_threshold;

        // Steer the active end (front in forward gear, rear in reverse gear) toward `dir`.
        let desired_heading = if self.reversing {
            (-dir).to_angle()
        } else {
            dir.to_angle()
        };
        let turn_error = shortest_angle_diff(self.hull_angle, desired_heading);

        let max_turn = tank::HULL_TURN_SPEED * dt;
        let turn_step = turn_error.clamp(-max_turn, max_turn);
        self.hull_angle = (self.hull_angle + turn_step).rem_euclid(TAU);

        // Scale linear speed by cos^2(remaining_error) so the tank pivots on its
        // treads during sharp turns instead of drifting sideways.
        let remaining_error = shortest_angle_diff(self.hull_angle, desired_heading);
        let alignment = remaining_error.cos().max(0.0).powi(2);

        let speed_scale = if self.speed_boost_timer > 0.0 {
            powerup::SPEED_BOOST_MULTIPLIER
        } else {
            1.0
        };
        let target_speed = if self.reversing {
            -tank::MAX_REVERSE_SPEED * alignment * speed_scale
        } else {
            tank::MAX_FORWARD_SPEED * alignment * speed_scale
        };

        (target_speed, turn_step)
    }

    fn accelerate_toward(&mut self, target_speed: f32, dt: f32) {
        let rate = if target_speed.abs() > self.linear_speed.abs() {
            tank::ACCELERATION
        } else {
            tank::DECELERATION
        };
        let speed_diff = target_speed - self.linear_speed;
        self.linear_speed += speed_diff.clamp(-rate * dt, rate * dt);
    }

    fn advance_treads(&mut self, prev_pos: Vec2, forward: Vec2, turn_step: f32) {
        let actual_forward_travel = (self.pos - prev_pos).dot(forward);
        let rotational_arc = turn_step * tank::TREAD_LATERAL_OFFSET;
        self.left_tread_phase = (self.left_tread_phase + actual_forward_travel + rotational_arc)
            .rem_euclid(tank::TREAD_CLEAT_SPACING);
        self.right_tread_phase = (self.right_tread_phase + actual_forward_travel - rotational_arc)
            .rem_euclid(tank::TREAD_CLEAT_SPACING);
    }

    fn update_aim(&mut self, aim_world: Option<Vec2>) {
        match aim_world {
            Some(target) => {
                let to_aim = target - self.pos;
                if to_aim.length_squared() > tank::MIN_AIM_DIST_SQ {
                    self.aim_angle = to_aim.to_angle();
                }
            }
            None => {
                self.aim_angle = self.hull_angle;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::vec2;

    fn empty_map() -> WorldMap {
        WorldMap {
            walls: Vec::new(),
            rocks: Vec::new(),
            reachable_spots: Vec::new(),
        }
    }

    #[test]
    fn opposite_input_reverses_without_180_hull_spin() {
        let map = empty_map();
        let mut tank = Tank::new(1, vec2(500.0, 500.0));
        tank.hull_angle = 0.0; // Facing East (+X)

        // Press West (-X): tank should shift into reverse and keep hull facing ~East (0 rad).
        for _ in 0..10 {
            tank.update(vec2(-1.0, 0.0), Some(vec2(600.0, 500.0)), &map, 1.0 / 60.0);
        }

        assert!(tank.reversing);
        assert!(tank.pos.x < 500.0, "tank should move West in reverse");
        assert!(
            shortest_angle_diff(tank.hull_angle, 0.0).abs() < 1e-4,
            "hull should not spin 180 degrees when reversing straight back"
        );
    }

    #[test]
    fn perpendicular_input_never_scrubs_sideways() {
        let map = empty_map();
        let mut tank = Tank::new(1, vec2(500.0, 500.0));
        tank.hull_angle = 0.0; // Facing East (+X)

        let prev_pos = tank.pos;
        // Input straight South (+Y) for a single small step:
        tank.update(vec2(0.0, 1.0), Some(vec2(600.0, 500.0)), &map, 1.0 / 60.0);

        let displacement = tank.pos - prev_pos;
        let lateral_axis = Vec2::from_angle(tank.hull_angle).perp();
        let lateral_slip = displacement.dot(lateral_axis).abs();

        assert!(
            lateral_slip < 1e-4,
            "displacement must be strictly aligned with tread direction (lateral slip = {lateral_slip})"
        );
    }
}
