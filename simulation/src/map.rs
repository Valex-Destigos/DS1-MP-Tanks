//! Symmetric 3-4 player arena layout and static obstacle collision resolution.

use crate::config::{arena, powerup, tank};
use crate::physics::{Rect, resolve_circle_circle, resolve_circle_rect};
use glam::{Vec2, vec2};
use std::collections::VecDeque;

/// Circular static obstacle.
#[derive(Clone, Copy, Debug)]
pub struct Rock {
    pub pos: Vec2,
    pub radius: f32,
}

/// Static arena geometry (walls and rocks) plus precomputed tank-reachable spawn points.
#[derive(Clone, Debug)]
pub struct WorldMap {
    pub walls: Vec<Rect>,
    pub rocks: Vec<Rock>,
    pub reachable_spots: Vec<Vec2>,
}

impl WorldMap {
    /// Generates the balanced, symmetric 2000x1400 arena with a completely clear
    /// handover overlap zone `x ∈ [HANDOFF_MIN_X, HANDOFF_MAX_X]`.
    #[must_use]
    pub fn generate(spawn: Vec2) -> Self {
        let (w, h, t) = (arena::SIZE.x, arena::SIZE.y, arena::BORDER_THICKNESS);

        let walls = vec![
            // Outer arena perimeter
            Rect::new(0.0, 0.0, w, t),
            Rect::new(0.0, h - t, w, t),
            Rect::new(0.0, 0.0, t, h),
            Rect::new(w - t, 0.0, t, h),
            // Quadrant L-shaped spawn cover (Sector A)
            Rect::new(310.0, 180.0, 140.0, 28.0),
            Rect::new(310.0, 180.0, 28.0, 150.0),
            Rect::new(310.0, 1192.0, 140.0, 28.0),
            Rect::new(310.0, 1070.0, 28.0, 150.0),
            // Quadrant L-shaped spawn cover (Sector B, mirrored across x = 1000)
            Rect::new(1550.0, 180.0, 140.0, 28.0),
            Rect::new(1662.0, 180.0, 28.0, 150.0),
            Rect::new(1550.0, 1192.0, 140.0, 28.0),
            Rect::new(1662.0, 1070.0, 28.0, 150.0),
            // Mid-sector bunker walls framing the blue crossover zone
            Rect::new(580.0, 400.0, 30.0, 180.0),
            Rect::new(580.0, 820.0, 30.0, 180.0),
            Rect::new(1390.0, 400.0, 30.0, 180.0),
            Rect::new(1390.0, 820.0, 30.0, 180.0),
            // Side lane low-mid horizontal cover
            Rect::new(170.0, 686.0, 170.0, 28.0),
            Rect::new(1660.0, 686.0, 170.0, 28.0),
        ];

        let rocks = vec![
            // Sector A tactical boulders
            Rock {
                pos: vec2(455.0, 560.0),
                radius: 24.0,
            },
            Rock {
                pos: vec2(455.0, 840.0),
                radius: 24.0,
            },
            Rock {
                pos: vec2(640.0, 200.0),
                radius: 28.0,
            },
            Rock {
                pos: vec2(640.0, 1200.0),
                radius: 28.0,
            },
            // Sector B mirrored boulders
            Rock {
                pos: vec2(1545.0, 560.0),
                radius: 24.0,
            },
            Rock {
                pos: vec2(1545.0, 840.0),
                radius: 24.0,
            },
            Rock {
                pos: vec2(1360.0, 200.0),
                radius: 28.0,
            },
            Rock {
                pos: vec2(1360.0, 1200.0),
                radius: 28.0,
            },
        ];

        let mut map = Self {
            walls,
            rocks,
            reachable_spots: Vec::new(),
        };
        map.reachable_spots = map.compute_reachable_spawn_spots(spawn);
        map
    }

    /// Returns precomputed tank-reachable locations suitable for power-up spawning.
    #[must_use]
    pub fn reachable_spawn_spots(&self) -> &[Vec2] {
        &self.reachable_spots
    }

    /// Returns `true` if `pos` is obstacle-free for a tank and lies near a BFS-reachable cell.
    #[must_use]
    pub fn is_tank_reachable(&self, pos: Vec2) -> bool {
        let min_x = arena::BORDER_THICKNESS + tank::COLLISION_RADIUS;
        let max_x = arena::SIZE.x - arena::BORDER_THICKNESS - tank::COLLISION_RADIUS;
        let min_y = arena::BORDER_THICKNESS + tank::COLLISION_RADIUS;
        let max_y = arena::SIZE.y - arena::BORDER_THICKNESS - tank::COLLISION_RADIUS;
        if pos.x < min_x || pos.x > max_x || pos.y < min_y || pos.y > max_y {
            return false;
        }
        if self.intersects_circle(pos, tank::COLLISION_RADIUS) {
            return false;
        }
        let max_dist_sq = (powerup::REACHABILITY_GRID_STEP * 0.75).powi(2);
        self.reachable_spots
            .iter()
            .any(|spot| spot.distance_squared(pos) <= max_dist_sq)
    }

    fn compute_reachable_spawn_spots(&self, origin: Vec2) -> Vec<Vec2> {
        let step = powerup::REACHABILITY_GRID_STEP;
        let cols = (arena::SIZE.x / step).floor() as usize;
        let rows = (arena::SIZE.y / step).floor() as usize;
        if cols == 0 || rows == 0 {
            return Vec::new();
        }

        let cell_center = |col: usize, row: usize| -> Vec2 {
            vec2((col as f32 + 0.5) * step, (row as f32 + 0.5) * step)
        };
        let is_passable = |pos: Vec2, radius: f32| -> bool {
            let min_x = arena::BORDER_THICKNESS + radius;
            let max_x = arena::SIZE.x - arena::BORDER_THICKNESS - radius;
            let min_y = arena::BORDER_THICKNESS + radius;
            let max_y = arena::SIZE.y - arena::BORDER_THICKNESS - radius;
            pos.x >= min_x
                && pos.x <= max_x
                && pos.y >= min_y
                && pos.y <= max_y
                && !self.intersects_circle(pos, radius)
        };

        let start_col = ((origin.x / step).floor() as usize).min(cols - 1);
        let start_row = ((origin.y / step).floor() as usize).min(rows - 1);
        let mut visited = vec![false; cols * rows];
        let mut queue = VecDeque::new();
        let idx = |c: usize, r: usize| r * cols + c;

        if is_passable(cell_center(start_col, start_row), tank::COLLISION_RADIUS) {
            visited[idx(start_col, start_row)] = true;
            queue.push_back((start_col, start_row));
        }

        let mut spots = Vec::new();
        while let Some((col, row)) = queue.pop_front() {
            let pos = cell_center(col, row);
            if is_passable(pos, powerup::CLEARANCE_RADIUS) {
                spots.push(pos);
            }

            let neighbors = [
                (col.wrapping_sub(1), row),
                (col + 1, row),
                (col, row.wrapping_sub(1)),
                (col, row + 1),
            ];
            for (nc, nr) in neighbors {
                if nc >= cols || nr >= rows {
                    continue;
                }
                let nidx = idx(nc, nr);
                if visited[nidx] {
                    continue;
                }
                if is_passable(cell_center(nc, nr), tank::COLLISION_RADIUS) {
                    visited[nidx] = true;
                    queue.push_back((nc, nr));
                }
            }
        }
        spots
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

    #[test]
    fn reachable_powerup_spots_are_non_empty_clear_and_flood_fill_reachable() {
        let map = WorldMap::generate(arena::SPAWN_POS);
        let spots = map.reachable_spawn_spots();
        assert!(!spots.is_empty(), "expected reachable spawn spots");
        for &pos in spots {
            assert!(
                !map.intersects_circle(pos, powerup::CLEARANCE_RADIUS),
                "spot {pos:?} lacks powerup clearance"
            );
            assert!(
                map.is_tank_reachable(pos),
                "spot {pos:?} must be tank-reachable"
            );
        }
        // Inside an outer wall must not be considered reachable.
        assert!(!map.is_tank_reachable(vec2(10.0, 10.0)));
    }
}
