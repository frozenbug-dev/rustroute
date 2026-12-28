//! Lane selection along a fixed route, and the route drawn in its lane.
//!
//! The road route is chosen first and never changes here: `turn:lanes` is evidence for which
//! lane to use, not a permission. Each traversal gets the travel strips this mode can use
//! from the rustile-compatible [`CrossSection`]. A Viterbi pass picks one strip per
//! traversal, minimising lane changes, late changes before a junction and lanes whose
//! arrows do not serve the routed movement. A movement no lane's arrows serve keeps every
//! lane open: the route's legality comes from restrictions, so the tags are presumed wrong.

mod divided;
mod joins;
mod streets;
mod walk;

use serde::Serialize;

use crate::access::{FactsRef, hierarchy};
use crate::guidance::{Step, modifier, signed, tiers};
use crate::section::{CrossSection, Direction, Strip};
use crate::{ArcId, Mode, Policy, Route};
use divided::Divided;
use streets::Streets;

/// Lanes whose arrows do not serve the routed movement. High, but finite: tags can be wrong.
const WRONG_ARROW: f64 = 8.;
const CHANGE: f64 = 1.;
/// A change needs this much road; shorter traversals pay extra per change.
const CHANGE_ROOM_MM: u64 = 30_000;
const LATE_CHANGE: f64 = 2.;
/// Per lane beyond the first crossed on one traversal: two lanes at once is a harder move
/// than one now and one further on.
const EXTRA_LANE: f64 = 0.5;
/// Per change on a ring way or on the way straight after a turn, so a vehicle settles in
/// its lane before the junction or a little after it. Above the car's keep-right cost.
const SETTLE: f64 = 0.25;
/// On a ring, where ways are short.
const RING_CHANGE_ROOM_MM: u64 = 10_000;
/// Car keeps right except to pass or turn (in town only where it picks a lane); a bike on
/// the carriageway keeps far right.
const KEEP_RIGHT: [f64; 3] = [0.05, 1., 0.];
/// Per lane from the right and per kilometre on motorways, trunk roads and motor roads: a
/// car does not cruise in a left lane there, so a long stretch outweighs the change back.
/// In town any lane will do.
const KEEP_RIGHT_PER_KM: [f64; 3] = [1., 0., 0.];
/// A lane further than this from every lane across a straight join has ended there.
const GONE_M: f64 = 2.2;
/// A pedestrian on a road without a sidewalk walks this far inside its right edge.
const EDGE_M: f64 = 0.5;
/// How far back arrows still tell which lanes carry on where a road narrows straight on.
const CARRY_MM: u64 = 100_000;
/// Strips closer than this across a join count as the same position.
const SAME_M: f64 = 0.3;
/// Approach arrows that lead into a ring and round it, for any exit after the first.
const ONWARD: &[&str] = &[
    "through",
    "none",
    "slight_left",
    "left",
    "sharp_left",
    "reverse",
];
/// Per lane away from the side of an untagged left or right turn.
const SIDE: f64 = 3.;
/// Per lane inside the lane the roundabout sweep calls for, per ring way.
const RING_LANE: f64 = 1.;
/// Per lane outside it, per ring way: the further round, the further in.
const RING_OUTSIDE: f64 = 1.;
/// Per lane lost crossing a junction into a narrower road on the turn side: the lane
/// counted from that side does not exist, so the change belongs before the junction.
const SQUEEZE: f64 = 4.;
/// Lateral distance over which a drawn lane change is spread.
const CHANGE_DRAW_M: f64 = 25.;
/// Cut back on each side of a junction whose drawn ends do not meet, replaced by a curve.
const JOIN_M: f64 = 6.;
/// The longest cut on either side of a junction curve, for the sharpest bends.
const JOIN_MAX_M: f64 = 18.;
const JOIN_STEPS: usize = 12;
/// The longest cut where the lanes move over between the corners of a junction.
const CROSS_M: f64 = 10.;
/// Handles of the curve that leads lanes from one road to the next, as fractions of its length,
/// from rustile's `junction.rs`.
const TAPER_HANDLE: f64 = 0.45;
/// Spacing of the drawn lane-change curve.
const CHANGE_SAMPLE_M: f64 = 1.5;
/// Heading change between neighbouring strips that is drawn as a curve even if they meet.
const JOIN_BEND_DEG: f64 = 15.;

/// The lane to hold round a ring (right-hand traffic): the further the exit, the further
/// in. The sweep from entry to exit picks the lane counted from the outside: a quarter
/// turn takes the outer lane, a full turn the inner one, so straight across (half a turn)
/// keeps to the outer half, `ceil((sweep - 90) / 270 * lanes)`, held for the whole pass.
/// The exit number caps it, as drivers count exits rather than degrees: the second exit
/// never needs more than the second lane from the outside. A
/// narrower exit road is handled by the squeeze cost at the exit. `None` off rings and on a
/// ring the route never leaves.
fn ring_targets(
    graph: &crate::Graph,
    route: &Route,
    ring: &[bool],
    lanes: impl Fn(usize) -> usize,
    exit_number: impl Fn(usize) -> Option<u32>,
) -> Vec<Option<usize>> {
    let n = route.trace.len();
    let mut out = vec![None; n];
    for first in 0..n {
        if !ring[first] || (first > 0 && ring[first - 1]) {
            continue;
        }
        let Some(exit) = (first + 1..n).find(|&k| !ring[k]) else {
            continue;
        };
        // Net turning from the first ring traversal to the exit road, right positive.
        let mut turn = 0.;
        for k in first..exit {
            let arc = route.trace[k].arc;
            turn += signed(graph.arrival(arc) - graph.departure(arc));
            turn += signed(graph.departure(route.trace[k + 1].arc) - graph.arrival(arc));
        }
        // Leaving at once is a quarter right turn; each degree of left turning adds sweep.
        let sweep = (90. - turn).clamp(0., 360.);
        for (i, slot) in out.iter_mut().enumerate().take(exit).skip(first) {
            let width = lanes(i);
            if width >= 2 {
                let by_sweep = ((sweep - 90.) / 270. * width as f64).ceil() as usize;
                let from_outside = exit_number(first)
                    .map_or(by_sweep, |e| by_sweep.min(e as usize))
                    .clamp(1, width);
                *slot = Some(width - from_outside);
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LaneChoice {
    /// Strip index in the way's cross-section, left to right along the way, as rustile
    /// numbers its strips. `None` on ways without a cross-section.
    pub strip: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<Strip>,
    /// Index among the usable strips, left to right looking along travel.
    pub lane: Option<usize>,
    pub lanes: usize,
    /// Metres from the OSM line to the strip centre, positive to the right of travel.
    pub offset_m: f64,
    /// The lane count came from lane tags rather than defaults.
    pub tagged: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LanePath {
    pub traversals: Vec<LaneChoice>,
    /// The route offset into its selected strips, WGS84 `[lon, lat]`.
    pub geometry: Vec<[f64; 2]>,
    pub changes: usize,
    /// Junctions where no lane's arrows serve the routed movement.
    pub conflicts: usize,
}

struct Candidate {
    strip: usize,
    offset: f64,
    kind: Strip,
    turn: Option<String>,
    /// Closed to this mode by per-lane access tags.
    closed: bool,
}

/// Lanes `mode` may not use by per-lane access (`access:lanes=yes|yes|no` on a bus lane
/// mapped without `bus:lanes`) are closed, unless that would close them all. They stay in
/// the section so the lanes beside them keep their places.
fn close_lanes(
    facts: FactsRef<'_>,
    mode: Mode,
    dir: Direction,
    travel: &[usize],
    lanes: &mut [Candidate],
) {
    let oneway = matches!(facts.get("oneway"), Some("yes" | "1" | "-1"));
    let key = match (oneway, dir) {
        (true, _) => "",
        (false, Direction::Forward) => ":forward",
        (false, _) => ":backward",
    };
    let closed = |n: usize| {
        hierarchy(mode).iter().find_map(|class| {
            let values: Vec<&str> = facts
                .get(&format!("{class}:lanes{key}"))?
                .split('|')
                .collect();
            // A list that does not match the lanes says nothing about them.
            if values.len() != travel.len() {
                return None;
            }
            match values[n].trim() {
                "" => None,
                v => Some(matches!(v, "no" | "private")),
            }
        }) == Some(true)
    };
    let shut: Vec<bool> = lanes
        .iter()
        .map(|c| {
            travel
                .iter()
                .position(|&t| t == c.strip)
                .is_some_and(closed)
        })
        .collect();
    if shut.contains(&false) {
        for (c, shut) in lanes.iter_mut().zip(shut) {
            c.closed = shut;
        }
    }
}

struct Options {
    section: Option<CrossSection>,
    lanes: Vec<Candidate>,
    tagged: bool,
    /// The way also carries traffic the other way: its line is the road's centre, not
    /// this carriageway's.
    two_way: bool,
    /// For a walk, the strip on the left of travel. `lanes` holds the one on the right.
    walk_left: Option<Candidate>,
}

impl Options {
    /// The side a pedestrian has to walk on because the road's only sidewalk is there.
    /// `None` where both sides will do, and on paths.
    fn only_side(&self) -> Option<walk::Side> {
        let (left, right) = (self.walk_left.as_ref()?, self.lanes.first()?);
        let road = self
            .section
            .as_ref()?
            .parts
            .iter()
            .any(|p| p.strip.traffic().is_some());
        (road && left.strip == right.strip && left.kind == Strip::Sidewalk).then_some(
            if left.offset < 0. {
                walk::Side::Left
            } else {
                walk::Side::Right
            },
        )
    }
}

fn tagged(facts: FactsRef<'_>) -> bool {
    facts
        .keys()
        .any(|k| k == "lanes" || k.starts_with("lanes:") || k.starts_with("turn:lanes"))
}

impl Policy<'_> {
    fn lane_options(&self, streets: &mut Streets<'_>, arc: ArcId) -> Options {
        let graph = self.graph;
        let Some(facts) = graph.facts(arc.segment()) else {
            return Options {
                section: None,
                lanes: vec![],
                tagged: false,
                two_way: false,
                walk_left: None,
            };
        };
        let section = streets.section(arc.segment());
        let mut lanes = Vec::new();
        let mut two_way = false;
        let mut walk_left = None;
        if let Some(s) = &section {
            let dir = if arc.reverse() {
                Direction::Backward
            } else {
                Direction::Forward
            };
            let mine = |d: Direction| d == dir || d == Direction::Both;
            two_way = s
                .parts
                .iter()
                .any(|p| matches!(p.strip, Strip::Driving(d) if !mine(d)));
            // Left to right looking along travel.
            let order: Vec<usize> = if arc.reverse() {
                (0..s.parts.len()).rev().collect()
            } else {
                (0..s.parts.len()).collect()
            };
            let pick = |want: &dyn Fn(Strip) -> bool| -> Vec<Candidate> {
                order
                    .iter()
                    .filter(|&&i| want(s.parts[i].strip))
                    .map(|&i| Candidate {
                        strip: i,
                        offset: if arc.reverse() {
                            -s.offset(i)
                        } else {
                            s.offset(i)
                        },
                        kind: s.parts[i].strip,
                        turn: s.parts[i].turn.clone(),
                        closed: false,
                    })
                    .collect()
            };
            let driving = |k| matches!(k, Strip::Driving(d) if mine(d));
            lanes = match self.mode {
                Mode::Car => pick(&driving),
                Mode::Bike => {
                    let cycle = pick(
                        &|k| matches!(k, Strip::CycleLane(d) | Strip::CycleTrack(d) if mine(d)),
                    );
                    if cycle.is_empty() {
                        pick(&driving)
                    } else {
                        cycle
                    }
                }
                Mode::Walk => {
                    let [left, right] = walk::strips(s, &order, arc.reverse());
                    walk_left = left;
                    right.into_iter().collect()
                }
            };
            // Every lane in this direction, bus lanes included, as `*:lanes` counts them.
            let travel: Vec<usize> = order
                .iter()
                .copied()
                .filter(
                    |&i| matches!(s.parts[i].strip, Strip::Driving(d) | Strip::Bus(d) if mine(d)),
                )
                .collect();
            close_lanes(facts, self.mode, dir, &travel, &mut lanes);
        }
        Options {
            section,
            lanes,
            tagged: tagged(facts),
            two_way,
            walk_left,
        }
    }

    /// Choose a strip for every traversal of a route found by this policy.
    pub fn lane_path(&self, route: &Route) -> LanePath {
        self.lane_path_with_steps(route, None)
    }

    /// Like [`Self::lane_path`], reusing [`Self::directions`] for this same route and policy
    /// when available. Step indices must still refer to this leg's own geometry.
    #[allow(clippy::too_many_lines)] // One Viterbi pass plus geometry; splitting hides the flow.
    pub fn lane_path_with_steps(&self, route: &Route, steps: Option<&[Step]>) -> LanePath {
        let graph = self.graph;
        let n = route.trace.len();
        if n == 0 {
            return LanePath {
                traversals: Vec::new(),
                geometry: route.geometry.clone(),
                changes: 0,
                conflicts: 0,
            };
        }
        let mut streets = Streets::new(graph);
        let mut options: Vec<Options> = route
            .trace
            .iter()
            .map(|t| self.lane_options(&mut streets, t.arc))
            .collect();
        if self.mode == Mode::Walk {
            let sides = walk::sides(graph, route, &options);
            for (o, side) in options.iter_mut().zip(sides) {
                if side == walk::Side::Left
                    && let Some(left) = o.walk_left.take()
                {
                    o.lanes = vec![left];
                }
            }
        }
        let width = |i: usize| options[i].lanes.len().max(1);
        let keep_right = KEEP_RIGHT[self.mode as usize];
        let keep_right_km = KEEP_RIGHT_PER_KM[self.mode as usize];
        let open_road: Vec<bool> = route
            .trace
            .iter()
            .map(|t| {
                graph.facts(t.arc.segment()).is_some_and(|f| {
                    matches!(f.get("highway"), Some("motorway" | "trunk"))
                        || f.get("motorroad").is_some_and(|v| v == "yes")
                })
            })
            .collect();
        let ring: Vec<bool> = route
            .trace
            .iter()
            .map(|t| graph.roundabout(t.arc))
            .collect();
        // First traversal after the ring that traversal i is on or about to enter.
        let ring_exit = |i: usize| (i + 1..n).find(|&k| !ring[k]);
        let computed;
        let steps = match (self.mode, n, steps) {
            (Mode::Car, 2.., Some(steps)) => steps,
            (Mode::Car, 2.., None) => {
                computed = self.directions(route);
                &computed
            }
            _ => &[],
        };
        // The movement guidance announces at each manoeuvre junction (a fork's "keep right"
        // rather than its near-straight angle), so lane choice and lane hints agree.
        let announced: std::collections::HashMap<usize, &'static str> = steps
            .iter()
            .filter(|s| !matches!(s.maneuver.kind, "depart" | "arrive" | "roundabout"))
            .filter_map(|s| Some((s.geometry_range[0], s.maneuver.modifier?)))
            .collect();
        // Announced roundabout exit numbers, by the junction where the ring is entered.
        let exits: std::collections::HashMap<usize, u32> = steps
            .iter()
            .filter(|s| s.maneuver.kind == "roundabout")
            .filter_map(|s| Some((s.geometry_range[0], s.maneuver.exit?)))
            .collect();
        // Cars spiral in toward later exits; a bike on a ring keeps to the outer edge.
        let mut ring_lane = if self.mode == Mode::Car {
            ring_targets(
                graph,
                route,
                &ring,
                |i| options[i].lanes.len(),
                |first| {
                    first
                        .checked_sub(1)
                        .and_then(|k| exits.get(&route.ends[k]).copied())
                },
            )
        } else {
            vec![None; n]
        };
        // A tagged ring way at the exit says itself which lanes leave there.
        for i in 0..n.saturating_sub(1) {
            if ring[i] && !ring[i + 1] && options[i].lanes.iter().any(|l| l.turn.is_some()) {
                ring_lane[i] = None;
            }
        }
        // Junctions where this mode could leave by another road than the route's (or turn
        // back): only there do lane arrows choose anything.
        let decision: Vec<bool> = (0..n)
            .map(|i| {
                if i + 1 >= n {
                    return false;
                }
                let (a, b) = (route.trace[i].arc, route.trace[i + 1].arc);
                let vertex = graph.segment(a).ends(a.reverse()).1;
                let back = a.segment().arc(!a.reverse());
                graph
                    .outgoing(vertex)
                    .iter()
                    .any(|&x| x != back && x != b && self.usable(Some(a), x))
            })
            .collect();
        // Traversals i and i + 1 are one road (class and name or ref), not a ramp or side
        // road joining it.
        let same_road = |i: usize| {
            let facts = |k: usize| graph.facts(route.trace[k].arc.segment());
            let (Some(a), Some(b)) = (facts(i), facts(i + 1)) else {
                return false;
            };
            let tag = |f: FactsRef<'_>, k: &str| f.get(k).map(str::to_owned);
            tag(a, "highway") == tag(b, "highway")
                && (tag(a, "name") == tag(b, "name")
                    || (tag(a, "ref").is_some() && tag(a, "ref") == tag(b, "ref")))
        };
        let way_end =
            |i: usize| i + 1 >= n || route.trace[i].span.way != route.trace[i + 1].span.way;
        let mut conflicts = 0;
        // Arrow penalty for leaving traversal i in lane j, at junction i.
        let arrows: Vec<Vec<f64>> = (0..n)
            .map(|i| {
                let mut cost = vec![0.; width(i)];
                if i + 1 == n || self.mode != Mode::Car {
                    return cost;
                }
                let (a, b) = (route.trace[i].arc, route.trace[i + 1].arc);
                // Arrows inside a ring describe exits, not the bend to the next node.
                if ring[i] && ring[i + 1] {
                    return cost;
                }
                // Entering a ring, the arrows describe the whole roundabout manoeuvre.
                let entering = !ring[i] && ring[i + 1];
                // Nothing to choose where no other road leaves.
                if !entering && !decision[i] {
                    return cost;
                }
                let toward = if entering {
                    ring_exit(i + 1).map_or(b, |e| route.trace[e].arc)
                } else {
                    b
                };
                let angle = signed(graph.departure(toward) - graph.arrival(a));
                let movement = match announced.get(&route.ends[i]) {
                    Some(&m) if !entering => m,
                    // Leaving a ring is a right turn off it, whatever the bend at the node.
                    _ if ring[i] && !ring[i + 1] => {
                        if angle > 30. {
                            "right"
                        } else {
                            "slight right"
                        }
                    }
                    _ => modifier(angle),
                };
                // `turn:lanes` describe the junction at the end of their way. A way that
                // ends where nothing branches off hands its arrows on to the next junction.
                let mut src = i;
                while src > 0
                    && options[src].lanes.iter().all(|l| l.turn.is_none())
                    && width(src - 1) == width(i)
                    && !ring[src - 1]
                    && !(decision[src - 1] && way_end(src - 1))
                {
                    src -= 1;
                }
                let lanes = &options[src].lanes;
                let applies = (way_end(i) || src != i) && lanes.iter().any(|l| l.turn.is_some());
                if !applies {
                    // Untagged, or tagged for a junction further on: turn from the side you
                    // turn to (an announced fork included), unless entering or leaving a ring.
                    let lanes = &options[i].lanes;
                    let forked = announced.contains_key(&route.ends[i]);
                    // At a fork the branch takes as many lanes from its side as it has.
                    let branch = width(i + 1).saturating_sub(1);
                    if !ring[i] && !ring[i + 1] {
                        let last = lanes.len().saturating_sub(1);
                        for (j, c) in cost.iter_mut().enumerate().take(lanes.len()) {
                            *c = SIDE
                                * match movement {
                                    "right" | "sharp right" => (last - j) as f64,
                                    "left" | "sharp left" | "uturn" => j as f64,
                                    "slight right" if forked => {
                                        (last - j).saturating_sub(branch) as f64
                                    }
                                    "slight left" if forked => j.saturating_sub(branch) as f64,
                                    _ => 0.,
                                };
                        }
                    }
                    return cost;
                }
                let indications: Vec<Vec<&str>> = lanes
                    .iter()
                    .map(|l| {
                        l.turn
                            .as_deref()
                            .map_or(vec!["none"], |t| t.split(';').collect())
                    })
                    .collect();
                let serves = |tier: &[&str], l: &Vec<&str>| l.iter().any(|a| tier.contains(a));
                // Past the first exit, every lane that leads into the ring will do: the
                // ring lane rule, not the arrow, says how far in to drive.
                let onward: &[&[&str]] = &[ONWARD];
                let candidates = if entering && !movement.ends_with("right") {
                    onward
                } else {
                    tiers(movement)
                };
                match candidates
                    .iter()
                    .find(|tier| indications.iter().any(|l| serves(tier, l)))
                {
                    Some(tier) => {
                        for (j, l) in indications.iter().enumerate() {
                            if !serves(tier, l) {
                                cost[j] = WRONG_ARROW;
                            }
                        }
                    }
                    None => conflicts += 1,
                }
                cost
            })
            .collect();
        let ring_cost = |target: Option<usize>, k: usize| {
            target.map_or(0., |t| {
                if k < t {
                    RING_LANE * (t - k) as f64
                } else {
                    RING_OUTSIDE * (k - t) as f64
                }
            })
        };
        let angle_at = |i: usize| {
            signed(graph.departure(route.trace[i + 1].arc) - graph.arrival(route.trace[i].arc))
        };
        // Where a one-way road only changes its width, how its lane lines carry on.
        let lines: Vec<Option<isize>> = (0..n - 1)
            .map(|i| {
                if self.mode != Mode::Car || width(i) == width(i + 1) || ring[i] || ring[i + 1] {
                    return None;
                }
                let (a, b) = (route.trace[i].arc, route.trace[i + 1].arc);
                let vertex = graph.segment(a).ends(a.reverse()).1;
                streets.lines(vertex, a.segment(), b.segment())
            })
            .collect();
        let median_shifts: Vec<_> = (0..n - 1)
            .map(|i| {
                let arc = route.trace[i].arc;
                if self.mode != Mode::Car
                    || width(i) >= width(i + 1)
                    || !options[i].two_way
                    || options[i + 1].two_way
                    || ring[i]
                    || ring[i + 1]
                {
                    return None;
                }
                streets.median_shift(
                    graph.segment(arc).ends(arc.reverse()).1,
                    arc.segment(),
                    route.trace[i + 1].arc.segment(),
                    width(i + 1) - width(i),
                )
            })
            .collect();
        // Across a near-straight join off rings, the strip on traversal i + 1 nearest lane j
        // of traversal i, with its distance. Offsets compare directly when both ways are
        // drawn the same way (placement included); between a one-way carriageway and a
        // two-way road they are measured from the left edge of this direction's lanes.
        let nearest = |i: usize, j: usize| -> Option<(Vec<usize>, f64)> {
            let (here, next) = (&options[i].lanes, &options[i + 1].lanes);
            // At a fork or junction the side of the turn decides; this is for joins where the
            // road only changes its lanes.
            if here.is_empty()
                || next.is_empty()
                || ring[i]
                || ring[i + 1]
                || decision[i]
                || !same_road(i)
                || angle_at(i).abs() > 30.
            {
                return None;
            }
            let base = |o: &Options| {
                if options[i].two_way == options[i + 1].two_way {
                    0.
                } else {
                    o.lanes[0].offset
                }
            };
            let at = here[j].offset - base(&options[i]);
            let gaps: Vec<f64> = next
                .iter()
                .map(|c| (c.offset - base(&options[i + 1]) - at).abs())
                .collect();
            let best = gaps.iter().copied().fold(f64::INFINITY, f64::min);
            let mut near: Vec<usize> = (0..next.len())
                .filter(|&k| gaps[k] <= best + SAME_M)
                .collect();
            // Between two lanes as close, the drawn lines decide. The outer lanes also open
            // into any lane added outside them.
            if near.len() > 1
                && let Some(shift) = lines[i]
            {
                let on = j as isize + shift;
                let reaches = |&k: &usize| {
                    let k = k as isize;
                    k == on || (j == 0 && k < on) || (j + 1 == here.len() && k > on)
                };
                if near.iter().any(reaches) {
                    near.retain(reaches);
                }
            }
            Some((near, best))
        };
        // Where a one-way road splits or one-way roads merge, the lanes that carry on.
        let shares: Vec<Option<joins::Share>> = (0..n - 1)
            .map(|i| {
                let (a, b) = (route.trace[i].arc, route.trace[i + 1].arc);
                let oneway = |i: usize| {
                    let section = options[i].section.as_ref();
                    !options[i].lanes.is_empty() && section.is_some_and(|s| s.oneway().is_some())
                };
                if self.mode != Mode::Car || !oneway(i) || !oneway(i + 1) {
                    return None;
                }
                let vertex = graph.segment(a).ends(a.reverse()).1;
                if ring[i] || ring[i + 1] {
                    // A mapped split can take the outer lanes off the ring.
                    // Counting from the outside would then change lanes.
                    return streets.mapped_share(vertex, a.segment(), b.segment());
                }
                streets.share(vertex, a.segment(), b.segment())
            })
            .collect();
        // Lane j of traversal i among all its travel lanes, bus lanes included, from the left.
        let ordinal = |i: usize, j: usize| -> usize {
            let strip = options[i].lanes[j].strip;
            let parts = options[i].section.iter().flat_map(|s| s.parts.iter());
            let reverse = route.trace[i].arc.reverse();
            parts
                .enumerate()
                .filter(|&(k, p)| p.strip.travel() && k != strip && (k > strip) == reverse)
                .count()
        };
        // The lane that lane j of traversal i becomes at such a split or merge, and how many
        // lanes over it is from the lanes that lead there.
        let continued = |i: usize, j: usize| -> Option<(usize, usize)> {
            let share = shares[i]?;
            let (at, last) = (ordinal(i, j), share.first + share.lanes - 1);
            let (lane, lost) = if share.splits {
                let on = at.clamp(share.first, last);
                (on - share.first, at.abs_diff(on))
            } else {
                ((share.first + at).min(last), 0)
            };
            let lane = (0..width(i + 1)).min_by_key(|&k| ordinal(i + 1, k).abs_diff(lane))?;
            Some((lane, lost))
        };
        // Lanes lost leaving traversal i in lane j: the same lane counted from the turn side
        // does not exist on the next road.
        let squeeze = |i: usize, j: usize| -> usize {
            if let Some((_, lost)) = continued(i, j) {
                return lost;
            }
            let (from, to) = (width(i), width(i + 1));
            if from <= to || options[i + 1].lanes.is_empty() {
                return 0;
            }
            let angle = angle_at(i);
            if angle > 30. || (ring[i] && !ring[i + 1]) {
                (from - 1 - j).saturating_sub(to - 1)
            } else if angle < -30. {
                j.saturating_sub(to - 1)
            } else {
                // Straight on, a lane with nothing near it on the narrower road has ended.
                nearest(i, j).map_or(0, |(_, gap)| usize::from(gap > GONE_M))
            }
        };
        // Lanes of traversal i that serve the routed movement, by the arrows at the end of
        // its way or of a way just before it of the same width, when exactly as many as
        // the next traversal has lanes.
        let carried = |i: usize| -> Option<Vec<usize>> {
            let to = width(i + 1);
            let mut walked = 0;
            for k in (0..=i).rev() {
                if width(k) != width(i) || walked > CARRY_MM {
                    break;
                }
                let served: Vec<usize> = (0..width(k)).filter(|&j| arrows[k][j] == 0.).collect();
                if served.len() < width(k) {
                    return (served.len() == to).then_some(served);
                }
                let t = &route.trace[k];
                walked += u64::from(t.start_mm.abs_diff(t.end_mm));
            }
            None
        };
        // The same lane counted from the side of the turn.
        let counted = |i: usize, j: usize| -> usize {
            let (from, to) = (width(i), width(i + 1));
            let angle = angle_at(i);
            // Leaving a ring is a right turn whatever the bend at the exit node, and round a
            // ring lanes count from the outside.
            if angle > 30. || ring[i] {
                (to - 1).saturating_sub(from - 1 - j)
            } else if angle < -30. {
                j.min(to - 1)
            } else if from == 1 {
                to - 1
            } else if let Some(served) = (from > to).then(|| carried(i)).flatten() {
                // Straight on into fewer lanes: the lanes whose arrows serve the movement
                // carry on in order, the others ended at the junction.
                served.iter().filter(|&&k| k < j).count().min(to - 1)
            } else {
                ((j as f64) * (to - 1) as f64 / (from - 1) as f64).round() as usize
            }
        };
        // Natural lane on traversal i + 1 when leaving traversal i in lane j, for a vehicle
        // heading for lane `toward` there: where two lanes sit equally close (a lane added
        // half a lane to each side of the line), either is natural.
        let entry = |i: usize, j: usize, toward: usize| -> usize {
            if let Some(shift) = median_shifts[i] {
                // A new outer lane can be entered directly from the lane beside it.
                let on = j + shift;
                let first = if j == 0 { 0 } else { on };
                let last = if j + 1 == width(i) {
                    width(i + 1) - 1
                } else {
                    on
                };
                return toward.clamp(first, last);
            }
            if let Some((lane, _)) = continued(i, j) {
                return lane;
            }
            let (from, to) = (width(i), width(i + 1));
            if from == to {
                return j;
            }
            // A bike joins a road of another width at its right edge, whatever the turn.
            if self.mode == Mode::Bike {
                return to - 1;
            }
            let counted = counted(i, j);
            // Straight on, the lane in the same place (where a lane is added or ends on
            // one side), counting from the turn side only to break a tie.
            match nearest(i, j) {
                Some((near, _)) if near.contains(&toward) => toward,
                Some((near, _)) if near.contains(&counted) => counted,
                Some((near, _)) => near[0],
                None => counted,
            }
        };
        let changes_cost = |i: usize, natural: usize, j: usize| {
            let k = natural.abs_diff(j) as f64;
            let t = &route.trace[i];
            let room = u64::from(t.start_mm.abs_diff(t.end_mm));
            // Ring ways are short by nature.
            let needed = if ring[i] {
                RING_CHANGE_ROOM_MM
            } else {
                CHANGE_ROOM_MM
            };
            // Change before the ring or further along the road, not across the junction.
            let settle = ring[i] || (i > 0 && (angle_at(i - 1).abs() > 30. || ring[i - 1]));
            k * CHANGE
                + (k - 1.).max(0.) * EXTRA_LANE
                + if room < needed { k * LATE_CHANGE } else { 0. }
                + if settle { k * SETTLE } else { 0. }
        };
        let prefer = |i: usize, j: usize| {
            let lanes = &options[i].lanes;
            if lanes.is_empty() {
                return 0.;
            }
            let on_carriageway = matches!(lanes[j].kind, Strip::Driving(_));
            if self.mode == Mode::Car || on_carriageway {
                let t = &route.trace[i];
                let km = if open_road[i] {
                    f64::from(t.start_mm.abs_diff(t.end_mm)) / 1e6
                } else {
                    0.
                };
                // In town a car holds its lane: it keeps right only where it picks a lane
                // anyway (at the start, after a turn, where lanes are added or the lanes
                // begin), so a later need pulls it over near that junction rather than at
                // the first chance.
                let picks = self.mode != Mode::Car
                    || open_road[i]
                    || i == 0
                    || angle_at(i - 1).abs() > 30.
                    || ring[i - 1]
                    || options[i - 1].lanes.len() != lanes.len();
                let per_way = if picks { keep_right } else { 0. };
                (lanes.len() - 1 - j) as f64 * (per_way + km * keep_right_km)
            } else {
                0.
            }
        };
        let closed = |i: usize, j: usize| options[i].lanes.get(j).is_some_and(|c| c.closed);
        // Viterbi over traversals.
        let mut best: Vec<Vec<f64>> = vec![
            (0..width(0))
                .map(|j| {
                    prefer(0, j)
                        + ring_cost(ring_lane[0], j)
                        + if closed(0, j) { WRONG_ARROW } else { 0. }
                })
                .collect(),
        ];
        let mut back: Vec<Vec<usize>> = vec![vec![0; width(0)]];
        for i in 0..n.saturating_sub(1) {
            let mut row = vec![f64::INFINITY; width(i + 1)];
            let mut from = vec![0; width(i + 1)];
            let mut moved = vec![0; width(i + 1)];
            for (j, &score) in best[i].iter().enumerate() {
                let leave = score + arrows[i][j];
                for (k, slot) in row.iter_mut().enumerate() {
                    let natural = entry(i, j, k);
                    let c = leave
                        + squeeze(i, j) as f64 * SQUEEZE
                        // A lane that carries on as a closed one ends for this mode there.
                        + if closed(i + 1, natural) { SQUEEZE } else { 0. }
                        + if closed(i + 1, k) { WRONG_ARROW } else { 0. }
                        + changes_cost(i + 1, natural, k)
                        + prefer(i + 1, k)
                        + ring_cost(ring_lane[i + 1], k);
                    // On a tie the change comes as late as it can: a vehicle holds its
                    // lane until the change pays off.
                    let gap = natural.abs_diff(k);
                    let tie = (c - *slot).abs() < 1e-9;
                    if (c < *slot && !tie) || (tie && gap > 0 && (moved[k] == 0 || gap < moved[k]))
                    {
                        *slot = c;
                        from[k] = j;
                        moved[k] = gap;
                    }
                }
            }
            best.push(row);
            back.push(from);
        }
        let mut chosen = vec![0; n];
        if n > 0 {
            chosen[n - 1] = best[n - 1]
                .iter()
                .enumerate()
                .min_by(|a, b| a.1.total_cmp(b.1))
                .map_or(0, |(j, _)| j);
            for i in (1..n).rev() {
                chosen[i - 1] = back[i][chosen[i]];
            }
        }
        let traversals: Vec<LaneChoice> = (0..n)
            .map(|i| {
                let o = &options[i];
                let c = o.lanes.get(chosen[i]);
                LaneChoice {
                    strip: c.map(|c| c.strip),
                    kind: c.map(|c| c.kind),
                    lane: c.map(|_| chosen[i]),
                    lanes: o.lanes.len(),
                    offset_m: c.map_or(0., |c| (c.offset * 100.).round() / 100.),
                    tagged: o.tagged && o.section.is_some(),
                }
            })
            .collect();
        let mut changes = 0;
        for i in 0..n.saturating_sub(1) {
            if !options[i + 1].lanes.is_empty() {
                changes += entry(i, chosen[i], chosen[i + 1]).abs_diff(chosen[i + 1])
                    + squeeze(i, chosen[i]);
            }
        }
        // Offset each traversal's geometry (a change eases in over the first metres), then
        // round off the junctions where neighbouring strips do not meet.
        let lat = route
            .geometry
            .first()
            .map_or(0., |p| p[1].to_radians().cos());
        // A short piece tagged unlike the road on both sides of it (a few metres mapped with
        // extra lanes where an approach merges) is drawn in line with its neighbours rather
        // than as a bulge.
        let mut draw: Vec<Option<f64>> = vec![None; n];
        for i in 1..n.saturating_sub(1) {
            let t = &route.trace[i];
            let (before, here, after) = (
                traversals[i - 1].offset_m,
                traversals[i].offset_m,
                traversals[i + 1].offset_m,
            );
            if t.start_mm.abs_diff(t.end_mm) < SPIKE_MM
                && !(ring[i] && !ring[i - 1] && !ring[i + 1])
                && (before - after).abs() <= SPIKE_SAME_M
                && (here - before).abs() > SPIKE_JUMP_M
                && !options[i].lanes.is_empty()
            {
                draw[i] = Some(f64::midpoint(before, after));
            }
        }
        // The lines rustile moves apart at a median, or between a merge and a split. The lanes
        // already meet there.
        let mut divided = Divided::default();
        let fits: Vec<_> = (0..n)
            .map(|i| {
                let id = route.trace[i].arc.segment();
                divided.fit(&mut streets, id, ring[i])
            })
            .collect();
        let joined = |i: usize| {
            let at = route.geometry[route.ends[i]];
            fits[i..=i + 1].iter().flatten().any(|f| f.joined_at(at))
        };
        let mut slips = if self.mode == Mode::Car {
            slip_lanes(&mut streets, route)
        } else {
            Vec::new()
        };
        // Where the next road has the lane in another place (a carriageway that meets a two-way
        // road, a lane that opens on one side), how far from the vertex the line starts to move
        // over, as rustile draws the lanes there.
        let mut asides: Vec<Aside> = slips.iter_mut().filter_map(|s| s.beside.take()).collect();
        let mut medians = Vec::new();
        let mut cuts: Vec<Option<[f64; 2]>> = (0..n)
            .map(|i| {
                let next = options
                    .get(i + 1)?
                    .lanes
                    .get(entry(i, chosen[i], chosen[i + 1]))?;
                let here = options[i].lanes.get(chosen[i])?.offset;
                let (a, b) = (route.trace[i].arc, route.trace[i + 1].arc);
                let turn = angle_at(i);
                let angle = turn.abs();
                let step = (next.offset - here).abs();
                if joined(i)
                    || draw[i].is_some()
                    || draw[i + 1].is_some()
                    || step < 0.05
                    || slips.iter().any(|s| s.link == i + usize::from(s.exit))
                {
                    return None;
                }
                let car = self.mode == Mode::Car;
                if ring[i] && ring[i + 1] {
                    // When a lane leaves the ring, hold it to the fork.
                    return (car && width(i) > width(i + 1) && angle < 35.)
                        .then_some([JOIN_M / 2., JOIN_M]);
                }
                if angle > 35. {
                    // On an oblique entry the outer lane meets the side
                    // road before the two mapped centre lines intersect.
                    return (car
                        && !ring[i + 1]
                        && (35. ..85.).contains(&turn)
                        && width(i) == 1
                        && width(i + 1) > 1
                        && next.offset - here >= 3.)
                        .then(|| [JOIN_M + step / angle.to_radians().sin(), JOIN_M / 2.]);
                }
                let vertex = graph.segment(a).ends(a.reverse()).1;
                let (a, b) = (a.segment(), b.segment());
                // At a shallow roundabout entrance or exit the lane dividers
                // follow the fork. Use its trims, but keep the usual turn
                // curve if there is no fork or both trims are short.
                if ring[i] || ring[i + 1] {
                    if self.mode != Mode::Car || streets.share(vertex, a, b).is_none() {
                        return None;
                    }
                    return joins::tapers(&mut streets, &mut divided, vertex, a, b)
                        .filter(|cuts| cuts.iter().any(|&cut| cut > JOIN_M));
                }
                if self.mode == Mode::Car
                    && let Some((main, exit)) = streets.aside(vertex, a, b)
                {
                    let lane = if exit { here } else { -next.offset };
                    let link = if exit { b } else { a };
                    let own = if exit { next.offset } else { -here };
                    if joins::clears(&mut streets, &mut divided, link, main, lane - own)
                        && let Some(main) = divided.road_line(&mut streets, main)
                    {
                        asides.push(Aside {
                            link: i + usize::from(exit),
                            exit,
                            main,
                            lane,
                            reach: joins::ASIDE,
                        });
                        return None;
                    }
                }
                let cuts = joins::tapers(&mut streets, &mut divided, vertex, a, b);
                if let Some(trim) = cuts
                    && options[i].two_way != options[i + 1].two_way
                    && self.mode == Mode::Car
                {
                    let outgoing = options[i].two_way;
                    let side = usize::from(outgoing);
                    let arms = streets.meeting(vertex);
                    if fits[i + side].is_none()
                        && arms.len() >= 3
                        && arms.iter().filter(|a| a.section.oneway().is_none()).count() == 1
                    {
                        medians.push((i + side, outgoing, trim[side]));
                    }
                }
                if let Some(cuts) = cuts {
                    // On a single-lane exit beside a median a long approach
                    // would cut across the opposing lane before the split.
                    if car
                        && options[i].two_way
                        && !options[i + 1].two_way
                        && width(i) == 1
                        && width(i + 1) == 1
                        && cuts[0] > 2. * cuts[1]
                    {
                        return Some([cuts[0].min(JOIN_M), cuts[1]]);
                    }
                    return Some(cuts.map(|c| c.max(1.5 * step)));
                }
                // With no marked taper, make the shift in the junction.
                // Keep the wider road's divider alongside the car up to
                // the corner, particularly at a bend beside a median.
                let half = here.abs().max(next.offset.abs());
                let bend = 2. * half * (angle.to_radians() / 2.).tan() + 3.;
                let length = (4. * step).max(bend).min(CROSS_M);
                Some([i, i + 1].map(|k| {
                    let other = if k == i { i + 1 } else { i };
                    let median = !options[other].two_way && angle >= JOIN_BEND_DEG;
                    if car && options[k].two_way && (median || width(k) > width(other)) {
                        length.min(4.)
                    } else {
                        length
                    }
                }))
            })
            .collect();
        let mut start_from: Vec<Option<f64>> = vec![None; n];
        let mut end_at: Vec<Option<f64>> = vec![None; n];
        // Where the traversal's first and last lanes hold for longer than a lane change.
        let mut holds = vec![[CHANGE_DRAW_M; 2]; n];
        for s in &slips {
            let Some((offset, hold)) = s.lane else {
                continue;
            };
            if s.exit {
                end_at[s.link - 1] = Some(offset);
                holds[s.link - 1][1] = hold;
            } else {
                start_from[s.link + 1] = Some(offset);
                holds[s.link + 1][0] = hold;
            }
        }
        let flat = |p: [f64; 2]| [p[0] * M_PER_DEG_LON * lat, p[1] * M_PER_DEG_LAT];
        let mut parts = Vec::with_capacity(n);
        let mut offsets = Vec::with_capacity(n);
        for i in 0..n {
            let start = if i == 0 { 0 } else { route.ends[i - 1] };
            let points = &route.geometry[start..=route.ends[i].min(route.geometry.len() - 1)];
            let moved = fits[i]
                .as_ref()
                .and_then(|f| f.piece(points[0], points[points.len() - 1]));
            let points = moved.as_deref().unwrap_or(points);
            let to = draw[i].unwrap_or(traversals[i].offset_m);
            let from = if draw[i].is_some() {
                to
            } else if i > 0 && !options[i].lanes.is_empty() {
                options[i]
                    .lanes
                    .get(entry(i - 1, chosen[i - 1], chosen[i]))
                    .map_or(to, |c| c.offset)
            } else {
                to
            };
            let from = start_from[i].unwrap_or(from);
            let xy: Vec<[f64; 2]> = points.iter().copied().map(flat).collect();
            let end = end_at[i].unwrap_or(to);
            parts.push(xy);
            offsets.push([from, to, end]);
        }
        for (start, outgoing, cut) in medians {
            if let Some(turn) =
                median_tangent(&mut parts, &offsets, route, &streets, start, outgoing, cut)
            {
                cuts[turn].get_or_insert([JOIN_M; 2]);
            }
        }
        for (i, part) in parts.iter_mut().enumerate() {
            let [from, to, end] = offsets[i];
            *part = offset_line(part, from, to, end, holds[i]);
        }
        if self.mode == Mode::Car {
            for i in 1..n.saturating_sub(1) {
                if !ring[i - 1]
                    && ring[i]
                    && ring[i + 1]
                    && width(i - 1) >= 2
                    && width(i) >= 2
                    && angle_at(i - 1) > 35.
                    && cuts[i - 1].is_none()
                    && !joined(i - 1)
                {
                    let (before, after) = parts.split_at_mut(i);
                    cuts[i - 1] = ring_entry(
                        &before[i - 1],
                        &mut after[0],
                        options[i - 1].two_way,
                        angle_at(i - 1),
                    );
                }
            }
            // Keep left turns close to the intersection so they cross opposing
            // traffic at the junction. Preserve the full rounding around bends.
            for i in 0..n.saturating_sub(1) {
                let turn = angle_at(i);
                if cuts[i].is_none()
                    && !ring[i]
                    && !ring[i + 1]
                    && (-120. ..-35.).contains(&turn)
                    && [offsets[i][2], offsets[i + 1][0]]
                        .iter()
                        .all(|d| (0. ..3.).contains(d))
                {
                    // At a marked one-way corner the turn must clear
                    // the outer dividers even on a curved approach.
                    let marked_corner =
                        turn < -60. && (i..=i + 1).all(|k| !options[k].two_way && width(k) > 1);
                    let reach = turn_cut(turn.abs()) + 2.;
                    let incoming = parts[..=i].iter().rev().flat_map(|p| p.iter().rev());
                    let outgoing = parts[i + 1..].iter().flatten();
                    if marked_corner
                        || straight_approach(incoming, reach) && straight_approach(outgoing, reach)
                    {
                        cuts[i] = Some([JOIN_M; 2]);
                    }
                }
            }
        }
        for aside in &asides {
            aside.lead(&mut parts, flat);
        }
        let mut geometry: Vec<[f64; 2]> = join(parts, &cuts)
            .into_iter()
            .map(|p| [p[0] / (M_PER_DEG_LON * lat), p[1] / M_PER_DEG_LAT])
            .collect();
        geometry.dedup();
        LanePath {
            traversals,
            geometry,
            changes,
            conflicts,
        }
    }
}

/// The usual turn can cut across the first divider when another road
/// meets the ring within a few metres. Finish the turn on that first arc.
fn ring_entry(
    approach: &[[f64; 2]],
    ring: &mut Vec<[f64; 2]>,
    two_way: bool,
    turn: f64,
) -> Option<[f64; 2]> {
    let len = streets::length(ring);
    if len <= 1. || len >= turn_cut(turn) {
        return None;
    }
    let end = *approach.last()?;
    // Where the two lane centres already meet, round the corner without
    // skipping the first arc. Keep the usual blend for a lateral shift.
    if (ring[0][0] - end[0]).hypot(ring[0][1] - end[1]) < 0.05 {
        return Some([JOIN_M, len]);
    }
    // A wide two-way road meets the ring at its centre line. The outer
    // approach lane can already be alongside a later point on the ring.
    // Start there so the curve never doubles back towards the centre line.
    if !two_way {
        return None;
    }
    let (_, along, _) = streets::project(ring, end);
    let at = along.min(len - 1.);
    if at <= 1. {
        return None;
    }
    let start = streets::sample(ring, at).0;
    let k = cumulative(ring).partition_point(|&s| s <= at);
    ring.drain(..k - 1);
    ring[0] = start;
    Some([JOIN_M, len - at])
}

/// A slip road on the route, and the lane rustile draws for it beside the motorway.
struct SlipLane {
    /// The slip road's traversal. The motorway is before it on an exit, else after it.
    link: usize,
    exit: bool,
    /// The added lane on the motorway's traversal: its offset to the right of travel, and
    /// how far it reaches from the slip road. `None` where the lane is on the map or absent.
    lane: Option<(f64, f64)>,
    beside: Option<Aside>,
}

/// Rustile samples the carriageway tangent at the cut on the road axis, in metres.
/// Extend that tangent back through the portion the cubic replaces. Measuring along
/// the offset lane instead can put the cut on the wrong side of a bend.
/// Return the joint that needs a shorter turn to clear this curve.
fn median_tangent(
    parts: &mut [Vec<[f64; 2]>],
    offsets: &[[f64; 3]],
    route: &Route,
    streets: &Streets<'_>,
    start: usize,
    outgoing: bool,
    cut: f64,
) -> Option<usize> {
    let mut run = 0.;
    let mut i = start;
    let offset = offsets[start][0];
    let mut inside: Vec<(usize, usize, f64)> = Vec::new();
    // A footway can split the taper into several traversals.
    // Compare their offsets at the precision of the reported lanes.
    let spans_crossing = streets::length(&parts[start]) < cut;
    let tolerance = if spans_crossing { 0.005_001 } else { 0.001 };
    loop {
        if offsets[i].iter().any(|d| (d - offset).abs() > tolerance) {
            return None;
        }
        let line = &parts[i];
        let index = |k: usize| if outgoing { k } else { line.len() - 1 - k };
        for k in 1..line.len() {
            let [p, q] = [k - 1, k].map(|j| line[index(j)]);
            let d = [q[0] - p[0], q[1] - p[1]];
            let len = d[0].hypot(d[1]);
            if run + len >= cut && len > 0. {
                // Keep room for a turn at the far end of a short carriageway.
                // Its rounding can reach back into the median curve.
                let rest = if outgoing {
                    &line[k..]
                } else {
                    &line[..=index(k)]
                };
                let room = run + len - cut + streets::length(rest);
                let next = if outgoing { i + 1 } else { i.wrapping_sub(1) };
                let mut short_turn = None;
                if let Some(other) = route.trace.get(next) {
                    let here = route.trace[i].arc;
                    let (a, b) = if outgoing {
                        (here, other.arc)
                    } else {
                        (other.arc, here)
                    };
                    let graph = streets.graph();
                    let turn = signed(graph.departure(b) - graph.arrival(a));
                    // On the inside of a turn the offset lines meet before the vertex.
                    let inset = (offset * (turn.to_radians() / 2.).tan()).max(0.);
                    // A long turn here cuts across the inside curb. Keep the
                    // median tangent if a compact turn still fits beyond it.
                    if turn.abs() > 35. && room - inset < turn_cut(turn.abs()) {
                        if room - inset < JOIN_M {
                            return None;
                        }
                        short_turn = Some(i.min(next));
                    }
                }
                for (idx, j, s) in inside {
                    parts[idx][j] = [0, 1].map(|v| p[v] + d[v] * ((s - run) / len));
                }
                return short_turn;
            }
            inside.push((i, index(k - 1), run));
            run += len;
        }
        // A path can split the routing graph at a bend that rustile draws through.
        let next = if outgoing { i + 1 } else { i.wrapping_sub(1) };
        let t = route.trace.get(next)?;
        let here = &route.trace[i];
        let (from, to) = streets.graph().segment(here.arc).ends(here.reverse);
        if t.span.way != here.span.way
            || t.reverse != here.reverse
            || line.len() < 2
            || !streets.passes(if outgoing { to } else { from })
        {
            return None;
        }
        inside.push((i, index(line.len() - 1), run));
        i = next;
    }
}

/// A road of one lane that leaves or joins another at its side. Its first metres run in a lane
/// of that road, until its own line is that far out.
struct Aside {
    /// Its traversal. The other road is before it on an exit, else after it.
    link: usize,
    exit: bool,
    /// The other road past the vertex, away from it.
    main: Vec<[f64; 2]>,
    /// The lane's distance to the right of `main`.
    lane: f64,
    /// How far its road is followed until it is clear of the other one.
    reach: f64,
}

impl Aside {
    /// Move the drawn lines of its road into that lane. Footways cut the road into several
    /// traversals, and its own line can get far enough out on a later one.
    fn lead(&self, parts: &mut [Vec<[f64; 2]>], flat: impl Fn([f64; 2]) -> [f64; 2]) {
        let mut main: Vec<[f64; 2]> = self.main.iter().copied().map(flat).collect();
        // The other road can end before this one is clear of it. Its lane goes on as it was.
        let (end, d) = streets::sample(&main, f64::INFINITY);
        main.push([0, 1].map(|i| end[i] + d[i] * self.reach));
        let mut moved = Vec::new();
        let mut run = 0.;
        let mut at = Some(self.link);
        while let Some(i) = at.filter(|&i| i < parts.len() && run < self.reach) {
            let mut line = parts[i].clone();
            if !self.exit {
                line.reverse();
            }
            run += streets::length(&line);
            line = densify(&line, f64::INFINITY, f64::INFINITY, CHANGE_SAMPLE_M);
            let clear = streets::beside(&mut line, &main, self.lane);
            if !self.exit {
                line.reverse();
            }
            moved.push((i, line));
            if clear {
                for (i, line) in moved {
                    parts[i] = line;
                }
                return;
            }
            at = if self.exit {
                Some(i + 1)
            } else {
                i.checked_sub(1)
            };
        }
    }
}

fn slip_lanes(streets: &mut Streets<'_>, route: &Route) -> Vec<SlipLane> {
    let graph = streets.graph();
    let is_link = |arc: ArcId| {
        graph
            .facts(arc.segment())
            .and_then(|f| f.get("highway"))
            .is_some_and(|h| h.ends_with("_link"))
    };
    let mut out = Vec::new();
    for (i, pair) in route.trace.windows(2).enumerate() {
        let (a, b) = (pair[0].arc, pair[1].arc);
        let exit = is_link(b);
        if is_link(a) == exit {
            continue;
        }
        let (link, main) = if exit { (b, a) } else { (a, b) };
        let vertex = graph.segment(a).ends(a.reverse()).1;
        let Some(slip) = streets
            .slip(vertex)
            .filter(|s| s.link == link.segment() && s.lane.0 == main.segment())
        else {
            continue;
        };
        let lane = streets.extras(slip.lane.0)[slip.lane.1].map(|e| {
            let offset = if main.reverse() { -e.offset } else { e.offset };
            (offset, e.length)
        });
        let link = i + usize::from(exit);
        let beside = streets.extras(slip.through.0)[slip.through.1].map(|e| {
            let shape = graph.shape(slip.through.0).iter();
            let mut main: Vec<_> = shape.map(|c| c.position()).collect();
            let mut lane = e.offset;
            if slip.through.1 == 1 {
                main.reverse();
                lane = -lane;
            }
            Aside {
                link,
                exit,
                main,
                lane,
                reach: 2. * streets::SLIP_LANE,
            }
        });
        out.push(SlipLane {
            link,
            exit,
            lane,
            beside,
        });
    }
    out
}

/// Pieces shorter than this whose strip jumps out and back are drawn in line.
const SPIKE_MM: u32 = 12_000;
const SPIKE_SAME_M: f64 = 0.5;
const SPIKE_JUMP_M: f64 = 1.;

const M_PER_DEG_LAT: f64 = 110_540.;
const M_PER_DEG_LON: f64 = 111_320.;

/// Offset a polyline in local metres to the right by `from` metres at its start, easing to
/// `to` metres over [`CHANGE_DRAW_M`], and from `to` to `end` over the same distance before
/// its end. `holds` says how far from the start the first change is over, and how far from
/// the end the second one begins.
fn offset_line(xy: &[[f64; 2]], from: f64, to: f64, end: f64, holds: [f64; 2]) -> Vec<[f64; 2]> {
    if xy.len() < 2 {
        return xy.to_vec();
    }
    let total = cumulative(xy).last().copied().unwrap_or(0.);
    // One added lane from an entry to the next exit: stay in it.
    let to = if (from - end).abs() < 0.01 && holds[0] + holds[1] > total {
        from
    } else {
        to
    };
    let (starts, ends) = ((from - to).abs() > 1e-3, (end - to).abs() > 1e-3);
    let share = if starts && ends { 0.4 } else { 0.8 };
    let ease = CHANGE_DRAW_M.min(total * share).max(1e-9);
    // Where the first change is over and where the second one begins.
    let over = holds[0].min(total * share).max(ease);
    let begins = total - holds[1].min(total * share).max(ease);
    // Sample the changes densely so their curves survive sparse OSM vertices.
    let owned;
    let xy = if starts || ends {
        owned = densify(
            xy,
            if starts { over } else { 0. },
            if ends { begins } else { f64::INFINITY },
            CHANGE_SAMPLE_M,
        );
        &owned[..]
    } else {
        xy
    };
    let along = cumulative(xy);
    let smooth = |t: f64| t * t * (3. - 2. * t);
    let normal = |a: [f64; 2], b: [f64; 2]| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = dx.hypot(dy).max(1e-9);
        // Right of travel.
        [dy / len, -dx / len]
    };
    (0..xy.len())
        .map(|k| {
            let n = if k == 0 {
                normal(xy[0], xy[1])
            } else if k == xy.len() - 1 {
                normal(xy[k - 1], xy[k])
            } else {
                let (a, b) = (normal(xy[k - 1], xy[k]), normal(xy[k], xy[k + 1]));
                let m = [a[0] + b[0], a[1] + b[1]];
                let len = m[0].hypot(m[1]);
                if len < 1e-6 {
                    a
                } else {
                    // Miter along the bisector, limited so hairpins do not spike.
                    let unit = [m[0] / len, m[1] / len];
                    let scale = 1. / (unit[0] * a[0] + unit[1] * a[1]).max(0.5);
                    [unit[0] * scale, unit[1] * scale]
                }
            };
            // Smoothstep: a cubic with flat ends, so the change leaves and joins each lane
            // parallel to it.
            let t = ((along[k] - (over - ease)) / ease).clamp(0., 1.);
            let u = ((along[k] - begins) / ease).clamp(0., 1.);
            let d = from + (to - from) * smooth(t) + (end - to) * smooth(u);
            [xy[k][0] + n[0] * d, xy[k][1] + n[1] * d]
        })
        .collect()
}

/// Extra vertices every `step` metres over the first `until` metres and from `after`
/// metres on.
fn densify(xy: &[[f64; 2]], until: f64, after: f64, step: f64) -> Vec<[f64; 2]> {
    let mut out = vec![xy[0]];
    let mut run = 0.;
    for w in xy.windows(2) {
        let len = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        let dense = run < until || run + len > after;
        if dense && len > step {
            let parts = (len / step).ceil() as usize;
            for s in 1..parts {
                let t = (s as f64 * step / len).min(1.);
                out.push([
                    w[0][0] + (w[1][0] - w[0][0]) * t,
                    w[0][1] + (w[1][1] - w[0][1]) * t,
                ]);
            }
        }
        out.push(w[1]);
        run += len;
    }
    out
}

fn cumulative(xy: &[[f64; 2]]) -> Vec<f64> {
    let mut along = vec![0.; xy.len()];
    for k in 1..xy.len() {
        along[k] = along[k - 1] + (xy[k][0] - xy[k - 1][0]).hypot(xy[k][1] - xy[k - 1][1]);
    }
    along
}

/// A junction in the drawn line: the last point before it, the bend there in degrees, and the
/// cuts before and after it where the drawn lanes set them.
type Joint = (usize, f64, Option<[f64; 2]>);

/// A short turn must not expose a sharp bend previously inside the curve.
/// Walk across the splits at footways, using local metres.
fn straight_approach<'a>(mut points: impl Iterator<Item = &'a [f64; 2]>, mut reach: f64) -> bool {
    let Some(mut p) = points.next() else {
        return false;
    };
    let mut initial = None;
    for q in points {
        let d = [q[0] - p[0], q[1] - p[1]];
        p = q;
        let len = d[0].hypot(d[1]);
        if len < 0.01 {
            continue;
        }
        let u = d.map(|x| x / len);
        let v = initial.get_or_insert(u);
        if u[0] * v[0] + u[1] * v[1] < JOIN_BEND_DEG.to_radians().cos() {
            return false;
        }
        reach -= len;
        if reach <= 0. {
            return true;
        }
    }
    false
}

/// Metres used to round a turn of this many degrees on either side.
fn turn_cut(bend: f64) -> f64 {
    (JOIN_M * (1. + bend.min(150.) / 90.)).min(JOIN_MAX_M)
}

/// Where the curve at each joint starts and ends along the line, which is `total` metres long.
/// `spans` has the end of the strip before each joint and the start of the one after it.
fn curves(joints: &[Joint], spans: &[(f64, f64)], total: f64) -> Vec<Option<(f64, f64)>> {
    // A small bend split by a footway leaves a gap between the offset
    // endpoints even when the lane continues. Let the taper span it.
    let bends = |j: usize, taper_angle: f64| {
        let gap = spans[j].1 - spans[j].0;
        joints[j].2.is_none()
            && (gap < 0.05 || (taper_angle < 5. && joints[j].1 < 5. && gap < 0.25))
    };
    let mut curves: Vec<Option<(f64, f64)>> = vec![None; joints.len()];
    let mut previous = 0.;
    let mut upcoming = (0..joints.len())
        .filter(|&j| joints[j].2.is_some())
        .peekable();
    for tapers in [true, false] {
        for (j, &(_, bend, cut)) in joints.iter().enumerate() {
            if cut.is_some() != tapers {
                continue;
            }
            let round = turn_cut(bend);
            // Even without a step the two lines can miss each other by a little.
            let want = cut.map_or([round; 2], |c| c.map(|c| c.max(1.)));
            let (s0, s1) = spans[j];
            let blocks = |&k: &usize| !tapers || !bends(k, bend);
            let before = (0..j).rev().find(blocks).map_or(s0, |k| match curves[k] {
                Some((_, to)) if !tapers && joints[k].2.is_some() => s0 - to,
                _ => (s0 - spans[k].1) / 2.,
            });
            let after =
                (j + 1..joints.len())
                    .find(blocks)
                    .map_or(total - s1, |k| match curves[k] {
                        Some((from, _)) if !tapers && joints[k].2.is_some() => from - s1,
                        _ => (spans[k].0 - s1) / 2.,
                    });
            let (mut before, mut after) = (before, after);
            if !tapers {
                // A taper can span several bends. Only round the portions
                // left between consecutive tapers.
                while let Some(k) = upcoming.next_if(|&k| k < j) {
                    if let Some((_, end)) = curves[k] {
                        previous = end;
                    }
                }
                before = before.min(s0 - previous);
                if let Some(&k) = upcoming.peek()
                    && let Some((start, _)) = curves[k]
                {
                    after = after.min(start - s1);
                }
                if before < 0. || after < 0. {
                    continue;
                }
            }
            let from = s0 - want[0].min(before.max(0.));
            let to = s1 + want[1].min(after.max(0.));
            curves[j] = Some((from, to));
        }
    }
    curves
}

/// Concatenate offset traversals. Where one strip's end does not meet the next one's start,
/// or the two meet at a bend (a turn, a lane shift across a junction, a one-way
/// carriageway joining a two-way way), cut the line back on both sides and bridge the gap
/// with a cubic Bézier whose handles follow the line, so it leaves one strip and joins the
/// next tangentially. The cut grows with the bend (an offset strip overshoots the inside of
/// a corner), may run across short traversals and stops halfway to the neighbouring curve,
/// so the line cannot fold back on itself. `cuts` gives the cut after a traversal where the
/// drawn lanes set it.
fn join(parts: Vec<Vec<[f64; 2]>>, cuts: &[Option<[f64; 2]>]) -> Vec<[f64; 2]> {
    let unit = |a: [f64; 2], b: [f64; 2]| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = dx.hypot(dy).max(1e-9);
        [dx / len, dy / len]
    };
    // The whole line, and each junction as (index of the last point before it, bend).
    let mut pts: Vec<[f64; 2]> = Vec::new();
    let mut joints: Vec<Joint> = Vec::new();
    for (i, part) in parts.into_iter().enumerate().filter(|p| p.1.len() >= 2) {
        if pts.len() >= 2 {
            let (end, start) = (pts[pts.len() - 1], part[0]);
            let (din, dout) = (unit(pts[pts.len() - 2], end), unit(start, part[1]));
            let bend = (din[0] * dout[1] - din[1] * dout[0])
                .atan2(din[0] * dout[0] + din[1] * dout[1])
                .to_degrees()
                .abs();
            let gap = [start[0] - end[0], start[1] - end[1]];
            let length = gap[0].hypot(gap[1]);
            if length >= 0.05 || bend >= JOIN_BEND_DEG {
                let cut = i
                    .checked_sub(1)
                    .and_then(|i| cuts.get(i).copied().flatten());
                joints.push((pts.len() - 1, bend, cut));
            } else if gap[0] * din[0] + gap[1] * din[1] < -0.5 * length {
                // A tiny overlap at a graph split would draw a backwards
                // step between the two nearly coincident lane endpoints.
                pts.extend_from_slice(&part[1..]);
                continue;
            }
        }
        pts.extend(part);
    }
    if joints.is_empty() {
        return pts;
    }
    let along = cumulative(&pts);
    let total = along[along.len() - 1];
    let at = |s: f64| -> ([f64; 2], [f64; 2]) {
        let k = along.partition_point(|&a| a <= s).clamp(1, pts.len() - 1);
        let span = (along[k] - along[k - 1]).max(1e-9);
        let t = ((s - along[k - 1]) / span).clamp(0., 1.);
        let (a, b) = (pts[k - 1], pts[k]);
        (
            [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t],
            unit(a, b),
        )
    };
    // Each curve as an interval along the line: [junction end - back, junction start + ahead].
    let spans: Vec<(f64, f64)> = joints
        .iter()
        .map(|&(k, ..)| (along[k], along[(k + 1).min(pts.len() - 1)]))
        .collect();
    let curves = curves(&joints, &spans, total);
    let mut out = Vec::with_capacity(pts.len() + joints.len() * JOIN_STEPS);
    let mut k = 0;
    for (curve, &(.., cut)) in curves.iter().zip(&joints) {
        let &Some((from, to)) = curve else {
            continue;
        };
        while k < pts.len() && along[k] < from {
            out.push(pts[k]);
            k += 1;
        }
        let ((a, ta), (b, tb)) = (at(from), at(to));
        let reach = if cut.is_some() { TAPER_HANDLE } else { 1. / 3. };
        let h = (b[0] - a[0]).hypot(b[1] - a[1]) * reach;
        let (c1, c2) = (
            [a[0] + ta[0] * h, a[1] + ta[1] * h],
            [b[0] - tb[0] * h, b[1] - tb[1] * h],
        );
        for s in 0..=JOIN_STEPS {
            let t = s as f64 / JOIN_STEPS as f64;
            let u = 1. - t;
            let w = [u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t];
            out.push([
                w[0] * a[0] + w[1] * c1[0] + w[2] * c2[0] + w[3] * b[0],
                w[0] * a[1] + w[1] * c1[1] + w[2] * c2[1] + w[3] * b[1],
            ]);
        }
        while k < pts.len() && along[k] <= to {
            k += 1;
        }
    }
    out.extend(&pts[k..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widening_taper_spans_small_bends_at_a_crossing() {
        // Two short graph segments before the extra lane on Avram Iancu.
        // Their offset ends miss by centimetres. Neither needs its own curve.
        let joints = [(1, 2.1, None), (3, 2.5, None), (5, 0.1, Some([6.5; 2]))];
        let spans = [(10., 10.12), (14.95, 15.09), (16., 17.625)];
        assert_eq!(
            curves(&joints, &spans, 40.),
            vec![None, None, Some((9.5, 24.125))]
        );

        // At a fork the bend marks where the branch turns away.
        let mut fork = joints;
        fork[2].1 = 8.;
        assert!(curves(&fork, &spans, 40.)[2].unwrap().0 > 15.);
    }

    #[test]
    fn small_overlap_at_a_split_does_not_reverse_the_driving_line() {
        let line = join(
            vec![vec![[0., 0.], [8., 0.]], vec![[7.97, 0.], [18., 0.]]],
            &[],
        );
        assert!(line.windows(2).all(|w| w[0][0] < w[1][0]));
    }

    #[test]
    fn join_bridges_a_lane_shift_without_folding_back() {
        // Heading east 1.6 m left of the line, then after a bend 1.6 m right of it.
        let a = offset_line(&[[0., 0.], [30., 0.]], -1.6, -1.6, -1.6, [CHANGE_DRAW_M; 2]);
        let b = offset_line(&[[30., 0.], [50., 10.]], 1.6, 1.6, 1.6, [CHANGE_DRAW_M; 2]);
        let line = join(vec![a, b], &[]);
        assert!(
            line.windows(2).all(|w| w[1][0] >= w[0][0] - 1e-9),
            "{line:?}"
        );
        // The shift is spread over a curve, not a jump at the junction.
        let bridge: Vec<_> = line.iter().filter(|p| p[0] > 22. && p[0] < 38.).collect();
        assert!(bridge.len() >= JOIN_STEPS - 1, "{line:?}");
        assert!(
            bridge.windows(2).all(|w| (w[1][1] - w[0][1]).abs() < 0.75),
            "{line:?}"
        );
        // Meeting ends are left alone.
        let c = offset_line(&[[0., 0.], [10., 0.]], 1., 1., 1., [CHANGE_DRAW_M; 2]);
        let d = offset_line(&[[10., 0.], [20., 0.]], 1., 1., 1., [CHANGE_DRAW_M; 2]);
        assert_eq!(
            join(vec![c, d], &[]),
            vec![[0., -1.], [10., -1.], [10., -1.], [20., -1.]]
        );
    }
}
