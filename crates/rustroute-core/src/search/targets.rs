//! Index matrix destinations once for all rows, with a direct comparison
//! for routes and one-column matrices.

use super::Position;
use crate::SegmentId;
use std::collections::HashMap;

pub(crate) enum Targets {
    One(Position),
    Many {
        positions: HashMap<Position, u32>,
        interiors: HashMap<SegmentId, Vec<(u32, u32)>>,
    },
}

impl Targets {
    pub(crate) fn new(positions: HashMap<Position, u32>) -> Self {
        if positions.len() == 1 {
            return Self::One(*positions.keys().next().expect("single target"));
        }
        let mut interiors = HashMap::<_, Vec<_>>::new();
        for (&pos, &index) in &positions {
            if let Position::Interior(id, station) = pos {
                interiors.entry(id).or_default().push((index, station));
            }
        }
        for stops in interiors.values_mut() {
            stops.sort_unstable();
        }
        Self::Many {
            positions,
            interiors,
        }
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Many { positions, .. } => positions.len(),
        }
    }

    pub(super) fn positions(&self) -> impl Iterator<Item = Position> + '_ {
        let (single, many) = match self {
            Self::One(to) => (Some(*to), None),
            Self::Many { positions, .. } => (None, Some(positions.keys().copied())),
        };
        single.into_iter().chain(many.into_iter().flatten())
    }

    pub(super) fn at(&self, pos: Position) -> Option<u32> {
        match self {
            Self::One(to) => (*to == pos).then_some(0),
            Self::Many { positions, .. } => positions.get(&pos).copied(),
        }
    }

    pub(super) fn along(&self, id: SegmentId) -> impl Iterator<Item = (u32, u32)> + '_ {
        let single = match self {
            Self::One(Position::Interior(s, end)) if *s == id => Some((0, *end)),
            _ => None,
        };
        let many = match self {
            Self::Many { interiors, .. } => interiors.get(&id),
            Self::One(_) => None,
        };
        single
            .into_iter()
            .chain(many.into_iter().flatten().copied())
    }
}
