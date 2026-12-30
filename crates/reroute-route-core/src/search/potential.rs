//! Lower bounds for A*, including rounding on short segments and ordered waypoints.

use super::{Coord, Graph, Policy, Position, State, VertexId};
use crate::access::{self, GRANTED_KPH, Tags};
use crate::tags::TagStore;

/// A short segment may cost less than the straight-line estimate after rounding.
/// Store just the sum of those deficits per mode, shared by every policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Bounds {
    top_kph: u8,
    deficit_mm: u64,
    /// The top speed when weight is time alone, as in a search for the earliest arrival: a ferry
    /// faster than any road then counts in full. Zero in graphs from before there were ferries.
    #[serde(default)]
    ferry_kph: u8,
}

/// Scaling down the estimate keeps long segments out of the rounding budget.
const SCALE_PERCENT: u64 = 98;

impl Bounds {
    fn deficit(self, s: &crate::Segment, speed: u8, bias: f64) -> u64 {
        // Each shape piece lost at most half a millimetre. Allow a full mm.
        let length = u64::from(s.length_mm);
        let upper = (length + u64::from(s.span.last - s.span.first)) * SCALE_PERCENT;
        let min_ms = length * 36 / (10 * u64::from(speed));
        let weight = (min_ms as f64 * bias) as u64;
        let deficit = |least: u64, top_kph: u8| {
            let paid = least * u64::from(top_kph) * 1000 / 36;
            upper.saturating_sub(paid).div_ceil(100)
        };
        deficit(weight, self.top_kph).max(deficit(min_ms, self.ferry_kph))
    }

    /// The rounding sum is additive while the global speed ceilings stay fixed.
    /// A change to a possible maximum needs the full reduction over the graph.
    pub(crate) fn changed_road(mut self, s: &crate::Segment, new: crate::Speeds) -> Option<Self> {
        let car = crate::Mode::Car as usize;
        let speed = |v: crate::Speeds| v[0][car].max(v[1][car]).max(GRANTED_KPH[car]);
        let (old, new) = (speed(s.speeds), speed(new));
        if old == new {
            return Some(self);
        }
        if old >= self.top_kph
            || new > self.top_kph
            || old >= self.ferry_kph
            || new > self.ferry_kph
        {
            return None;
        }
        self.deficit_mm = self
            .deficit_mm
            .checked_sub(self.deficit(s, old, 1.))?
            .checked_add(self.deficit(s, new, 1.))?;
        Some(self)
    }

    /// The rounding allowance is additive. If a changed road sets a new
    /// ceiling or might have been its last witness, rebuild the allowance.
    pub(crate) fn updated(
        old: &Graph,
        new: &crate::GraphBuilder,
        changed: &[usize],
    ) -> Option<[Self; 3]> {
        let mut bounds = old.bounds;
        let mut top = [GRANTED_KPH; 2];
        let mut ferry = top;
        for (k, data) in [&old.data, new].into_iter().enumerate() {
            for s in changed.iter().filter_map(|&i| data.segments.get(i)) {
                let (potential, bias) =
                    data.classes
                        .get(s.class)
                        .map_or(([[0; 3]; 2], [1.; 3]), |facts| {
                            let pairs = access::pairs(facts);
                            let tags = Tags(&pairs);
                            (
                                tags.potential().unwrap_or_default(),
                                if tags.ferry() {
                                    access::MODES.map(|mode| tags.ferry_bias(mode))
                                } else {
                                    [1.; 3]
                                },
                            )
                        });
                for (m, b) in bounds.iter_mut().enumerate() {
                    let speed = s.speeds[0][m]
                        .max(s.speeds[1][m])
                        .max(potential[0][m])
                        .max(potential[1][m]);
                    ferry[k][m] = ferry[k][m].max(speed);
                    top[k][m] = top[k][m].max((f64::from(speed) / bias[m]).round() as u8);
                    let cost = b.deficit(s, speed.max(GRANTED_KPH[m]), bias[m]);
                    b.deficit_mm = if k == 0 {
                        b.deficit_mm.checked_sub(cost)?
                    } else {
                        b.deficit_mm.checked_add(cost)?
                    };
                }
            }
        }
        let stable = |[before, after]: [[u8; 3]; 2], m: usize, limit: u8| {
            after[m] <= limit && (before[m] < limit || after[m] == limit)
        };
        bounds
            .iter()
            .enumerate()
            .all(|(m, b)| stable(top, m, b.top_kph) && stable(ferry, m, b.ferry_kph))
            .then_some(bounds)
    }

    pub(crate) fn build(segments: &[crate::Segment], classes: &TagStore) -> [Self; 3] {
        // Speed rows are fixed when the graph is built, but policies read speeds from the tags
        // with the current rules. Take the faster of both, so a graph built before a speed was
        // raised still gets an admissible potential.
        let classes: Vec<([u8; 3], Option<[f64; 3]>)> = classes
            .iter()
            .map(|facts| {
                let pairs = access::pairs(facts);
                let tags = Tags(&pairs);
                let now = tags.potential().unwrap_or_default();
                let bias = access::MODES.map(|mode| tags.ferry_bias(mode));
                (
                    std::array::from_fn(|m| now[0][m].max(now[1][m])),
                    tags.ferry().then_some(bias),
                )
            })
            .collect();
        let class = |s: &crate::Segment| {
            (s.class as usize)
                .checked_sub(1)
                .and_then(|c| classes.get(c))
        };
        let fastest = |s: &crate::Segment, m: usize| {
            s.speeds[0][m]
                .max(s.speeds[1][m])
                .max(class(s).map_or(0, |c| c.0[m]))
        };
        let bias = |s: &crate::Segment, m: usize| class(s).and_then(|c| c.1).map_or(1., |b| b[m]);
        // Include explicit grants on otherwise closed road classes and the fastest
        // permitted push. Conditional rows already include the uncapped class speed.
        let mut bounds = GRANTED_KPH.map(|top_kph| Self {
            top_kph,
            deficit_mm: 0,
            ferry_kph: top_kph,
        });
        for s in segments {
            for (m, b) in bounds.iter_mut().enumerate() {
                let speed = fastest(s, m);
                // By weight, a fast ferry is no faster than the best road.
                let weighed = (f64::from(speed) / bias(s, m)).round() as u8;
                b.top_kph = b.top_kph.max(weighed);
                b.ferry_kph = b.ferry_kph.max(speed);
            }
        }
        for s in segments {
            for (m, b) in bounds.iter_mut().enumerate() {
                b.deficit_mm += b.deficit(s, fastest(s, m).max(GRANTED_KPH[m]), bias(s, m));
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
        let mut bounds = policy.graph.bounds[policy.mode as usize];
        if policy.prediction.is_some() {
            bounds.top_kph = bounds.top_kph.max(bounds.ferry_kph);
        }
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

#[cfg(test)]
mod tests {
    use crate::{ALL, Coord, GraphBuilder, Mode, Span, access::Tags, predict::Prediction};
    use std::sync::Arc;

    /// A path of 20 km along the coast, and a port 1 km the other way with a ferry to its end
    /// that is much faster than walking.
    #[test]
    fn a_faster_ferry_that_leaves_the_other_way_is_found() {
        let mut b = GraphBuilder::default();
        let at = |km: i32, north: i32| Coord {
            lat_e7: north * 10_000,
            lon_e7: km * 90_000,
        };
        let mut vertex = |id, place| b.vertex(id, place, ALL).unwrap();
        let start = vertex(1, at(0, 0));
        let port = vertex(2, at(-1, 0));
        let end = vertex(3, at(20, 0));
        let mut way = |id, from, to, tags: &[(&str, &str)]| {
            let class = b.add_class(&Tags(tags).facts()).unwrap();
            let span = Span {
                way: id,
                first: 0,
                last: 1,
            };
            b.classified_segment(from, to, span, &[], class).unwrap();
        };
        way(1, start, end, &[("highway", "footway")]);
        way(2, start, port, &[("highway", "footway")]);
        // As a build would add them. `facts` leaves out tags of that name found on a way.
        let ferry: crate::access::Facts = [
            ("route", "ferry"),
            ("ferry:kph", "50"),
            ("ferry:wait_min", "5"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into();
        let class = b.add_class(&ferry).unwrap();
        let span = Span {
            way: 3,
            first: 0,
            last: 1,
        };
        b.classified_segment(port, end, span, &[], class).unwrap();
        let graph = b.build().unwrap();

        // Both agree by weight, where the ferry counts like a walk of the same length.
        let depart = "2026-12-24T10:00:00Z".parse().unwrap();
        let prediction = Prediction::new(&graph, Mode::Walk, depart, 86_400_000, None, None);
        let prediction = Arc::new(prediction.unwrap());
        let [quick, plain] = [true, false].map(|quick| {
            let policy = || graph.default_policy(Mode::Walk).with_acceleration(quick);
            let route = |policy: crate::Policy<'_>| {
                let route = policy.route(at(0, 0), at(20, 0), 10., false, false);
                let route = route.unwrap();
                (route.weight, route.trace.iter().any(|t| t.ferry))
            };
            let timed = policy().with_prediction(Arc::clone(&prediction)).unwrap();
            (route(policy()), route(timed))
        });
        assert_eq!(quick, plain);
        assert!(!quick.0.1, "a detour to a ferry along the coast");
        assert!(quick.1.1, "the ferry arrives hours earlier");
    }
}
