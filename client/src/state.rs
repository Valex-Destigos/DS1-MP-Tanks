//! Non-authoritative client mirror of the server's latest snapshot.

use macroquad::prelude::Vec2;
use protocol::{BulletSnapshot, ImpactSnapshot, PowerUpSnapshot, ServerSnapshot, TankSnapshot};
use simulation::WorldMap;
use simulation::config::{arena, tank};
use simulation::physics::shortest_angle_diff;
use std::collections::BTreeMap;

/// Visual representation of a tank driven by server-authoritative snapshots.
#[derive(Clone, Debug)]
pub struct RenderTank {
    pub id: u32,
    pub name: String,
    pub color_index: u8,
    pub pos: Vec2,
    pub hull_angle: f32,
    pub aim_angle: f32,
    pub left_tread_phase: f32,
    pub right_tread_phase: f32,
    pub hp: u8,
}

impl RenderTank {
    #[must_use]
    fn from_snapshot(snap: TankSnapshot) -> Self {
        Self {
            id: snap.id,
            name: snap.name,
            color_index: snap.color_index,
            pos: snap.position,
            hull_angle: snap.rotation,
            aim_angle: snap.aim_angle,
            left_tread_phase: 0.0,
            right_tread_phase: 0.0,
            hp: snap.hp,
        }
    }

    /// Updates authoritative pose from a snapshot and advances tread animation purely visually.
    fn apply_pose(&mut self, snap: TankSnapshot) {
        let turn_step = shortest_angle_diff(self.hull_angle, snap.rotation);
        let forward = Vec2::from_angle(snap.rotation);
        let forward_travel = (snap.position - self.pos).dot(forward);
        let rotational_arc = turn_step * tank::TREAD_LATERAL_OFFSET;

        self.left_tread_phase = (self.left_tread_phase + forward_travel + rotational_arc)
            .rem_euclid(tank::TREAD_CLEAT_SPACING);
        self.right_tread_phase = (self.right_tread_phase + forward_travel - rotational_arc)
            .rem_euclid(tank::TREAD_CLEAT_SPACING);

        self.name = snap.name;
        self.color_index = snap.color_index;
        self.pos = snap.position;
        self.hull_angle = snap.rotation;
        self.aim_angle = snap.aim_angle;
        self.hp = snap.hp;
    }
}

/// Client-side render state hydrated exclusively from incoming [`ServerSnapshot`]s.
pub struct ClientState {
    pub map: WorldMap,
    pub tanks: BTreeMap<u32, RenderTank>,
    pub bullets: Vec<BulletSnapshot>,
    pub impacts: Vec<ImpactSnapshot>,
    pub powerups: Vec<PowerUpSnapshot>,
    pub scores: Vec<(u32, u32)>,
    pub local_tank_id: Option<u32>,
    pub server_tick: Option<u64>,
    pub current_sector: Option<protocol::SectorId>,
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
            bullets: Vec::new(),
            impacts: Vec::new(),
            powerups: Vec::new(),
            scores: Vec::new(),
            local_tank_id: None,
            server_tick: None,
            current_sector: None,
        }
    }

    /// Records the server-assigned tank ID and owning sector for this client.
    pub fn assign_local_tank(&mut self, id: u32, sector: protocol::SectorId) {
        self.local_tank_id = Some(id);
        self.current_sector = Some(sector);
    }

    /// Reconciles the local mirror against an authoritative server snapshot.
    ///
    /// Stale or duplicate snapshots (`tick <= server_tick`) are ignored.
    pub fn apply_snapshot(&mut self, snapshot: ServerSnapshot) {
        if self.server_tick.is_some_and(|last| snapshot.tick <= last) {
            return;
        }
        self.server_tick = Some(snapshot.tick);

        let mut next_tanks = BTreeMap::new();
        for snap in snapshot.tanks {
            let id = snap.id;
            let render_tank = match self.tanks.remove(&id) {
                Some(mut existing) => {
                    existing.apply_pose(snap);
                    existing
                }
                None => RenderTank::from_snapshot(snap),
            };
            next_tanks.insert(id, render_tank);
        }
        self.tanks = next_tanks;
        self.bullets = snapshot.bullets;
        self.impacts = snapshot.impacts;
        self.powerups = snapshot.powerups;
        self.scores = snapshot.scores;
    }

    /// Resets per-shard tick state when redirected to a new shard worker.
    pub fn on_shard_redirect(&mut self, sector: protocol::SectorId) {
        self.server_tick = None;
        self.current_sector = Some(sector);
    }

    /// Updates purely cosmetic turret aiming for the local player's tank.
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

    /// Returns the local player's authoritative tank if known.
    #[must_use]
    pub fn local_tank(&self) -> Option<&RenderTank> {
        self.local_tank_id.and_then(|id| self.tanks.get(&id))
    }

    /// Position the camera should track (falls back to arena spawn before first snapshot).
    #[must_use]
    pub fn focus_pos(&self) -> Vec2 {
        self.local_tank().map_or(arena::SPAWN_POS, |tank| tank.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::TankSnapshot;

    #[test]
    fn apply_snapshot_updates_and_drops_stale_ticks() {
        let mut state = ClientState::new();
        state.assign_local_tank(1, protocol::SectorId::SectorA);
        assert_eq!(state.current_sector, Some(protocol::SectorId::SectorA));

        state.apply_snapshot(ServerSnapshot {
            tick: 5,
            tanks: vec![TankSnapshot {
                id: 1,
                name: "Ace".to_owned(),
                color_index: 2,
                position: Vec2::new(300.0, 400.0),
                rotation: 1.0,
                aim_angle: 1.5,
                hp: 100,
            }],
            bullets: vec![BulletSnapshot {
                position: Vec2::new(350.0, 400.0),
            }],
            impacts: Vec::new(),
            powerups: Vec::new(),
            scores: vec![(1, 2)],
        });

        assert_eq!(state.server_tick, Some(5));
        assert_eq!(state.local_tank().unwrap().pos, Vec2::new(300.0, 400.0));
        assert_eq!(state.local_tank().unwrap().aim_angle, 1.5);
        assert_eq!(state.local_tank().unwrap().name, "Ace");
        assert_eq!(state.local_tank().unwrap().color_index, 2);
        assert_eq!(state.bullets.len(), 1);

        // Older/duplicate tick must be ignored.
        state.apply_snapshot(ServerSnapshot {
            tick: 4,
            tanks: vec![TankSnapshot {
                id: 1,
                name: "Old".to_owned(),
                color_index: 0,
                position: Vec2::new(10.0, 10.0),
                rotation: 0.0,
                aim_angle: 0.0,
                hp: 50,
            }],
            bullets: Vec::new(),
            impacts: Vec::new(),
            powerups: Vec::new(),
            scores: Vec::new(),
        });

        assert_eq!(state.server_tick, Some(5));
        assert_eq!(state.local_tank().unwrap().pos, Vec2::new(300.0, 400.0));
        assert_eq!(state.bullets.len(), 1);
    }
}
