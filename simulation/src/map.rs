//! Static arena layout, deterministic obstacle generation, and collision resolution.

use crate::config::{arena, tank};
use crate::physics::{Rect, resolve_circle_circle, resolve_circle_rect};
use glam::{Vec2, vec2};

/// Small deterministic SplitMix64 PRNG so server and client generate identical maps
/// without external RNG or rendering dependencies.
struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn gen_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u32 << 24) as f32
    }

    fn gen_range(&mut self, min: f32, max: f32) -> f32 {
        min + self.gen_f32() * (max - min)
    }
}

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
    /// Generates the deterministic arena layout around `spawn`.
    #[must_use]
    pub fn generate(spawn: Vec2) -> Self {
        let (w, h, t) = (arena::SIZE.x, arena::SIZE.y, arena::BORDER_THICKNESS);

        let walls = vec![
            // Outer arena boundary
            Rect::new(0.0, 0.0, w, t),
            Rect::new(0.0, h - t, w, t),
            Rect::new(0.0, 0.0, t, h),
            Rect::new(w - t, 0.0, t, h),
            // Interior cover walls
            Rect::new(500.0, 300.0, 400.0, 30.0),
            Rect::new(500.0, 300.0, 30.0, 350.0),
            Rect::new(1200.0, 700.0, 30.0, 600.0),
            Rect::new(1400.0, 400.0, 500.0, 30.0),
            Rect::new(2100.0, 900.0, 30.0, 500.0),
            Rect::new(2100.0, 1400.0, 450.0, 30.0),
            Rect::new(700.0, 1500.0, 600.0, 30.0),
            Rect::new(2400.0, 300.0, 30.0, 350.0),
            // Center sector divider wall with pass-through gap
            Rect::new(1485.0, 1100.0, 30.0, 860.0),
        ];

        let mut map = Self {
            walls,
            rocks: Vec::with_capacity(arena::ROCK_COUNT),
        };

        let mut rng = DeterministicRng::new(arena::RNG_SEED);
        let (min_r, max_r) = arena::ROCK_RADIUS_RANGE;
        let clearance = tank::COLLISION_RADIUS * 2.0;

        for _ in 0..arena::ROCK_PLACEMENT_ATTEMPTS {
            if map.rocks.len() >= arena::ROCK_COUNT {
                break;
            }
            let radius = rng.gen_range(min_r, max_r);
            let pos = vec2(
                rng.gen_range(t + radius, w - t - radius),
                rng.gen_range(t + radius, h - t - radius),
            );

            let near_spawn = pos.distance(spawn) < arena::SPAWN_SAFE_RADIUS;
            if !near_spawn && !map.intersects_circle(pos, radius + clearance) {
                map.rocks.push(Rock { pos, radius });
            }
        }

        map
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
