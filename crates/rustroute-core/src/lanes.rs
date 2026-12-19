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
/// Lateral distance over which a drawn lane change is spread.
const CHANGE_DRAW_M: f64 = 25.;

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
        let mut conflicts = 0;
        // Arrow penalty for leaving traversal i in lane j, at junction i.
        let arrows: Vec<Vec<f64>> = (0..n)
            .map(|i| {
                let mut cost = vec![0.; width(i)];
                if i + 1 == n || self.mode != Mode::Car {
                    return cost;
                }
                let (a, b) = (route.trace[i].arc, route.trace[i + 1].arc);
                let movement = modifier(signed(graph.departure(b) - graph.arrival(a)));
                let lanes = &options[i].lanes;
                if lanes.iter().all(|l| l.turn.is_none()) {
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
        let mut best: Vec<Vec<f64>> = vec![(0..width(0)).map(|j| prefer(0, j)).collect()];
        let mut back: Vec<Vec<usize>> = vec![vec![0; width(0)]];
        for i in 0..n.saturating_sub(1) {
            let mut row = vec![f64::INFINITY; width(i + 1)];
            let mut from = vec![0; width(i + 1)];
            for (j, &score) in best[i].iter().enumerate() {
                let leave = score + arrows[i][j];
                let natural = entry(i, j);
                for (k, slot) in row.iter_mut().enumerate() {
                    let c = leave + changes_cost(i + 1, natural, k) + prefer(i + 1, k);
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
        // Offset each traversal's geometry; a change eases in over the first metres.
        let mut geometry = Vec::with_capacity(route.geometry.len());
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
            geometry.extend(offset_line(points, from, to));
        }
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

/// Offset a polyline to the right by `from` metres at its start, easing to `to` metres
/// over [`CHANGE_DRAW_M`].
fn offset_line(points: &[[f64; 2]], from: f64, to: f64) -> Vec<[f64; 2]> {
    if points.len() < 2 {
        return points.to_vec();
    }
    let lat = points[0][1].to_radians().cos();
    let xy: Vec<[f64; 2]> = points
        .iter()
        .map(|p| [p[0] * M_PER_DEG_LON * lat, p[1] * M_PER_DEG_LAT])
        .collect();
    let mut along = vec![0.; xy.len()];
    for k in 1..xy.len() {
        along[k] = along[k - 1] + (xy[k][0] - xy[k - 1][0]).hypot(xy[k][1] - xy[k - 1][1]);
    }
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
            let p = [xy[k][0] + n[0] * d, xy[k][1] + n[1] * d];
            [p[0] / (M_PER_DEG_LON * lat), p[1] / M_PER_DEG_LAT]
        })
        .collect()
}
