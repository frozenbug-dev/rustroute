//! Turn-by-turn steps, intersections and lane guidance for a routed path.
//!
//! The route is fixed first; guidance never changes it. Legality at each junction comes from
//! replaying the exact search states (turn history and access phase), so a lane arrow that
//! contradicts a turn restriction is reported as a conflict, never followed.
use crate::{
    ArcId, Coord, Graph, Mode, Policy, Route, VertexId, access::FactsRef, policy::Approach,
};
use serde::Serialize;

/// Distance used to sample approach and departure bearings, ignoring tiny shape kinks.
const SAMPLE_MM: u64 = 15_000;
/// How much farther a competing branch can turn from straight and still look like a fork.
const FORK_MARGIN_DEG: f64 = 15.;
/// A following maneuver this close shapes the lane recommendation.
const LOOKAHEAD_MM: u64 = 250_000;

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Step {
    pub maneuver: Maneuver,
    pub instruction: String,
    pub name: Option<String>,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
    pub distance_mm: u64,
    pub duration_ms: u64,
    /// Inclusive indices into the route geometry. Consecutive steps share a boundary point.
    pub geometry_range: [usize; 2],
    pub intersections: Vec<Intersection>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Maneuver {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub modifier: Option<&'static str>,
    pub location: [f64; 2],
    pub bearing_before: u16,
    pub bearing_after: u16,
    /// Roundabout exit number, counting exits open to this mode.
    pub exit: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Intersection {
    pub location: [f64; 2],
    pub geometry_index: usize,
    /// Outward bearings, clockwise from north, of every road at the junction.
    pub bearings: Vec<u16>,
    /// Whether this mode may legally leave along each bearing from the incoming arc.
    pub entry: Vec<bool>,
    #[serde(rename = "in")]
    pub incoming: Option<usize>,
    pub out: usize,
    /// Travel lanes left to right, from `turn:lanes` on the approach. Absent without tags.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lanes: Option<Vec<Lane>>,
    /// The tagged arrows contradict the routed (legal) movement: no lane is valid.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lane_conflict: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Lane {
    pub indications: Vec<String>,
    /// The lane's arrows include this movement.
    pub valid: bool,
    /// Best lanes for this movement, considering the next close maneuver.
    pub recommended: bool,
}

/// One junction along the route, between traversal `k` and `k + 1`.
struct Junction {
    vertex: VertexId,
    index: usize,
    bearing_in: f64,
    bearing_out: f64,
    angle: f64,
    roads: Vec<Road>,
    out: usize,
    incoming: Option<usize>,
    in_arc: ArcId,
    out_arc: ArcId,
}

impl Junction {
    /// Side of the chosen branch relative to the other arm of a fork.
    fn keep(&self, other: f64) -> &'static str {
        if self.angle < other {
            "slight left"
        } else {
            "slight right"
        }
    }

    /// Legal alternatives, excluding the chosen road and the way back.
    fn alternatives(&self) -> impl Iterator<Item = &Road> {
        self.roads
            .iter()
            .enumerate()
            .filter(move |&(i, r)| r.legal && i != self.out && Some(i) != self.incoming)
            .map(|(_, r)| r)
    }
}

struct Road {
    bearing: f64,
    legal: bool,
    arc: Option<ArcId>,
}

fn bearing(a: Coord, b: Coord) -> f64 {
    let (la, lb) = (a.lat().to_radians(), b.lat().to_radians());
    let dl = (b.lon() - a.lon()).to_radians();
    let y = dl.sin() * lb.cos();
    let x = la.cos() * lb.sin() - la.sin() * lb.cos() * dl.cos();
    (y.atan2(x).to_degrees() + 360.) % 360.
}

pub(crate) fn signed(delta: f64) -> f64 {
    let d = (delta + 540.) % 360. - 180.;
    if d <= -180. { 180. } else { d }
}

fn round(b: f64) -> u16 {
    (b.round() as u16) % 360
}

impl Graph {
    /// Shape of an arc in travel order.
    fn travel_shape(&self, arc: ArcId) -> Vec<Coord> {
        let mut shape = self.shape(arc.segment()).to_vec();
        if arc.reverse() {
            shape.reverse();
        }
        shape
    }

    /// Bearing leaving the arc's tail, sampled a little way along it.
    pub(crate) fn departure(&self, arc: ArcId) -> f64 {
        let shape = self.travel_shape(arc);
        bearing(shape[0], sample(&shape))
    }

    /// Bearing arriving at the arc's head.
    pub(crate) fn arrival(&self, arc: ArcId) -> f64 {
        let mut shape = self.travel_shape(arc);
        shape.reverse();
        let back = sample(&shape);
        bearing(back, shape[0])
    }

    /// A readable description for an unnamed way, from its highway class.
    fn kind(&self, arc: ArcId) -> String {
        if self.ferry(arc) {
            return "the ferry".to_owned();
        }
        let highway = self.highway(arc);
        match highway {
            "service" => "the service road".to_owned(),
            "footway" | "path" | "cycleway" | "steps" | "pedestrian" | "track" => {
                format!("the {}", highway.replace('_', " "))
            }
            "motorway_link" | "trunk_link" | "primary_link" | "secondary_link"
            | "tertiary_link" => "the ramp".to_owned(),
            _ => "the road".to_owned(),
        }
    }

    fn labels(&self, arc: ArcId) -> (Option<&str>, Option<&str>) {
        let facts = self.facts(arc.segment());
        let get = |k: &str| facts.and_then(|f| f.get(k));
        (get("name"), get("ref"))
    }

    fn name(&self, arc: ArcId) -> (Option<String>, Option<String>) {
        let (name, reference) = self.labels(arc);
        (name.map(str::to_owned), reference.map(str::to_owned))
    }

    /// A shared way, name or route number survives most splits at junctions. Two
    /// unnamed streets don't count as a match just because both names are missing.
    fn same_road(&self, a: ArcId, b: ArcId) -> bool {
        if self.segment(a).span.way == self.segment(b).span.way {
            return true;
        }
        let (name, reference) = self.labels(a);
        let (other_name, other_ref) = self.labels(b);
        (name.is_some() && name == other_name) || (reference.is_some() && reference == other_ref)
    }

    fn highway(&self, arc: ArcId) -> &str {
        self.facts(arc.segment())
            .and_then(|f| f.get("highway"))
            .unwrap_or_default()
    }

    fn ferry(&self, arc: ArcId) -> bool {
        self.facts(arc.segment())
            .is_some_and(|f| f.get("route").is_some())
    }

    /// Going on board, ashore, or from one ferry to another.
    fn ferry_maneuver(&self, j: &Junction) -> Option<&'static str> {
        match (self.ferry(j.in_arc), self.ferry(j.out_arc)) {
            (false, true) => Some("ferry"),
            (true, false) => Some("disembark"),
            // Lines share their way at sea, where nobody changes ships.
            (true, true) => {
                let port = j
                    .roads
                    .iter()
                    .any(|r| r.arc.is_some_and(|a| !self.ferry(a)));
                (port && !self.same_road(j.in_arc, j.out_arc)).then_some("ferry")
            }
            (false, false) => None,
        }
    }

    fn driving_maneuver(&self, j: &Junction) -> Option<(&'static str, &'static str)> {
        let movement = modifier(j.angle);
        if movement == "uturn" {
            return Some(("turn", movement));
        }
        let from = self.highway(j.in_arc);
        let to = self.highway(j.out_arc);
        let same = self.same_road(j.in_arc, j.out_arc);
        // Mark where a ramp joins the main road, or the ramp instruction could
        // appear to last until the next motorway exit, many kilometres away.
        let joining = from.ends_with("_link") && matches!(to, "motorway" | "trunk");
        if j.alternatives().next().is_none() {
            // A change of sign or a bend with nowhere else to go needs no instruction.
            if j.angle.abs() >= 50. && !same && self.labels(j.out_arc) != (None, None) {
                return Some(("turn", movement));
            }
            return joining.then_some(("continue", "straight"));
        }

        let minor = |h: &str| h.ends_with("_link") || matches!(h, "service" | "track");
        let leaving = minor(to) && !minor(from);
        let staying = !minor(from) && !minor(to) && (same || movement == "straight");
        // Keep a choice between comparable branches, even if the name stays the same.
        // A clearly straighter continuation wins unless we're taking an exit.
        let other = j
            .alternatives()
            .filter_map(|r| {
                let arc = r.arc?;
                let angle = signed(r.bearing - j.bearing_in);
                if angle.abs() >= 50. || j.angle.abs() >= 50. || (angle - j.angle).abs() >= 60. {
                    return None;
                }
                if staying && minor(self.highway(arc)) {
                    return None;
                }
                (leaving
                    || joining
                    || angle.abs() <= j.angle.abs() + FORK_MARGIN_DEG
                    || (!same && self.same_road(j.in_arc, arc)))
                .then_some(angle)
            })
            .min_by(|a, b| (a - j.angle).abs().total_cmp(&(b - j.angle).abs()));
        if let Some(angle) = other {
            return Some(("fork", j.keep(angle)));
        }
        if movement == "straight" {
            return (joining || leaving).then_some(("continue", movement));
        }
        // A road can bend past a cross street. Still speak up if another road goes
        // straight ahead or if staying on this one requires a substantial turn.
        let bend = if same {
            j.angle.abs() < 60.
        } else {
            j.angle.abs() < 45. && from == to && self.labels(j.in_arc) == self.labels(j.out_arc)
        };
        if bend
            && !leaving
            && !joining
            && j.alternatives()
                .all(|r| signed(r.bearing - j.bearing_in).abs() > j.angle.abs() + FORK_MARGIN_DEG)
        {
            return None;
        }
        Some(("turn", movement))
    }

    /// Walking and cycling retain street name changes as orientation cues.
    fn walk_or_bike_maneuver(&self, j: &Junction) -> Option<(&'static str, &'static str)> {
        let renamed = self.labels(j.in_arc) != self.labels(j.out_arc);
        let movement = modifier(j.angle);
        let obvious = !renamed
            && j.angle.abs() < 45.
            && j.alternatives()
                .all(|r| signed(r.bearing - j.bearing_in).abs() > j.angle.abs() + 35.);
        if j.alternatives().next().is_none() || obvious {
            return (renamed && self.labels(j.out_arc).0.is_some())
                .then_some(("new name", movement));
        }
        let angles = || j.alternatives().map(|r| signed(r.bearing - j.bearing_in));
        if j.angle.abs() < 50. && angles().any(|a| a.abs() < 50. && (a - j.angle).abs() < 60.) {
            let other =
                angles().min_by(|a, b| (a - j.angle).abs().total_cmp(&(b - j.angle).abs()))?;
            return Some(("fork", j.keep(other)));
        }
        if movement == "straight" {
            return renamed.then_some(("continue", movement));
        }
        Some(("turn", movement))
    }

    pub(crate) fn roundabout(&self, arc: ArcId) -> bool {
        self.facts(arc.segment())
            .and_then(|f| f.get("junction"))
            .is_some_and(|j| j == "roundabout" || j == "circular")
    }
}

/// The first point at least `SAMPLE_MM` along the shape, else its end.
fn sample(shape: &[Coord]) -> Coord {
    let mut run = 0;
    for pair in shape.windows(2) {
        run += pair[0].distance_mm(pair[1]);
        if run >= SAMPLE_MM {
            return pair[1];
        }
    }
    shape[shape.len() - 1]
}

pub(crate) fn modifier(angle: f64) -> &'static str {
    let a = angle.abs();
    let side = |l, r| if angle < 0. { l } else { r };
    if a < 20. {
        "straight"
    } else if a < 50. {
        side("slight left", "slight right")
    } else if a < 130. {
        side("left", "right")
    } else if a < 170. {
        side("sharp left", "sharp right")
    } else {
        "uturn"
    }
}

fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (1, x) if x != 11 => "st",
        (2, x) if x != 12 => "nd",
        (3, x) if x != 13 => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

fn compass(b: f64) -> &'static str {
    [
        "north",
        "northeast",
        "east",
        "southeast",
        "south",
        "southwest",
        "west",
        "northwest",
    ][((b + 22.5) / 45.) as usize % 8]
}

/// Lane arrows on the approach, direction aware. OSM lists lanes left to right in the
/// direction of travel for forward and backward lists alike.
fn turn_lanes(facts: FactsRef<'_>, reverse: bool) -> Option<Vec<Vec<String>>> {
    let oneway = facts.get("oneway");
    let value = if reverse {
        facts.get("turn:lanes:backward").or_else(|| {
            (oneway == Some("-1"))
                .then(|| facts.get("turn:lanes"))
                .flatten()
        })
    } else {
        facts
            .get("turn:lanes:forward")
            .or_else(|| facts.get("turn:lanes"))
    }?;
    Some(
        value
            .split('|')
            .map(|lane| {
                let arrows: Vec<String> = lane
                    .split(';')
                    .map(|a| {
                        if a.is_empty() {
                            "none".to_owned()
                        } else {
                            a.to_owned()
                        }
                    })
                    .collect();
                arrows
            })
            .collect(),
    )
}

/// Which arrows serve a movement, in tiers from most to least specific. The first tier
/// with any matching lane decides validity.
pub(crate) fn tiers(modifier: &str) -> &'static [&'static [&'static str]] {
    match modifier {
        "straight" => &[&["through", "none"], &["slight_left", "slight_right"]],
        "slight left" => &[&["slight_left"], &["left"], &["through", "none"]],
        "slight right" => &[&["slight_right"], &["right"], &["through", "none"]],
        "left" => &[&["left"], &["slight_left", "sharp_left"]],
        "right" => &[&["right"], &["slight_right", "sharp_right"]],
        "sharp left" => &[&["sharp_left"], &["left"]],
        "sharp right" => &[&["sharp_right"], &["right"]],
        _ => &[&["reverse"], &["left"]],
    }
}

fn lane_guidance(
    arrows: Vec<Vec<String>>,
    movement: &str,
    next: Option<&str>,
) -> (Vec<Lane>, bool) {
    let serves = |set: &[&str], lane: &[String]| lane.iter().any(|a| set.contains(&a.as_str()));
    let family = tiers(movement)
        .iter()
        .copied()
        .find(|tier| arrows.iter().any(|l| serves(tier, l)));
    let valid: Vec<bool> = arrows
        .iter()
        .map(|l| family.is_some_and(|f| serves(f, l)))
        .collect();
    let mut recommended = valid.clone();
    // A close following maneuver favours the valid lanes on its side.
    if let Some(next) = next {
        let left = next.contains("left");
        let right = next.contains("right");
        let positions: Vec<usize> = (0..valid.len()).filter(|&i| valid[i]).collect();
        if positions.len() > 1 && (left || right) {
            let keep = if left {
                positions[0]
            } else {
                positions[positions.len() - 1]
            };
            for (i, r) in recommended.iter_mut().enumerate() {
                *r = i == keep;
            }
        }
    }
    let lanes = arrows
        .into_iter()
        .zip(valid.iter().zip(recommended))
        .map(|(indications, (&valid, recommended))| Lane {
            indications,
            valid,
            recommended,
        })
        .collect();
    (lanes, family.is_none())
}

struct Pending {
    kind: &'static str,
    modifier: Option<&'static str>,
    junction: Option<usize>,
    exit: Option<u32>,
    first: usize,
    /// Traversal whose road names the step: the exit road for a roundabout.
    named: usize,
}

impl Policy<'_> {
    fn junctions(&self, route: &Route) -> Vec<Junction> {
        let graph = self.graph;
        // Replay the search states so legality matches the router exactly.
        let (mut previous, mut history, mut phase) = route.initial.approach();
        let mut states = Vec::with_capacity(route.trace.len());
        for t in &route.trace {
            states.push((previous, history, phase));
            if let Ok((_, h, p)) = self.transition(previous, history, phase, t.arc) {
                history = h;
                phase = p;
            }
            previous = Approach::Junction(t.arc);
        }
        let mut out = Vec::new();
        for k in 0..route.trace.len().saturating_sub(1) {
            let (in_arc, out_arc) = (route.trace[k].arc, route.trace[k + 1].arc);
            let vertex = graph.segment(in_arc).ends(in_arc.reverse()).1;
            let (_, history, phase) = states[k + 1];
            let bearing_in = graph.arrival(in_arc);
            let mut roads: Vec<Road> = graph
                .outgoing(vertex)
                .iter()
                .map(|&arc| Road {
                    bearing: graph.departure(arc),
                    legal: self
                        .transition(Approach::Junction(in_arc), history, phase, arc)
                        .is_ok(),
                    arc: Some(arc),
                })
                .collect();
            let back = in_arc.segment().arc(!in_arc.reverse());
            let incoming = roads.iter().position(|r| r.arc == Some(back)).or_else(|| {
                roads.push(Road {
                    bearing: (bearing_in + 180.) % 360.,
                    legal: false,
                    arc: None,
                });
                Some(roads.len() - 1)
            });
            let out_pos = roads
                .iter()
                .position(|r| r.arc == Some(out_arc))
                .expect("routed arc leaves its junction");
            let bearing_out = roads[out_pos].bearing;
            out.push(Junction {
                vertex,
                index: route.ends[k],
                bearing_in,
                bearing_out,
                angle: signed(bearing_out - bearing_in),
                roads,
                out: out_pos,
                incoming,
                in_arc,
                out_arc,
            });
        }
        out
    }

    /// Group the route into steps. Requires a route produced by this policy.
    #[allow(clippy::too_many_lines)] // One pass over junctions with a small state machine.
    pub fn directions(&self, route: &Route) -> Vec<Step> {
        let graph = self.graph;
        if route.trace.is_empty() {
            return vec![];
        }
        let junctions = self.junctions(route);
        // Decide which junctions start a new step.
        let mut maneuvers: Vec<Pending> = vec![Pending {
            kind: "depart",
            modifier: None,
            junction: None,
            exit: None,
            first: 0,
            named: 0,
        }];
        let mut ring: Option<(usize, u32)> = None;
        for (k, j) in junctions.iter().enumerate() {
            let (in_ring, out_ring) = (graph.roundabout(j.in_arc), graph.roundabout(j.out_arc));
            let exits = j
                .alternatives()
                .filter(|r| r.arc.is_some_and(|a| !graph.roundabout(a)))
                .count() as u32;
            match (in_ring, out_ring) {
                (false, true) => ring = Some((k, 0)),
                (true, true) => {
                    if let Some((_, n)) = &mut ring {
                        *n += exits;
                    }
                }
                (true, false) => {
                    let (start, n) = ring.take().unwrap_or((k, 0));
                    let entry = &junctions[start];
                    maneuvers.push(Pending {
                        kind: "roundabout",
                        modifier: Some(modifier(signed(j.bearing_out - entry.bearing_in))),
                        junction: Some(start),
                        exit: Some(n + 1),
                        first: start + 1,
                        named: k + 1,
                    });
                }
                (false, false) => {
                    let (pushed, pushing) = (route.trace[k].push, route.trace[k + 1].push);
                    let ferry = graph.ferry_maneuver(j);
                    if let Some(kind) = ferry {
                        maneuvers.push(Pending {
                            kind,
                            modifier: None,
                            junction: Some(k),
                            exit: None,
                            first: k + 1,
                            named: k + 1,
                        });
                    }
                    if ferry.is_some() || graph.ferry(j.in_arc) {
                        continue;
                    }
                    let action = if pushed != pushing {
                        Some((
                            if pushing { "dismount" } else { "remount" },
                            modifier(j.angle),
                        ))
                    } else if self.mode == Mode::Car {
                        graph.driving_maneuver(j)
                    } else {
                        graph.walk_or_bike_maneuver(j)
                    };
                    if let Some((kind, movement)) = action {
                        maneuvers.push(Pending {
                            kind,
                            modifier: Some(movement),
                            junction: Some(k),
                            exit: None,
                            first: k + 1,
                            named: k + 1,
                        });
                    }
                }
            }
        }
        // Traversal costs per step, and the next maneuver for lane lookahead.
        let mut steps = Vec::with_capacity(maneuvers.len() + 1);
        for (m, pending) in maneuvers.iter().enumerate() {
            let last = maneuvers.get(m + 1).map_or(route.trace.len(), |n| n.first);
            let traversals = &route.trace[pending.first..last];
            let distance_mm: u64 = traversals
                .iter()
                .map(|t| u64::from(t.start_mm.abs_diff(t.end_mm)))
                .sum();
            let duration_ms = traversals.iter().map(|t| t.duration_ms).sum();
            let start_index = pending.junction.map_or(0, |k| junctions[k].index);
            let end_index = route.ends[last - 1];
            let first_arc = route.trace[pending.first].arc;
            let (name, reference) = graph.name(route.trace[pending.named].arc);
            // Count down once per step. A long stretch without instructions can have
            // hundreds of lane-tagged intersections before the next maneuver.
            let mut remaining_mm = distance_mm;
            let next = maneuvers.get(m + 1).and_then(|n| n.modifier);
            let mut intersections = Vec::new();
            if pending.junction.is_none() {
                let b = graph.departure(first_arc);
                intersections.push(Intersection {
                    location: route.geometry[0],
                    geometry_index: 0,
                    bearings: vec![round(b)],
                    entry: vec![true],
                    incoming: None,
                    out: 0,
                    lanes: None,
                    lane_conflict: false,
                });
            }
            // The maneuver junction, then every junction passed before the next step.
            let first_junction = pending
                .junction
                .unwrap_or(0)
                .max(pending.first.saturating_sub(1));
            let passed = if pending.junction.is_some() {
                first_junction
            } else {
                0
            };
            let end = last.saturating_sub(1).min(junctions.len());
            for (k, j) in junctions.iter().enumerate().take(end).skip(passed) {
                if pending.junction.is_none() && k < pending.first {
                    continue;
                }
                if k >= pending.first {
                    let t = &route.trace[k];
                    remaining_mm -= u64::from(t.start_mm.abs_diff(t.end_mm));
                }
                let decision = j.alternatives().next().is_some();
                let movement = if Some(k) == pending.junction {
                    pending.modifier.unwrap_or("straight")
                } else {
                    modifier(j.angle)
                };
                let (lanes, conflict) = match graph
                    .facts(j.in_arc.segment())
                    .and_then(|f| turn_lanes(f, j.in_arc.reverse()))
                {
                    Some(arrows) if decision || Some(k) == pending.junction => {
                        let (lanes, conflict) = lane_guidance(
                            arrows,
                            movement,
                            next.filter(|_| remaining_mm <= LOOKAHEAD_MM),
                        );
                        (Some(lanes), conflict)
                    }
                    _ => (None, false),
                };
                intersections.push(Intersection {
                    location: graph.vertices()[j.vertex.0 as usize].coord.position(),
                    geometry_index: j.index,
                    bearings: j.roads.iter().map(|r| round(r.bearing)).collect(),
                    entry: j.roads.iter().map(|r| r.legal).collect(),
                    incoming: j.incoming,
                    out: j.out,
                    lanes,
                    lane_conflict: conflict,
                });
            }
            let (location, before, after) = match pending.junction {
                None => (route.geometry[0], 0., graph.departure(first_arc)),
                Some(k) => {
                    let j = &junctions[k];
                    let after = if pending.kind == "roundabout" {
                        junctions[pending.named - 1].bearing_out
                    } else {
                        j.bearing_out
                    };
                    (
                        graph.vertices()[j.vertex.0 as usize].coord.position(),
                        j.bearing_in,
                        after,
                    )
                }
            };
            let road = name
                .clone()
                .or_else(|| reference.clone())
                .unwrap_or_else(|| graph.kind(route.trace[pending.named].arc));
            let mut instruction =
                instruction(pending.kind, pending.modifier, pending.exit, after, &road);
            if pending.kind == "depart" && route.trace[0].push {
                instruction.push_str(", pushing your bike");
            }
            steps.push(Step {
                maneuver: Maneuver {
                    kind: pending.kind,
                    modifier: pending.modifier,
                    location,
                    bearing_before: round(before),
                    bearing_after: round(after),
                    exit: pending.exit,
                },
                instruction,
                name,
                reference,
                distance_mm,
                duration_ms,
                geometry_range: [start_index, end_index],
                intersections,
            });
        }
        let end = route.geometry.len() - 1;
        let last_arc = route.trace[route.trace.len() - 1].arc;
        let (name, reference) = graph.name(last_arc);
        steps.push(Step {
            maneuver: Maneuver {
                kind: "arrive",
                modifier: None,
                location: route.geometry[end],
                bearing_before: round(graph.arrival(last_arc)),
                bearing_after: 0,
                exit: None,
            },
            instruction: "You have arrived".to_owned(),
            name,
            reference,
            distance_mm: 0,
            duration_ms: 0,
            geometry_range: [end, end],
            intersections: vec![Intersection {
                location: route.geometry[end],
                geometry_index: end,
                bearings: vec![round((graph.arrival(last_arc) + 180.) % 360.)],
                entry: vec![true],
                incoming: Some(0),
                out: 0,
                lanes: None,
                lane_conflict: false,
            }],
        });
        collapse(&mut steps);
        steps
    }
}

/// Spoken text for one maneuver onto `road`.
fn instruction(
    kind: &str,
    modifier: Option<&str>,
    exit: Option<u32>,
    after: f64,
    road: &str,
) -> String {
    match kind {
        "depart" => format!("Head {} on {road}", compass(after)),
        "ferry" if road == "the ferry" => "Take the ferry".to_owned(),
        "ferry" => format!("Take the ferry {road}"),
        "disembark" => format!("Leave the ferry and continue on {road}"),
        "roundabout" => {
            format!(
                "At the roundabout, take the {} exit onto {road}",
                ordinal(exit.unwrap_or(1))
            )
        }
        "fork" => format!(
            "Keep {} at the fork onto {road}",
            if modifier == Some("slight left") {
                "left"
            } else {
                "right"
            }
        ),
        "new name" | "continue" if modifier.is_none_or(|m| m == "straight") => {
            format!("Continue onto {road}")
        }
        "dismount" if modifier.is_none_or(|m| m == "straight") => {
            format!("Dismount and push your bike along {road}")
        }
        "dismount" => format!(
            "Turn {} and push your bike along {road}",
            modifier.unwrap_or("straight")
        ),
        "remount" if modifier.is_none_or(|m| m == "straight") => {
            format!("Get back on your bike along {road}")
        }
        "remount" => format!(
            "Turn {} and ride on along {road}",
            modifier.unwrap_or("straight")
        ),
        _ if modifier == Some("uturn") => format!("Make a U-turn onto {road}"),
        _ => format!("Turn {} onto {road}", modifier.unwrap_or("straight")),
    }
}

/// Steps shorter than this merge with a following maneuver that stays on the same road.
const SHORT_STEP_MM: u64 = 35_000;

/// Merge `later` into `step`, keeping the first maneuver's location and entry bearing.
fn absorb(step: &mut Step, later: Step) {
    step.distance_mm += later.distance_mm;
    step.duration_ms += later.duration_ms;
    step.geometry_range[1] = later.geometry_range[1];
    step.intersections.extend(later.intersections);
}

/// Fold jitter from dual carriageways and short connectors: a short step followed by a turn
/// back onto the same named road, or onto the road before it, becomes one maneuver with the
/// combined bearing change, and a maneuver that ends up straight on the previous road
/// disappears.
fn collapse(steps: &mut Vec<Step>) {
    let mut i = 1;
    while i + 2 < steps.len() {
        let (a, b) = (&steps[i], &steps[i + 1]);
        // A name change just before a roundabout is usually the approach arm taking the
        // square's name: the roundabout instruction already covers it.
        if a.distance_mm < 2 * SHORT_STEP_MM
            && matches!(a.maneuver.kind, "new name" | "continue")
            && a.maneuver.modifier.is_none_or(|m| m == "straight")
            && b.maneuver.kind == "roundabout"
        {
            let step = steps.remove(i);
            absorb(&mut steps[i - 1], step);
            continue;
        }
        let mergeable = a.distance_mm < SHORT_STEP_MM
            && !matches!(
                a.maneuver.kind,
                "roundabout" | "dismount" | "remount" | "ferry" | "disembark"
            )
            && !matches!(
                b.maneuver.kind,
                "roundabout" | "fork" | "arrive" | "dismount" | "remount" | "ferry" | "disembark"
            )
            && b.name.is_some()
            // Back onto the same road (a jog), or onto the previous road (a U-turn through a
            // median opening or a short cross street).
            && (a.name == b.name || b.name == steps[i - 1].name);
        if !mergeable {
            i += 1;
            continue;
        }
        let later = steps.remove(i + 1);
        let after = later.maneuver.bearing_after;
        let step = &mut steps[i];
        step.name.clone_from(&later.name);
        step.reference.clone_from(&later.reference);
        absorb(step, later);
        let angle = signed(f64::from(after) - f64::from(step.maneuver.bearing_before));
        let turn = modifier(angle);
        step.maneuver.bearing_after = after;
        step.maneuver.modifier = Some(turn);
        if step.maneuver.kind == "turn" && turn == "straight" {
            step.maneuver.kind = "continue";
        } else if step.maneuver.kind == "continue" && turn != "straight" {
            step.maneuver.kind = "turn";
        }
        let road = step.name.clone().unwrap_or_default();
        step.instruction = instruction(
            step.maneuver.kind,
            step.maneuver.modifier,
            step.maneuver.exit,
            f64::from(after),
            &road,
        );
        // Straight on along the road we were already on: no maneuver at all.
        if turn == "straight" && steps[i - 1].name == steps[i].name {
            let step = steps.remove(i);
            absorb(&mut steps[i - 1], step);
            i = i.max(2) - 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Maneuver, Step, collapse};
    use crate::{ALL, Coord, GraphBuilder, Mode, Span, access::Tags};

    /// Approach from the south. The chosen road and an optional branch end at
    /// (x, y) relative to the junction, in units of roughly 11 m.
    fn drive(
        approach: &[(&str, &str)],
        onward: &[(&str, &str)],
        end: (i32, i32),
        branch: Option<(&str, i32, i32)>,
    ) -> Vec<Step> {
        let mut b = GraphBuilder::default();
        let mut vertex = |id, (x, y)| {
            b.vertex(
                id,
                Coord {
                    lon_e7: x * 1000,
                    lat_e7: y * 1000,
                },
                ALL,
            )
            .unwrap()
        };
        let start = vertex(1, (0, -10));
        let junction = vertex(2, (0, 0));
        let target = vertex(3, end);
        let other = branch.map(|(h, x, y)| (h, vertex(4, (x, y))));
        let mut road = |way, from, to, tags: &[(&str, &str)]| {
            let class = b.add_class(&Tags(tags).facts()).unwrap();
            b.classified_segment(
                from,
                to,
                Span {
                    way,
                    first: 0,
                    last: 1,
                },
                &[],
                class,
            )
            .unwrap();
        };
        road(1, start, junction, approach);
        road(2, junction, target, onward);
        if let Some((highway, v)) = other {
            road(3, junction, v, &[("highway", highway)]);
        }
        let graph = b.build().unwrap();
        let policy = graph.default_policy(Mode::Car);
        let route = policy.route_vertices(start, target, false).unwrap();
        let steps = policy.directions(&route);
        assert_eq!(
            steps.iter().map(|s| s.distance_mm).sum::<u64>(),
            route.distance_mm
        );
        assert_eq!(
            steps.iter().map(|s| s.duration_ms).sum::<u64>(),
            route.duration_ms
        );
        steps
    }

    #[test]
    fn straight_crossings_keep_lane_hints_without_announcing_a_new_name() {
        let main = [
            ("highway", "primary"),
            ("name", "Main"),
            ("turn:lanes", "left|through"),
        ];
        let next = [("highway", "primary"), ("name", "High Street")];
        let steps = drive(&main, &next, (0, 10), Some(("secondary", -10, 0)));
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].geometry_range, [0, 2]);
        let lanes = steps[0].intersections[1].lanes.as_ref().unwrap();
        assert!(!lanes[0].valid && lanes[1].recommended);
        assert_eq!(steps[1].name.as_deref(), Some("High Street"));
        assert_eq!(drive(&main, &next, (4, 10), None).len(), 2);
    }

    #[test]
    fn passing_a_ramp_is_quiet_but_taking_it_and_joining_the_motorway_are_not() {
        let road = [("highway", "motorway"), ("ref", "A1")];
        let ramp = [("highway", "motorway_link")];
        let through = drive(&road, &road, (0, 10), Some(("motorway_link", 1, 10)));
        assert_eq!(through.len(), 2);
        let service = drive(&road, &road, (0, 10), Some(("service", -1, 10)));
        assert_eq!(service.len(), 2);
        let exit = drive(&road, &ramp, (1, 10), Some(("motorway", 0, 10)));
        assert_eq!(exit[1].instruction, "Keep right at the fork onto the ramp");
        let merge = drive(&ramp, &road, (0, 10), None);
        assert_eq!(merge[1].instruction, "Continue onto A1");
    }

    #[test]
    fn a_bend_is_quiet_but_a_fork_or_turn_on_the_same_street_still_matters() {
        let main = [("highway", "primary"), ("name", "Main")];
        let numbered = [("highway", "primary"), ("name", "Main"), ("ref", "DN1")];
        let bend = drive(&main, &numbered, (10, 8), Some(("secondary", -10, 0)));
        assert_eq!(bend.len(), 2);
        let fork = drive(&main, &main, (-2, 10), Some(("primary", 2, 10)));
        assert_eq!(fork[1].instruction, "Keep left at the fork onto Main");
        let turn = drive(&main, &main, (10, 0), Some(("primary", 0, 10)));
        assert_eq!(turn[1].instruction, "Turn right onto Main");
    }

    fn step(kind: &'static str, name: &str, before: u16, after: u16, metres: u64) -> Step {
        Step {
            maneuver: Maneuver {
                kind,
                modifier: None,
                location: [0., 0.],
                bearing_before: before,
                bearing_after: after,
                exit: None,
            },
            instruction: String::new(),
            name: Some(name.to_owned()),
            reference: None,
            distance_mm: metres * 1000,
            duration_ms: metres * 100,
            geometry_range: [0, 0],
            intersections: vec![],
        }
    }

    fn summary(steps: &[Step]) -> Vec<String> {
        steps
            .iter()
            .map(|s| format!("{} {}m", s.instruction, s.distance_mm / 1000))
            .collect()
    }

    #[test]
    fn short_cross_street_u_turn_becomes_one_maneuver() {
        let mut steps = vec![
            step("depart", "Main", 0, 0, 800),
            step("turn", "Cross", 0, 270, 15),
            step("turn", "Main", 270, 180, 100),
            step("arrive", "Main", 180, 0, 0),
        ];
        collapse(&mut steps);
        assert_eq!(
            summary(&steps[1..]),
            ["Make a U-turn onto Main 115m", " 0m"]
        );
        assert_eq!(steps[1].maneuver.modifier, Some("uturn"));
    }

    #[test]
    fn jog_back_onto_the_same_road_disappears_and_approach_arms_fold() {
        let mut steps = vec![
            step("depart", "Main", 0, 0, 500),
            step("turn", "Main", 0, 90, 20),
            step("turn", "Main", 90, 5, 300),
            step("new name", "Square", 5, 5, 50),
            step("roundabout", "Exit", 5, 90, 150),
            step("arrive", "Exit", 90, 0, 0),
        ];
        steps[4].instruction = "At the roundabout".to_owned();
        steps[5].instruction = "You have arrived".to_owned();
        collapse(&mut steps);
        let kinds: Vec<_> = steps.iter().map(|s| s.maneuver.kind).collect();
        assert_eq!(kinds, ["depart", "roundabout", "arrive"]);
        assert_eq!(steps[0].distance_mm, 870_000);
    }
}
