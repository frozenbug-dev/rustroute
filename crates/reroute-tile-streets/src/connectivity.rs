//! Lane numbers in OSM connectivity relations run left to right in travel order.
//! They describe movements. Only direct, ordered continuations locate a strip of asphalt.
use crate::{Direction, PartKind, RoadSegment};
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub struct Connectivity {
    nodes: BTreeMap<i64, Vec<Movement>>,
}

use reroute_streets::Movement;

/// First lane of each branch on the trunk, indexed by input arm.
#[derive(Debug)]
pub(super) struct Groups {
    pub trunk: usize,
    pub starts: Vec<usize>,
    /// One incoming lane can fan out across several trunk lanes.
    pub fan: Option<usize>,
}

impl Connectivity {
    /// Movement inputs that can affect the lane geometry at this junction.
    pub fn movements(&self, node: i64) -> &[Movement] {
        self.nodes.get(&node).map_or(&[], Vec::as_slice)
    }

    /// Record a single via-node movement. Unsupported syntax (including shared
    /// centre lanes) leaves the junction to the geometric fallback.
    pub fn insert(&mut self, via: i64, from: i64, to: i64, text: &str) -> bool {
        let Some(movement) = Movement::parse(from, to, text) else {
            return false;
        };
        self.nodes.entry(via).or_default().push(movement);
        true
    }

    pub(super) fn at_nodes(
        &self,
        ends: &crate::network::Ends,
        segments: &[RoadSegment<'_>],
        way: &impl Fn(usize) -> i64,
    ) -> BTreeMap<i64, Groups> {
        if self.nodes.is_empty() {
            return BTreeMap::new();
        }
        ends.iter()
            .filter_map(|(&node, arms)| self.groups(node, arms, segments, way).map(|g| (node, g)))
            .collect()
    }

    fn groups(
        &self,
        node: i64,
        arms: &[(usize, usize)],
        segments: &[RoadSegment<'_>],
        way: &impl Fn(usize) -> i64,
    ) -> Option<Groups> {
        if arms.len() < 3 {
            return None;
        }
        let movements = self.nodes.get(&node)?;
        let mut roads = Vec::with_capacity(arms.len());
        for &(i, end) in arms {
            let s = segments[i].section;
            let dir = s.oneway()?;
            if s.parts.iter().any(|p| p.kind == PartKind::Turn) {
                return None;
            }
            let id = way(i);
            if roads.iter().any(|&(other, _, _)| other == id) {
                return None;
            }
            roads.push((id, (end == 0) == (dir == Direction::Forward), s.lanes(dir)));
        }
        let trunk = roads
            .iter()
            .position(|a| roads.iter().filter(|b| b.1 == a.1).count() == 1)?;
        let (id, leaves, total) = roads[trunk];
        let mut starts = vec![0; arms.len()];
        let mut fan = None;
        for (j, &(other, _, count)) in roads.iter().enumerate() {
            if j == trunk {
                continue;
            }
            let pair = if leaves { (other, id) } else { (id, other) };
            let mut matching = movements.iter().filter(|m| m.ways() == pair);
            let first = matching.next()?;
            if let Some(start) = first.start(total, count, !leaves) {
                if matching.any(|m| m.start(total, count, !leaves) != Some(start)) {
                    return None;
                }
                // At a split the outward trunk faces against travel.
                starts[j] = if leaves { start } else { total - start - count };
            } else if leaves
                && arms.len() == 3
                && fan.is_none()
                && first.fans_out(count, total)
                && matching.all(|m| m == first)
            {
                fan = Some(j);
            } else {
                return None;
            }
        }
        Some(Groups { trunk, starts, fan })
    }
}
