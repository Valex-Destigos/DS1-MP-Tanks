//! Non-authoritative client mirror of the server's latest snapshot.

use crate::config::{arena, tank};
use crate::physics::{resolve_circle_rect, shortest_angle_diff};
use macroquad::prelude::*;
use protocol::{ServerSnapshot, TankSnapshot};
use std::collections::BTreeMap;

/// Circular static obstacle.
#[derive(Clone, Copy, Debug)]
pub struct Rock {
    pub pos: Vec2,
    pub radius: f32,
}

/// Static arena geometry (walls and rocks).
pub struct WorldMap {
    pub walls: Vec<Rect>,
    pub rocks: Vec<Rock>,
}

impl WorldMap {
    /// Generates the deterministic arena layout around `spawn`.
    #[must_use]
    pub fn generate(spawn: Vec2) -> Self {
        let (w, h, t) = (arena::SIZE.x, arena::SIZE.y, arena::BORDER_THICKNESS);

        let walls = vec![
            Rect::new(0.0, 0.0, w, t),
            Rect::new(0.0, h - t, w, t),
            Rect::new(0.0, 0.0, t, h),
            Rect::new(w - t, 0.0, t, h),
            Rect::new(500.0, 300.0, 400.0, 30.0),
            Rect::new(500.0, 300.0, 30.0, 350.0),
            Rect::new(1200.0, 700.0, 30.0, 600.0),
            Rect::new(1400.0, 400.0, 500.0, 30.0),
            Rect::new(2100.0, 900.0, 30.0, 500.0),
            Rect::new(2100.0, 1400.0, 450.0, 30.0),
            Rect::new(700.0, 1500.0, 600.0, 30.0),
            Rect::new(2400.0, 300.0, 30.0, 350.0),
            Rect::new(1485.0, 1100.0, 30.0, 860.0),
        ];

        let mut map = Self {
            walls,
            rocks: Vec::with_capacity(arena::ROCK_COUNT),
        };

        rand::srand(arena::RNG_SEED);
        let (min_r, max_r) = arena::ROCK_RADIUS_RANGE;
        let clearance = tank::COLLISION_RADIUS * 2.0;

        for _ in 0..arena::ROCK_PLACEMENT_ATTEMPTS {
            if map.rocks.len() >= arena::ROCK_COUNT {
                break;
            }
            let radius = rand::gen_range(min_r, max_r);
            let pos = vec2(
                rand::gen_range(t + radius, w - t - radius),
                rand::gen_range(t + radius, h - t - radius),
            );

            let near_spawn = pos.distance(spawn) < arena::SPAWN_SAFE_RADIUS;
            if !near_spawn && !map.intersects_circle(pos, radius + clearance) {
                map.rocks.push(Rock { pos, radius });
            }
        }

        map
    }

    #[must_use]
    pub fn intersects_circle(&self, pos: Vec2, radius: f32) -> bool {
        let mut probe = pos;
        self.walls
            .iter()
            .any(|w| resolve_circle_rect(&mut probe, radius, w))
            || self
                .rocks
                .iter()
                .any(|r| pos.distance_squared(r.pos) < (radius + r.radius).powi(2))
    }

    #[must_use]
    pub fn total_obstacles(&self) -> usize {
        self.walls.len() + self.rocks.len()
    }
}

/// Visual representation of a tank driven by server-authoritative snapshots.
#[derive(Clone, Debug)]
pub struct RenderTank {
    pub id: u32,
    pub pos: Vec2,
    pub hull_angle: f32,
    pub aim_angle: f32,
    pub left_tread_phase: f32,
    pub right_tread_phase: f32,
}

impl RenderTank {
    #[must_use]
    fn from_snapshot(snap: TankSnapshot) -> Self {
        Self {
            id: snap.id,
            pos: snap.position,
            hull_angle: snap.rotation,
            aim_angle: snap.aim_angle,
            left_tread_phase: 0.0,
            right_tread_phase: 0.0,
        }
    }

    fn apply_pose(&mut self, snap: TankSnapshot) {
        let turn_step = shortest_angle_diff(self.hull_angle, snap.rotation);
        let forward = Vec2::from_angle(snap.rotation);
        let forward_travel = (snap.position - self.pos).dot(forward);
        let rotational_arc = turn_step * tank::TREAD_LATERAL_OFFSET;

        self.left_tread_phase = (self.left_tread_phase + forward_travel + rotational_arc)
            .rem_euclid(tank::TREAD_CLEAT_SPACING);
        self.right_tread_phase = (self.right_tread_phase + forward_travel - rotational_arc)
            .rem_euclid(tank::TREAD_CLEAT_SPACING);

        self.pos = snap.position;
        self.hull_angle = snap.rotation;
        self.aim_angle = snap.aim_angle;
    }
}

/// Client-side render state hydrated exclusively from incoming [`ServerSnapshot`]s.
pub struct ClientState {
    pub map: WorldMap,
    pub tanks: BTreeMap<u32, RenderTank>,
    pub local_tank_id: Option<u32>,
    pub server_tick: Option<u64>,
}

impl Default for ClientState {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            map: WorldMap::generate(arena::SPAWN_POS),
            tanks: BTreeMap::new(),
            local_tank_id: None,
            server_tick: None,
        }
    }

    pub fn assign_local_tank(&mut self, id: u32) {
        self.local_tank_id = Some(id);
    }

    pub fn apply_snapshot(&mut self, snapshot: ServerSnapshot) {
        if self.server_tick.is_some_and(|last| snapshot.tick <= last) {
            return;
        }
        self.server_tick = Some(snapshot.tick);

        let mut next_tanks = BTreeMap::new();
        for snap in snapshot.tanks {
            let mut render_tank = self
                .tanks
                .remove(&snap.id)
                .unwrap_or_else(|| RenderTank::from_snapshot(snap));
            render_tank.apply_pose(snap);
            next_tanks.insert(snap.id, render_tank);
        }
        self.tanks = next_tanks;
    }

    pub fn update_local_aim(&mut self, aim_world: Vec2) {
        let Some(id) = self.local_tank_id else {
            return;
        };
        if let Some(tank) = self.tanks.get_mut(&id) {
            let to_aim = aim_world - tank.pos;
            if to_aim.length_squared() > tank::MIN_AIM_DIST_SQ {
                tank.aim_angle = to_aim.to_angle();
            }
        }
    }

    #[must_use]
    pub fn local_tank(&self) -> Option<&RenderTank> {
        self.local_tank_id.and_then(|id| self.tanks.get(&id))
    }

    #[must_use]
    pub fn focus_pos(&self) -> Vec2 {
        self.local_tank().map_or(arena::SPAWN_POS, |tank| tank.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_snapshot_updates_and_drops_stale_ticks() {
        let mut state = ClientState::new();
        state.assign_local_tank(1);

        state.apply_snapshot(ServerSnapshot {
            tick: 5,
            tanks: vec![TankSnapshot {
                id: 1,
                position: Vec2::new(300.0, 400.0),
                rotation: 1.0,
                aim_angle: 1.5,
            }],
        });

        assert_eq!(state.server_tick, Some(5));
        assert_eq!(state.local_tank().unwrap().pos, Vec2::new(300.0, 400.0));
        assert_eq!(state.local_tank().unwrap().aim_angle, 1.5);

        state.apply_snapshot(ServerSnapshot {
            tick: 4,
            tanks: vec![TankSnapshot {
                id: 1,
                position: Vec2::new(10.0, 10.0),
                rotation: 0.0,
                aim_angle: 0.0,
            }],
        });

        assert_eq!(state.server_tick, Some(5));
        assert_eq!(state.local_tank().unwrap().pos, Vec2::new(300.0, 400.0));
    }
}
