//! Pure, deterministic server-authoritative game simulation.
//!
//! Contains arena geometry, tank kinematics, collisions, projectiles, and the
//! tick-driven [`World`] state machine with zero networking or rendering code.

pub mod config;
pub mod map;
pub mod physics;
pub mod sector;
pub mod tank;
pub mod world;

pub use map::{Rock, WorldMap};
pub use tank::Tank;
pub use world::{Bullet, Impact, SectorSimulation, World};
