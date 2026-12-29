//! Where rustile moves the line of a one-way road at a median or at a short merge and split.
//!
//! Mappers let two carriageways converge on one node, long before they are clear of each other.
//! rustile keeps them side by side there, so the drawn route has to follow the moved line. This
//! mirrors `divided.rs` of rustile's `reroute-tile-streets`. Change both together.
//!
//! Distances are in metres. Offsets from a line are positive to its left, as in rustile.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f64::consts::{PI, TAU};
use std::rc::Rc;

use super::streets::{Arm, Streets, bend, length, project, sample, straight};
use super::{M_PER_DEG_LAT, M_PER_DEG_LON};
use crate::access::FactsRef;
use crate::section::{CrossSection, Direction, RoadClass, Strip};
use crate::{SegmentId, VertexId};

type Point = [f64; 2];
type Line = Vec<Point>;
/// A road and one of its ends: 0 where it starts along its way, 1 where it stops.
type End = (usize, usize);
/// OSM node ids come first, so that roads are fitted in the order rustile uses.
type Node = (i64, VertexId);
type Ends = BTreeMap<Node, Vec<End>>;
/// Moved lines in degrees, by road.
type Lines = BTreeMap<usize, Line>;

/// Roads shorter than this are looked through to the next junction.
const SHORT: f64 = 40.;

/// Local metres around a point in degrees.
#[derive(Clone, Copy)]
struct Frame {
    origin: Point,
    scale: Point,
}

impl Frame {
    fn new(origin: Point) -> Self {
        Self {
            origin,
            scale: [M_PER_DEG_LON * origin[1].to_radians().cos(), M_PER_DEG_LAT],
        }
    }

    fn local(&self, p: Point) -> Point {
        [0, 1].map(|i| (p[i] - self.origin[i]) * self.scale[i])
    }

    fn world(&self, p: Point) -> Point {
        [0, 1].map(|i| self.origin[i] + p[i] / self.scale[i])
    }

    fn lines(&self, line: &[Point]) -> Line {
        line.iter().map(|&p| self.local(p)).collect()
    }
}

/// A road between two junctions, as rustile sees it. The graph also cuts ways where footways
/// cross, so a road can be several segments.
struct Road {
    way: i64,
    /// Position of its first point in the way.
    first: u32,
    nodes: [Node; 2],
    /// In degrees, along the way.
    line: Line,
    length: f64,
    section: CrossSection,
    level: i8,
}

impl Road {
    /// Direction away from one end over the first metres, in radians.
    fn bearing(&self, end: usize) -> f64 {
        let at = self.line[if end == 0 { 0 } else { self.line.len() - 1 }];
        let mut line = Frame::new(at).lines(&self.line);
        if end == 1 {
            line.reverse();
        }
        let p = sample(&line, 5_f64.min(self.length / 2.)).0;
        p[1].atan2(p[0])
    }

    fn half_width(&self) -> f64 {
        let lanes = self.section.parts.iter().filter(|p| p.strip.travel());
        lanes.map(|p| p.width).sum::<f64>() / 2.
    }

    fn has_centre_turn(&self) -> bool {
        self.section.parts.iter().any(|p| p.strip == Strip::Turn)
    }
}

/// The line rustile draws for a road.
pub(super) struct Fit {
    frame: Frame,
    /// Local metres along the way.
    line: Line,
    /// Where the road's ends are on the map, in the same metres.
    ends: [Point; 2],
    /// Ends where the lanes of the roads already meet.
    pub joined: [bool; 2],
}

impl Fit {
    /// The part of the moved line from `a` to `b`, which are on the mapped line. All in degrees.
    pub(super) fn piece(&self, a: Point, b: Point) -> Option<Vec<Point>> {
        let total = length(&self.line);
        let [from, to] = [a, b].map(|p| {
            let p = self.frame.local(p);
            if distance(p, self.ends[0]) < 0.05 {
                0.
            } else if distance(p, self.ends[1]) < 0.05 {
                total
            } else {
                project(&self.line, p).1
            }
        });
        if (from - to).abs() < 0.01 {
            return None;
        }
        let mut line = stretch(&self.line, from.min(to), from.max(to));
        if from > to {
            line.reverse();
        }
        Some(line.into_iter().map(|p| self.frame.world(p)).collect())
    }

    /// Whether the lanes of the roads already meet at a point in degrees.
    pub(super) fn joined_at(&self, p: Point) -> bool {
        let p = self.frame.local(p);
        (0..2).any(|i| self.joined[i] && distance(p, self.ends[i]) < 0.05)
    }
}

/// Moved lines of the roads along a route. Remembers the roads it has looked at.
#[derive(Default)]
pub(super) struct Divided {
    roads: Vec<Road>,
    of: HashMap<SegmentId, Option<usize>>,
    ends: HashMap<VertexId, Rc<[End]>>,
    fits: HashMap<usize, Option<Rc<Fit>>>,
}

impl Divided {
    /// The moved line of the road a segment is part of. `None` where rustile keeps the map's.
    pub(super) fn fit(
        &mut self,
        streets: &mut Streets<'_>,
        id: SegmentId,
        ring: bool,
    ) -> Option<Rc<Fit>> {
        // Only the one-way roads of a fork move. This rules out most roads cheaply.
        let section = streets.section(id)?;
        if section.oneway().is_none() || section.class == RoadClass::Link {
            return None;
        }
        let road = self.road(streets, id)?;
        // Ordinary ring bends keep their mapped axis. A connected
        // branch can span multiple graph segments cut by crossings.
        if ring
            && !self.roads[road]
                .nodes
                .iter()
                .any(|n| streets.graph().data.connectivity.contains_key(&n.0))
        {
            return None;
        }
        if let Some(known) = self.fits.get(&road) {
            return known.clone();
        }
        let fit = self.find(streets, road).map(Rc::new);
        self.fits.insert(road, fit.clone());
        fit
    }

    /// The whole road a segment is part of, in degrees, starting at the given end of it.
    pub(super) fn road_line(
        &mut self,
        streets: &mut Streets<'_>,
        (id, end): (SegmentId, usize),
    ) -> Option<Vec<Point>> {
        let road = self.road(streets, id)?;
        let mut line = self.roads[road].line.clone();
        if end == 1 {
            line.reverse();
        }
        Some(line)
    }

    /// The same in local metres around that end.
    pub(super) fn away(
        &mut self,
        streets: &mut Streets<'_>,
        at: (SegmentId, usize),
    ) -> Option<Vec<Point>> {
        let line = self.road_line(streets, at)?;
        Some(Frame::new(line[0]).lines(&line))
    }

    fn find(&mut self, streets: &mut Streets<'_>, road: usize) -> Option<Fit> {
        let nodes = self.roads[road].nodes;
        if nodes[0] == nodes[1] {
            return None;
        }
        // The junctions at both ends, then those behind the short roads there: a fit can
        // reach past a short road.
        let mut network = Ends::new();
        let mut todo = nodes.to_vec();
        for round in 0..3 {
            let mut next = Vec::new();
            for node in std::mem::take(&mut todo) {
                if network.contains_key(&node) {
                    continue;
                }
                let arms = self.arms(streets, node.1);
                for &(i, end) in arms.iter() {
                    if self.roads[i].length < SHORT {
                        next.push(self.roads[i].nodes[1 - end]);
                    }
                }
                network.insert(node, arms.to_vec());
            }
            todo = next;
            let forks = |arms: &Vec<End>| {
                let oneway = |a: &&End| self.roads[a.0].section.oneway().is_some();
                arms.len() == 3 && arms.iter().filter(oneway).count() >= 2
            };
            if round == 1 && !network.values().any(forks) {
                return None;
            }
        }
        let (mut splits, mut lines) = align(&self.roads, &network);
        pair_forks(&self.roads, &network, &mut splits, &mut lines);
        for (&node, arms) in &network {
            if arms.len() != 3 || splits.contains(&node) {
                continue;
            }
            let Some((way, _)) = streets.connected_fork(node.1) else {
                continue;
            };
            let Some(&(index, end)) = arms.iter().find(|&&(i, _)| self.roads[i].way == way) else {
                continue;
            };
            let main = &self.roads[index];
            if main.section.placed
                || main.section.class != RoadClass::Other
                || main.has_centre_turn()
                || lines.contains_key(&index)
            {
                continue;
            }
            if let Some(moved) = fork_end(&self.roads, &network, index, end, Transition::Connected)
                && moved.iter().all(|(i, _)| !lines.contains_key(i))
            {
                lines.extend(moved);
                splits.insert(node);
            }
        }
        let joined = nodes.map(|n| splits.contains(&n));
        let moved = lines.remove(&road);
        if moved.is_none() && joined == [false; 2] {
            return None;
        }
        let mapped = &self.roads[road].line;
        let frame = Frame::new(mapped[0]);
        Some(Fit {
            line: frame.lines(moved.as_ref().unwrap_or(mapped)),
            ends: [mapped[0], mapped[mapped.len() - 1]].map(|p| frame.local(p)),
            frame,
            joined,
        })
    }

    /// The roads that meet at a vertex, in way order.
    fn arms(&mut self, streets: &mut Streets<'_>, v: VertexId) -> Rc<[End]> {
        if let Some(known) = self.ends.get(&v) {
            return known.clone();
        }
        let mut arms = Vec::new();
        for &Arm { at: (id, end), .. } in streets.meeting(v).iter() {
            // The other end of the road can be further along the way.
            if let Some(road) = self.road(streets, id)
                && self.roads[road].nodes[end].1 == v
                && !arms.contains(&(road, end))
            {
                arms.push((road, end));
            }
        }
        let arms: Rc<[End]> = arms.into();
        self.ends.insert(v, arms.clone());
        arms
    }

    fn road(&mut self, streets: &mut Streets<'_>, id: SegmentId) -> Option<usize> {
        if let Some(&known) = self.of.get(&id) {
            return known;
        }
        let graph = streets.graph();
        let segments = graph.segments();
        let start = &segments[id.0 as usize];
        let mut rows: Vec<usize> = graph.way_rows(start.span.way).collect();
        rows.sort_unstable_by_key(|&i| (segments[i].span.first, i));
        let at = rows.iter().position(|&i| i == id.0 as usize)?;
        // The way carries on past a vertex where no other road meets it.
        let on = |a: usize, b: usize| {
            let (a, b) = (&segments[a], &segments[b]);
            a.span.last == b.span.first && a.to == b.from && streets.passes(a.to)
        };
        let (mut from, mut to) = (at, at);
        while from > 0 && on(rows[from - 1], rows[from]) {
            from -= 1;
        }
        while to + 1 < rows.len() && on(rows[to], rows[to + 1]) {
            to += 1;
        }
        let rows = &rows[from..=to];
        let ids = rows.iter().map(|&i| SegmentId(i as u32));
        let road = streets.section(id).and_then(|section| {
            let mut line: Line = Vec::new();
            for id in ids.clone() {
                line.extend(graph.shape(id).iter().map(|c| c.position()));
            }
            line.dedup();
            let node = |v: VertexId| (graph.vertices()[v.0 as usize].node, v);
            (line.len() > 1).then(|| Road {
                way: start.span.way,
                first: segments[rows[0]].span.first,
                nodes: [
                    node(segments[rows[0]].from),
                    node(segments[rows[rows.len() - 1]].to),
                ],
                length: length(&Frame::new(line[0]).lines(&line)),
                line,
                section,
                level: graph.facts(id).map_or(0, level),
            })
        });
        let index = road.map(|road| {
            self.roads.push(road);
            self.roads.len() - 1
        });
        self.of.extend(ids.map(|id| (id, index)));
        index
    }
}

/// Vertical order of a road, as rustile reads it: a bridge or tunnel without a layer is one
/// above or below the ground.
fn level(facts: FactsRef<'_>) -> i8 {
    let layer = facts
        .get("layer")
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(0)
        .clamp(-5, 5) as i8;
    let is = |k| facts.get(k).is_some_and(|v| !matches!(v, "no" | ""));
    match layer {
        0 if is("bridge") => 1,
        0 if is("tunnel") => -1,
        layer => layer,
    }
}

fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn beside(p: Point, d: Point, offset: f64) -> Point {
    [p[0] - d[1] * offset, p[1] + d[0] * offset]
}

/// The part of a line from `from` to `to` metres.
fn stretch(line: &[Point], from: f64, to: f64) -> Line {
    let mut result = vec![sample(line, from).0];
    let mut along = 0.;
    for pair in line.windows(2) {
        along += distance(pair[0], pair[1]);
        if along > from + 1e-6 && along < to - 1e-6 {
            result.push(pair[1]);
        }
    }
    result.push(sample(line, to).0);
    result.dedup_by(|a, b| distance(*a, *b) < 1e-6);
    result
}

/// A cubic between two points, leaving against `u` and arriving along `v`. The handles
/// are fractions of the distance.
fn bezier((p, u): (Point, Point), (q, v): (Point, Point), first: f64, last: f64) -> Line {
    let length = distance(p, q);
    if length < 1e-6 {
        return vec![p];
    }
    let (first, last) = (first * length, last * length);
    (0..=12)
        .map(|i| {
            let t = f64::from(i) / 12.;
            let s = 1. - t;
            [0, 1].map(|j| {
                s * s * s * p[j]
                    + 3. * s * s * t * (p[j] - first * u[j])
                    + 3. * s * t * t * (q[j] - last * v[j])
                    + t * t * t * q[j]
            })
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Transition<'a> {
    Median(&'a Lines),
    Paired,
    Connected,
}

impl<'a> Transition<'a> {
    /// A median can close again at the far end of this road or the next one. Keep that fit
    /// even when a short tag split separates the two ends.
    fn axis(self, index: usize, mapped: &'a [Point]) -> &'a [Point] {
        match self {
            Self::Median(lines) => lines.get(&index).map_or(mapped, Vec::as_slice),
            Self::Paired | Self::Connected => mapped,
        }
    }
}

struct Branch {
    index: usize,
    end: usize,
    axis: Line,
    half: f64,
    next: Option<(End, f64)>,
    side: Option<End>,
}

impl Branch {
    fn new((index, end): End, road: &Road, transition: Transition<'_>, frame: Frame) -> Self {
        let mut axis = frame.lines(transition.axis(index, &road.line));
        if end == 1 {
            axis.reverse();
        }
        Self {
            index,
            end,
            axis,
            half: road.half_width(),
            next: None,
            side: None,
        }
    }

    /// Look through a short tag split, and for paired forks also past a single narrow
    /// access. Both pieces must carry the same lanes in the same direction.
    fn extend(&mut self, roads: &[Road], ends: &Ends, frame: Frame, transition: Transition<'_>) {
        let run = length(&self.axis);
        if run >= SHORT {
            return;
        }
        let road = &roads[self.index];
        let Some(arms) = ends.get(&road.nodes[1 - self.end]) else {
            return;
        };
        let mut others = arms.iter().copied().filter(|a| a.0 != self.index);
        let Some(mut other) = others.next() else {
            return;
        };
        if let Some(mut side) = others.next() {
            if !matches!(transition, Transition::Paired) || arms.len() != 3 || self.half < 2.5 {
                return;
            }
            if roads[other.0].half_width() < roads[side.0].half_width() {
                std::mem::swap(&mut side, &mut other);
            }
            let access = &roads[side.0];
            if access.half_width() > 2. || access.section.placed || access.level != road.level {
                return;
            }
            self.side = Some(side);
        }
        let (index, at) = other;
        let next = &roads[index];
        let Some(dir) = road.section.oneway() else {
            return;
        };
        let expected = if self.end == at { dir } else { dir.reverse() };
        if next.section.placed
            || next.section.oneway() != Some(expected)
            || next.section.class != road.section.class
            || next.level != road.level
            || next.section.lanes(expected) != road.section.lanes(dir)
            || (next.half_width() - self.half).abs() > 0.01
            || !straight(road.bearing(1 - self.end), next.bearing(at))
        {
            return;
        }
        let mut points = frame.lines(transition.axis(index, &next.line));
        if at == 1 {
            points.reverse();
        }
        self.axis.extend(points.into_iter().skip(1));
        self.next = Some(((index, at), run));
    }

    /// Give both pieces of a road split by a tag change the same new end.
    fn store(&self, frame: Frame, line: Line, lines: &mut Vec<(usize, Line)>, roads: &[Road]) {
        let mut push = |(index, at): End, mut points: Line| {
            if at == 1 {
                points.reverse();
            }
            lines.push((index, points.into_iter().map(|p| frame.world(p)).collect()));
        };
        let Some((next, run)) = self.next else {
            push((self.index, self.end), line);
            return;
        };
        let total = length(&line);
        let cut = run.min(total * 0.95);
        push((self.index, self.end), stretch(&line, 0., cut));
        push(next, stretch(&line, cut, total));
        if let Some((index, end)) = self.side {
            // All arms must still share a node after moving the carriageway.
            let mut side = roads[index].line.clone();
            let at = if end == 0 { 0 } else { side.len() - 1 };
            side[at] = frame.world(sample(&line, cut).0);
            lines.push((index, side));
        }
    }

    /// Start on the trunk's tangent and ease back onto the mapped line. Keep the far end
    /// untouched so the next junction retains its approach direction.
    fn aligned(
        &mut self,
        along: Point,
        offset: f64,
        straight: f64,
        finish: f64,
        connected: bool,
    ) -> Option<(Line, usize)> {
        if let Some((_, run)) = self.next
            && finish <= run
        {
            self.axis = stretch(&self.axis, 0., run);
            self.next = None;
        }
        let start = beside(along.map(|v| straight * v), along, offset);
        let (target, tangent) = sample(&self.axis, finish);
        let run = (target[0] - start[0]) * along[0] + (target[1] - start[1]) * along[1];
        let forward = tangent[0] * along[0] + tangent[1] * along[1];
        if run < 1. || forward < if connected { 0.25 } else { 0.5 } {
            return None;
        }
        // Do not pull a branch back across the divider to match a steep tangent.
        let step = (lateral(along, target) - offset).abs();
        let slope = lateral(along, tangent).abs();
        let handle = if connected {
            0.35
        } else if slope > 1e-6 {
            (step / (slope * distance(start, target))).clamp(0.18, 0.35)
        } else {
            0.35
        };
        let mut line = vec![beside([0., 0.], along, offset)];
        line.extend(bezier(
            (start, along.map(|v| -v)),
            (target, tangent),
            0.35,
            handle,
        ));
        let bend = line.len();
        let rest = stretch(&self.axis, finish, length(&self.axis));
        line.extend(rest.into_iter().skip(1));
        Some((line, bend))
    }
}

/// How far `p` is to the left of a line through the origin.
fn lateral(along: Point, p: Point) -> f64 {
    along[0] * p[1] - along[1] * p[0]
}

/// Two independently tangent curves can still overlap on the inside of a bend. Share the
/// correction equally, measuring perpendicular to the other line. Only the curves move.
fn separate(a: &mut [Point], b: &mut [Point], width: f64) -> Option<()> {
    let corrected = |line: &[Point], other: &[Point]| -> Option<Line> {
        line.iter()
            .skip(2)
            .map(|&p| {
                let (right, s, _) = project(other, p);
                let d = right.abs();
                if d >= width {
                    return Some(p);
                }
                if d < width * 0.5 {
                    return None;
                }
                let q = sample(other, s).0;
                Some([0, 1].map(|i| p[i] + (p[i] - q[i]) * (width - d) / (2. * d)))
            })
            .collect()
    };
    // A second pass accounts for the change in tangent on the first pass.
    for _ in 0..2 {
        let l = corrected(a, b)?;
        let r = corrected(b, a)?;
        a[2..].copy_from_slice(&l);
        b[2..].copy_from_slice(&r);
    }
    Some(())
}

/// Only driving lanes can run side by side. A sidewalk, parking or shoulder on the inner
/// edge needs the median from the start. `left` is the branch on the left, looking from
/// the trunk.
fn open_inside(section: &CrossSection, at: usize, left: bool) -> bool {
    let inner = if left == (at == 0) {
        section.parts.last()
    } else {
        section.parts.first()
    };
    inner.is_some_and(|p| p.strip.travel())
}

/// Offset of the opposing-traffic divider, including any shift for a turn pocket.
fn divider(main: &CrossSection, end: usize) -> f64 {
    let before = main
        .parts
        .iter()
        .take_while(|p| p.strip.traffic() != Some(Direction::Forward))
        .map(|p| p.width)
        .sum::<f64>();
    (main.line_offset - before) * if end == 0 { -1. } else { 1. }
}

/// Two complementary one-way arms and one undivided road on the same level.
fn trunk_index(roads: [&Road; 3]) -> Option<usize> {
    let mut trunks = roads
        .iter()
        .enumerate()
        .filter(|(_, r)| r.section.oneway().is_none());
    let (trunk, main) = trunks.next()?;
    let fits = trunks.next().is_none()
        && roads.iter().all(|r| {
            r.section.class != RoadClass::Link
                && !r.section.placed
                && r.level == main.level
                && !r.has_centre_turn()
        });
    fits.then_some(trunk)
}

/// The approach direction and the order of the arms are fixed before any branch is moved.
struct Fork {
    frame: Frame,
    angles: [f64; 3],
    trunk: usize,
}

impl Fork {
    fn new(roads: &[Road], ends: [End; 3], trunk: usize) -> Self {
        let (index, end) = ends[trunk];
        let line = &roads[index].line;
        Self {
            frame: Frame::new(line[if end == 0 { 0 } else { line.len() - 1 }]),
            angles: ends.map(|(i, at)| roads[i].bearing(at)),
            trunk,
        }
    }

    /// How far a branch bends off the trunk, positive to the left.
    fn turn(&self, i: usize) -> f64 {
        (self.angles[i] - self.angles[self.trunk]).rem_euclid(TAU) - PI
    }

    fn bends(&self, i: usize) -> bool {
        bend(self.angles[i], self.angles[self.trunk]) > 35_f64.to_radians()
    }
}

/// A median: looking from the two-way road, one branch arrives and one leaves.
fn divide(
    roads: &[Road],
    network: &Ends,
    lines: &Lines,
    ends: [End; 3],
) -> Option<Vec<(usize, Line)>> {
    let trunk = trunk_index(ends.map(|(i, _)| &roads[i]))?;
    let main = &roads[ends[trunk].0].section;
    let end = ends[trunk].1;
    let fork = Fork::new(roads, ends, trunk);
    // The left carriageway arrives, the right one leaves (right-hand traffic).
    let mut branches = [None, None];
    for i in (0..3).filter(|&i| i != trunk) {
        let (index, at) = ends[i];
        let section = &roads[index].section;
        let traffic = section.oneway()?;
        let outgoing = (at == 0) == (traffic == Direction::Forward);
        let direction = if outgoing == (end == 1) {
            Direction::Forward
        } else {
            Direction::Backward
        };
        let turn = fork.turn(i);
        if main.lanes(direction) != section.lanes(traffic)
            || fork.bends(i)
            || outgoing == (turn > 0.) && turn.abs() > 5_f64.to_radians()
            || !open_inside(section, at, !outgoing)
        {
            return None;
        }
        let branch = Branch::new(
            ends[i],
            &roads[index],
            Transition::Median(lines),
            fork.frame,
        );
        branches[usize::from(outgoing)] = Some(branch);
    }
    fit(
        roads,
        network,
        &fork,
        branches,
        divider(main, end),
        Transition::Median(lines),
    )
}

fn fit(
    roads: &[Road],
    network: &Ends,
    fork: &Fork,
    branches: [Option<Branch>; 2],
    divider: f64,
    transition: Transition<'_>,
) -> Option<Vec<(usize, Line)>> {
    let [Some(mut left), Some(mut right)] = branches else {
        return None;
    };
    let forward = fork.angles[fork.trunk] + PI;
    let along = [forward.cos(), forward.sin()];
    left.extend(roads, network, fork.frame, transition);
    right.extend(roads, network, fork.frame, transition);

    // Rustile tests the gap at whole metres in spherical Mercator. At
    // Griviței the last sample falls at 26.01 m there but 25.98 m in the
    // route frame. Keep the actual lane offsets in the route frame.
    let mercator = |p: Point| [p[0], p[1] * M_PER_DEG_LON / M_PER_DEG_LAT];
    let [x, y] = mercator(along);
    let direction = [x / x.hypot(y), y / x.hypot(y)];
    let mut reach = 60_f64;
    let [a, b] = [&left, &right].map(|branch| {
        let far = roads[branch.index].nodes[1 - branch.end];
        // Reserve half the road if the same two branches meet a second trunk.
        let both = network.get(&far).is_some_and(|arms| {
            arms.iter().any(|a| a.0 == left.index) && arms.iter().any(|a| a.0 == right.index)
        });
        let axis: Line = branch.axis.iter().copied().map(mercator).collect();
        reach = reach.min(length(&axis) * if both { 0.45 } else { 0.75 });
        axis
    });
    let clear = (1..=reach as u32).map(f64::from).find(|&s| {
        lateral(direction, sample(&a, s).0) - lateral(direction, sample(&b, s).0)
            >= left.half + right.half
    })?;
    // Keep a straight approach for the divider, then ease the lines apart over roughly the
    // distance it took the mapped ways to clear one another.
    // A mapped exit may bend sharply just past the split. Join it
    // beyond the bend to avoid a second turn back towards the ring.
    let connected = matches!(transition, Transition::Connected);
    let finish = (clear * if connected { 1.5 } else { 1.25 }).min(reach);
    let straight = clear * if connected { 0.25 } else { 0.4 };
    let mut lines = Vec::new();
    let (mut a, n) = left.aligned(along, divider + left.half, straight, finish, connected)?;
    let (mut b, m) = right.aligned(along, divider - right.half, straight, finish, connected)?;
    if matches!(transition, Transition::Paired | Transition::Connected) {
        separate(&mut a[..n], &mut b[..m], left.half + right.half)?;
    }
    left.store(fork.frame, a, &mut lines, roads);
    right.store(fork.frame, b, &mut lines, roads);
    Some(lines)
}

/// Where a short one-way road connects a merge to a split, the four branches share one lane
/// grid. Fits the branches at one end of that road.
fn fork_end(
    roads: &[Road],
    network: &Ends,
    index: usize,
    end: usize,
    transition: Transition<'_>,
) -> Option<Vec<(usize, Line)>> {
    let road = &roads[index];
    let arms: [End; 3] = network.get(&road.nodes[end])?.as_slice().try_into().ok()?;
    let trunk = arms.iter().position(|a| *a == (index, end))?;
    let main = &road.section;
    let traffic = main.oneway()?;
    let leaves = (end == 0) == (traffic == Direction::Forward);
    let fork = Fork::new(roads, arms, trunk);
    let mut order = [(trunk + 1) % 3, (trunk + 2) % 3];
    order.sort_by(|&a, &b| fork.turn(a).total_cmp(&fork.turn(b)));
    let mut branches = [None, None];
    let mut count = 0;
    let mut right = 0;
    for (side, i) in order.into_iter().enumerate() {
        let (id, at) = arms[i];
        let branch = &roads[id];
        let section = &branch.section;
        let dir = section.oneway()?;
        if ((at == 0) == (dir == Direction::Forward)) == leaves
            || fork.bends(i)
            || section.placed
            || !open_inside(section, at, side == 1)
            || section.class != RoadClass::Other
            || branch.level != road.level
            || branch.has_centre_turn()
        {
            return None;
        }
        count += section.lanes(dir);
        if side == 0 {
            right = count;
        }
        branches[1 - side] = Some(Branch::new(arms[i], branch, transition, fork.frame));
    }
    if count != main.lanes(traffic) {
        return None;
    }
    // The boundary between the lanes of the two branches.
    let before = if end == 0 { right } else { count - right };
    let edge = main.parts.iter().take_while(|p| !p.strip.travel());
    let lanes = main.parts.iter().filter(|p| p.strip.travel()).take(before);
    let boundary = main.line_offset - edge.chain(lanes).map(|p| p.width).sum::<f64>();
    let offset = if end == 0 { -boundary } else { boundary };
    fit(roads, network, &fork, branches, offset, transition)
}

/// Fits both ends of a short road between a merge and a split, or neither.
fn pair_forks(roads: &[Road], network: &Ends, splits: &mut BTreeSet<Node>, lines: &mut Lines) {
    // In way order, whatever order the route met them in.
    let around: BTreeSet<(i64, u32, usize)> = network
        .values()
        .flatten()
        .map(|&(i, _)| (roads[i].way, roads[i].first, i))
        .collect();
    for (.., index) in around {
        let road = &roads[index];
        let main = &road.section;
        if main.placed
            || main.class != RoadClass::Other
            || main.parts.len() < 3
            || road.nodes[0] == road.nodes[1]
            || !(1.0..=SHORT).contains(&road.length)
            || !road
                .nodes
                .iter()
                .all(|n| network.get(n).is_some_and(|arms| arms.len() == 3) && !splits.contains(n))
            || main.oneway().is_none_or(|d| main.lanes(d) < 3)
            || road.has_centre_turn()
        {
            continue;
        }
        let [Some(first), Some(last)] =
            [0, 1].map(|at| fork_end(roads, network, index, at, Transition::Paired))
        else {
            continue;
        };
        if lines.contains_key(&index)
            || first
                .iter()
                .chain(&last)
                .any(|(i, _)| lines.contains_key(i))
            || first.iter().any(|(i, _)| last.iter().any(|(j, _)| i == j))
        {
            continue;
        }
        lines.extend(first);
        lines.extend(last);
        splits.extend(road.nodes);
    }
}

/// Fits the medians of a network. Returns the nodes where they start, and the moved lines.
fn align(roads: &[Road], network: &Ends) -> (BTreeSet<Node>, Lines) {
    let mut splits = BTreeSet::new();
    let mut lines = Lines::new();
    for (&node, arms) in network {
        if let &[a, b, c] = arms.as_slice()
            && let Some(moved) = divide(roads, network, &lines, [a, b, c])
        {
            splits.insert(node);
            lines.extend(moved);
        }
    }
    (splits, lines)
}

#[cfg(test)]
mod tests {
    use super::super::streets::tests::{Tags, drive, network, y_at};

    const ROAD: Tags<'_> = &[("highway", "primary"), ("lanes", "4")];
    const HALF: Tags<'_> = &[("highway", "primary"), ("lanes", "2"), ("oneway", "yes")];
    const PATH: Tags<'_> = &[("highway", "footway")];

    /// A four-lane road that divides at the origin. The carriageways are mapped from one node
    /// and are 12 m apart after 40 m.
    fn median(path: bool) -> crate::Graph {
        let points = [
            [-200., 0.],
            [0., 0.],
            [40., -6.],
            [200., -6.],
            [40., 6.],
            [200., 6.],
            [20., -3.],
            [20., -30.],
        ];
        let mut ways: Vec<(&[usize], Tags<'_>)> =
            vec![(&[0, 1], ROAD), (&[1, 6, 2, 3], HALF), (&[5, 4, 1], HALF)];
        if path {
            ways.push((&[7, 6], PATH));
        }
        network(&points, &ways)
    }

    #[test]
    fn lanes_run_straight_into_a_carriageway() {
        for path in [false, true] {
            let line = drive(&median(path), 0, 3);
            // The right lane, whose centre is 5.25 m right of the road's line, and later
            // 1.75 m right of the carriageway's.
            for (x, y) in [(-50., -5.25), (-5., -5.25), (5., -5.25), (150., -7.75)] {
                assert!((y_at(&line, x) - y).abs() < 0.1, "{x}: {}", y_at(&line, x));
            }
            // It only ever moves away from the other carriageway.
            assert!(
                line.windows(2).all(|w| w[1][1] <= w[0][1] + 0.02),
                "{line:?}"
            );
        }
    }

    #[test]
    fn both_directions_fit_alike() {
        let there = drive(&median(false), 0, 3);
        let back = drive(&median(false), 5, 0);
        for x in [-20., 0., 10., 25., 60.] {
            assert!(
                (y_at(&there, x) + y_at(&back.iter().rev().copied().collect::<Vec<_>>(), x)).abs()
                    < 0.1
            );
        }
    }

    #[test]
    fn a_footway_at_a_bend_does_not_shorten_the_median_taper() {
        // Calea Circumvalațiunii, in metres along and left of the two-way road.
        let points = [
            [-56.7, 0.],
            [0., 0.],
            [12.52, -4.88],
            [29.8, -5.3],
            [10.4, 3.8],
            [21.5, 4.0],
            [12., -20.],
        ];
        let trunk = &[
            ("highway", "primary"),
            ("lanes", "5"),
            ("lanes:forward", "3"),
            ("lanes:backward", "2"),
            ("sidewalk", "both"),
        ];
        let branch = &[
            ("highway", "primary"),
            ("oneway", "yes"),
            ("lanes", "3"),
            ("sidewalk", "both"),
        ];
        for incoming in [false, true] {
            let mut roads = [vec![0, 1], vec![1, 2, 3], vec![5, 4, 1]];
            let mut points = points;
            if incoming {
                for road in &mut roads {
                    road.reverse();
                }
                for p in &mut points {
                    p[0] = -p[0];
                }
            }
            let mut ways: Vec<(&[usize], Tags<'_>)> =
                vec![(&roads[0], trunk), (&roads[1], branch), (&roads[2], HALF)];
            let (from, to) = if incoming { (3, 0) } else { (0, 3) };
            let whole = drive(&network(&points, &ways), from, to);
            ways.push((&[6, 2], PATH));
            let split = drive(&network(&points, &ways), from, to);
            for x in [-12., -6., 0., 6., 12.] {
                assert!((y_at(&whole, x) - y_at(&split, x)).abs() < 0.1);
                // The outside lane stays to the right of its divider (5.25 m).
                assert!(y_at(&split, x) < -6., "{x}: {}", y_at(&split, x));
            }
        }
    }

    #[test]
    fn short_carriageway_keeps_the_outside_lane_before_a_right_turn() {
        // Calea Sever Bocu. A path splits the road at the end of its diagonal.
        let points = [
            [-100., 0.],
            [0., 0.],
            [9.6, -2.7],
            [25., -2.4],
            [10., 3.1],
            [25., 3.3],
            [20., -50.],
            [10., -20.],
        ];
        let g = network(
            &points,
            &[
                (&[0, 1], ROAD),
                (&[1, 2, 3], HALF),
                (&[5, 4, 1], HALF),
                (&[3, 6], &[("highway", "secondary")]),
                (&[7, 2], PATH),
            ],
        );
        let line = drive(&g, 0, 6);
        // The turn must not start early enough to cut the inside curb.
        assert!(y_at(&line, 18.) > -5., "{line:?}");
        for x in [-8., -4., 0., 4., 8.] {
            assert!(y_at(&line, x) < -4., "{line:?}");
        }
    }

    #[test]
    fn widening_carriageway_does_not_swing_inwards() {
        let points = [
            [-25., 0.],
            [0., 0.],
            [12., -5.],
            [55., -5.],
            [12., 5.],
            [55., 5.],
        ];
        let wide = &[("highway", "primary"), ("lanes", "4"), ("oneway", "yes")];
        let g = network(
            &points,
            &[(&[0, 1], ROAD), (&[1, 2, 3], wide), (&[5, 4, 1], wide)],
        );
        let line = drive(&g, 0, 3);
        assert!(
            line.windows(2).all(|p| p[1][1] <= p[0][1] + 0.01),
            "{line:?}"
        );
    }

    #[test]
    fn last_metre_of_a_short_median_counts_for_clearance() {
        // The two axes clear 7 m at the last whole metre in the tile frame.
        let points = [[-100., 0.], [0., 0.], [34.4, -4.65], [34.4, 4.65]];
        let g = network(
            &points,
            &[(&[0, 1], ROAD), (&[1, 2], HALF), (&[3, 1], HALF)],
        );
        let line = drive(&g, 0, 2);
        assert!((y_at(&line, 5.) + 5.25).abs() < 0.05, "{line:?}");
    }
}
