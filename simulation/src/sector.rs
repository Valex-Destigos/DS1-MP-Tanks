//! Spatial sharding, hysteresis handoff zone, and outer ghost-visibility rules.
//!
//! Two nested bands surround `SECTOR_SPLIT_X`:
//! - **Inner handoff zone `Z = [HANDOFF_MIN_X, HANDOFF_MAX_X]`**: governs authority
//!   transfer with hysteresis to prevent ping-pong handoffs.
//! - **Outer ghost-visibility zone `[GHOST_MIN_X, GHOST_MAX_X]`**: extends
//!   `GHOST_VISIBILITY_MARGIN` beyond `Z` so players near the boundary always see
//!   neighboring tanks and bullets symmetrically inside their camera viewport.

use crate::config::arena;
use protocol::SectorId;

/// Returns `true` if `x` lies inside the inclusive inner handover overlap zone `Z`.
#[must_use]
pub fn is_in_overlap_zone(x: f32) -> bool {
    (arena::HANDOFF_MIN_X..=arena::HANDOFF_MAX_X).contains(&x)
}

/// Returns `true` if `x` lies inside the inclusive outer ghost-visibility zone.
#[must_use]
pub fn is_in_ghost_zone(x: f32) -> bool {
    (arena::GHOST_MIN_X..=arena::GHOST_MAX_X).contains(&x)
}

/// Returns the sector owning coordinate `x` relative to the arena split line.
#[must_use]
pub fn sector_for_x(x: f32) -> SectorId {
    SectorId::from_x(x, arena::SECTOR_SPLIT_X)
}

/// Returns the neighbor sector that should simulate a ghost for an entity owned by `owner` at `x`.
#[must_use]
pub fn should_replicate_ghost(owner: SectorId, x: f32) -> Option<SectorId> {
    if is_in_ghost_zone(x) {
        Some(owner.other())
    } else {
        None
    }
}

/// Returns the target sector when a tank owned by `owner` has completely crossed
/// out of the inner overlap zone `Z` and must undergo authoritative handoff.
#[must_use]
pub fn should_handoff(owner: SectorId, x: f32) -> Option<SectorId> {
    match owner {
        SectorId::SectorA if x > arena::HANDOFF_MAX_X => Some(SectorId::SectorB),
        SectorId::SectorB if x < arena::HANDOFF_MIN_X => Some(SectorId::SectorA),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghost_visibility_margin_and_handoff_hysteresis_are_decoupled() {
        let mid = arena::SECTOR_SPLIT_X;
        let h_min = arena::HANDOFF_MIN_X;
        let h_max = arena::HANDOFF_MAX_X;
        let g_min = arena::GHOST_MIN_X;
        let g_max = arena::GHOST_MAX_X;

        // Outside outer ghost margin: neither replicated nor handed off.
        assert_eq!(should_replicate_ghost(SectorId::SectorA, g_min - 1.0), None);
        assert_eq!(should_handoff(SectorId::SectorA, g_min - 1.0), None);
        assert_eq!(should_replicate_ghost(SectorId::SectorB, g_max + 1.0), None);
        assert_eq!(should_handoff(SectorId::SectorB, g_max + 1.0), None);

        // Between GHOST_MIN_X and HANDOFF_MIN_X (e.g. x = 704): ghosted to B without handoff!
        assert_eq!(
            should_replicate_ghost(SectorId::SectorA, g_min),
            Some(SectorId::SectorB)
        );
        assert_eq!(
            should_replicate_ghost(SectorId::SectorA, 704.0),
            Some(SectorId::SectorB)
        );
        assert_eq!(should_handoff(SectorId::SectorA, 704.0), None);

        // Inside inner overlap zone Z: both keep authority and replicate ghosts.
        assert_eq!(
            should_replicate_ghost(SectorId::SectorA, h_min),
            Some(SectorId::SectorB)
        );
        assert_eq!(should_handoff(SectorId::SectorA, mid), None);
        assert_eq!(should_handoff(SectorId::SectorA, h_max), None);
        assert_eq!(
            should_handoff(SectorId::SectorA, h_max + 0.1),
            Some(SectorId::SectorB)
        );

        // Symmetrically for Sector B: ghosted between HANDOFF_MAX_X and GHOST_MAX_X,
        // handed off only when crossing below HANDOFF_MIN_X.
        assert_eq!(
            should_replicate_ghost(SectorId::SectorB, g_max),
            Some(SectorId::SectorA)
        );
        assert_eq!(
            should_replicate_ghost(SectorId::SectorB, h_max + 20.0),
            Some(SectorId::SectorA)
        );
        assert_eq!(should_handoff(SectorId::SectorB, h_max), None);
        assert_eq!(should_handoff(SectorId::SectorB, h_min), None);
        assert_eq!(
            should_handoff(SectorId::SectorB, h_min - 0.1),
            Some(SectorId::SectorA)
        );
    }
}
