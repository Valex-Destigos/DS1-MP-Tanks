//! Symmetric 3-4 player arena layout and static obstacle collision resolution.

use crate::config::arena;
use crate::physics::{Rect, resolve_circle_circle, resolve_circle_rect};
use glam::{Vec2, vec2};

/// Circular static obstacle.
#[derive(Clone, Copy, Debug)]
pub struct Rock {
    pub pos: Vec2,
    pub radius: f32,
}

/// Static arena geometry (walls and rocks).
#[derive(Clone, Debug)]
pub struct WorldMap {
    pub walls: Vec<Rect>,
    pub rocks: Vec<Rock>,
}

impl WorldMap {
    /// Generates the balanced, symmetric 2000x1400 arena with a completely clear
    /// handover overlap zone `x ∈ [HANDOFF_MIN_X, HANDOFF_MAX_X]`.
    #[must_use]
    pub fn generate(_spawn: Vec2) -> Self {
        let (w, h, t) = (arena::SIZE.x, arena::SIZE.y, arena::BORDER_THICKNESS);

        let walls = vec![
            // Outer arena perimeter
            Rect::new(0.0, 0.0, w, t),
            Rect::new(0.0, h - t, w, t),
            Rect::new(0.0, 0.0, t, h),
            Rect::new(w - t, 0.0, t, h),
            // Quadrant L-shaped spawn cover (Sector A)
            Rect::new(360.0, 210.0, 160.0, 28.0),
            Rect::new(360.0, 210.0, 28.0, 170.0),
            Rect::new(360.0, 1162.0, 160.0, 28.0),
            Rect::new(360.0, 1020.0, 28.0, 170.0),
            // Quadrant L-shaped spawn cover (Sector B, mirrored across x = 1000)
            Rect::new(1480.0, 210.0, 160.0, 28.0),
            Rect::new(1612.0, 210.0, 28.0, 170.0),
            Rect::new(1480.0, 1162.0, 160.0, 28.0),
            Rect::new(1612.0, 1020.0, 28.0, 170.0),
            // Mid-sector bunker walls flanking the open center lane
            Rect::new(680.0, 420.0, 32.0, 180.0),
            Rect::new(680.0, 800.0, 32.0, 180.0),
            Rect::new(1288.0, 420.0, 32.0, 180.0),
            Rect::new(1288.0, 800.0, 32.0, 180.0),
            // Side lane low-mid horizontal cover
            Rect::new(220.0, 686.0, 200.0, 28.0),
            Rect::new(1580.0, 686.0, 200.0, 28.0),
        ];

        let rocks = vec![
            // Sector A tactical boulders
            Rock {
                pos: vec2(560.0, 520.0),
                radius: 26.0,
            },
            Rock {
                pos: vec2(560.0, 880.0),
                radius: 26.0,
            },
            Rock {
                pos: vec2(696.0, 190.0),
                radius: 30.0,
            },
            Rock {
                pos: vec2(696.0, 1210.0),
                radius: 30.0,
            },
            // Sector B mirrored boulders
            Rock {
                pos: vec2(1440.0, 520.0),
                radius: 26.0,
            },
            Rock {
                pos: vec2(1440.0, 880.0),
                radius: 26.0,
            },
            Rock {
                pos: vec2(1304.0, 190.0),
                radius: 30.0,
            },
            Rock {
                pos: vec2(1304.0, 1210.0),
                radius: 30.0,
            },
        ];

        Self { walls, rocks }
    }

    /// Returns `true` if a circle at `pos` with `radius` overlaps any wall or rock.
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

    /// Resolves collisions for a dynamic circle against all static obstacles and
    /// clamps it inside the outer arena bounds.
    pub fn resolve_circle_collisions(&self, pos: &mut Vec2, radius: f32) {
        let min_x = arena::BORDER_THICKNESS + radius;
        let max_x = arena::SIZE.x - arena::BORDER_THICKNESS - radius;
        let min_y = arena::BORDER_THICKNESS + radius;
        let max_y = arena::SIZE.y - arena::BORDER_THICKNESS - radius;

        for _ in 0..arena::COLLISION_SOLVER_ITERATIONS {
            let mut hit = false;
            for wall in &self.walls {
                hit |= resolve_circle_rect(pos, radius, wall);
            }
            for rock in &self.rocks {
                hit |= resolve_circle_circle(pos, radius, rock.pos, rock.radius);
            }
            pos.x = pos.x.clamp(min_x, max_x);
            pos.y = pos.y.clamp(min_y, max_y);
            if !hit {
                break;
            }
        }
    }

    #[must_use]
    pub fn total_obstacles(&self) -> usize {
        self.walls.len() + self.rocks.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tank;

    #[test]
    fn handoff_overlap_zone_is_completely_clear_of_obstacles() {
        let map = WorldMap::generate(arena::SPAWN_POS);
        let overlap_band = Rect::new(
            arena::HANDOFF_MIN_X,
            arena::BORDER_THICKNESS + 1.0,
            arena::HANDOFF_MAX_X - arena::HANDOFF_MIN_X,
            arena::SIZE.y - 2.0 * arena::BORDER_THICKNESS - 2.0,
        );

        // Skip the 4 outer boundary walls.
        for wall in map.walls.iter().skip(4) {
            assert!(
                !wall.overlaps(&overlap_band),
                "interior wall {wall:?} intrudes into overlap zone {overlap_band:?}"
            );
        }

        for rock in &map.rocks {
            let left = rock.pos.x - rock.radius;
            let right = rock.pos.x + rock.radius;
            assert!(
                right < arena::HANDOFF_MIN_X || left > arena::HANDOFF_MAX_X,
                "rock {rock:?} intrudes into overlap zone [{}, {}]",
                arena::HANDOFF_MIN_X,
                arena::HANDOFF_MAX_X
            );
        }
    }

    #[test]
    fn all_spawn_points_are_obstacle_free() {
        let map = WorldMap::generate(arena::SPAWN_POS);
        for spawn in arena::SPAWN_POINTS {
            assert!(
                !map.intersects_circle(spawn, tank::COLLISION_RADIUS * 1.5),
                "spawn point {spawn:?} overlaps an obstacle"
            );
        }
    }
}
