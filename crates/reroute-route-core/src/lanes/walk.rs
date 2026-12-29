//! The side of the road a walk is on.
//!
//! A pedestrian may use either side, so the side follows from where the walk starts and
//! ends and from the roads it has to cross. A pass over the fixed route keeps to one side
//! as long as it can: it starts on the side of the origin, crosses where that costs least
//! and arrives on the side of the destination.

use super::{Candidate, EDGE_M, M_PER_DEG_LAT, M_PER_DEG_LON, Options};
use crate::guidance::signed;
use crate::section::{CrossSection, Strip};
use crate::{ArcId, Graph, Route, access};

/// Crossing a residential street or another minor road. The unit of every cost here.
const CROSS_MINOR: f64 = 1.;
/// Crossing any bigger road.
const CROSS_MAJOR: f64 = 2.;
/// Taken off for crossing at traffic lights, so a walk that may cross anywhere does it there.
const AT_LIGHTS: f64 = 0.25;
/// Extra for crossing between junctions, where no other way meets the road.
const BETWEEN_JUNCTIONS: f64 = 0.5;
/// Extra for starting or arriving on the far side: crossing at the door comes last.
const AT_THE_DOOR: f64 = 0.75;
/// A point closer to the line than this is on the road, not on one side of it.
const BESIDE_M: f64 = 1.;
/// Bends below this are straight on, in degrees. The side streets passed there are no
/// reason to change sides: every walk along the road passes them.
const STRAIGHT_DEG: f64 = 30.;

/// Looking along travel. The value indexes the pass below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Left = 0,
    Right = 1,
}
use Side::{Left, Right};

const SIDES: [Side; 2] = [Left, Right];

/// Where a pedestrian walks along a road, on its left and on its right looking along
/// travel: the sidewalk or path strip on that side, else the one on the other side, else
/// just inside that edge.
pub(super) fn strips(s: &CrossSection, order: &[usize], reverse: bool) -> [Option<Candidate>; 2] {
    let candidate = |i: usize, edge: f64| {
        let centre = if reverse { -s.offset(i) } else { s.offset(i) };
        let inset = if edge == 0. {
            0.
        } else {
            edge * (s.parts[i].width / 2. - EDGE_M).max(0.)
        };
        Candidate {
            strip: i,
            offset: centre + inset,
            kind: s.parts[i].strip,
            turn: None,
            closed: false,
        }
    };
    let walkable = |i: &&usize| matches!(s.parts[**i].strip, Strip::Sidewalk | Strip::Path);
    let left = order
        .iter()
        .find(walkable)
        .map(|&i| candidate(i, 0.))
        .or_else(|| order.first().map(|&i| candidate(i, -1.)));
    let right = order
        .iter()
        .rev()
        .find(walkable)
        .map(|&i| candidate(i, 0.))
        .or_else(|| order.last().map(|&i| candidate(i, 1.)));
    [left, right]
}

/// What it costs to cross this way on foot. Nothing for paths and other ways without a
/// carriageway, where both sides are the same place.
fn crossing(graph: &Graph, arc: ArcId) -> f64 {
    let highway = graph
        .facts(arc.segment())
        .and_then(|f| f.get("highway"))
        .map_or("", |h| h.trim_end_matches("_link"));
    match highway {
        "motorway" | "trunk" | "primary" | "secondary" | "tertiary" | "busway" => CROSS_MAJOR,
        "residential" | "unclassified" | "service" | "living_street" | "road" => CROSS_MINOR,
        _ => 0.,
    }
}

/// How far `point` lies to the right of the direction from `line`'s first point to the next
/// different one, in metres.
fn beside(point: [f64; 2], line: impl Iterator<Item = [f64; 2]>) -> Option<f64> {
    let lon = M_PER_DEG_LON * point[1].to_radians().cos();
    let mut line = line.map(|p| [(p[0] - point[0]) * lon, (p[1] - point[1]) * M_PER_DEG_LAT]);
    let a = line.next()?;
    line.find_map(|b| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = dx.hypot(dy);
        (len > 0.1).then(|| (a[1] * dx - a[0] * dy) / len)
    })
}

/// The sides of the first and last traversal that the requested points are on. `None` on
/// the road itself, and for routes between vertices.
fn ends(route: &Route) -> [Option<Side>; 2] {
    let Some([from, to]) = route.snaps else {
        return [None; 2];
    };
    let line = &route.geometry;
    let side = |right_m: Option<f64>| {
        right_m
            .filter(|m| m.abs() >= BESIDE_M)
            .map(|m| if m > 0. { Right } else { Left })
    };
    [
        side(beside(from.point, line.iter().copied())),
        // Looking back along the last piece, right and left swap.
        side(beside(to.point, line.iter().rev().copied()).map(|m| -m)),
    ]
}

/// A pedestrian round a ring keeps to its outside, whichever way round it walks: the side
/// away from the centre, which the turn of the whole pass gives. That is the traffic's right
/// where it drives on the right and its left elsewhere. `None` off rings.
fn outside(graph: &Graph, route: &Route) -> Vec<Option<Side>> {
    let n = route.trace.len();
    let ring: Vec<bool> = route
        .trace
        .iter()
        .map(|t| graph.roundabout(t.arc))
        .collect();
    let lat = route
        .geometry
        .first()
        .map_or(0., |p| p[1].to_radians().cos());
    let mut out = vec![None; n];
    let mut i = 0;
    while i < n {
        if !ring[i] {
            i += 1;
            continue;
        }
        let end = (i..n).find(|&k| !ring[k]).unwrap_or(n);
        let first = if i == 0 { 0 } else { route.ends[i - 1] };
        let last = route.ends[end - 1].min(route.geometry.len() - 1);
        let xy: Vec<[f64; 2]> = route.geometry[first..=last]
            .iter()
            .map(|p| [p[0] * lat, p[1]])
            .collect();
        let turn: f64 = xy
            .windows(3)
            .map(|w| {
                let (u, v) = (
                    [w[1][0] - w[0][0], w[1][1] - w[0][1]],
                    [w[2][0] - w[1][0], w[2][1] - w[1][1]],
                );
                (u[0] * v[1] - u[1] * v[0]).atan2(u[0] * v[0] + u[1] * v[1])
            })
            .sum();
        // Turning right: the centre is on the right, the outside on the left.
        out[i..end].fill(Some(if turn < -0.1 { Left } else { Right }));
        i = end;
    }
    out
}

/// What it costs to go from each side of `a` to each side of `b` at the junction between
/// them, indexed `[side of a][side of b]`.
///
/// A walker on one side of a road reaches the junction in the corner between that road and
/// the next one round. The way to the corner it leaves from goes round the junction one way
/// or the other, crossing every road in between.
fn corner(graph: &Graph, a: ArcId, b: ArcId) -> [[f64; 2]; 2] {
    let (cross_a, cross_b) = (crossing(graph, a), crossing(graph, b));
    if a.segment() == b.segment() {
        // Turning back swaps left and right.
        return [[cross_a, 0.], [0., cross_a]];
    }
    let vertex = graph.segment(a).ends(a.reverse()).1;
    let arrival = graph.arrival(a);
    // Clockwise from the road the walk arrives on.
    let around = |arc: ArcId| (graph.departure(arc) - arrival + 540.).rem_euclid(360.);
    let to = around(b);
    let straight = signed(graph.departure(b) - arrival).abs() <= STRAIGHT_DEG;
    let (mut clockwise, mut counter) = (0., 0.);
    let mut junction = false;
    for &arc in graph.outgoing(vertex) {
        if arc.segment() == a.segment() || arc.segment() == b.segment() {
            continue;
        }
        junction = true;
        if !straight {
            *(if around(arc) < to {
                &mut clockwise
            } else {
                &mut counter
            }) += crossing(graph, arc);
        }
    }
    let lights = access::LIGHT[0] | access::LIGHT[1];
    let extra = if graph.vertices()[vertex.0 as usize].pass & lights != 0 {
        -AT_LIGHTS
    } else if junction {
        0.
    } else {
        BETWEEN_JUNCTIONS
    };
    SIDES.map(|from| {
        SIDES.map(|to| {
            let when = |yes: bool, cost: f64| if yes { cost } else { 0. };
            let cost = (when(from == Right, cross_a) + clockwise + when(to == Right, cross_b))
                .min(when(from == Left, cross_a) + counter + when(to == Left, cross_b));
            if cost > 0. { cost + extra } else { 0. }
        })
    })
}

/// The side to walk on for every traversal: the cheapest sequence of crossings, crossing as
/// late as possible and on the right where nothing decides.
pub(super) fn sides(graph: &Graph, route: &Route, options: &[Options]) -> Vec<Side> {
    let n = route.trace.len();
    let outside = outside(graph, route);
    let [origin, destination] = ends(route);
    // Cost of walking traversal i on `side`, apart from getting there.
    let stay = |i: usize, side: Side| {
        let mut cost = 0.;
        // Round a ring, or beside a road with its only sidewalk on one side, the side is given.
        let given = outside[i].or_else(|| options[i].only_side());
        if given.is_some_and(|s| s != side) {
            return f64::INFINITY;
        }
        let door = crossing(graph, route.trace[i].arc);
        for (at, point) in [(0, origin), (n - 1, destination)] {
            if i == at && door > 0. && point.is_some_and(|s| s != side) {
                cost += door + AT_THE_DOOR;
            }
        }
        cost
    };
    let mut best = SIDES.map(|s| stay(0, s));
    let mut back = vec![[Right; 2]; n];
    for i in 1..n {
        let turn = corner(graph, route.trace[i - 1].arc, route.trace[i].arc);
        best = SIDES.map(|to| {
            let reach = |from: Side| best[from as usize] + turn[from as usize][to as usize];
            let (hold, cross) = (to, if to == Left { Right } else { Left });
            // On a tie the walk crosses here rather than earlier.
            let from = if reach(cross) <= reach(hold) {
                cross
            } else {
                hold
            };
            back[i][to as usize] = from;
            reach(from) + stay(i, to)
        });
    }
    let mut side = if best[Left as usize] < best[Right as usize] {
        Left
    } else {
        Right
    };
    let mut out = vec![side; n];
    for i in (1..n).rev() {
        side = back[i][side as usize];
        out[i - 1] = side;
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::{Coord, Graph, GraphBuilder, Mode, Span, VertexId};

    /// About 0.11 m north and south, and nearly as much east and west, near the equator.
    const UNIT: f64 = 1e-6;

    fn at(x: f64, y: f64) -> Coord {
        Coord::from_degrees(y * UNIT, x * UNIT)
    }

    type Way<'a> = (usize, usize, &'a [(&'a str, &'a str)]);

    /// Ways from one numbered point to another, each with its tags.
    fn network(points: &[(f64, f64)], ways: &[Way<'_>]) -> Graph {
        let mut b = GraphBuilder::default();
        let v: Vec<VertexId> = points
            .iter()
            .zip(1..)
            .map(|(&(x, y), id)| b.vertex(id, at(x, y), 7).unwrap())
            .collect();
        for (&(from, to, tags), way) in ways.iter().zip(1..) {
            let facts = tags
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            let class = b.add_class(&facts).unwrap();
            let span = Span {
                way,
                first: 0,
                last: 1,
            };
            b.classified_segment(v[from], v[to], span, &[], class)
                .unwrap();
        }
        b.build().unwrap()
    }

    /// Metres right of travel on every traversal of a walk.
    fn walk(graph: &Graph, from: Coord, to: Coord) -> Vec<f64> {
        let policy = graph.default_policy(Mode::Walk);
        let route = policy.route(from, to, 60., true, false).unwrap();
        let path = policy.lane_path(&route);
        path.traversals.iter().map(|t| t.offset_m).collect()
    }

    const STREET: &[(&str, &str)] = &[("highway", "residential"), ("sidewalk", "both")];

    #[test]
    fn a_walk_keeps_to_the_side_it_starts_on() {
        // An eastbound street in two pieces, with side streets north and south between them.
        let g = network(
            &[
                (0., 0.),
                (1000., 0.),
                (2000., 0.),
                (1000., 1000.),
                (1000., -1000.),
            ],
            &[
                (0, 1, STREET),
                (1, 2, STREET),
                (1, 3, STREET),
                (1, 4, STREET),
            ],
        );
        let left = walk(&g, at(200., 100.), at(1800., 100.));
        assert!(left.iter().all(|&m| m < -1.), "{left:?}");
        let right = walk(&g, at(200., -100.), at(1800., -100.));
        assert!(right.iter().all(|&m| m > 1.), "{right:?}");
        // The same two places the other way round are on the other hand.
        let back = walk(&g, at(1800., 100.), at(200., 100.));
        assert!(back.iter().all(|&m| m > 1.), "{back:?}");
        // From one side to the other it crosses once, at the junction.
        let across = walk(&g, at(200., 100.), at(1800., -100.));
        assert!(across[0] < -1. && across[1] > 1., "{across:?}");
        // Points on the road have no side, so the walk keeps right.
        let middle = walk(&g, at(200., 0.), at(1800., 0.));
        assert!(middle.iter().all(|&m| m > 1.), "{middle:?}");
        // Turning left from the left sidewalk stays round the inside of the corner.
        let turn = walk(&g, at(200., 100.), at(900., 800.));
        assert!(turn.iter().all(|&m| m < -1.), "{turn:?}");
    }

    #[test]
    fn a_walk_uses_the_only_sidewalk() {
        let g = network(
            &[(0., 0.), (1000., 0.)],
            &[(
                0,
                1,
                &[("highway", "residential"), ("sidewalk:right", "yes")],
            )],
        );
        let east = walk(&g, at(200., 100.), at(800., 100.));
        assert!(east[0] > 1., "{east:?}");
        let west = walk(&g, at(800., 100.), at(200., 100.));
        assert!(west[0] < -1., "{west:?}");
    }

    #[test]
    fn points_snap_to_their_own_side_of_a_road() {
        // A road closed to walkers with a footway 5 m north of it and another 12 m south.
        let g = network(
            &[
                (0., 0.),
                (1000., 0.),
                (0., 50.),
                (1000., 50.),
                (0., -110.),
                (1000., -110.),
            ],
            &[
                (0, 1, &[("highway", "primary"), ("foot", "no")]),
                (2, 3, &[("highway", "footway")]),
                (4, 5, &[("highway", "footway")]),
            ],
        );
        let way = |mode, y, radius| {
            let snap = g.snap(at(500., y), mode, radius).unwrap();
            g.segments()[snap.segment.0 as usize].span.way
        };
        assert_eq!(way(Mode::Walk, 10., 50.), 2);
        assert_eq!(way(Mode::Walk, -10., 50.), 3);
        // Across the road is still better than nothing.
        assert_eq!(way(Mode::Walk, -10., 8.), 2);
        // On the road's own line neither side is across it.
        assert_eq!(way(Mode::Walk, 0., 50.), 2);
        assert_eq!(way(Mode::Car, -10., 50.), 1);
    }

    #[test]
    fn a_ride_changes_sides_only_for_a_way_open_both_ways() {
        // A road closed to bikes, a cycleway 5 m north of it and another 12 m south.
        let near_side = |oneway| {
            let g = network(
                &[
                    (0., 0.),
                    (1000., 0.),
                    (0., 50.),
                    (1000., 50.),
                    (0., -110.),
                    (1000., -110.),
                ],
                &[
                    (0, 1, &[("highway", "primary"), ("bicycle", "no")]),
                    (2, 3, &[("highway", "cycleway")]),
                    (4, 5, &[("highway", "cycleway"), ("oneway", oneway)]),
                ],
            );
            let snap = g.snap(at(500., -10.), Mode::Bike, 50.).unwrap();
            g.segments()[snap.segment.0 as usize].span.way == 3
        };
        assert!(near_side("no"));
        assert!(!near_side("yes"));
    }

    #[test]
    fn a_walk_starts_on_a_separate_sidewalk_beside_the_road() {
        let g = network(
            &[(0., 0.), (1000., 0.), (0., -60.), (1000., -60.)],
            &[
                (0, 1, &[("highway", "secondary"), ("sidewalk", "separate")]),
                (2, 3, &[("highway", "footway"), ("footway", "sidewalk")]),
            ],
        );
        let way = |y| {
            let snap = g.snap(at(500., y), Mode::Walk, 50.).unwrap();
            g.segments()[snap.segment.0 as usize].span.way
        };
        assert_eq!(way(-10.), 2);
        // From the other side the road itself is nearer than the sidewalk across it.
        assert_eq!(way(40.), 1);
        // A point exactly on the road stays there.
        assert_eq!(way(0.), 1);
    }
}
