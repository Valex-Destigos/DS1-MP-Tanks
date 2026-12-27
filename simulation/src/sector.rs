//! Spatial sharding and hysteresis overlap-zone rules.
//!
//! Overlap zone `Z = [HANDOFF_MIN_X, HANDOFF_MAX_X]` prevents ping-pong handoffs:
//! - While a tank owned by Sector A is inside `Z`, A keeps authority and replicates a
//!   ghost to Sector B. Only crossing past `HANDOFF_MAX_X` triggers handoff to B.
//! - Symmetrically, while owned by Sector B inside `Z`, B keeps authority and replicates
//!   a ghost to Sector A. Only crossing below `HANDOFF_MIN_X` triggers handoff to A.

use crate::config::arena;
use protocol::SectorId;

/// Returns `true` if `x` lies inside the inclusive handover overlap zone `Z`.
#[must_use]
pub fn is_in_overlap_zone(x: f32) -> bool {
    (arena::HANDOFF_MIN_X..=arena::HANDOFF_MAX_X).contains(&x)
}

/// Returns the sector owning coordinate `x` relative to the arena split line.
#[must_use]
pub fn sector_for_x(x: f32) -> SectorId {
    SectorId::from_x(x, arena::SECTOR_SPLIT_X)
}

/// Returns the neighbor sector that should simulate a ghost for a tank owned by `owner` at `x`.
#[must_use]
pub fn should_replicate_ghost(owner: SectorId, x: f32) -> Option<SectorId> {
    if is_in_overlap_zone(x) {
        Some(owner.other())
    } else {
        None
    }
}

/// Returns the target sector when a tank owned by `owner` has completely crossed
/// out of the overlap zone `Z` and must undergo authoritative handoff.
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
    fn hysteresis_overlap_zone_prevents_ping_pong() {
        let mid = arena::SECTOR_SPLIT_X;
        let min = arena::HANDOFF_MIN_X;
        let max = arena::HANDOFF_MAX_X;

        // Owner A moving east: inside A -> in Z (ghost to B) -> past max (handoff to B).
        assert_eq!(should_replicate_ghost(SectorId::SectorA, min - 1.0), None);
        assert_eq!(should_handoff(SectorId::SectorA, min - 1.0), None);

        assert_eq!(
            should_replicate_ghost(SectorId::SectorA, min),
            Some(SectorId::SectorB)
        );
        assert_eq!(should_handoff(SectorId::SectorA, min), None);
        assert_eq!(
            should_replicate_ghost(SectorId::SectorA, mid),
            Some(SectorId::SectorB)
        );
        assert_eq!(should_handoff(SectorId::SectorA, mid), None);
        assert_eq!(
            should_replicate_ghost(SectorId::SectorA, max),
            Some(SectorId::SectorB)
        );
        assert_eq!(should_handoff(SectorId::SectorA, max), None);

        assert_eq!(
            should_handoff(SectorId::SectorA, max + 0.1),
            Some(SectorId::SectorB)
        );

        // Owner B moving west: inside B -> in Z (ghost to A) -> past min (handoff to A).
        assert_eq!(should_replicate_ghost(SectorId::SectorB, max + 1.0), None);
        assert_eq!(should_handoff(SectorId::SectorB, max + 1.0), None);

        assert_eq!(
            should_replicate_ghost(SectorId::SectorB, max),
            Some(SectorId::SectorA)
        );
        assert_eq!(should_handoff(SectorId::SectorB, max), None);
        assert_eq!(
            should_replicate_ghost(SectorId::SectorB, mid),
            Some(SectorId::SectorA)
        );
        assert_eq!(should_handoff(SectorId::SectorB, mid), None);
        assert_eq!(
            should_replicate_ghost(SectorId::SectorB, min),
            Some(SectorId::SectorA)
        );
        assert_eq!(should_handoff(SectorId::SectorB, min), None);

        assert_eq!(
            should_handoff(SectorId::SectorB, min - 0.1),
            Some(SectorId::SectorA)
        );
    }
}
