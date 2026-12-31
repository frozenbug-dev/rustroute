//! Index complete segment envelopes, then project onto individual shape pieces.
use super::{ArcId, Coord, Graph, Mode, Policy, RouteError, SegmentId, Table, VertexId};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::collections::BTreeMap;

/// Direction of travel at a route's origin, clockwise from true north.
#[derive(Clone, Copy, Debug)]
pub struct Heading(f64);

/// Maximum extra metres for a road pointing the wrong way. Nearby carriageways
/// can trade places without letting the snap radius dictate the size of the bias.
const OPPOSITE_M: f64 = 30.;

impl Heading {
    /// Accept finite compass readings in degrees from 0 inclusive to 360 exclusive.
    pub fn from_degrees(degrees: f64) -> Option<Self> {
        (0.0..360.0).contains(&degrees).then_some(Self(degrees))
    }

    fn difference(self, east: f64, north: f64) -> f64 {
        let bearing = east.atan2(north).to_degrees();
        ((bearing - self.0 + 180.).rem_euclid(360.) - 180.).abs()
    }

    fn penalty_m(self, east: f64, north: f64, forward: bool, reverse: bool) -> f64 {
        let angle = self.difference(east, north);
        let best = match (forward, reverse) {
            (true, true) => angle.min(180. - angle),
            (true, false) => angle,
            (false, true) => 180. - angle,
            (false, false) => 180.,
        };
        best * (OPPOSITE_M / 180.)
    }

    /// Take the first nonempty piece *after* the snap in travel order. At a bend,
    /// the two possible departures need not point in opposite directions.
    pub(super) fn permits(self, graph: &Graph, arc: ArcId, start_mm: u32) -> bool {
        let mut skip = if arc.reverse() {
            graph.segment(arc).length_mm - start_mm
        } else {
            start_mm
        };
        let mut pieces = graph.shape(arc.segment()).windows(2);
        let leaving = |pair: &&[Coord]| {
            let len = pair[0].distance_mm(pair[1]) as u32;
            if len > skip {
                return true;
            }
            skip -= len;
            false
        };
        let piece = if arc.reverse() {
            pieces.rfind(leaving).map(|p| (p[1], p[0]))
        } else {
            pieces.find(leaving).map(|p| (p[0], p[1]))
        };
        piece.is_none_or(|(a, b)| {
            let east = delta(b.lon() - a.lon()) * a.lat().to_radians().cos();
            self.difference(east, b.lat() - a.lat()) <= 90.
        })
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Snap {
    pub segment: SegmentId,
    /// Station from the start in OSM way order.
    pub offset_mm: u32,
    pub location: [f64; 2],
    pub distance_m: f64,
    /// The requested point, which tells the side of the road a walk starts or ends on.
    #[serde(skip)]
    pub(crate) point: [f64; 2],
}

/// Extra distance, in metres, that a walk or a ride counts for a place across a road: a way
/// this much further on the near side is the better start.
const ACROSS_ROAD_M: f64 = 20.;
/// Extra distance, in metres, that a walk counts for a road whose sidewalk is its own way.
/// More than the usual gap between the two, so a point on the road starts on the sidewalk
/// beside it.
const OFF_SIDEWALK_M: f64 = 10.;

/// A place on a road is not across it. Well above the 1 cm that coordinates are rounded to.
const SHORT_OF_M: f64 = 0.1;

/// One straight piece of a road, in degrees relative to the requested point.
type Piece = [[f64; 2]; 2];

/// Whether going from the requested point to `to` crosses `piece`. Touching either end does
/// not count, so a road never lies between a point and itself.
fn crosses(to: [f64; 2], [a, b]: Piece) -> bool {
    let side = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    };
    side([0.; 2], to, a) * side([0.; 2], to, b) < 0. && side(a, b, [0.; 2]) * side(a, b, to) < 0.
}

fn delta(lon: f64) -> f64 {
    if lon.abs() <= 180. {
        lon
    } else {
        (lon + 180.).rem_euclid(360.) - 180.
    }
}

impl Graph {
    /// Which vertices the built-in policy of `mode` connects.
    pub(super) fn connected(&self, mode: Mode) -> &[u32] {
        self.components[mode as usize].get_or_init(|| self.default_policy(mode).components())
    }

    /// Nearest physical segment open in at least one direction for this mode.
    pub fn snap(&self, point: Coord, mode: Mode, radius_m: f64) -> Option<Snap> {
        self.default_policy(mode).snap(point, radius_m)
    }
}

impl Policy<'_> {
    pub fn snap(&self, point: Coord, radius_m: f64) -> Option<Snap> {
        self.snap_with_heading(point, radius_m, None)
    }

    fn snap_with_heading(
        &self,
        point: Coord,
        radius_m: f64,
        heading: Option<Heading>,
    ) -> Option<Snap> {
        self.nearest(point, radius_m, heading, |_| ())
            .into_values()
            .next()
            .map(|(snap, _)| snap)
    }

    /// The best place to start or end for each group of ways, with the distance that counts.
    /// Origin heading and the side of the road can outweigh small distance differences.
    fn nearest<K: Copy + Ord>(
        &self,
        point: Coord,
        radius_m: f64,
        heading: Option<Heading>,
        group: impl Fn(SegmentId) -> K,
    ) -> BTreeMap<K, (Snap, f64)> {
        let mut best = BTreeMap::new();
        let roads = self.candidates(point, radius_m, heading, |snap, metres| {
            self.prefer(&mut best, group(snap.segment), snap, metres);
        });
        let mut other = BTreeMap::new();
        best.retain(|&k, &mut (snap, metres)| {
            let detour = self.detour(snap, &roads);
            if detour != 0. {
                other.insert(k, (snap, metres + detour));
            }
            detour == 0.
        });
        if !other.is_empty() {
            self.candidates(point, radius_m, heading, |snap, metres| {
                let k = group(snap.segment);
                // Everything here only adds, so distance alone rules most ways out.
                if other.get(&k).is_some_and(|&(_, m)| metres <= m) {
                    let mut metres = metres + self.detour(snap, &roads);
                    // A one-way way on the near side may only lead away from where the ride
                    // goes, or be closed off from it, so it does not replace the nearest.
                    if self.mode == Mode::Bike && !self.both_ways(snap.segment) {
                        metres += ACROSS_ROAD_M;
                    }
                    self.prefer(&mut other, k, snap, metres);
                }
            });
        }
        best.append(&mut other);
        best
    }

    /// Keep the nearer of two places per group, where `metres` is the distance that counts.
    fn prefer<K: Ord>(
        &self,
        best: &mut BTreeMap<K, (Snap, f64)>,
        group: K,
        snap: Snap,
        metres: f64,
    ) {
        let key = |(s, m): (Snap, f64)| (m, self.origin(s.segment), s.offset_mm);
        best.entry(group)
            .and_modify(|old| {
                if key((snap, metres)) < key(*old) {
                    *old = (snap, metres);
                }
            })
            .or_insert((snap, metres));
    }

    /// Where a segment comes from in OSM. Settles which of two roads at the same distance to
    /// use, so that the answer does not depend on how the graph numbers its segments.
    fn origin(&self, id: SegmentId) -> (i64, u32) {
        let span = self.graph.segments()[id.0 as usize].span;
        (span.way, span.first)
    }

    /// How much further than its distance a way counts, in metres. A pedestrian or cyclist
    /// starts on their own side of the road, and a pedestrian on the sidewalk rather than on
    /// the road beside it. Nothing for a car, or for a point exactly on the way.
    fn detour(&self, snap: Snap, roads: &[Piece]) -> f64 {
        if self.mode == Mode::Car || snap.distance_m == 0. {
            return 0.;
        }
        // Stop just short of the way: its location is rounded, so it may lie a little beyond.
        let share = (1. - SHORT_OF_M / snap.distance_m).max(0.);
        let to = [
            delta(snap.location[0] - snap.point[0]) * share,
            (snap.location[1] - snap.point[1]) * share,
        ];
        let across = roads.iter().any(|&road| crosses(to, road));
        let off = self.has_separate_sidewalk(snap.segment);
        (if across { ACROSS_ROAD_M } else { 0. }) + (if off { OFF_SIDEWALK_M } else { 0. })
    }

    /// Visit every usable place within the radius, one per straight piece of a way. Returns
    /// the roads around the point that a pedestrian or cyclist would have to cross.
    fn candidates(
        &self,
        point: Coord,
        radius_m: f64,
        heading: Option<Heading>,
        mut visit: impl FnMut(Snap, f64),
    ) -> Vec<Piece> {
        let mut roads = Vec::new();
        if !point.valid() || !radius_m.is_finite() || radius_m < 0. {
            return roads;
        }
        let index = self.graph.index();
        let dy = radius_m / 110_000. + 1e-7;
        let cos = point.lat().to_radians().cos();
        let dx = dy / (point.lat().abs() + dy).min(90.).to_radians().cos();
        let (x, y) = (point.lon(), point.lat());
        let (west, east) = if x - dx < -180. || x + dx > 180. {
            (-180., 180.)
        } else {
            (x - dx, x + dx)
        };
        index.visit(self.graph, [west, y - dy, east, y + dy], |id| {
            if self.mode != Mode::Car && self.graph.carriageway(id) {
                let near = |p: Coord| [delta(p.lon() - x), p.lat() - y];
                roads.extend(
                    self.graph
                        .shape(id)
                        .windows(2)
                        .map(|p| [near(p[0]), near(p[1])]),
                );
            }
            // A trip starts and ends on land, even if a ferry passes closer than any road.
            if self.ferry(id.arc(false)) {
                return;
            }
            let directions = if let Some(h) = heading {
                let forward = self.can_start(id.arc(false));
                let reverse = self.can_start(id.arc(true));
                if !forward && !reverse {
                    return;
                }
                Some((h, forward, reverse))
            } else if self.eligible(id) {
                None
            } else {
                return;
            };
            let mut station = 0;
            for pair in self.graph.shape(id).windows(2) {
                let (a, b) = (pair[0], pair[1]);
                let len = a.distance_mm(b) as u32;
                let lon = delta(b.lon() - a.lon());
                let (vx, vy) = (lon * cos, b.lat() - a.lat());
                let (px, py) = (delta(x - a.lon()) * cos, y - a.lat());
                let t = if len == 0 {
                    0.
                } else {
                    ((px * vx + py * vy) / (vx * vx + vy * vy)).clamp(0., 1.)
                };
                let q = Coord::from_degrees(a.lat() + t * vy, delta(a.lon() + t * lon));
                let dist = point.distance_mm(q) as f64 / 1000.;
                let offset = station + (t * f64::from(len)).round() as u32;
                station += len;
                if dist <= radius_m {
                    // At a shared endpoint only score a direction that leaves
                    // along this piece. The next piece gets its own projection.
                    let penalty = directions.map_or(0., |(h, forward, reverse)| {
                        h.penalty_m(
                            vx,
                            vy,
                            forward && offset < station,
                            reverse && offset > station - len,
                        )
                    });
                    visit(
                        Snap {
                            segment: id,
                            offset_mm: offset,
                            location: q.position(),
                            distance_m: dist,
                            point: point.position(),
                        },
                        dist + penalty,
                    );
                }
            }
        });
        roads
    }

    // Union the endpoints of every segment accessible in either direction.
    /// A number for every vertex, equal where roads of this policy connect them.
    pub(super) fn connections(&self) -> &[u32] {
        self.private_components
            .as_ref()
            .unwrap_or(&self.graph.components[self.mode as usize])
            .get_or_init(|| self.components())
    }

    // These are necessary connectivity tests only. Search still checks turns,
    // direction and barriers on the chosen pair.
    fn components(&self) -> Table<u32> {
        fn root(ids: &mut [u32], mut v: u32) -> u32 {
            while ids[v as usize] != v {
                let next = ids[v as usize];
                ids[v as usize] = ids[next as usize];
                v = next;
            }
            v
        }
        let mut ids: Vec<_> = (0..self.graph.vertices().len() as u32).collect();
        for (i, s) in self.graph.segments().iter().enumerate() {
            if self.eligible(SegmentId(i as u32)) {
                let a = root(&mut ids, s.from.0);
                let b = root(&mut ids, s.to.0);
                ids[a.max(b) as usize] = a.min(b);
            }
        }
        for i in 0..ids.len() {
            ids[i] = root(&mut ids, i as u32);
        }
        ids.into()
    }

    /// One physical snap per point. All legs must share a component, including
    /// where two unrelated roads have nodes with identical coordinates.
    pub(super) fn route_snaps(
        &self,
        points: &[Coord],
        radius_m: f64,
        connected: bool,
        heading: Option<Heading>,
    ) -> Result<Vec<Snap>> {
        let at = |i| if i == 0 { heading } else { None };
        let missing = |i| {
            if i == 0 {
                RouteError::NoOriginSnap
            } else {
                RouteError::NoDestinationSnap
            }
        };
        if !connected {
            return points
                .iter()
                .enumerate()
                .map(|(i, &point)| {
                    self.snap_with_heading(point, radius_m, at(i))
                        .context(missing(i))
                })
                .collect();
        }
        let components = self.connections();
        let by_component = |point, heading: Option<Heading>| {
            let mut candidates = self.nearest(point, radius_m, heading, |segment| {
                components[self.graph.segments()[segment.0 as usize].from.0 as usize]
            });
            // Keep exact contacts fixed unless a better-aligned origin is
            // close enough to beat the exact contact on its own.
            if let Some(limit) = candidates
                .values()
                .filter(|(s, _)| s.distance_m == 0.)
                .map(|(_, m)| *m)
                .reduce(f64::min)
            {
                candidates
                    .retain(|_, (s, m)| s.distance_m == 0. || (heading.is_some() && *m < limit));
            }
            candidates
        };
        let mut common = BTreeMap::<u32, Vec<(Snap, f64)>>::new();
        for (i, &point) in points.iter().enumerate() {
            let candidates = by_component(point, at(i));
            ensure!(!candidates.is_empty(), missing(i));
            if i == 0 {
                common.extend(candidates.into_iter().map(|(id, snap)| (id, vec![snap])));
            } else {
                common.retain(|id, snaps| {
                    if let Some(&snap) = candidates.get(id) {
                        snaps.push(snap);
                        true
                    } else {
                        false
                    }
                });
            }
        }
        let distance = |snaps: &[(Snap, f64)]| {
            snaps
                .iter()
                .map(|(_, m)| (m * 1000.).round() as u64)
                .sum::<u64>()
        };
        common
            .into_values()
            .min_by(|a, b| {
                distance(a).cmp(&distance(b)).then_with(|| {
                    a.iter()
                        .map(|(s, _)| self.origin(s.segment))
                        .cmp(b.iter().map(|(s, _)| self.origin(s.segment)))
                })
            })
            .map(|snaps| snaps.into_iter().map(|(snap, _)| snap).collect())
            .context(RouteError::NoPath)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Position {
    Node(VertexId),
    Interior(SegmentId, u32),
}
impl Snap {
    pub(super) fn position(self, graph: &Graph) -> Position {
        let s = &graph.segments()[self.segment.0 as usize];
        if self.offset_mm == 0 {
            Position::Node(s.from)
        } else if self.offset_mm == s.length_mm {
            Position::Node(s.to)
        } else {
            Position::Interior(self.segment, self.offset_mm)
        }
    }
}
