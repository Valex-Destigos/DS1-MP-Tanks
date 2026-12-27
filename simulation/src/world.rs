//! Authoritative tick-driven simulation world, projectiles, and snapshot generation.

use crate::config::{arena, bullet};
use crate::map::WorldMap;
use crate::tank::Tank;
use glam::Vec2;
use protocol::{BulletSnapshot, ImpactSnapshot, InputFrame, SectorId, ServerSnapshot};
use std::collections::BTreeMap;

/// Active projectile in flight.
#[derive(Clone, Copy, Debug)]
pub struct Bullet {
    pub owner_id: u32,
    pub pos: Vec2,
    pub vel: Vec2,
    pub ttl: f32,
}

impl Bullet {
    #[must_use]
    pub fn to_snapshot(&self) -> BulletSnapshot {
        BulletSnapshot { position: self.pos }
    }
}

/// Short-lived visual impact event when a projectile strikes an obstacle.
#[derive(Clone, Copy, Debug)]
pub struct Impact {
    pub pos: Vec2,
    pub ttl: f32,
}

impl Impact {
    #[must_use]
    pub fn to_snapshot(&self) -> ImpactSnapshot {
        ImpactSnapshot {
            position: self.pos,
            ttl: self.ttl,
        }
    }
}

/// Authoritative server-side simulation world for a sector or full arena.
#[derive(Clone, Debug)]
pub struct World {
    pub tick: u64,
    pub map: WorldMap,
    tanks: BTreeMap<u32, Tank>,
    inputs: BTreeMap<u32, InputFrame>,
    pub bullets: Vec<Bullet>,
    pub impacts: Vec<Impact>,
    next_tank_id: u32,
}

pub type SectorSimulation = World;

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

impl World {
    /// Creates a new simulation world with the deterministic arena map.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tick: 0,
            map: WorldMap::generate(arena::SPAWN_POS),
            tanks: BTreeMap::new(),
            inputs: BTreeMap::new(),
            bullets: Vec::new(),
            impacts: Vec::new(),
            next_tank_id: arena::INITIAL_TANK_ID,
        }
    }

    /// Spawns a new tank cycling across the arena's symmetric spawn points.
    pub fn spawn_tank(&mut self) -> u32 {
        let id = self.next_tank_id;
        self.next_tank_id = self.next_tank_id.wrapping_add(1);
        let spawn = arena::SPAWN_POINTS[self.tanks.len() % arena::SPAWN_POINTS.len()];
        self.spawn_tank_at(id, spawn);
        id
    }

    /// Spawns a new tank inside `sector`'s designated spawn points.
    pub fn spawn_tank_in_sector(&mut self, sector: SectorId) -> u32 {
        let id = self.next_tank_id;
        self.next_tank_id = self.next_tank_id.wrapping_add(1);
        let sector_spawns: Vec<Vec2> = arena::SPAWN_POINTS
            .into_iter()
            .filter(|p| SectorId::from_x(p.x, arena::SECTOR_SPLIT_X) == sector)
            .collect();
        let spawn = if sector_spawns.is_empty() {
            arena::SPAWN_POS
        } else {
            sector_spawns[self.tanks.len() % sector_spawns.len()]
        };
        self.spawn_tank_at(id, spawn);
        id
    }

    /// Updates a tank's sanitized display name.
    pub fn set_tank_name(&mut self, id: u32, raw_name: &str) {
        if let Some(tank) = self.tanks.get_mut(&id) {
            tank.name = protocol::sanitize_player_name(raw_name, id);
        }
    }

    /// Spawns or replaces a tank with an explicit `id` and `pos`.
    pub fn spawn_tank_at(&mut self, id: u32, pos: Vec2) -> &mut Tank {
        if id >= self.next_tank_id {
            self.next_tank_id = id.wrapping_add(1);
        }
        self.tanks.entry(id).or_insert_with(|| Tank::new(id, pos))
    }

    /// Removes a tank and its buffered input from the world.
    pub fn remove_tank(&mut self, id: u32) -> Option<Tank> {
        self.inputs.remove(&id);
        self.tanks.remove(&id)
    }

    #[must_use]
    pub fn tank(&self, id: u32) -> Option<&Tank> {
        self.tanks.get(&id)
    }

    pub fn tank_mut(&mut self, id: u32) -> Option<&mut Tank> {
        self.tanks.get_mut(&id)
    }

    pub fn tanks(&self) -> impl Iterator<Item = &Tank> {
        self.tanks.values()
    }

    /// Stores the latest accepted input for tank `id` to be applied on the next [`World::step`].
    pub fn set_input(&mut self, id: u32, input: InputFrame) {
        self.inputs.insert(id, input);
    }

    /// Advances the deterministic simulation by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        let map = &self.map;
        let bullets = &mut self.bullets;
        let inputs = &self.inputs;

        for (id, tank) in &mut self.tanks {
            let (move_dir, aim_world, shoot) = match inputs.get(id) {
                Some(input) => (input.move_dir, Some(input.aim_world), input.shoot),
                None => (Vec2::ZERO, None, false),
            };

            tank.update(move_dir, aim_world, map, dt);

            if shoot && let Some(proj) = tank.try_fire() {
                bullets.push(proj);
            }
        }

        self.step_bullets(dt);
        self.tick += 1;
    }

    /// Builds a [`ServerSnapshot`] of the current authoritative world state.
    #[must_use]
    pub fn snapshot(&self) -> ServerSnapshot {
        ServerSnapshot {
            tick: self.tick,
            tanks: self.tanks.values().map(Tank::to_snapshot).collect(),
            bullets: self.bullets.iter().map(Bullet::to_snapshot).collect(),
            impacts: self.impacts.iter().map(Impact::to_snapshot).collect(),
        }
    }

    fn step_bullets(&mut self, dt: f32) {
        let map = &self.map;
        let impacts = &mut self.impacts;

        self.bullets.retain_mut(|b| {
            b.ttl -= dt;
            if b.ttl <= 0.0 {
                return false;
            }

            // Sub-step high-speed projectiles so they cannot tunnel through thin walls.
            let travel = b.vel * dt;
            let steps = (travel.length() / bullet::RADIUS).ceil().max(1.0) as usize;
            let step_vec = travel / steps as f32;

            for _ in 0..steps {
                b.pos += step_vec;
                if map.intersects_circle(b.pos, bullet::RADIUS) {
                    impacts.push(Impact {
                        pos: b.pos,
                        ttl: bullet::IMPACT_LIFETIME,
                    });
                    return false;
                }
            }
            true
        });

        self.impacts.retain_mut(|i| {
            i.ttl -= dt;
            i.ttl > 0.0
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tank;
    use glam::vec2;

    #[test]
    fn world_step_moves_tank_and_produces_snapshot() {
        let mut world = World::new();
        let id = world.spawn_tank();
        let start = world.tank(id).unwrap().pos;

        world.set_input(
            id,
            InputFrame {
                seq: 1,
                move_dir: Vec2::X,
                aim_world: start + vec2(0.0, 200.0),
                shoot: false,
            },
        );
        for _ in 0..10 {
            world.step(1.0 / 30.0);
        }

        let snap = world.snapshot();
        assert_eq!(snap.tick, 10);
        assert_eq!(snap.tanks.len(), 1);
        assert_eq!(snap.tanks[0].id, id);
        assert!(snap.tanks[0].position.x > start.x);
        assert!(snap.tanks[0].aim_angle > 0.5);
    }

    #[test]
    fn world_enforces_arena_boundaries() {
        let mut world = World::new();
        let id = world.spawn_tank_at(1, vec2(80.0, 80.0)).id;

        world.set_input(
            id,
            InputFrame {
                seq: 1,
                move_dir: vec2(-1.0, -1.0),
                aim_world: vec2(0.0, 0.0),
                shoot: false,
            },
        );
        for _ in 0..120 {
            world.step(1.0 / 30.0);
        }

        let pos = world.tank(id).unwrap().pos;
        let min_bound = arena::BORDER_THICKNESS + tank::COLLISION_RADIUS;
        assert!(pos.x >= min_bound - 1e-3);
        assert!(pos.y >= min_bound - 1e-3);
    }

    #[test]
    fn world_projectile_spawns_moves_and_decays() {
        let mut world = World::new();
        let id = world.spawn_tank();
        let spawn = world.tank(id).unwrap().pos;

        world.set_input(
            id,
            InputFrame {
                seq: 1,
                move_dir: Vec2::ZERO,
                aim_world: spawn + vec2(200.0, 0.0),
                shoot: true,
            },
        );
        world.step(1.0 / 30.0);
        assert_eq!(world.bullets.len(), 1);
        assert_eq!(world.snapshot().bullets.len(), 1);
        let initial_pos = world.bullets[0].pos;

        world.set_input(
            id,
            InputFrame {
                seq: 2,
                move_dir: Vec2::ZERO,
                aim_world: spawn + vec2(200.0, 0.0),
                shoot: false,
            },
        );
        world.step(1.0 / 30.0);
        assert_eq!(world.bullets.len(), 1);
        assert!(world.bullets[0].pos.x > initial_pos.x);

        // Advance past bullet lifetime so it decays cleanly.
        for _ in 0..90 {
            world.step(1.0 / 30.0);
        }
        assert!(world.bullets.is_empty());
    }

    #[test]
    fn spawns_have_distinct_colors_and_sanitized_names() {
        let mut world = World::new();
        let ids: Vec<u32> = (0..4).map(|_| world.spawn_tank()).collect();
        let colors: std::collections::HashSet<u8> = ids
            .iter()
            .map(|id| world.tank(*id).unwrap().color_index)
            .collect();
        assert_eq!(colors.len(), 4);

        world.set_tank_name(ids[0], "  Valkyrie  ");
        let snap = world.tank(ids[0]).unwrap().to_snapshot();
        assert_eq!(snap.name, "Valkyrie");

        world.set_tank_name(ids[1], "   ");
        assert_eq!(world.tank(ids[1]).unwrap().name, format!("Tank-{}", ids[1]));

        let a_id = world.spawn_tank_in_sector(SectorId::SectorA);
        let b_id = world.spawn_tank_in_sector(SectorId::SectorB);
        assert!(world.tank(a_id).unwrap().pos.x < arena::SECTOR_SPLIT_X);
        assert!(world.tank(b_id).unwrap().pos.x >= arena::SECTOR_SPLIT_X);
    }
}
