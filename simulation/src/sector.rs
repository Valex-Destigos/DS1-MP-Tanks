//! Dynamic 2D rectangular spatial sharding, hysteresis handoff, and multi-neighbor ghost rules.
//!
//! Each shard owns one or more non-overlapping 2D [`Region`] rectangles tiling the arena.
//! Around every region boundary, two decoupled bands operate without physical walls:
//! - **Inner handoff hysteresis band** (`HANDOFF_HALF_WIDTH`): an authoritative tank stays
//!   with its current region until it leaves `owner.bounds.inflated(HANDOFF_HALF_WIDTH)`.
//! - **Outer ghost-visibility band** (`GHOST_VISIBILITY_MARGIN`, plus `TANK_GHOST_PADDING`
//!   for tanks): an entity replicates to every neighbor `region_j` whose inflated bounds
//!   contain its position — handling X edges, Y edges, and 4-way corners uniformly.

use crate::config::arena;
use glam::Vec2;
use protocol::{DEFAULT_REGION_A, DEFAULT_REGION_B, Rect, Region, RegionId};

/// Returns the default 2-region vertical split tiling of the arena (`Region 1` left, `Region 2` right).
#[must_use]
pub fn default_two_regions() -> [Region; 2] {
    [
        Region::new(
            DEFAULT_REGION_A,
            Rect::new(0.0, 0.0, arena::SECTOR_SPLIT_X, arena::SIZE.y),
        ),
        Region::new(
            DEFAULT_REGION_B,
            Rect::new(
                arena::SECTOR_SPLIT_X,
                0.0,
                arena::SIZE.x - arena::SECTOR_SPLIT_X,
                arena::SIZE.y,
            ),
        ),
    ]
}

/// Returns the default bounds for startup region ID `1` or `2` (falling back to full arena).
#[must_use]
pub fn default_region_for_id(id: RegionId) -> Region {
    match id {
        DEFAULT_REGION_A => default_two_regions()[0],
        DEFAULT_REGION_B => default_two_regions()[1],
        other => Region::new(other, Rect::new(0.0, 0.0, arena::SIZE.x, arena::SIZE.y)),
    }
}

/// Returns `true` if `x` lies inside the classic 2-region inner handover overlap zone `Z`.
#[must_use]
pub fn is_in_overlap_zone(x: f32) -> bool {
    (arena::HANDOFF_MIN_X..=arena::HANDOFF_MAX_X).contains(&x)
}

/// Returns `true` if `pos` lies inside `target`'s bullet ghost-visibility zone.
///
/// A tank owned by `target` can roam up to `HANDOFF_HALF_WIDTH` past `target.bounds` before
/// handoff, and its fixed camera extends `GHOST_VISIBILITY_MARGIN` further beyond that.
#[must_use]
pub fn is_in_ghost_zone_for_region(target: &Region, pos: Vec2) -> bool {
    target
        .bounds
        .inflated(arena::HANDOFF_HALF_WIDTH + arena::GHOST_VISIBILITY_MARGIN)
        .contains_inclusive(pos)
}

/// Returns `true` if `pos` lies inside `target`'s tank ghost-visibility zone
/// (padded by `TANK_GHOST_PADDING` for hull + barrel length so firing tanks always replicate
/// whenever their newly spawned bullets do).
#[must_use]
pub fn is_in_tank_ghost_zone_for_region(target: &Region, pos: Vec2) -> bool {
    target
        .bounds
        .inflated(
            arena::HANDOFF_HALF_WIDTH + arena::GHOST_VISIBILITY_MARGIN + arena::TANK_GHOST_PADDING,
        )
        .contains_inclusive(pos)
}

/// Returns the region owning coordinate `pos` among `regions` (clamping `pos` inside arena bounds).
#[must_use]
pub fn region_for_pos(pos: Vec2, regions: &[Region]) -> Option<RegionId> {
    let clamped = Vec2::new(
        pos.x.clamp(0.0, arena::SIZE.x),
        pos.y.clamp(0.0, arena::SIZE.y),
    );
    regions
        .iter()
        .find(|r| r.bounds.contains_partition(clamped, arena::SIZE))
        .or_else(|| {
            regions
                .iter()
                .find(|r| r.bounds.contains_inclusive(clamped))
        })
        .map(|r| r.id)
}

/// Returns all neighbor regions `region_j != owner_region` that should simulate a ghost tank
/// for an authoritative tank owned by `owner_region` at `pos` (X edges, Y edges, 4-way corners).
#[must_use]
pub fn ghost_target_regions_for_tank(
    owner_region: RegionId,
    pos: Vec2,
    regions: &[Region],
) -> Vec<RegionId> {
    regions
        .iter()
        .filter(|r| r.id != owner_region && is_in_tank_ghost_zone_for_region(r, pos))
        .map(|r| r.id)
        .collect()
}

/// Returns all neighbor regions `region_j != owner_region` that should mirror a ghost bullet
/// for an authoritative bullet owned by `owner_region` at `pos`.
#[must_use]
pub fn ghost_target_regions_for_bullet(
    owner_region: RegionId,
    pos: Vec2,
    regions: &[Region],
) -> Vec<RegionId> {
    regions
        .iter()
        .filter(|r| r.id != owner_region && is_in_ghost_zone_for_region(r, pos))
        .map(|r| r.id)
        .collect()
}

/// Returns the target region when a tank owned by `owner_region` has completely exited
/// `owner_region.bounds.inflated(HANDOFF_HALF_WIDTH)` and must undergo authoritative handoff.
#[must_use]
pub fn should_handoff(owner_region: RegionId, pos: Vec2, regions: &[Region]) -> Option<RegionId> {
    let owner = regions.iter().find(|r| r.id == owner_region)?;
    if owner
        .bounds
        .inflated(arena::HANDOFF_HALF_WIDTH)
        .contains_inclusive(pos)
    {
        return None;
    }
    let target = region_for_pos(pos, regions)?;
    if target == owner_region {
        None
    } else {
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::vec2;

    #[test]
    fn two_region_ghost_visibility_padding_and_handoff_hysteresis_are_decoupled() {
        let regions = default_two_regions();
        let mid = arena::SECTOR_SPLIT_X;
        let h_min = arena::HANDOFF_MIN_X;
        let h_max = arena::HANDOFF_MAX_X;
        let g_min = arena::GHOST_MIN_X;
        let g_max = arena::GHOST_MAX_X;
        let tg_min = arena::TANK_GHOST_MIN_X;
        let tg_max = arena::TANK_GHOST_MAX_X;

        // Outside outer padded tank ghost margin: neither replicated nor handed off.
        assert!(
            ghost_target_regions_for_tank(DEFAULT_REGION_A, vec2(tg_min - 1.0, 500.0), &regions)
                .is_empty()
        );
        assert_eq!(
            should_handoff(DEFAULT_REGION_A, vec2(tg_min - 1.0, 500.0), &regions),
            None
        );
        assert!(
            ghost_target_regions_for_tank(DEFAULT_REGION_B, vec2(tg_max + 1.0, 500.0), &regions)
                .is_empty()
        );

        // Tank just outside bullet ghost band still replicates due to TANK_GHOST_PADDING.
        assert!(
            ghost_target_regions_for_bullet(DEFAULT_REGION_A, vec2(g_min - 5.0, 500.0), &regions)
                .is_empty()
        );
        assert_eq!(
            ghost_target_regions_for_tank(DEFAULT_REGION_A, vec2(g_min - 5.0, 500.0), &regions),
            vec![DEFAULT_REGION_B]
        );
        assert_eq!(
            ghost_target_regions_for_tank(DEFAULT_REGION_B, vec2(g_max + 5.0, 500.0), &regions),
            vec![DEFAULT_REGION_A]
        );

        // Inside inner overlap zone Z: keeps authority, replicates to neighbor.
        assert_eq!(
            should_handoff(DEFAULT_REGION_A, vec2(mid, 500.0), &regions),
            None
        );
        assert_eq!(
            should_handoff(DEFAULT_REGION_A, vec2(h_max, 500.0), &regions),
            None
        );
        assert_eq!(
            should_handoff(DEFAULT_REGION_A, vec2(h_max + 0.1, 500.0), &regions),
            Some(DEFAULT_REGION_B)
        );

        // Symmetric handoff from B back to A only past HANDOFF_MIN_X.
        assert_eq!(
            should_handoff(DEFAULT_REGION_B, vec2(h_min, 500.0), &regions),
            None
        );
        assert_eq!(
            should_handoff(DEFAULT_REGION_B, vec2(h_min - 0.1, 500.0), &regions),
            Some(DEFAULT_REGION_A)
        );
    }

    #[test]
    fn four_way_corner_2d_regions_replicate_ghosts_and_handoff_across_x_and_y() {
        // 2x2 grid tiling the 2000x1400 arena:
        // R1: [0..1000, 0..700], R2: [1000..2000, 0..700]
        // R3: [0..1000, 700..1400], R4: [1000..2000, 700..1400]
        let regions = [
            Region::new(1, Rect::new(0.0, 0.0, 1000.0, 700.0)),
            Region::new(2, Rect::new(1000.0, 0.0, 1000.0, 700.0)),
            Region::new(3, Rect::new(0.0, 700.0, 1000.0, 700.0)),
            Region::new(4, Rect::new(1000.0, 700.0, 1000.0, 700.0)),
        ];

        // Tank near the 4-way center corner in R1 replicates to R2, R3, AND R4!
        let corner_pos = vec2(900.0, 620.0);
        let targets = ghost_target_regions_for_tank(1, corner_pos, &regions);
        assert_eq!(targets, vec![2, 3, 4]);
        assert_eq!(should_handoff(1, corner_pos, &regions), None);

        // Crossing down past Y hysteresis (700 + 240 = 940) hands off from R1 -> R3.
        assert_eq!(should_handoff(1, vec2(400.0, 945.0), &regions), Some(3));
        // Crossing diagonally past both X & Y hysteresis hands off from R1 -> R4.
        assert_eq!(should_handoff(1, vec2(1250.0, 950.0), &regions), Some(4));

        // Exact region lookup on outer edges and interior boundaries.
        assert_eq!(region_for_pos(vec2(0.0, 0.0), &regions), Some(1));
        assert_eq!(region_for_pos(vec2(1000.0, 700.0), &regions), Some(4));
        assert_eq!(region_for_pos(vec2(2000.0, 1400.0), &regions), Some(4));
    }
}
