//! Lane selection along a fixed route, and the route drawn in its lane.
//!
//! The road route is chosen first and never changes here: `turn:lanes` is evidence for which
//! lane to use, not a permission. Each traversal gets the travel strips this mode can use
//! from the rustile-compatible [`CrossSection`]. A Viterbi pass picks one strip per
//! traversal, minimising lane changes, late changes before a junction and lanes whose
//! arrows do not serve the routed movement. A movement no lane's arrows serve keeps every
//! lane open: the route's legality comes from restrictions, so the tags are presumed wrong.

use serde::Serialize;

use crate::guidance::{modifier, signed, tiers};
use crate::section::{CrossSection, Direction, Strip};
use crate::{ArcId, Mode, Policy, Route};

/// Lanes whose arrows do not serve the routed movement. High, but finite: tags can be wrong.
const WRONG_ARROW: f64 = 8.;
const CHANGE: f64 = 1.;
/// A change needs this much road; shorter traversals pay extra per change.
const CHANGE_ROOM_MM: u64 = 30_000;
const LATE_CHANGE: f64 = 2.;
/// Car keeps right except to pass or turn; a bike on the carriageway keeps far right.
const KEEP_RIGHT: [f64; 3] = [0.05, 1., 0.];
/// Per lane away from the side of an untagged left or right turn.
const SIDE: f64 = 3.;
/// Per lane away from the roundabout lane for the remaining sweep, per traversal.
const RING_LANE: f64 = 2.;
/// Lateral distance over which a drawn lane change is spread.
const CHANGE_DRAW_M: f64 = 25.;
/// Cut back on each side of a junction whose drawn ends do not meet, replaced by a curve.
const JOIN_M: f64 = 6.;
const JOIN_STEPS: usize = 8;

/// The lane to hold on each ring traversal: the further round, the further in. The sweep
/// from entry to exit (right-hand traffic) picks the lane counted from the outside,
/// `ceil(sweep / 360 * lanes)`, held for the whole pass; the exit junction then joins it to
/// the exit road. `None` off rings and on a ring the route never leaves.
fn ring_targets(
    graph: &crate::Graph,
    route: &Route,
    ring: &[bool],
    lanes: impl Fn(usize) -> usize,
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
                let from_outside = ((sweep / 360. * width as f64).ceil() as usize).clamp(1, width);
                *slot = Some(width - from_outside);
            }
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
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
}

struct Options {
    section: Option<CrossSection>,
    lanes: Vec<Candidate>,
    tagged: bool,
}

fn tagged(facts: &crate::access::Facts) -> bool {
    facts
        .keys()
        .any(|k| k == "lanes" || k.starts_with("lanes:") || k.starts_with("turn:lanes"))
}

impl Policy<'_> {
    fn lane_options(&self, arc: ArcId) -> Options {
        let graph = self.graph;
        let Some(facts) = graph.facts(arc.segment()) else {
            return Options {
                section: None,
                lanes: vec![],
                tagged: false,
            };
        };
        let section = CrossSection::read(facts);
        let mut lanes = Vec::new();
        if let Some(s) = &section {
            let dir = if arc.reverse() {
                Direction::Backward
            } else {
                Direction::Forward
            };
            let mine = |d: Direction| d == dir || d == Direction::Both;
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
                    let mut walk = pick(&|k| matches!(k, Strip::Sidewalk | Strip::Path));
                    // Either sidewalk will do; draw the one on the right.
                    walk.drain(..walk.len().saturating_sub(1));
                    walk
                }
            };
        }
        Options {
            section,
            lanes,
            tagged: tagged(facts),
        }
    }

    /// Choose a strip for every traversal of a route found by this policy.
    #[allow(clippy::too_many_lines)] // One Viterbi pass plus geometry; splitting hides the flow.
    pub fn lane_path(&self, route: &Route) -> LanePath {
        let graph = self.graph;
        let n = route.trace.len();
        let options: Vec<Options> = route
            .trace
            .iter()
            .map(|t| self.lane_options(t.arc))
            .collect();
        let width = |i: usize| options[i].lanes.len().max(1);
        let keep_right = KEEP_RIGHT[self.mode as usize];
        let prefer = |i: usize, j: usize| {
            let lanes = &options[i].lanes;
            if lanes.is_empty() {
                return 0.;
            }
            let on_carriageway = matches!(lanes[j].kind, Strip::Driving(_));
            if self.mode == Mode::Car || on_carriageway {
                (lanes.len() - 1 - j) as f64 * keep_right
            } else {
                0.
            }
        };
        let ring: Vec<bool> = route
            .trace
            .iter()
            .map(|t| graph.roundabout(t.arc))
            .collect();
        // First traversal after the ring that traversal i is on or about to enter.
        let ring_exit = |i: usize| (i + 1..n).find(|&k| !ring[k]);
        let ring_lane = ring_targets(graph, route, &ring, |i| options[i].lanes.len());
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
                let toward = if !ring[i] && ring[i + 1] {
                    ring_exit(i + 1).map_or(b, |e| route.trace[e].arc)
                } else {
                    b
                };
                let movement = modifier(signed(graph.departure(toward) - graph.arrival(a)));
                let lanes = &options[i].lanes;
                if lanes.iter().all(|l| l.turn.is_none()) {
                    // Untagged: turn from the side you turn to, unless entering or leaving a ring.
                    if !ring[i] && !ring[i + 1] {
                        let last = lanes.len().saturating_sub(1);
                        for (j, c) in cost.iter_mut().enumerate().take(lanes.len()) {
                            *c = SIDE
                                * match movement {
                                    "right" | "sharp right" => (last - j) as f64,
                                    "left" | "sharp left" | "uturn" => j as f64,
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
                match tiers(movement)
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
        // Natural lane on traversal i + 1 when leaving traversal i in lane j.
        let entry = |i: usize, j: usize| -> usize {
            let (from, to) = (width(i), width(i + 1));
            if from == to {
                return j;
            }
            let angle =
                signed(graph.departure(route.trace[i + 1].arc) - graph.arrival(route.trace[i].arc));
            if angle > 30. {
                (to - 1).saturating_sub(from - 1 - j)
            } else if angle < -30. {
                j.min(to - 1)
            } else if from == 1 {
                to - 1
            } else {
                ((j as f64) * (to - 1) as f64 / (from - 1) as f64).round() as usize
            }
        };
        let changes_cost = |i: usize, natural: usize, j: usize| {
            let k = natural.abs_diff(j) as f64;
            let t = &route.trace[i];
            let room = u64::from(t.start_mm.abs_diff(t.end_mm));
            k * CHANGE
                + if room < CHANGE_ROOM_MM {
                    k * LATE_CHANGE
                } else {
                    0.
                }
        };
        // Viterbi over traversals.
        let mut best: Vec<Vec<f64>> = vec![
            (0..width(0))
                .map(|j| {
                    prefer(0, j) + ring_lane[0].map_or(0., |t| RING_LANE * t.abs_diff(j) as f64)
                })
                .collect(),
        ];
        let mut back: Vec<Vec<usize>> = vec![vec![0; width(0)]];
        for i in 0..n.saturating_sub(1) {
            let mut row = vec![f64::INFINITY; width(i + 1)];
            let mut from = vec![0; width(i + 1)];
            for (j, &score) in best[i].iter().enumerate() {
                let leave = score + arrows[i][j];
                let natural = entry(i, j);
                for (k, slot) in row.iter_mut().enumerate() {
                    let ring_cost =
                        ring_lane[i + 1].map_or(0., |t| RING_LANE * t.abs_diff(k) as f64);
                    let c = leave + changes_cost(i + 1, natural, k) + prefer(i + 1, k) + ring_cost;
                    if c < *slot {
                        *slot = c;
                        from[k] = j;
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
                changes += entry(i, chosen[i]).abs_diff(chosen[i + 1]);
            }
        }
        // Offset each traversal's geometry (a change eases in over the first metres), then
        // round off the junctions where neighbouring strips do not meet.
        let lat = route
            .geometry
            .first()
            .map_or(0., |p| p[1].to_radians().cos());
        let mut parts = Vec::with_capacity(n);
        for i in 0..n {
            let start = if i == 0 { 0 } else { route.ends[i - 1] };
            let points = &route.geometry[start..=route.ends[i].min(route.geometry.len() - 1)];
            let to = traversals[i].offset_m;
            let from = if i > 0 && !options[i].lanes.is_empty() {
                options[i]
                    .lanes
                    .get(entry(i - 1, chosen[i - 1]))
                    .map_or(to, |c| c.offset)
            } else {
                to
            };
            let xy: Vec<[f64; 2]> = points
                .iter()
                .map(|p| [p[0] * M_PER_DEG_LON * lat, p[1] * M_PER_DEG_LAT])
                .collect();
            parts.push(offset_line(&xy, from, to));
        }
        let mut geometry: Vec<[f64; 2]> = join(parts)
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

const M_PER_DEG_LAT: f64 = 110_540.;
const M_PER_DEG_LON: f64 = 111_320.;

/// Offset a polyline in local metres to the right by `from` metres at its start, easing to
/// `to` metres over [`CHANGE_DRAW_M`].
fn offset_line(xy: &[[f64; 2]], from: f64, to: f64) -> Vec<[f64; 2]> {
    if xy.len() < 2 {
        return xy.to_vec();
    }
    let along = cumulative(xy);
    let normal = |a: [f64; 2], b: [f64; 2]| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = dx.hypot(dy).max(1e-9);
        // Right of travel.
        [dy / len, -dx / len]
    };
    let ease = CHANGE_DRAW_M.min(along[along.len() - 1] / 2.).max(1e-9);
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
            let t = (along[k] / ease).min(1.);
            let d = from + (to - from) * t;
            [xy[k][0] + n[0] * d, xy[k][1] + n[1] * d]
        })
        .collect()
}

fn cumulative(xy: &[[f64; 2]]) -> Vec<f64> {
    let mut along = vec![0.; xy.len()];
    for k in 1..xy.len() {
        along[k] = along[k - 1] + (xy[k][0] - xy[k - 1][0]).hypot(xy[k][1] - xy[k - 1][1]);
    }
    along
}

/// The point `d` metres along a polyline, and the index of the first vertex after it.
fn cut(xy: &[[f64; 2]], d: f64) -> ([f64; 2], usize) {
    let along = cumulative(xy);
    let k = along.partition_point(|&a| a <= d).clamp(1, xy.len() - 1);
    let span = (along[k] - along[k - 1]).max(1e-9);
    let t = ((d - along[k - 1]) / span).clamp(0., 1.);
    let (a, b) = (xy[k - 1], xy[k]);
    ([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t], k)
}

/// Concatenate offset traversals. Where one strip's end does not meet the next one's start
/// (a lane shift across a junction, or a bend between offset lines), cut both back by up to
/// [`JOIN_M`] and bridge them with a quadratic curve through the middle of the gap, so the
/// line cannot fold back on itself.
fn join(parts: Vec<Vec<[f64; 2]>>) -> Vec<[f64; 2]> {
    let mut out: Vec<[f64; 2]> = Vec::new();
    // Length of the last part still in `out`, so a cut never reaches into an earlier one.
    let mut last_len = 0.;
    for part in parts.into_iter().filter(|p| !p.is_empty()) {
        let len = cumulative(&part).last().copied().unwrap_or(0.);
        let Some(&end) = out.last() else {
            out.extend(&part);
            last_len = len;
            continue;
        };
        let start = part[0];
        if (end[0] - start[0]).hypot(end[1] - start[1]) < 0.05 || part.len() < 2 || out.len() < 2 {
            out.extend(&part);
            last_len = len;
            continue;
        }
        // Cut the tail of `out`.
        let back = JOIN_M.min(0.4 * last_len);
        let mut run = 0.;
        let mut a = out[0];
        while out.len() >= 2 {
            let (p, q) = (out[out.len() - 1], out[out.len() - 2]);
            let step = (p[0] - q[0]).hypot(p[1] - q[1]);
            if run + step >= back {
                let t = ((back - run) / step.max(1e-9)).clamp(0., 1.);
                a = [p[0] + (q[0] - p[0]) * t, p[1] + (q[1] - p[1]) * t];
                out.pop();
                break;
            }
            run += step;
            out.pop();
        }
        out.push(a);
        // Cut the head of the part.
        let ahead = JOIN_M.min(0.4 * len);
        let (b, k) = cut(&part, ahead);
        let control = [end[0].midpoint(start[0]), end[1].midpoint(start[1])];
        for s in 1..JOIN_STEPS {
            let t = s as f64 / JOIN_STEPS as f64;
            let (u, v, w) = ((1. - t) * (1. - t), 2. * t * (1. - t), t * t);
            out.push([
                u * a[0] + v * control[0] + w * b[0],
                u * a[1] + v * control[1] + w * b[1],
            ]);
        }
        out.push(b);
        out.extend(&part[k..]);
        last_len = len - ahead;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_bridges_a_lane_shift_without_folding_back() {
        // Heading east 1.6 m left of the line, then after a bend 1.6 m right of it.
        let a = offset_line(&[[0., 0.], [30., 0.]], -1.6, -1.6);
        let b = offset_line(&[[30., 0.], [50., 10.]], 1.6, 1.6);
        let line = join(vec![a, b]);
        assert!(
            line.windows(2).all(|w| w[1][0] >= w[0][0] - 1e-9),
            "{line:?}"
        );
        // The shift is spread over a curve, not a jump at the junction.
        let bridge: Vec<_> = line.iter().filter(|p| p[0] > 24. && p[0] < 37.).collect();
        assert!(bridge.len() >= JOIN_STEPS - 1, "{line:?}");
        assert!(
            bridge.windows(2).all(|w| (w[1][1] - w[0][1]).abs() < 0.5),
            "{line:?}"
        );
        // Meeting ends are left alone.
        let c = offset_line(&[[0., 0.], [10., 0.]], 1., 1.);
        let d = offset_line(&[[10., 0.], [20., 0.]], 1., 1.);
        assert_eq!(
            join(vec![c, d]),
            vec![[0., -1.], [10., -1.], [10., -1.], [20., -1.]]
        );
    }
}
