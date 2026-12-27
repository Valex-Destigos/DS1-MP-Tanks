//! Authoritative tick-driven simulation world, projectiles, and snapshot generation.

use crate::config::{arena, bullet, powerup, tank};
use crate::map::WorldMap;
use crate::sector;
use crate::tank::Tank;
use glam::Vec2;
use protocol::{
    BulletSnapshot, BulletTransfer, GameEvent, ImpactSnapshot, InputFrame, NodeId, PowerUpKind,
    PowerUpSnapshot, Region, RegionId, ServerSnapshot, TankTransferState,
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
        BulletSnapshot {
            position: self.pos,
            velocity: self.vel,
        }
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

/// Scheduled respawn timer for a collected power-up slot.
#[derive(Clone, Copy, Debug)]
pub struct PendingPowerUpRespawn {
    pub id: u32,
    pub kind: PowerUpKind,
    pub remaining_secs: f32,
}

/// Authoritative server-side simulation world for a sector or full arena.
#[derive(Clone, Debug)]
pub struct World {
    pub tick: u64,
    pub map: WorldMap,
    tanks: BTreeMap<u32, Tank>,
    inputs: BTreeMap<u32, InputFrame>,
    /// Non-authoritative ghost tanks mirrored from neighbor shards keyed by `source_region`.
    ghost_tanks: BTreeMap<RegionId, BTreeMap<u32, (Tank, Option<InputFrame>)>>,
    /// Non-authoritative ghost bullets mirrored from neighbor shards keyed by `source_region`.
    ghost_bullets: BTreeMap<RegionId, Vec<Bullet>>,
    pub bullets: Vec<Bullet>,
    pub impacts: Vec<Impact>,
    pub powerups: BTreeMap<u32, (Vec2, PowerUpKind)>,
    pending_powerup_respawns: Vec<PendingPowerUpRespawn>,
    powerup_rng: u64,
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
    /// Creates a new simulation world with the default deterministic power-up seed.
    #[must_use]
    pub fn new() -> Self {
        Self::with_powerup_seed(powerup::DEFAULT_SEED)
    }

    /// Creates a new simulation world spawning initial power-ups at random tank-reachable
    /// positions seeded by `powerup_seed`.
    #[must_use]
    pub fn with_powerup_seed(powerup_seed: u64) -> Self {
        let mut world = Self {
            tick: 0,
            map: WorldMap::generate(arena::SPAWN_POS),
            tanks: BTreeMap::new(),
            inputs: BTreeMap::new(),
            ghost_tanks: BTreeMap::new(),
            ghost_bullets: BTreeMap::new(),
            bullets: Vec::new(),
            impacts: Vec::new(),
            powerups: BTreeMap::new(),
            pending_powerup_respawns: Vec::new(),
            powerup_rng: powerup_seed,
            scores: BTreeMap::new(),
            match_active: true,
            pending_events: Vec::new(),
            next_tank_id: arena::INITIAL_TANK_ID,
        };
        for (id, kind) in powerup::SPAWN_KINDS {
            let pos = world.sample_reachable_powerup_pos();
            world.powerups.insert(id, (pos, kind));
        }
        world
    }

    /// Creates a world whose auto-assigned tank IDs are namespaced by `node_id`
    /// so independent shards never mint colliding tank IDs.
    #[must_use]
    pub fn for_node(node_id: NodeId) -> Self {
        Self::for_node_with_seed(node_id, powerup::DEFAULT_SEED)
    }

    /// Creates a node-namespaced world with an explicit power-up spawn RNG seed.
    #[must_use]
    pub fn for_node_with_seed(node_id: NodeId, powerup_seed: u64) -> Self {
        let prefix = ((node_id & 0x0FFF) as u32) << 16;
        Self {
            next_tank_id: prefix | arena::INITIAL_TANK_ID,
            ..Self::with_powerup_seed(powerup_seed)
        }
    }

    /// Replaces active power-ups with the authoritative set broadcast by the Matchmaster.
    pub fn sync_initial_powerups(&mut self, powerups: &[PowerUpSnapshot]) {
        self.powerups.clear();
        self.pending_powerup_respawns.clear();
        for pu in powerups {
            self.powerups.insert(pu.id, (pu.position, pu.kind));
        }
    }

    /// Returns `true` when at least one collected power-up is waiting to respawn.
    #[must_use]
    pub fn has_pending_powerup_respawns(&self) -> bool {
        !self.pending_powerup_respawns.is_empty()
    }

    fn next_rng_u64(&mut self) -> u64 {
        self.powerup_rng = self.powerup_rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.powerup_rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn sample_reachable_powerup_pos(&mut self) -> Vec2 {
        let spots = self.map.reachable_spawn_spots();
        if spots.is_empty() {
            return arena::SPAWN_POS;
        }
        let min_sep_sq = powerup::MIN_SPAWN_SEPARATION * powerup::MIN_SPAWN_SEPARATION;
        let count = spots.len();
        let mut fallback = spots[0];

        for _ in 0..64 {
            let idx = (self.next_rng_u64() as usize) % count;
            let candidate = self.map.reachable_spawn_spots()[idx];
            fallback = candidate;
            let too_close = self
                .powerups
                .values()
                .any(|(pos, _)| pos.distance_squared(candidate) < min_sep_sq);
            if !too_close {
                return candidate;
            }
        }
        fallback
    }

    /// Spawns a new tank cycling across the arena's symmetric spawn points.
    pub fn spawn_tank(&mut self) -> u32 {
        let id = self.next_tank_id;
        self.next_tank_id = self.next_tank_id.wrapping_add(1);
        let spawn = arena::SPAWN_POINTS[self.tanks.len() % arena::SPAWN_POINTS.len()];
        self.spawn_tank_at(id, spawn);
        id
    }

    /// Spawns a new tank inside `region`'s bounds, preferring preset spawn points inside the region.
    pub fn spawn_tank_in_region(&mut self, region: &Region) -> u32 {
        let id = self.next_tank_id;
        self.next_tank_id = self.next_tank_id.wrapping_add(1);
        let region_spawns: Vec<Vec2> = arena::SPAWN_POINTS
            .into_iter()
            .filter(|&p| region.bounds.contains_partition(p, arena::SIZE))
            .collect();
        let spawn = if !region_spawns.is_empty() {
            region_spawns[self.tanks.len() % region_spawns.len()]
        } else {
            self.map
                .reachable_spawn_spots()
                .iter()
                .copied()
                .find(|&p| region.bounds.contains_partition(p, arena::SIZE))
                .unwrap_or_else(|| region.bounds.center())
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
        self.ghost_tanks
            .values()
            .find_map(|bucket| bucket.get(&id).map(|(t, _)| t))
    }

    pub fn ghost_tanks(&self) -> impl Iterator<Item = &Tank> {
        self.ghost_tanks
            .values()
            .flat_map(|bucket| bucket.values().map(|(t, _)| t))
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

    /// Imports a transferred tank into authoritative ownership, removing any matching ghost
    /// across all neighbor-region buckets.
    pub fn import_tank(&mut self, state: &TankTransferState) {
        for bucket in self.ghost_tanks.values_mut() {
            bucket.remove(&state.id);
        }
        let tank = Tank::from_transfer_state(state);
        self.tanks.insert(state.id, tank);
        if let Some(input) = state.last_input {
            self.inputs.insert(state.id, input);
        }
        if state.id >= self.next_tank_id {
            self.next_tank_id = state.id.wrapping_add(1);
        }
    }

    /// Inserts a single bridge ghost tank under `source_region` so local clients never see
    /// a freshly handed-off tank vanish before the neighbor's next `GhostSync`.
    pub fn add_ghost_tank(&mut self, source_region: RegionId, state: &TankTransferState) {
        if self.tanks.contains_key(&state.id) {
            return;
        }
        self.ghost_tanks.entry(source_region).or_default().insert(
            state.id,
            (Tank::from_transfer_state(state), state.last_input),
        );
    }

    /// Replaces the mirrored ghost tank bucket for `source_region` without disturbing other neighbors.
    pub fn sync_ghosts(&mut self, source_region: RegionId, ghosts: &[TankTransferState]) {
        self.sync_ghosts_preserving(source_region, ghosts, &HashSet::new());
    }

    /// Replaces `source_region`'s ghost tank bucket while retaining any existing IDs in `preserve_ids`
    /// that have not yet appeared in `ghosts`.
    pub fn sync_ghosts_preserving(
        &mut self,
        source_region: RegionId,
        ghosts: &[TankTransferState],
        preserve_ids: &HashSet<u32>,
    ) {
        let bucket = self.ghost_tanks.entry(source_region).or_default();
        bucket.retain(|id, _| preserve_ids.contains(id) && !self.tanks.contains_key(id));
        for state in ghosts {
            if self.tanks.contains_key(&state.id) {
                continue;
            }
            bucket.insert(
                state.id,
                (Tank::from_transfer_state(state), state.last_input),
            );
        }
        if bucket.is_empty() {
            self.ghost_tanks.remove(&source_region);
        }
    }

    /// Removes all mirrored ghost tanks and bullets belonging to `region_id` (e.g. after takeover or merge).
    pub fn clear_ghosts_from_region(&mut self, region_id: RegionId) {
        self.ghost_tanks.remove(&region_id);
        self.ghost_bullets.remove(&region_id);
    }

    /// Extracts all bullets that crossed out of `owned_regions` into another region in `regions`,
    /// returning `(target_region_id, BulletTransfer)` pairs for TCP forwarding.
    pub fn drain_bullets_for_other_regions(
        &mut self,
        owned_regions: &HashSet<RegionId>,
        regions: &[Region],
    ) -> Vec<(RegionId, BulletTransfer)> {
        let mut forwarded = Vec::new();
        self.bullets.retain(|b| {
            if let Some(target_region) = sector::region_for_pos(b.pos, regions)
                && !owned_regions.contains(&target_region)
            {
                forwarded.push((target_region, b.to_transfer()));
                return false;
            }
            true
        });
        forwarded
    }

    /// Inserts a bullet transferred from a neighbor shard.
    pub fn spawn_transferred_bullet(&mut self, transfer: BulletTransfer) {
        self.bullets.push(Bullet::from_transfer(transfer));
    }

    /// Exports all authoritative bullets (for checkpointing).
    #[must_use]
    pub fn export_bullets(&self) -> Vec<BulletTransfer> {
        self.bullets.iter().map(Bullet::to_transfer).collect()
    }

    /// Drains and exports all authoritative bullets whose positions lie inside `rect`.
    pub fn drain_bullets_in_rect(&mut self, rect: protocol::Rect) -> Vec<BulletTransfer> {
        let mut drained = Vec::new();
        self.bullets.retain(|b| {
            if rect.contains_partition(b.pos, arena::SIZE) {
                drained.push(b.to_transfer());
                false
            } else {
                true
            }
        });
        drained
    }

    /// Returns `true` if any ghost bullets are currently stored from any neighbor region.
    #[must_use]
    pub fn has_ghost_bullets(&self) -> bool {
        self.ghost_bullets.values().any(|v| !v.is_empty())
    }

    /// Iterates over all mirrored ghost bullets across all neighbor regions.
    pub fn ghost_bullets(&self) -> impl Iterator<Item = &Bullet> {
        self.ghost_bullets.values().flat_map(|v| v.iter())
    }

    /// Replaces `source_region`'s mirrored ghost bullets without disturbing other neighbors.
    pub fn sync_ghost_bullets(&mut self, source_region: RegionId, bullets: &[BulletTransfer]) {
        if bullets.is_empty() {
            self.ghost_bullets.remove(&source_region);
        } else {
            self.ghost_bullets.insert(
                source_region,
                bullets.iter().copied().map(Bullet::from_transfer).collect(),
            );
        }
    }

    /// Adds a temporary bridge ghost bullet under `source_region` so forwarded bullets do not blink.
    pub fn add_ghost_bullet(&mut self, source_region: RegionId, transfer: BulletTransfer) {
        self.ghost_bullets
            .entry(source_region)
            .or_default()
            .push(Bullet::from_transfer(transfer));
    }

    /// Collects transfer states for all authoritative bullets inside `target_region`'s ghost band.
    #[must_use]
    pub fn bullets_for_neighbor_region(&self, target_region: &Region) -> Vec<BulletTransfer> {
        self.bullets
            .iter()
            .filter(|b| sector::is_in_ghost_zone_for_region(target_region, b.pos))
            .map(Bullet::to_transfer)
            .collect()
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
                self.pending_powerup_respawns.retain(|p| p.id != powerup_id);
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
                self.pending_powerup_respawns.retain(|p| p.id != powerup_id);
                self.pending_powerup_respawns.push(PendingPowerUpRespawn {
                    id: powerup_id,
                    kind,
                    remaining_secs: powerup::RESPAWN_DELAY_SECS,
                });
            }
            GameEvent::MatchStateChanged { active } => {
                self.match_active = active;
            }
        }
    }

    /// Advances the deterministic simulation by `dt` seconds, emitting power-up respawn events.
    pub fn step(&mut self, dt: f32) {
        self.step_with_spawner(dt, true);
    }

    /// Advances the simulation by `dt` seconds; only emits `PowerUpSpawned` events when
    /// `emit_respawns` is `true` (so only the Matchmaster chooses random respawn locations).
    pub fn step_with_spawner(&mut self, dt: f32, emit_respawns: bool) {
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
        for bucket in self.ghost_tanks.values_mut() {
            for (ghost, input) in bucket.values_mut() {
                let (move_dir, aim_world) = match input {
                    Some(frame) => (frame.move_dir, Some(frame.aim_world)),
                    None => (Vec2::ZERO, None),
                };
                ghost.update(move_dir, aim_world, map, dt);
            }
        }

        self.step_bullets(dt);
        self.check_powerup_pickups();
        self.step_powerup_respawns(dt, emit_respawns);
        self.tick += 1;
    }

    fn step_powerup_respawns(&mut self, dt: f32, emit_respawns: bool) {
        let mut ready = Vec::new();
        self.pending_powerup_respawns.retain_mut(|entry| {
            entry.remaining_secs = (entry.remaining_secs - dt).max(0.0);
            if entry.remaining_secs <= 0.0 && emit_respawns {
                ready.push((entry.id, entry.kind));
                false
            } else {
                true
            }
        });

        for (powerup_id, kind) in ready {
            let position = self.sample_reachable_powerup_pos();
            self.pending_events.push(GameEvent::PowerUpSpawned {
                powerup_id,
                position,
                kind,
            });
        }
    }

    /// Builds a [`ServerSnapshot`] merging authoritative tanks and multi-neighbor ghosts.
    #[must_use]
    pub fn snapshot(&self) -> ServerSnapshot {
        let mut merged: BTreeMap<u32, _> = BTreeMap::new();
        for bucket in self.ghost_tanks.values() {
            for (id, (tank, _)) in bucket {
                merged.insert(*id, tank.to_snapshot());
            }
        }
        for (id, tank) in &self.tanks {
            merged.insert(*id, tank.to_snapshot());
        }

        ServerSnapshot {
            tick: self.tick,
            tanks: merged.into_values().collect(),
            bullets: self
                .bullets
                .iter()
                .chain(self.ghost_bullets())
                .map(Bullet::to_snapshot)
                .collect(),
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

        // Advance mirrored ghost bullets smoothly between TCP syncs without applying damage.
        for bucket in self.ghost_bullets.values_mut() {
            bucket.retain_mut(|b| {
                b.ttl -= dt;
                if b.ttl <= 0.0 {
                    return false;
                }
                let travel = b.vel * dt;
                let steps = (travel.length() / bullet::RADIUS).ceil().max(1.0) as usize;
                let step_vec = travel / steps as f32;
                for _ in 0..steps {
                    b.pos += step_vec;
                    if map.intersects_circle(b.pos, bullet::RADIUS) {
                        return false;
                    }
                }
                true
            });
        }
        self.ghost_bullets.retain(|_, v| !v.is_empty());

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

        let [region_a, region_b] = sector::default_two_regions();
        let a_id = world.spawn_tank_in_region(&region_a);
        let b_id = world.spawn_tank_in_region(&region_b);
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

    #[test]
    fn powerups_spawn_randomly_at_reachable_spots_and_respawn_after_15s() {
        let w1 = World::with_powerup_seed(111);
        let w2 = World::with_powerup_seed(222);

        assert_eq!(w1.powerups.len(), powerup::SPAWN_KINDS.len());
        for &(pos, _) in w1.powerups.values() {
            assert!(
                w1.map.is_tank_reachable(pos),
                "initial powerup at {pos:?} is not tank-reachable"
            );
        }

        let pos1: Vec<Vec2> = w1.powerups.values().map(|(p, _)| *p).collect();
        let pos2: Vec<Vec2> = w2.powerups.values().map(|(p, _)| *p).collect();
        assert_ne!(
            pos1, pos2,
            "different seeds should randomize powerup spawns"
        );

        // Simulate picking up powerup #1.
        let mut world = World::with_powerup_seed(333);
        let tank_id = world.spawn_tank_at(1, vec2(250.0, 250.0)).id;
        let kind = world.powerups[&1].1;
        world.apply_game_event(&GameEvent::PowerUpCollected {
            powerup_id: 1,
            tank_id,
            kind,
        });
        assert!(!world.powerups.contains_key(&1));
        assert!(world.has_pending_powerup_respawns());

        // After 14.5s (435 ticks at 30 Hz), powerup must NOT have respawned yet.
        let dt = 1.0 / 30.0;
        for _ in 0..435 {
            world.step(dt);
        }
        assert!(world.take_pending_events().is_empty());
        assert!(!world.powerups.contains_key(&1));

        // Advancing past 15.0s emits PowerUpSpawned at a tank-reachable location.
        for _ in 0..20 {
            world.step(dt);
        }
        let spawned = world.take_pending_events();
        assert_eq!(spawned.len(), 1);
        match spawned[0] {
            GameEvent::PowerUpSpawned {
                powerup_id,
                position,
                kind: spawned_kind,
            } => {
                assert_eq!(powerup_id, 1);
                assert_eq!(spawned_kind, kind);
                assert!(world.map.is_tank_reachable(position));
                world.apply_game_event(&spawned[0]);
                assert_eq!(world.powerups.get(&1), Some(&(position, kind)));
                assert!(!world.has_pending_powerup_respawns());
            }
            other => panic!("expected PowerUpSpawned, got {other:?}"),
        }
    }

    #[test]
    fn ghost_bullets_in_overlap_zone_merge_into_snapshot_and_advance_without_damage() {
        let mut world = World::new();
        let [_, region_b] = sector::default_two_regions();
        let target_id = world.spawn_tank_at(1, vec2(960.0, 700.0)).id;
        world.bullets.push(Bullet {
            owner_id: 2,
            pos: vec2(950.0, 500.0),
            vel: vec2(750.0, 0.0),
            ttl: 1.0,
        });
        world.bullets.push(Bullet {
            owner_id: 2,
            pos: vec2(arena::GHOST_MIN_X - 40.0, 500.0),
            vel: vec2(750.0, 0.0),
            ttl: 1.0,
        });

        let overlap = world.bullets_for_neighbor_region(&region_b);
        assert_eq!(overlap.len(), 1);
        assert_eq!(overlap[0].pos, vec2(950.0, 500.0));

        // Ghost bullet aimed straight at tank #1 moves and appears in snapshot without damaging.
        world.sync_ghost_bullets(
            2,
            &[BulletTransfer {
                owner_id: 99,
                pos: vec2(920.0, 700.0),
                vel: vec2(750.0, 0.0),
                ttl: 1.0,
            }],
        );
        assert_eq!(world.snapshot().bullets.len(), 3);

        world.step(1.0 / 30.0);
        assert_eq!(world.tank(target_id).unwrap().hp, tank::MAX_HP);
        assert!(world.ghost_bullets().next().unwrap().pos.x > 920.0);
    }

    #[test]
    fn bridge_ghost_tank_survives_stale_sync_and_multi_source_ghosts_do_not_overwrite() {
        let mut world = World::new();
        let tank_a = world.spawn_tank_at(42, vec2(1260.0, 700.0)).id;
        let bridge = world.export_tank(tank_a).unwrap();
        assert!(world.tank(tank_a).is_none());

        world.add_ghost_tank(2, &bridge);
        assert!(world.ghost_tank(tank_a).is_some());

        // Ghost from a third region (#3) coexists independently without overwriting #2's ghosts!
        let mut tank_c = bridge.clone();
        tank_c.id = 99;
        tank_c.pos = vec2(900.0, 900.0);
        world.sync_ghosts(3, &[tank_c]);
        assert!(world.ghost_tank(42).is_some());
        assert!(world.ghost_tank(99).is_some());

        // Stale empty sync for region #2 preserves protected bridge ghost #42 AND keeps region #3's #99.
        let mut preserve = HashSet::new();
        preserve.insert(42);
        world.sync_ghosts_preserving(2, &[], &preserve);
        assert_eq!(world.ghost_tank(42).unwrap().pos.x, 1260.0);
        assert!(world.ghost_tank(99).is_some());

        // Once region #2 confirms #42 at an updated position, it replaces cleanly.
        let mut updated = bridge.clone();
        updated.pos.x = 1280.0;
        world.sync_ghosts_preserving(2, &[updated], &preserve);
        assert_eq!(world.ghost_tank(42).unwrap().pos.x, 1280.0);

        // Clearing region #2 leaves region #3 untouched.
        world.sync_ghosts(2, &[]);
        assert!(world.ghost_tank(42).is_none());
        assert!(world.ghost_tank(99).is_some());
    }
}
