//! Where rustile draws lanes that come and go: turn lanes that open beside a road that
//! carries on, and the entry and exit lanes of motorways.
//!
//! This mirrors `lanes.rs` of rustile's `rustile-streets`, so the drawn route stays inside the
//! drawn lanes. Change both together. Distances are in metres.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::f64::consts::{PI, TAU};
use std::rc::Rc;

use super::{M_PER_DEG_LAT, M_PER_DEG_LON};
use crate::section::{CrossSection, Direction, RoadClass};
use crate::{Coord, Graph, SegmentId, VertexId};

/// Length of an entry or exit lane without its taper.
pub(super) const SLIP_LANE: f64 = 150.;

/// One end of a segment: 0 where it starts along its way, 1 where it stops.
pub(super) type End = (SegmentId, usize);

/// One road at a vertex.
#[derive(Clone)]
pub(super) struct Arm {
    pub at: End,
    way: i64,
    pub section: CrossSection,
    /// Direction away from the vertex over the first metres, in radians.
    pub bearing: f64,
}

/// A slip road that joins or leaves a motorway.
pub(super) struct Slip {
    /// The motorway before an exit or after an entry, which has the lane for the slip road.
    pub lane: End,
    /// The motorway on the other side of the vertex.
    pub through: End,
    pub link: SegmentId,
    /// The slip road is on the left of the segment with the lane, seen along its way.
    left: bool,
    /// The slip road is on the left of `through`, seen along its way.
    through_left: bool,
    /// The lane is on the map already.
    mapped: bool,
}

/// A lane that rustile adds at one end of a motorway segment.
#[derive(Debug, Clone, Copy)]
pub(super) struct Extra {
    /// From the OSM line to the lane's centre, positive to the right along the way.
    pub offset: f64,
    /// How far it reaches from that end.
    pub length: f64,
}

/// A way that ends at or passes a vertex, that end, and its direction away from the vertex.
type WayEnd = (i64, End, f64);

/// Cross-sections as rustile places them. Remembers the ways and vertices it has looked at.
pub(super) struct Streets<'g> {
    graph: &'g Graph,
    shifts: HashMap<i64, f64>,
    ends: RefCell<HashMap<VertexId, Rc<[WayEnd]>>>,
    met: RefCell<HashMap<VertexId, Rc<[Arm]>>>,
}

pub(super) fn straight(a: f64, b: f64) -> bool {
    bend(a, b) <= 35_f64.to_radians()
}

/// How far two roads at a vertex are from running straight on into each other, in radians.
pub(super) fn bend(a: f64, b: f64) -> f64 {
    ((a - b).rem_euclid(TAU) - PI).abs()
}

/// Local metres around the first point.
fn local(shape: &[Coord]) -> Vec<[f64; 2]> {
    let o = shape[0];
    let lon = M_PER_DEG_LON * o.lat().to_radians().cos();
    shape
        .iter()
        .map(|p| {
            [
                (p.lon() - o.lon()) * lon,
                (p.lat() - o.lat()) * M_PER_DEG_LAT,
            ]
        })
        .collect()
}

/// The point `s` metres along a line, and the direction there.
pub(super) fn sample(line: &[[f64; 2]], s: f64) -> ([f64; 2], [f64; 2]) {
    let mut run = 0.;
    let mut last = (line[0], [1., 0.]);
    for w in line.windows(2) {
        let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
        let len = dx.hypot(dy);
        if len < 1e-9 {
            continue;
        }
        let d = [dx / len, dy / len];
        if run + len >= s {
            let t = s - run;
            return ([w[0][0] + d[0] * t, w[0][1] + d[1] * t], d);
        }
        run += len;
        last = (w[1], d);
    }
    last
}

/// The nearest point of a line: how far `p` is to the right of it, how far along, and the
/// direction there.
pub(super) fn project(line: &[[f64; 2]], p: [f64; 2]) -> (f64, f64, [f64; 2]) {
    let mut run = 0.;
    let mut best = (f64::INFINITY, 0., 0., [1., 0.]);
    for w in line.windows(2) {
        let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
        let len = dx.hypot(dy);
        if len < 1e-9 {
            continue;
        }
        let d = [dx / len, dy / len];
        let q = [p[0] - w[0][0], p[1] - w[0][1]];
        let t = (q[0] * d[0] + q[1] * d[1]).clamp(0., len);
        let off = (q[0] - d[0] * t).hypot(q[1] - d[1] * t);
        if off < best.0 {
            let right = (q[0] * d[1] - q[1] * d[0]).signum() * off;
            best = (off, right, run + t, d);
        }
        run += len;
    }
    (best.1, best.2, best.3)
}

/// Lead a slip road's line along the lane beside the main road instead of from that road's
/// centre line, up to where the slip road itself is that far out. Both lines start at the
/// vertex, in local metres; `lane` is the distance of the lane's centre to the right of
/// `main`. Returns whether the line gets that far out.
pub(super) fn beside(link: &mut [[f64; 2]], main: &[[f64; 2]], lane: f64) -> bool {
    let clear = link
        .iter()
        .position(|&p| project(main, p).0 * lane.signum() >= lane.abs());
    let until = clear.unwrap_or(link.len());
    for p in &mut link[..until] {
        let (_, along, d) = project(main, *p);
        let on = sample(main, along).0;
        *p = [on[0] + d[1] * lane, on[1] - d[0] * lane];
    }
    clear.is_some()
}

impl<'g> Streets<'g> {
    pub(super) fn new(graph: &'g Graph) -> Self {
        Self {
            graph,
            shifts: HashMap::new(),
            ends: RefCell::default(),
            met: RefCell::default(),
        }
    }

    pub(super) fn graph(&self) -> &'g Graph {
        self.graph
    }

    /// A segment's cross-section where rustile draws it.
    pub(super) fn section(&mut self, id: SegmentId) -> Option<CrossSection> {
        let mut section = CrossSection::read(self.graph.facts(id)?)?;
        if section.has_pockets() {
            let way = self.graph.segments()[id.0 as usize].span.way;
            section.line_offset += self.shift(way);
        }
        Some(section)
    }

    /// The ways that meet at a vertex, one-way roads that only arrive included, with their
    /// directions away from it over the first metres, in radians.
    fn ends(&self, v: VertexId) -> Rc<[WayEnd]> {
        if let Some(known) = self.ends.borrow().get(&v) {
            return known.clone();
        }
        let ends: Rc<[WayEnd]> = self.look_around(v).into();
        self.ends.borrow_mut().insert(v, ends.clone());
        ends
    }

    fn look_around(&self, v: VertexId) -> Vec<WayEnd> {
        let graph = self.graph;
        let c = graph.vertices()[v.0 as usize].coord;
        let mut ends = Vec::new();
        // The graph has no list of arriving arcs, so look around the vertex.
        let unit = 1e-7;
        let around = [
            c.lon() - unit,
            c.lat() - unit,
            c.lon() + unit,
            c.lat() + unit,
        ];
        graph.index().visit(graph, around, |id| {
            let s = &graph.segments()[id.0 as usize];
            for (end, vertex) in [s.from, s.to].into_iter().enumerate() {
                if vertex == v {
                    ends.push((s.span.way, s.span.first, id, end));
                }
            }
        });
        // In way order, whatever the numbering of the graph.
        ends.sort_unstable_by_key(|&(way, first, id, end)| (way, first, end, id.0));
        ends.into_iter()
            .map(|(way, _, id, end)| {
                let line = self.away((id, end));
                let p = sample(&line, 5_f64.min(length(&line) / 2.)).0;
                (way, (id, end), p[1].atan2(p[0]))
            })
            .collect()
    }

    /// The roads among [`Self::ends`], with their cross-sections as tagged.
    fn arms(&self, ends: &[WayEnd]) -> Vec<Arm> {
        ends.iter()
            .filter_map(|&(way, at, bearing)| {
                let section = CrossSection::read(self.graph.facts(at.0)?)?;
                let road = section.parts.iter().any(|p| p.strip.travel());
                road.then_some(Arm {
                    at,
                    way,
                    section,
                    bearing,
                })
            })
            .collect()
    }

    /// Whether nothing but one way passes a vertex, or only paths join it there.
    pub(super) fn passes(&self, v: VertexId) -> bool {
        self.ends(v).len() == 2 || self.meeting(v).len() == 2
    }

    /// The roads that meet at a vertex, paths left out, in way order, with their
    /// cross-sections as tagged.
    pub(super) fn meeting(&self, v: VertexId) -> Rc<[Arm]> {
        if let Some(known) = self.met.borrow().get(&v) {
            return known.clone();
        }
        let arms: Rc<[Arm]> = self.arms(&self.ends(v)).into();
        self.met.borrow_mut().insert(v, arms.clone());
        arms
    }

    /// The same where three or more ways meet. Cheap where they do not.
    pub(super) fn junction(&self, v: VertexId) -> Option<Rc<[Arm]>> {
        (self.ends(v).len() >= 3).then(|| self.meeting(v))
    }

    /// A segment's line in local metres, starting at one of its ends.
    fn away(&self, (id, end): End) -> Vec<[f64; 2]> {
        let mut shape = self.graph.shape(id).to_vec();
        if end == 1 {
            shape.reverse();
        }
        local(&shape)
    }

    /// Metres to add to the line offset of a way, so its through lanes line up with the
    /// road it continues. One end that needs the way where it is wins over the other.
    fn shift(&mut self, way: i64) -> f64 {
        if let Some(&known) = self.shifts.get(&way) {
            return known;
        }
        let mut stack = vec![(way, 1_f64)];
        let mut group = HashMap::<i64, f64>::new();
        let mut offset: Option<f64> = None;
        while let Some((id, sign)) = stack.pop() {
            if let Some(&known) = group.get(&id) {
                if known.is_sign_negative() != sign.is_sign_negative() {
                    offset = Some(0.);
                }
                continue;
            }
            group.insert(id, sign);
            if let Some(shift) = self.way_shift(id, sign, &mut stack) {
                let value = sign * shift;
                offset = Some(if offset.is_some_and(|s| !s.total_cmp(&value).is_eq()) {
                    0.
                } else {
                    value
                });
            }
        }
        let shift = offset.unwrap_or_default();
        self.shifts
            .extend(group.into_iter().map(|(id, sign)| (id, sign * shift)));
        shift
    }

    fn way_shift(&self, way: i64, sign: f64, stack: &mut Vec<(i64, f64)>) -> Option<f64> {
        let vertices: BTreeSet<u32> = self
            .graph
            .way_rows(way)
            .flat_map(|i| {
                let s = &self.graph.segments()[i];
                [s.from.0, s.to.0]
            })
            .collect();
        let mut kept: Option<f64> = None;
        for v in vertices {
            let ends = self.ends(VertexId(v));
            // Most vertices lie inside the way, which continues in itself there and learns
            // nothing. The directions show that without reading any tags.
            let ends_here = ends.iter().enumerate().any(|(i, a)| {
                a.0 == way
                    && ends
                        .iter()
                        .enumerate()
                        .filter(|&(j, _)| i != j)
                        .min_by(|(_, x), (_, y)| bend(a.2, x.2).total_cmp(&bend(a.2, y.2)))
                        .is_some_and(|(_, next)| next.0 != way || !straight(a.2, next.2))
            });
            if !ends_here {
                continue;
            }
            let arms = self.arms(&ends);
            for i in (0..arms.len()).filter(|&i| arms[i].way == way) {
                if arms.len() == 2 {
                    let (a, b) = (&arms[i], &arms[1 - i]);
                    let reversed = a.at.1 == b.at.1;
                    if a.way != b.way
                        && straight(a.bearing, b.bearing)
                        && same_pocket(&a.section, &b.section, reversed)
                    {
                        stack.push((b.way, if reversed { -sign } else { sign }));
                        continue;
                    }
                }
                let Some(shift) = pocket_shift(&arms, i) else {
                    continue;
                };
                kept = Some(match kept {
                    Some(k) if k == 0. || (shift != 0. && (shift.abs(), shift) <= (k.abs(), k)) => {
                        k
                    }
                    _ => shift,
                });
            }
        }
        kept
    }

    /// The slip road at a vertex where exactly a motorway and a slip road meet.
    pub(super) fn slip(&self, v: VertexId) -> Option<Slip> {
        let arms = self.junction(v)?;
        if arms.len() != 3 {
            return None;
        }
        let link = arms.iter().find(|a| a.section.class == RoadClass::Link)?;
        // Traffic on an entry arrives at the vertex, on an exit it leaves it.
        let arrives = |a: &Arm| {
            let along = a.section.oneway()?;
            Some((a.at.1 == 1) == (along == Direction::Forward))
        };
        let entry = arrives(link)?;
        let (mut lane, mut through) = (None, None);
        for arm in arms.iter().filter(|a| a.at != link.at) {
            if arm.section.class != RoadClass::Fast {
                return None;
            }
            if arrives(arm)? == entry {
                through = Some(arm);
            } else {
                lane = Some(arm);
            }
        }
        let (lane, through) = (lane?, through?);
        if !straight(lane.bearing, through.bearing) {
            return None;
        }
        let count = |a: &Arm| a.section.oneway().map_or(0, |d| a.section.lanes(d));
        let mapped = match count(lane).checked_sub(count(through))? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let turn = (link.bearing - lane.bearing).rem_euclid(TAU) - PI;
        let left = (turn < 0.) == (lane.at.1 == 0);
        Some(Slip {
            lane: lane.at,
            through: through.at,
            link: link.at.0,
            left,
            through_left: left == (lane.section.oneway() == through.section.oneway()),
            mapped,
        })
    }

    /// Lanes that rustile adds at the start and end of a motorway segment.
    pub(super) fn extras(&mut self, id: SegmentId) -> [Option<Extra>; 2] {
        let Some(section) = self.section(id).filter(|s| s.class == RoadClass::Fast) else {
            return [None; 2];
        };
        // Bridges and tunnels keep the lanes on the map.
        if self.graph.facts(id).is_none_or(|f| {
            f.get("layer").is_some_and(|l| l != "0")
                || f.get("covered") == Some("yes")
                || ["bridge", "tunnel"]
                    .iter()
                    .any(|k| f.get(k).is_some_and(|v| !matches!(v, "no" | "")))
        }) {
            return [None; 2];
        }
        let s = &self.graph.segments()[id.0 as usize];
        let vertices = [s.from, s.to];
        let mut plan = [None; 2];
        for end in [0, 1] {
            let Some(slip) = self.slip(vertices[end]) else {
                continue;
            };
            plan[end] = if slip.lane == (id, end) {
                (!slip.mapped).then_some((slip.left, SLIP_LANE))
            } else {
                self.alongside(&slip)
                    .filter(|&run| run > 5.)
                    .map(|run| (slip.through_left, run))
            };
        }
        let total = length(&self.away((id, 0)));
        let extra = |left: bool, length: f64| {
            let outside = section.outside(left);
            Extra {
                offset: if left { -outside } else { outside },
                length,
            }
        };
        if let [Some((a, s)), Some((b, t))] = plan
            && a == b
            && s + t > total - 0.5 * SLIP_LANE
        {
            // One lane serves both.
            return [Some(extra(a, total)); 2];
        }
        let most = total
            * if plan.iter().all(Option::is_some) {
                0.35
            } else {
                0.6
            };
        plan.map(|p| p.map(|(left, run)| extra(left, run.min(most))))
    }

    /// How far from the vertex the slip road runs in the lane beside the motorway.
    fn alongside(&mut self, slip: &Slip) -> Option<f64> {
        let main = self.away(slip.through);
        // Both start at the vertex, so they share their local metres.
        let end = usize::from(
            self.graph.segments()[slip.link.0 as usize].from != self.vertex(slip.through),
        );
        let link = self.away((slip.link, end));
        let target = self.section(slip.through.0)?.outside(slip.through_left);
        let steps = (length(&link).min(2. * SLIP_LANE) / 2.) as u32;
        (0..=steps)
            .map(|i| project(&main, sample(&link, f64::from(i) * 2.).0))
            .find(|p| p.0.abs() >= target)
            .map(|p| p.1)
    }

    pub(super) fn vertex(&self, (id, end): End) -> VertexId {
        let s = &self.graph.segments()[id.0 as usize];
        if end == 0 { s.from } else { s.to }
    }
}

pub(super) fn length(line: &[[f64; 2]]) -> f64 {
    line.windows(2)
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .sum()
}

/// A change of way id inside a turn pocket does not end the pocket. Compare in
/// travel order, including widths in metres, even if the second way was drawn backwards.
fn same_pocket(a: &CrossSection, b: &CrossSection, reversed: bool) -> bool {
    let pockets = a.pockets();
    let mut next = b.pockets();
    if reversed {
        next.reverse();
    }
    if !pockets.iter().any(|p| p.0 > 0) || pockets != next || a.class != b.class {
        return false;
    }
    let first = a
        .parts
        .iter()
        .filter(|p| p.strip.travel())
        .map(|p| (p.strip.traffic(), p.width));
    let second = b
        .parts
        .iter()
        .filter(|p| p.strip.travel())
        .map(|p| (p.strip.traffic(), p.width));
    if reversed {
        first.eq(second.rev().map(|(d, w)| (d.map(Direction::reverse), w)))
    } else {
        first.eq(second)
    }
}

/// A wider one-way road fed by two whole carriageways already has all its lanes.
/// Turn arrows at its other end do not mean those lanes open beside the first road.
/// A single lane that joins from a side street does open beside the through lanes.
fn supplied_by_merge(arms: &[Arm], i: usize) -> bool {
    let section = &arms[i].section;
    let end = arms[i].at.1;
    let incoming = |j: usize| {
        let other = &arms[j];
        let dir = other.section.oneway()?;
        ((other.at.1 == 1) == (dir == Direction::Forward)
            && other.section.class == RoadClass::Other
            && straight(arms[i].bearing, other.bearing))
        .then(|| other.section.lanes(dir))
    };
    arms.len() == 3
        && section.class == RoadClass::Other
        && section.oneway().is_some_and(|dir| {
            (end == 0) == (dir == Direction::Forward)
                && incoming((i + 1) % 3)
                    .zip(incoming((i + 2) % 3))
                    .is_some_and(|(a, b)| a.min(b) > 1 && a + b == section.lanes(dir))
        })
}

/// How far to move the road at `arms[i]` so the lanes that carry on line up at this vertex.
/// Zero means it must stay: the road it continues has just as many lanes. `None` says
/// nothing about it.
fn pocket_shift(arms: &[Arm], i: usize) -> Option<f64> {
    let Arm {
        at: (_, end),
        way,
        section,
        bearing,
    } = &arms[i];
    if !section.has_pockets() {
        return None;
    }
    let next = arms
        .iter()
        .enumerate()
        .filter(|&(j, a)| {
            i != j && a.section.class != RoadClass::Link && straight(*bearing, a.bearing)
        })
        .map(|(_, a)| a)
        .min_by(|a, b| bend(*bearing, a.bearing).total_cmp(&bend(*bearing, b.bearing)))
        .filter(|a| a.way != *way)?;
    // Lanes along and against the way, counted in this way's direction.
    let turned = next.at.1 == *end;
    let ahead = |d: Direction| next.section.lanes(if turned { d.reverse() } else { d });
    if supplied_by_merge(arms, i)
        || section
            .parts
            .iter()
            .filter_map(|p| p.strip.traffic())
            .all(|d| ahead(d) == section.lanes(d))
    {
        return Some(0.);
    }
    let pockets = section.pockets();
    let mut shift = 0.;
    for (side, &(count, width)) in pockets.iter().enumerate().filter(|(_, p)| p.0 > 0) {
        let own = section.oneway().unwrap_or(if side == 1 {
            Direction::Forward
        } else {
            Direction::Backward
        });
        if ahead(own) + count == section.lanes(own)
            || ahead(own) + pockets[0].0 + pockets[1].0 == section.lanes(own)
        {
            shift += if side == 0 { width / 2. } else { -width / 2. };
        }
    }
    // A motorway lane that starts or ends at a slip road is on the slip road's side.
    if shift == 0.
        && let Some(own) = section
            .oneway()
            .filter(|_| section.class == RoadClass::Fast && next.section.class == RoadClass::Fast)
        && ahead(own) + 1 == section.lanes(own)
        && let Some(link) = arms.iter().find(|a| a.section.class == RoadClass::Link)
        && let Some(lane) = section.parts.iter().find(|p| p.strip.travel())
    {
        let turn = (link.bearing - bearing).rem_euclid(TAU) - PI;
        let left = (turn < 0.) == (*end == 0);
        shift = if left {
            lane.width / 2.
        } else {
            -lane.width / 2.
        };
    }
    (shift != 0.).then_some(shift)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{GraphBuilder, Mode, Span};

    pub(in crate::lanes) type Tags<'a> = &'a [(&'a str, &'a str)];
    /// Metres to degrees near the equator.
    const LON: f64 = 1. / M_PER_DEG_LON;
    const LAT: f64 = 1. / M_PER_DEG_LAT;

    /// Ways 1, 2, … along the numbered points (in metres). A way is cut into segments at the
    /// points where another one ends.
    pub(in crate::lanes) fn network(points: &[[f64; 2]], ways: &[(&[usize], Tags<'_>)]) -> Graph {
        let coord = |i: usize| Coord::from_degrees(points[i][1] * LAT, points[i][0] * LON);
        let mut b = GraphBuilder::default();
        let v: Vec<VertexId> = (0..points.len())
            .map(|i| b.vertex(i as i64 + 1, coord(i), 7).unwrap())
            .collect();
        for (&(refs, tags), way) in ways.iter().zip(1..) {
            let facts = tags
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            let class = b.add_class(&facts).unwrap();
            let ends = |i: usize| ways.iter().any(|w| w.0[0] == i || w.0.last() == Some(&i));
            let cuts: Vec<usize> = (0..refs.len()).filter(|&k| ends(refs[k])).collect();
            for cut in cuts.windows(2) {
                let (first, last) = (cut[0], cut[1]);
                let span = Span {
                    way,
                    first: first as u32,
                    last: last as u32,
                };
                let inner: Vec<Coord> = refs[first + 1..last].iter().map(|&i| coord(i)).collect();
                b.classified_segment(v[refs[first]], v[refs[last]], span, &inner, class)
                    .unwrap();
            }
        }
        b.build().unwrap()
    }

    const SINGLE: Tags<'_> = &[("highway", "primary"), ("oneway", "yes"), ("lanes", "1")];
    const POCKET: Tags<'_> = &[
        ("highway", "primary"),
        ("oneway", "yes"),
        ("lanes", "2"),
        ("turn:lanes", "through|right"),
    ];

    /// Metres right of travel of each traversal of a drive along the x axis.
    fn offsets(first: Tags<'_>, second: Tags<'_>) -> Vec<f64> {
        let g = network(
            &[[0., 0.], [100., 0.], [200., 0.]],
            &[(&[0, 1], first), (&[1, 2], second)],
        );
        let policy = g.default_policy(Mode::Car);
        let route = policy
            .route_vertices(VertexId(0), VertexId(2), false)
            .unwrap();
        let path = policy.lane_path(&route);
        path.traversals.iter().map(|t| t.offset_m).collect()
    }

    #[test]
    fn a_turn_lane_opens_beside_the_lane_that_carries_on() {
        let through = offsets(SINGLE, POCKET);
        assert_eq!(through, [0., 0.]);
        // A road with just as many lanes keeps it where it is, and so does `placement`.
        let equal: Tags<'_> = &[("highway", "primary"), ("oneway", "yes"), ("lanes", "2")];
        assert!(offsets(equal, POCKET)[1].abs() > 1.7);
        let placed = [POCKET, &[("placement", "right_of:1")]].concat();
        assert!(offsets(SINGLE, &placed)[1].abs() > 1.7);
    }

    const MOTORWAY: Tags<'_> = &[("highway", "motorway"), ("oneway", "yes"), ("lanes", "2")];
    const RAMP: Tags<'_> = &[
        ("highway", "motorway_link"),
        ("oneway", "yes"),
        ("lanes", "1"),
    ];

    /// The drawn line of a drive, in metres.
    pub(in crate::lanes) fn drive(g: &Graph, from: u32, to: u32) -> Vec<[f64; 2]> {
        let policy = g.default_policy(Mode::Car);
        let route = policy
            .route_vertices(VertexId(from), VertexId(to), false)
            .unwrap();
        let line = policy.lane_path(&route).geometry;
        line.iter().map(|p| [p[0] / LON, p[1] / LAT]).collect()
    }

    pub(in crate::lanes) fn y_at(line: &[[f64; 2]], x: f64) -> f64 {
        let w = line
            .windows(2)
            .find(|w| w[0][0] <= x && x <= w[1][0])
            .unwrap();
        let t = (x - w[0][0]) / (w[1][0] - w[0][0]).max(1e-9);
        w[0][1] + (w[1][1] - w[0][1]) * t
    }

    #[test]
    fn motorway_exits_and_entries_use_the_lane_drawn_for_them() {
        // Lane centres right of the line: 1.875 m, and 5.625 m for the added one.
        let (outer, added) = (-1.875, -5.625);
        let exit = network(
            &[
                [-600., 0.],
                [0., 0.],
                [600., 0.],
                [100., -20.],
                [200., -60.],
            ],
            &[(&[0, 1], MOTORWAY), (&[1, 2], MOTORWAY), (&[1, 3, 4], RAMP)],
        );
        let line = drive(&exit, 0, 4);
        for (x, y) in [(-300., outer), (-160., outer), (-100., added), (10., added)] {
            assert!((y_at(&line, x) - y).abs() < 0.1, "{x}: {}", y_at(&line, x));
        }
        // Once the slip road is further out than the lane, the line is the slip road's.
        assert!((y_at(&line, 60.) + 12.).abs() < 0.2);
        // Driving on past the exit changes nothing.
        let line = drive(&exit, 0, 2);
        assert!(line.iter().all(|p| (p[1] - outer).abs() < 0.1));

        let entry = network(
            &[
                [-600., 0.],
                [0., 0.],
                [600., 0.],
                [-100., -20.],
                [-200., -60.],
            ],
            &[(&[0, 1], MOTORWAY), (&[1, 2], MOTORWAY), (&[4, 3, 1], RAMP)],
        );
        let line = drive(&entry, 4, 2);
        for (x, y) in [(-10., added), (100., added), (160., outer), (300., outer)] {
            assert!((y_at(&line, x) - y).abs() < 0.1, "{x}: {}", y_at(&line, x));
        }
        // Nothing folds back.
        assert!(line.windows(2).all(|w| w[1][0] >= w[0][0] - 1e-6));
    }

    #[test]
    fn a_bridge_keeps_the_lanes_on_the_map() {
        let bridge = [MOTORWAY, &[("bridge", "yes"), ("layer", "1")]].concat();
        let g = network(
            &[
                [-600., 0.],
                [0., 0.],
                [600., 0.],
                [100., -20.],
                [200., -60.],
            ],
            &[(&[0, 1], &bridge), (&[1, 2], MOTORWAY), (&[1, 3, 4], RAMP)],
        );
        let line = drive(&g, 0, 4);
        assert!((y_at(&line, -60.) + 1.875).abs() < 0.1);
    }

    #[test]
    fn oituz_keeps_the_same_divider_across_way_boundaries() {
        let main: Tags<'_> = &[("highway", "primary"), ("lanes", "4")];
        let pocket: Tags<'_> = &[
            ("highway", "primary"),
            ("lanes", "5"),
            ("lanes:forward", "3"),
            ("lanes:backward", "2"),
            ("turn:lanes:forward", "through|through;right|right"),
        ];
        let reversed: Tags<'_> = &[
            ("highway", "primary"),
            ("lanes", "5"),
            ("lanes:backward", "3"),
            ("lanes:forward", "2"),
            ("turn:lanes:backward", "through|through;right|right"),
        ];
        let g = network(
            &[[0., 0.], [40., 0.], [70., 0.], [90., 0.], [110., 0.]],
            &[
                (&[0, 1], main),
                (&[1, 2], pocket),
                (&[2, 3], pocket),
                (&[4, 3], reversed),
            ],
        );
        for first in [2, 3, 4] {
            let mut streets = Streets::new(&g);
            streets.shift(first);
            assert_eq!(streets.shift(2), -1.75);
            assert_eq!(streets.shift(3), -1.75);
            assert_eq!(streets.shift(4), 1.75);
        }
    }

    #[test]
    fn two_incoming_roads_supply_all_five_lanes() {
        let two: Tags<'_> = &[("highway", "secondary"), ("oneway", "yes"), ("lanes", "2")];
        let three: Tags<'_> = &[("highway", "secondary"), ("oneway", "yes"), ("lanes", "3")];
        let five: Tags<'_> = &[
            ("highway", "secondary"),
            ("oneway", "yes"),
            ("lanes", "5"),
            ("turn:lanes", "left|through|right|right|right"),
        ];
        let g = network(
            &[[-20., 0.], [-20., 6.], [0., 0.], [13., 0.], [40., 0.]],
            &[
                (&[0, 2], two),
                (&[1, 2], three),
                (&[2, 3], five),
                (&[3, 4], two),
            ],
        );
        assert_eq!(Streets::new(&g).shift(3), 0.);
    }

    #[test]
    fn a_side_street_does_not_supply_the_turn_lane() {
        let two: Tags<'_> = &[("highway", "primary"), ("oneway", "yes"), ("lanes", "2")];
        let side: Tags<'_> = &[("highway", "service"), ("oneway", "yes")];
        let pocket: Tags<'_> = &[
            ("highway", "primary"),
            ("oneway", "yes"),
            ("lanes", "3"),
            ("turn:lanes", "through|through|right"),
        ];
        let g = network(
            &[[-20., 0.], [-20., 6.], [0., 0.], [40., 0.]],
            &[(&[0, 2], two), (&[1, 2], side), (&[2, 3], pocket)],
        );
        assert!(Streets::new(&g).shift(3) < 0.);
    }
}
