//! Index complete segment envelopes, then project onto individual shape pieces.
use super::{Coord, Graph, Mode, Policy, RouteError, SegmentId, VertexId};
use anyhow::{Context, Result, ensure};
use rstar::{
    AABB, RTree,
    primitives::{GeomWithData, Rectangle},
};
use serde::Serialize;
use std::collections::BTreeMap;

pub(super) type Index = RTree<GeomWithData<Rectangle<[f64; 2]>, SegmentId>>;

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
    fn index(&self) -> Index {
        let entries = self
            .segments()
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let id = SegmentId(i as u32);
                let shape = self.shape(id);
                let mut lo = shape[0].position();
                let mut hi = lo;
                for p in &shape[1..] {
                    for (j, v) in p.position().into_iter().enumerate() {
                        lo[j] = lo[j].min(v);
                        hi[j] = hi[j].max(v);
                    }
                }
                if hi[0] - lo[0] > 180. {
                    lo[0] = -180.;
                    hi[0] = 180.;
                }
                GeomWithData::new(Rectangle::from_corners(lo, hi), id)
            })
            .collect();
        RTree::bulk_load(entries)
    }

    /// Nearest physical segment open in at least one direction for this mode.
    pub fn snap(&self, point: Coord, mode: Mode, radius_m: f64) -> Option<Snap> {
        self.default_policy(mode).snap(point, radius_m)
    }
}

impl Policy<'_> {
    pub fn snap(&self, point: Coord, radius_m: f64) -> Option<Snap> {
        self.nearest(point, radius_m, |_| ())
            .into_values()
            .next()
            .map(|(snap, _)| snap)
    }

    /// The best place to start or end for each group of ways, with the distance that counts.
    /// That is the nearest one, unless it lies across a road or beside a separate sidewalk
    /// and another is hardly further.
    fn nearest<K: Copy + Ord>(
        &self,
        point: Coord,
        radius_m: f64,
        group: impl Fn(SegmentId) -> K,
    ) -> BTreeMap<K, (Snap, f64)> {
        let mut best = BTreeMap::new();
        let roads = self.candidates(point, radius_m, |snap| {
            prefer(&mut best, group(snap.segment), snap, snap.distance_m);
        });
        let mut other = BTreeMap::new();
        best.retain(|&k, &mut (snap, _)| {
            let detour = self.detour(snap, &roads);
            if detour != 0. {
                other.insert(k, (snap, snap.distance_m + detour));
            }
            detour == 0.
        });
        if !other.is_empty() {
            self.candidates(point, radius_m, |snap| {
                let k = group(snap.segment);
                // Everything here only adds, so distance alone rules most ways out.
                if other.get(&k).is_some_and(|&(_, m)| snap.distance_m <= m) {
                    let mut metres = snap.distance_m + self.detour(snap, &roads);
                    // A one-way way on the near side may only lead away from where the ride
                    // goes, or be closed off from it, so it does not replace the nearest.
                    if self.mode == Mode::Bike && !self.both_ways(snap.segment) {
                        metres += ACROSS_ROAD_M;
                    }
                    prefer(&mut other, k, snap, metres);
                }
            });
        }
        best.append(&mut other);
        best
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
    fn candidates(&self, point: Coord, radius_m: f64, mut visit: impl FnMut(Snap)) -> Vec<Piece> {
        let mut roads = Vec::new();
        if !point.valid() || !radius_m.is_finite() || radius_m < 0. {
            return roads;
        }
        let index = self.graph.spatial.get_or_init(|| self.graph.index());
        let dy = radius_m / 110_000. + 1e-7;
        let cos = point.lat().to_radians().cos();
        let dx = dy / (point.lat().abs() + dy).min(90.).to_radians().cos();
        let (x, y) = (point.lon(), point.lat());
        let (west, east) = if x - dx < -180. || x + dx > 180. {
            (-180., 180.)
        } else {
            (x - dx, x + dx)
        };
        let bounds = AABB::from_corners([west, y - dy], [east, y + dy]);

        for entry in index.locate_in_envelope_intersecting(bounds) {
            let id = entry.data;
            if self.mode != Mode::Car && self.graph.carriageway(id) {
                let near = |p: Coord| [delta(p.lon() - x), p.lat() - y];
                roads.extend(
                    self.graph
                        .shape(id)
                        .windows(2)
                        .map(|p| [near(p[0]), near(p[1])]),
                );
            }
            if !self.eligible(id) {
                continue;
            }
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
                    visit(Snap {
                        segment: id,
                        offset_mm: offset,
                        location: q.position(),
                        distance_m: dist,
                        point: point.position(),
                    });
                }
            }
        }
        roads
    }

    // Union the endpoints of every segment accessible in either direction.
    // These are necessary connectivity tests only. Search still checks turns,
    // direction and barriers on the chosen pair.
    fn components(&self) -> Vec<u32> {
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
        ids
    }

    /// One physical snap per point. All legs must share a component, including
    /// where two unrelated roads have nodes with identical coordinates.
    pub(super) fn route_snaps(
        &self,
        points: &[Coord],
        radius_m: f64,
        connected: bool,
    ) -> Result<Vec<Snap>> {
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
                .map(|(i, &point)| self.snap(point, radius_m).context(missing(i)))
                .collect();
        }
        let cache = self
            .private_components
            .as_ref()
            .unwrap_or(&self.graph.components[self.mode as usize]);
        let components = cache.get_or_init(|| self.components());
        let by_component = |point| {
            let mut candidates = self.nearest(point, radius_m, |segment| {
                components[self.graph.segments()[segment.0 as usize].from.0 as usize]
            });
            // Do not move an exactly located endpoint onto a nearby road.
            if candidates.values().any(|(s, _)| s.distance_m == 0.) {
                candidates.retain(|_, (s, _)| s.distance_m == 0.);
            }
            candidates
        };
        let mut common = BTreeMap::<u32, Vec<(Snap, f64)>>::new();
        for (i, &point) in points.iter().enumerate() {
            let candidates = by_component(point);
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
                        .map(|(s, _)| s.segment)
                        .cmp(b.iter().map(|(s, _)| s.segment))
                })
            })
            .map(|snaps| snaps.into_iter().map(|(snap, _)| snap).collect())
            .context(RouteError::NoPath)
    }
}

/// Keep the nearer of two places per group, where `metres` is the distance that counts.
fn prefer<K: Ord>(best: &mut BTreeMap<K, (Snap, f64)>, group: K, snap: Snap, metres: f64) {
    let key = |(s, m): (Snap, f64)| (m, s.segment, s.offset_mm);
    best.entry(group)
        .and_modify(|old| {
            if key((snap, metres)) < key(*old) {
                *old = (snap, metres);
            }
        })
        .or_insert((snap, metres));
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
