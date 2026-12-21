//! Lower bounds for A*, including rounding on short segments and ordered waypoints.

use super::{Coord, Graph, Policy, Position, State, VertexId};
use crate::Speeds;
use crate::access::{self, Facts, GRANTED_KPH, Tags};

/// A short segment may cost less than the straight-line estimate after rounding.
/// Store just the sum of those deficits per mode, shared by every policy.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bounds {
    top_kph: u8,
    deficit_mm: u64,
}

/// Scaling down the estimate keeps long segments out of the rounding budget.
const SCALE_PERCENT: u64 = 98;

impl Bounds {
    pub(crate) fn build(segments: &[crate::Segment], classes: &[(Facts, Speeds)]) -> [Self; 3] {
        // Speed rows are fixed when the graph is built, but policies read speeds from the tags
        // with the current rules. Take the faster of both, so a graph built before a speed was
        // raised still gets an admissible potential.
        let classes: Vec<[u8; 3]> = classes
            .iter()
            .map(|(facts, stored)| {
                let now = Tags(&access::pairs(facts)).potential().unwrap_or_default();
                std::array::from_fn(|m| {
                    stored[0][m].max(stored[1][m]).max(now[0][m]).max(now[1][m])
                })
            })
            .collect();
        let fastest = |s: &crate::Segment, m: usize| {
            let class = (s.class as usize)
                .checked_sub(1)
                .and_then(|c| classes.get(c));
            s.speeds[0][m]
                .max(s.speeds[1][m])
                .max(class.map_or(0, |c| c[m]))
        };
        // Include explicit grants on otherwise closed road classes and the fastest
        // permitted push. Conditional rows already include the uncapped class speed.
        let mut bounds = GRANTED_KPH.map(|top_kph| Self {
            top_kph,
            deficit_mm: 0,
        });
        for s in segments {
            for (m, b) in bounds.iter_mut().enumerate() {
                b.top_kph = b.top_kph.max(fastest(s, m));
            }
        }
        for s in segments {
            // Each shape piece lost at most half a millimetre. Allow a full mm.
            let length = u64::from(s.length_mm);
            let upper = (length + u64::from(s.span.last - s.span.first)) * SCALE_PERCENT;
            for (m, b) in bounds.iter_mut().enumerate() {
                let speed = fastest(s, m).max(GRANTED_KPH[m]);
                let min_ms = length * 36 / (10 * u64::from(speed));
                let paid = min_ms * u64::from(b.top_kph) * 1000 / 36;
                b.deficit_mm += upper.saturating_sub(paid).div_ceil(100);
            }
        }
        bounds
    }
}

#[derive(Debug, Clone, Copy)]
struct Target {
    first: Coord,
    other: Option<Coord>,
    remaining: u64,
}

impl Target {
    fn new(graph: &Graph, position: Position) -> Self {
        let coord = |v: VertexId| graph.vertices()[v.0 as usize].coord;
        // An interior goal can be reached from either endpoint. Ignore the final
        // partial traversal entirely, including any error in the snap projection.
        let (first, other) = match position {
            Position::Node(v) => (coord(v), None),
            Position::Interior(id, _) => {
                let s = &graph.segments()[id.0 as usize];
                (coord(s.from), Some(coord(s.to)))
            }
        };
        Self {
            first,
            other,
            remaining: 0,
        }
    }

    fn from(self, here: Coord, bounds: Bounds) -> u64 {
        let mut mm = here.distance_mm(self.first);
        if let Some(other) = self.other {
            mm = mm.min(here.distance_mm(other));
        }
        // Erase cycles from this leg for the geometric bound only. Costs are
        // nonnegative, so each segment's deficit is needed at most once per leg.
        let scaled = mm.saturating_sub(1) * SCALE_PERCENT / 100;
        self.remaining
            + scaled.saturating_sub(bounds.deficit_mm) * 36 / (10 * u64::from(bounds.top_kph))
    }
}

pub(super) struct Potential {
    bounds: Bounds,
    goal: Target,
    vias: Vec<Target>,
}

impl Potential {
    pub(super) fn new(policy: &Policy<'_>, to: Position) -> Option<Self> {
        Self::through(policy, to, &[])
    }

    pub(super) fn through(policy: &Policy<'_>, to: Position, vias: &[Position]) -> Option<Self> {
        if !policy.time_bound_applies() {
            return None;
        }
        let bounds = policy.graph.bounds[policy.mode as usize];
        let goal = Target::new(policy.graph, to);
        // Price the remaining legs once. At an interior waypoint allow departure
        // from either end for free, even if the actual route has to turn back.
        let mut next = goal;
        let mut targets = Vec::with_capacity(vias.len());
        for &position in vias.iter().rev() {
            let mut via = Target::new(policy.graph, position);
            via.remaining = next.from(via.first, bounds);
            if let Some(other) = via.other {
                via.remaining = via.remaining.min(next.from(other, bounds));
            }
            targets.push(via);
            next = via;
        }
        targets.reverse();
        Some(Self {
            bounds,
            goal,
            vias: targets,
        })
    }

    pub(super) fn tail(&self, via: usize) -> u64 {
        self.vias[via].remaining
    }

    pub(super) fn at(&self, graph: &Graph, state: State) -> u64 {
        let State::Arrival(arc, _, _, via) = state else {
            return 0;
        };
        let v = graph.segment(arc).ends(arc.reverse()).1;
        let here = graph.vertices()[v.0 as usize].coord;
        self.vias
            .get(usize::from(via))
            .unwrap_or(&self.goal)
            .from(here, self.bounds)
    }
}
