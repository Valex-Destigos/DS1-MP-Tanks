//! Authoritative tick-driven simulation world, projectiles, and snapshot generation.

use crate::config::{arena, bullet, powerup, tank};
use crate::map::WorldMap;
use crate::sector;
use crate::tank::Tank;
use glam::Vec2;
use protocol::{
    BulletSnapshot, BulletTransfer, GameEvent, ImpactSnapshot, InputFrame, NodeId, PowerUpKind,
    PowerUpSnapshot, SectorId, ServerSnapshot, TankTransferState,
};
use std::collections::{BTreeMap, HashSet};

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

    #[must_use]
    pub fn to_transfer(&self) -> BulletTransfer {
        BulletTransfer {
            owner_id: self.owner_id,
            pos: self.pos,
            vel: self.vel,
            ttl: self.ttl,
        }
    }

    #[must_use]
    pub fn from_transfer(t: BulletTransfer) -> Self {
        Self {
            owner_id: t.owner_id,
            pos: t.pos,
            vel: t.vel,
            ttl: t.ttl,
        }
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
    /// Non-authoritative ghost tanks mirrored from neighbor shards inside overlap zone `Z`.
    ghost_tanks: BTreeMap<u32, (Tank, Option<InputFrame>)>,
    pub bullets: Vec<Bullet>,
    pub impacts: Vec<Impact>,
    pub powerups: BTreeMap<u32, (Vec2, PowerUpKind)>,
    pub scores: BTreeMap<u32, u32>,
    pub match_active: bool,
    pending_events: Vec<GameEvent>,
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
        let mut powerups = BTreeMap::new();
        for (id, pos, kind) in powerup::INITIAL_PADS {
            powerups.insert(id, (pos, kind));
        }
        Self {
            tick: 0,
            map: WorldMap::generate(arena::SPAWN_POS),
            tanks: BTreeMap::new(),
            inputs: BTreeMap::new(),
            ghost_tanks: BTreeMap::new(),
            bullets: Vec::new(),
            impacts: Vec::new(),
            powerups,
            scores: BTreeMap::new(),
            match_active: true,
            pending_events: Vec::new(),
            next_tank_id: arena::INITIAL_TANK_ID,
        }
    }

    /// Creates a world whose auto-assigned tank IDs are namespaced by `node_id`
    /// so independent shards never mint colliding tank IDs.
    #[must_use]
    pub fn for_node(node_id: NodeId) -> Self {
        let prefix = ((node_id & 0x0FFF) as u32) << 16;
        Self {
            next_tank_id: prefix | arena::INITIAL_TANK_ID,
            ..Self::new()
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

    #[must_use]
    pub fn ghost_tank(&self, id: u32) -> Option<&Tank> {
        self.ghost_tanks.get(&id).map(|(t, _)| t)
    }

    pub fn ghost_tanks(&self) -> impl Iterator<Item = &Tank> {
        self.ghost_tanks.values().map(|(t, _)| t)
    }

    /// Exports an authoritative tank's full transfer state without removing it.
    #[must_use]
    pub fn export_tank_state(&self, id: u32) -> Option<TankTransferState> {
        let tank = self.tanks.get(&id)?;
        let last_input = self.inputs.get(&id).copied();
        Some(tank.to_transfer_state(last_input))
    }

    /// Removes and exports an authoritative tank during shard handoff.
    pub fn export_tank(&mut self, id: u32) -> Option<TankTransferState> {
        let tank = self.tanks.remove(&id)?;
        let last_input = self.inputs.remove(&id);
        Some(tank.to_transfer_state(last_input))
    }

    /// Imports a transferred tank into authoritative ownership, removing any matching ghost.
    pub fn import_tank(&mut self, state: &TankTransferState) {
        self.ghost_tanks.remove(&state.id);
        let tank = Tank::from_transfer_state(state);
        self.tanks.insert(state.id, tank);
        if let Some(input) = state.last_input {
            self.inputs.insert(state.id, input);
        }
        if state.id >= self.next_tank_id {
            self.next_tank_id = state.id.wrapping_add(1);
        }
    }

    /// Replaces the mirrored ghost set for a neighbor shard's overlap-zone tanks.
    ///
    /// Tanks already owned authoritatively by this world are skipped to prevent double simulation.
    pub fn sync_ghosts(&mut self, ghosts: &[TankTransferState]) {
        self.ghost_tanks.clear();
        for state in ghosts {
            if self.tanks.contains_key(&state.id) {
                continue;
            }
            self.ghost_tanks.insert(
                state.id,
                (Tank::from_transfer_state(state), state.last_input),
            );
        }
    }

    /// Collects transfer states for all authoritative tanks currently inside overlap zone `Z`.
    #[must_use]
    pub fn tanks_in_overlap_zone(&self, owned_sector: SectorId) -> Vec<TankTransferState> {
        self.tanks
            .iter()
            .filter(|(_, tank)| sector::should_replicate_ghost(owned_sector, tank.pos.x).is_some())
            .map(|(id, tank)| tank.to_transfer_state(self.inputs.get(id).copied()))
            .collect()
    }

    /// Extracts all bullets that crossed out of `owned_sectors` so they can be forwarded over TCP.
    pub fn drain_bullets_for_other_sector(
        &mut self,
        owned_sectors: &HashSet<SectorId>,
    ) -> Vec<BulletTransfer> {
        let mut forwarded = Vec::new();
        self.bullets.retain(|b| {
            let bullet_sector = sector::sector_for_x(b.pos.x);
            if !owned_sectors.contains(&bullet_sector) {
                forwarded.push(b.to_transfer());
                false
            } else {
                true
            }
        });
        forwarded
    }

    /// Inserts a bullet transferred from a neighbor shard.
    pub fn spawn_transferred_bullet(&mut self, transfer: BulletTransfer) {
        self.bullets.push(Bullet::from_transfer(transfer));
    }

    /// Exports all authoritative bullets currently inside `sector` (for checkpointing).
    #[must_use]
    pub fn export_bullets(&self) -> Vec<BulletTransfer> {
        self.bullets.iter().map(Bullet::to_transfer).collect()
    }

    /// Stores the latest accepted input for tank `id` to be applied on the next [`World::step`].
    pub fn set_input(&mut self, id: u32, input: InputFrame) {
        self.inputs.insert(id, input);
    }

    /// Drains game-critical events generated during recent simulation ticks
    /// so the shard server can propose them to the Matchmaster total-order sequencer.
    pub fn take_pending_events(&mut self) -> Vec<GameEvent> {
        std::mem::take(&mut self.pending_events)
    }

    /// Deterministically applies a totally ordered [`GameEvent`] from the sequencer.
    pub fn apply_game_event(&mut self, event: &GameEvent) {
        match *event {
            GameEvent::TankEliminated {
                victim_id,
                killer_id,
            } => {
                *self.scores.entry(killer_id).or_insert(0) += 1;
                if let Some(victim) = self.tanks.get_mut(&victim_id) {
                    victim.hp = 0;
                    victim.linear_speed = 0.0;
                    if victim.respawn_timer <= 0.0 {
                        victim.respawn_timer = tank::RESPAWN_DELAY_SECS;
                    }
                }
            }
            GameEvent::PowerUpSpawned {
                powerup_id,
                position,
                kind,
            } => {
                self.powerups.insert(powerup_id, (position, kind));
            }
            GameEvent::PowerUpCollected {
                powerup_id,
                tank_id,
                kind,
            } => {
                self.powerups.remove(&powerup_id);
                if let Some(tank) = self.tanks.get_mut(&tank_id) {
                    tank.apply_powerup(kind);
                }
            }
            GameEvent::MatchStateChanged { active } => {
                self.match_active = active;
            }
        }
    }

    /// Advances the deterministic simulation by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        let map = &self.map;
        let bullets = &mut self.bullets;
        let inputs = &self.inputs;

        for (id, tank) in &mut self.tanks {
            if !tank.is_alive() {
                tank.respawn_timer = (tank.respawn_timer - dt).max(0.0);
                if tank.respawn_timer <= 0.0 {
                    let idx = (*id as usize) % arena::SPAWN_POINTS.len();
                    tank.respawn_at(arena::SPAWN_POINTS[idx]);
                }
                continue;
            }

            let (move_dir, aim_world, shoot) = match inputs.get(id) {
                Some(input) => (input.move_dir, Some(input.aim_world), input.shoot),
                None => (Vec2::ZERO, None, false),
            };

            tank.update(move_dir, aim_world, map, dt);

            if shoot && let Some(proj) = tank.try_fire() {
                bullets.push(proj);
            }
        }

        // Simulate mirrored ghost tanks locally between TCP sync packets for smooth motion.
        for (ghost, input) in self.ghost_tanks.values_mut() {
            let (move_dir, aim_world) = match input {
                Some(frame) => (frame.move_dir, Some(frame.aim_world)),
                None => (Vec2::ZERO, None),
            };
            ghost.update(move_dir, aim_world, map, dt);
        }

        self.step_bullets(dt);
        self.check_powerup_pickups();
        self.tick += 1;
    }

    /// Builds a [`ServerSnapshot`] merging authoritative tanks and overlap-zone ghosts.
    #[must_use]
    pub fn snapshot(&self) -> ServerSnapshot {
        let mut merged: BTreeMap<u32, _> = self
            .ghost_tanks
            .iter()
            .map(|(id, (tank, _))| (*id, tank.to_snapshot()))
            .collect();
        for (id, tank) in &self.tanks {
            merged.insert(*id, tank.to_snapshot());
        }

        ServerSnapshot {
            tick: self.tick,
            tanks: merged.into_values().collect(),
            bullets: self.bullets.iter().map(Bullet::to_snapshot).collect(),
            impacts: self.impacts.iter().map(Impact::to_snapshot).collect(),
            powerups: self
                .powerups
                .iter()
                .map(|(&id, &(position, kind))| PowerUpSnapshot { id, position, kind })
                .collect(),
            scores: self.scores.iter().map(|(&id, &s)| (id, s)).collect(),
        }
    }

    fn step_bullets(&mut self, dt: f32) {
        let map = &self.map;
        let impacts = &mut self.impacts;
        let tanks = &mut self.tanks;
        let pending_events = &mut self.pending_events;
        let hit_radius_sq = (tank::COLLISION_RADIUS + bullet::RADIUS).powi(2);

        self.bullets.retain_mut(|b| {
            b.ttl -= dt;
            if b.ttl <= 0.0 {
                return false;
            }

            // Sub-step high-speed projectiles so they cannot tunnel through thin walls or tanks.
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
                for tank in tanks.values_mut() {
                    if tank.id != b.owner_id
                        && tank.is_alive()
                        && b.pos.distance_squared(tank.pos) <= hit_radius_sq
                    {
                        impacts.push(Impact {
                            pos: b.pos,
                            ttl: bullet::IMPACT_LIFETIME,
                        });
                        if tank.apply_damage(tank::BULLET_DAMAGE) {
                            pending_events.push(GameEvent::TankEliminated {
                                victim_id: tank.id,
                                killer_id: b.owner_id,
                            });
                        }
                        return false;
                    }
                }
            }
            true
        });

        self.impacts.retain_mut(|i| {
            i.ttl -= dt;
            i.ttl > 0.0
        });
    }

    fn check_powerup_pickups(&mut self) {
        let pickup_radius_sq = (tank::COLLISION_RADIUS + powerup::RADIUS).powi(2);
        let mut collected = Vec::new();
        for (&powerup_id, &(pos, kind)) in &self.powerups {
            if let Some(tank) = self
                .tanks
                .values()
                .find(|t| t.is_alive() && t.pos.distance_squared(pos) <= pickup_radius_sq)
            {
                collected.push((powerup_id, tank.id, kind));
            }
        }
        for (powerup_id, tank_id, kind) in collected {
            self.powerups.remove(&powerup_id);
            self.pending_events.push(GameEvent::PowerUpCollected {
                powerup_id,
                tank_id,
                kind,
            });
        }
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

    #[test]
    fn combat_eliminations_respawn_and_powerup_events_apply_deterministically() {
        let mut world = World::new();
        let killer = world.spawn_tank_at(1, vec2(400.0, 500.0)).id;
        let victim = world.spawn_tank_at(2, vec2(520.0, 500.0)).id;

        // Three shots (3 * 34 = 102 >= 100 HP) eliminate the victim.
        for seq in 1..=3 {
            world.set_input(
                killer,
                InputFrame {
                    seq,
                    move_dir: Vec2::ZERO,
                    aim_world: vec2(520.0, 500.0),
                    shoot: true,
                },
            );
            for _ in 0..10 {
                world.step(1.0 / 30.0);
            }
        }

        let events = world.take_pending_events();
        assert!(events.contains(&GameEvent::TankEliminated {
            victim_id: victim,
            killer_id: killer,
        }));
        assert!(!world.tank(victim).unwrap().is_alive());

        for ev in &events {
            world.apply_game_event(ev);
        }
        assert_eq!(world.scores.get(&killer), Some(&1));

        // Advance past respawn delay -> victim respawns with full HP.
        for _ in 0..70 {
            world.step(1.0 / 30.0);
        }
        assert!(world.tank(victim).unwrap().is_alive());
        assert_eq!(world.tank(victim).unwrap().hp, tank::MAX_HP);
    }
}
