//! Non-authoritative client mirror of the server's snapshots with smooth interpolation.

use crate::config::view;
use macroquad::prelude::Vec2;
use protocol::{
    BulletSnapshot, ImpactSnapshot, PowerUpSnapshot, Region, ServerSnapshot, TankSnapshot,
};
use simulation::WorldMap;
use simulation::config::{arena, bullet, powerup, tank};
use simulation::physics::shortest_angle_diff;
use simulation::sector;
use std::collections::BTreeMap;
use std::f32::consts::TAU;

/// Visual representation of a tank smoothly interpolated between server snapshots.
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
    prev_pos: Vec2,
    target_pos: Vec2,
    velocity: Vec2,
    prev_hull_angle: f32,
    target_hull_angle: f32,
    prev_aim_angle: f32,
    target_aim_angle: f32,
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
            prev_pos: snap.position,
            target_pos: snap.position,
            velocity: Vec2::ZERO,
            prev_hull_angle: snap.rotation,
            target_hull_angle: snap.rotation,
            prev_aim_angle: snap.aim_angle,
            target_aim_angle: snap.aim_angle,
        }
    }

    /// Sets a new authoritative target pose while preserving visual continuity.
    fn apply_target(&mut self, snap: TankSnapshot, segment_dt: f32) {
        self.name = snap.name;
        self.color_index = snap.color_index;
        self.hp = snap.hp;

        // Large jumps (e.g. respawn across the arena) snap immediately instead of gliding.
        if snap.position.distance_squared(self.pos) > view::TELEPORT_SNAP_DIST_SQ {
            self.pos = snap.position;
            self.prev_pos = snap.position;
            self.target_pos = snap.position;
            self.velocity = Vec2::ZERO;
            self.hull_angle = snap.rotation;
            self.prev_hull_angle = snap.rotation;
            self.target_hull_angle = snap.rotation;
            self.aim_angle = snap.aim_angle;
            self.prev_aim_angle = snap.aim_angle;
            self.target_aim_angle = snap.aim_angle;
            return;
        }

        let dt = segment_dt.max(view::SERVER_TICK_DT);
        let max_speed = tank::MAX_FORWARD_SPEED * powerup::SPEED_BOOST_MULTIPLIER;
        self.velocity = ((snap.position - self.target_pos) / dt).clamp_length_max(max_speed);

        // Start the next interpolation segment from the currently rendered pose.
        self.prev_pos = self.pos;
        self.target_pos = snap.position;
        self.prev_hull_angle = self.hull_angle;
        self.target_hull_angle = snap.rotation;
        self.prev_aim_angle = self.aim_angle;
        self.target_aim_angle = snap.aim_angle;
    }

    /// Interpolates rendered pose and tread phases between `prev_*` and `target_*`,
    /// optionally extrapolating slightly past `target_pos` during a shard handoff.
    fn interpolate(&mut self, alpha: f32, extrap_secs: f32, map: &WorldMap) {
        let mut next_pos = self.prev_pos.lerp(self.target_pos, alpha);
        if extrap_secs > 0.0 {
            let candidate = next_pos + self.velocity * extrap_secs;
            if !map.intersects_circle(candidate, tank::COLLISION_RADIUS) {
                next_pos = candidate;
            }
        }
        let hull_diff = shortest_angle_diff(self.prev_hull_angle, self.target_hull_angle);
        let next_hull = (self.prev_hull_angle + hull_diff * alpha).rem_euclid(TAU);
        let aim_diff = shortest_angle_diff(self.prev_aim_angle, self.target_aim_angle);
        let next_aim = (self.prev_aim_angle + aim_diff * alpha).rem_euclid(TAU);

        let turn_step = shortest_angle_diff(self.hull_angle, next_hull);
        let forward = Vec2::from_angle(next_hull);
        let forward_travel = (next_pos - self.pos).dot(forward);
        let rotational_arc = turn_step * tank::TREAD_LATERAL_OFFSET;

        self.left_tread_phase = (self.left_tread_phase + forward_travel + rotational_arc)
            .rem_euclid(tank::TREAD_CLEAT_SPACING);
        self.right_tread_phase = (self.right_tread_phase + forward_travel - rotational_arc)
            .rem_euclid(tank::TREAD_CLEAT_SPACING);

        self.pos = next_pos;
        self.hull_angle = next_hull;
        self.aim_angle = next_aim;
    }
}

/// Visual representation of a bullet advanced smoothly along its velocity between snapshots.
#[derive(Clone, Copy, Debug)]
pub struct RenderBullet {
    pub base_pos: Vec2,
    pub pos: Vec2,
    pub velocity: Vec2,
}

impl RenderBullet {
    #[must_use]
    fn from_snapshot(snap: BulletSnapshot) -> Self {
        Self {
            base_pos: snap.position,
            pos: snap.position,
            velocity: snap.velocity,
        }
    }
}

/// Client-side render state hydrated from incoming [`ServerSnapshot`]s and smoothed per frame.
pub struct ClientState {
    pub map: WorldMap,
    pub tanks: BTreeMap<u32, RenderTank>,
    pub bullets: Vec<RenderBullet>,
    pub impacts: Vec<ImpactSnapshot>,
    pub powerups: Vec<PowerUpSnapshot>,
    pub scores: Vec<(u32, u32)>,
    pub local_tank_id: Option<u32>,
    pub server_tick: Option<u64>,
    pub current_region: Option<protocol::RegionId>,
    pub regions: Vec<Region>,
    pub topology_epoch: u64,
    interp_elapsed: f32,
    interp_duration: f32,
    extrapolate_until_snap: bool,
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
            current_region: None,
            regions: sector::default_two_regions().to_vec(),
            topology_epoch: 0,
            interp_elapsed: 0.0,
            interp_duration: view::SERVER_TICK_DT,
            extrapolate_until_snap: false,
        }
    }

    /// Records the server-assigned tank ID and owning region for this client.
    pub fn assign_local_tank(&mut self, id: u32, region_id: protocol::RegionId) {
        self.local_tank_id = Some(id);
        self.current_region = Some(region_id);
    }

    /// Updates the client's dynamic N-region layout when a newer or equal epoch arrives.
    pub fn apply_region_layout(&mut self, epoch: u64, regions: Vec<Region>) {
        if regions.is_empty() || (epoch < self.topology_epoch && epoch != 0) {
            return;
        }
        self.topology_epoch = epoch;
        self.regions = regions;
    }

    /// Reconciles the local mirror against an authoritative server snapshot.
    ///
    /// Stale or duplicate snapshots (`tick <= server_tick`) are ignored.
    pub fn apply_snapshot(&mut self, snapshot: ServerSnapshot) {
        if self.server_tick.is_some_and(|last| snapshot.tick <= last) {
            return;
        }
        let delta_ticks = self
            .server_tick
            .map_or(1, |last| snapshot.tick.saturating_sub(last));
        self.server_tick = Some(snapshot.tick);
        let segment_dt = (delta_ticks as f32 * view::SERVER_TICK_DT)
            .clamp(view::SERVER_TICK_DT, view::MAX_INTERP_DURATION);
        self.interp_elapsed = 0.0;
        self.interp_duration = segment_dt;
        self.extrapolate_until_snap = false;

        let mut next_tanks = BTreeMap::new();
        for snap in snapshot.tanks {
            let id = snap.id;
            let render_tank = match self.tanks.remove(&id) {
                Some(mut existing) => {
                    existing.apply_target(snap, segment_dt);
                    existing
                }
                None => RenderTank::from_snapshot(snap),
            };
            next_tanks.insert(id, render_tank);
        }
        self.tanks = next_tanks;
        self.bullets = snapshot
            .bullets
            .into_iter()
            .map(RenderBullet::from_snapshot)
            .collect();
        self.impacts = snapshot.impacts;
        self.powerups = snapshot.powerups;
        self.scores = snapshot.scores;
    }

    /// Advances smooth tank interpolation, velocity-based bullet motion, and impact decay.
    pub fn interpolate(&mut self, dt: f32) {
        self.interp_elapsed += dt;
        let alpha = (self.interp_elapsed / self.interp_duration).clamp(0.0, 1.0);
        let extrap_secs = if self.extrapolate_until_snap {
            (self.interp_elapsed - self.interp_duration).clamp(0.0, view::MAX_TANK_EXTRAP_SECS)
        } else {
            0.0
        };

        let map = &self.map;
        for tank in self.tanks.values_mut() {
            tank.interpolate(alpha, extrap_secs, map);
        }

        let bullet_t = self.interp_elapsed.min(view::MAX_BULLET_EXTRAP_SECS);
        for b in &mut self.bullets {
            let candidate = b.base_pos + b.velocity * bullet_t;
            if !self.map.intersects_circle(candidate, bullet::RADIUS) {
                b.pos = candidate;
            }
        }

        for impact in &mut self.impacts {
            impact.ttl = (impact.ttl - dt).max(0.0);
        }
    }

    /// Resets per-shard tick state when redirected to a new shard worker without rewinding
    /// the active interpolation segment.
    pub fn on_shard_redirect(&mut self, region_id: protocol::RegionId) {
        self.server_tick = None;
        self.current_region = Some(region_id);
        self.extrapolate_until_snap = true;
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

    fn snapshot_with_tank(
        tick: u64,
        pos: Vec2,
        rot: f32,
        aim: f32,
        bullets: Vec<BulletSnapshot>,
    ) -> ServerSnapshot {
        ServerSnapshot {
            tick,
            tanks: vec![TankSnapshot {
                id: 1,
                name: "Ace".to_owned(),
                color_index: 2,
                position: pos,
                rotation: rot,
                aim_angle: aim,
                hp: 100,
            }],
            bullets,
            impacts: Vec::new(),
            powerups: Vec::new(),
            scores: vec![(1, 2)],
        }
    }

    #[test]
    fn apply_snapshot_updates_and_drops_stale_ticks() {
        let mut state = ClientState::new();
        state.assign_local_tank(1, protocol::DEFAULT_REGION_A);
        assert_eq!(state.current_region, Some(protocol::DEFAULT_REGION_A));

        state.apply_snapshot(snapshot_with_tank(
            5,
            Vec2::new(300.0, 400.0),
            1.0,
            1.5,
            vec![BulletSnapshot {
                position: Vec2::new(350.0, 400.0),
                velocity: Vec2::new(750.0, 0.0),
            }],
        ));

        assert_eq!(state.server_tick, Some(5));
        assert_eq!(state.local_tank().unwrap().pos, Vec2::new(300.0, 400.0));
        assert_eq!(state.local_tank().unwrap().aim_angle, 1.5);
        assert_eq!(state.local_tank().unwrap().name, "Ace");
        assert_eq!(state.local_tank().unwrap().color_index, 2);
        assert_eq!(state.bullets.len(), 1);

        // Older/duplicate tick must be ignored.
        state.apply_snapshot(snapshot_with_tank(
            4,
            Vec2::new(10.0, 10.0),
            0.0,
            0.0,
            Vec::new(),
        ));

        assert_eq!(state.server_tick, Some(5));
        assert_eq!(state.local_tank().unwrap().pos, Vec2::new(300.0, 400.0));
        assert_eq!(state.bullets.len(), 1);
    }

    #[test]
    fn tank_interpolates_smoothly_and_wraps_shortest_angle() {
        let mut state = ClientState::new();
        state.assign_local_tank(1, protocol::DEFAULT_REGION_A);

        state.apply_snapshot(snapshot_with_tank(
            1,
            Vec2::new(400.0, 500.0),
            TAU - 0.1,
            0.1,
            Vec::new(),
        ));
        state.apply_snapshot(snapshot_with_tank(
            2,
            Vec2::new(460.0, 500.0),
            0.1,
            TAU - 0.1,
            Vec::new(),
        ));

        state.interpolate(view::SERVER_TICK_DT * 0.5);
        let mid = state.local_tank().unwrap();
        assert!((mid.pos.x - 430.0).abs() < 1e-3);
        // Shortest path across 0 / TAU passes through ~0, not ~PI.
        assert!(shortest_angle_diff(mid.hull_angle, 0.0).abs() < 1e-3);
        assert!(shortest_angle_diff(mid.aim_angle, 0.0).abs() < 1e-3);

        state.interpolate(view::SERVER_TICK_DT);
        let end = state.local_tank().unwrap();
        assert!((end.pos.x - 460.0).abs() < 1e-3);
    }

    #[test]
    fn large_teleport_snaps_immediately_without_lerping() {
        let mut state = ClientState::new();
        state.assign_local_tank(1, protocol::DEFAULT_REGION_A);

        state.apply_snapshot(snapshot_with_tank(
            1,
            Vec2::new(180.0, 220.0),
            0.0,
            0.0,
            Vec::new(),
        ));
        state.apply_snapshot(snapshot_with_tank(
            2,
            Vec2::new(1200.0, 900.0),
            0.0,
            0.0,
            Vec::new(),
        ));

        assert_eq!(state.local_tank().unwrap().pos, Vec2::new(1200.0, 900.0));
    }

    #[test]
    fn bullet_advances_along_velocity_with_extrapolation_clamp() {
        let mut state = ClientState::new();
        state.apply_snapshot(snapshot_with_tank(
            1,
            Vec2::new(200.0, 500.0),
            0.0,
            0.0,
            vec![BulletSnapshot {
                position: Vec2::new(200.0, 500.0),
                velocity: Vec2::new(750.0, 0.0),
            }],
        ));

        state.interpolate(0.02);
        assert!((state.bullets[0].pos.x - 215.0).abs() < 1e-3);

        // Advancing far past MAX_BULLET_EXTRAP_SECS clamps bullet extrapolation.
        state.interpolate(1.0);
        let expected_max = 200.0 + 750.0 * view::MAX_BULLET_EXTRAP_SECS;
        assert!((state.bullets[0].pos.x - expected_max).abs() < 1e-3);
    }

    #[test]
    fn shard_redirect_does_not_rewind_and_extrapolates_smoothly() {
        let mut state = ClientState::new();
        state.assign_local_tank(1, protocol::DEFAULT_REGION_A);

        state.apply_snapshot(snapshot_with_tank(
            10,
            Vec2::new(1200.0, 700.0),
            0.0,
            0.0,
            Vec::new(),
        ));
        state.apply_snapshot(snapshot_with_tank(
            11,
            Vec2::new(1208.0, 700.0),
            0.0,
            0.0,
            Vec::new(),
        ));

        state.interpolate(view::SERVER_TICK_DT * 0.6);
        let before_redirect_x = state.local_tank().unwrap().pos.x;
        assert!(before_redirect_x > 1204.0);

        // Redirect must not rewind interpolation back to prev_pos.
        state.on_shard_redirect(protocol::DEFAULT_REGION_B);
        state.interpolate(view::SERVER_TICK_DT * 0.1);
        let after_redirect_x = state.local_tank().unwrap().pos.x;
        assert!(after_redirect_x >= before_redirect_x);

        // Waiting past segment end extrapolates forward (bounded by MAX_TANK_EXTRAP_SECS).
        state.interpolate(view::SERVER_TICK_DT * 0.6);
        let extrap_x = state.local_tank().unwrap().pos.x;
        assert!(extrap_x > 1208.0);
        state.interpolate(1.0);
        let clamped_x = state.local_tank().unwrap().pos.x;
        assert!(clamped_x <= 1208.0 + 240.0 * view::MAX_TANK_EXTRAP_SECS + 1e-2);

        // Lower tick number from Sector B is accepted once redirected.
        state.apply_snapshot(snapshot_with_tank(
            1,
            Vec2::new(1214.0, 700.0),
            0.0,
            0.0,
            Vec::new(),
        ));
        assert_eq!(state.server_tick, Some(1));
        assert!(!state.extrapolate_until_snap);
    }

    #[test]
    fn region_layout_updates_monotonically_and_ignores_stale_epochs() {
        let mut state = ClientState::new();
        assert_eq!(state.regions.len(), 2);

        let three_regions = vec![
            Region::new(1, protocol::Rect::new(0.0, 0.0, 1000.0, 1400.0)),
            Region::new(2, protocol::Rect::new(1000.0, 0.0, 1000.0, 700.0)),
            Region::new(3, protocol::Rect::new(1000.0, 700.0, 1000.0, 700.0)),
        ];
        state.apply_region_layout(2, three_regions.clone());
        assert_eq!(state.topology_epoch, 2);
        assert_eq!(state.regions, three_regions);

        // Older epoch must be ignored.
        state.apply_region_layout(1, sector::default_two_regions().to_vec());
        assert_eq!(state.topology_epoch, 2);
        assert_eq!(state.regions.len(), 3);
    }
}
