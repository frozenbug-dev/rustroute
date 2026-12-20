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
        let mut best = None;
        self.candidates(point, radius_m, |snap| prefer(&mut best, snap));
        best
    }

    fn candidates(&self, point: Coord, radius_m: f64, mut visit: impl FnMut(Snap)) {
        if !point.valid() || !radius_m.is_finite() || radius_m < 0. {
            return;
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
                    });
                }
            }
        }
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
            let mut candidates = BTreeMap::new();
            self.candidates(point, radius_m, |snap| {
                let v = self.graph.segments()[snap.segment.0 as usize].from;
                prefer(
                    candidates.entry(components[v.0 as usize]).or_default(),
                    snap,
                );
            });
            // Do not move an exactly located endpoint onto a nearby road.
            if candidates
                .values()
                .any(|v| v.is_some_and(|s| s.distance_m == 0.))
            {
                candidates.retain(|_, v| v.is_some_and(|s| s.distance_m == 0.));
            }
            candidates
        };
        let mut common = BTreeMap::<u32, Vec<Snap>>::new();
        for (i, &point) in points.iter().enumerate() {
            let candidates = by_component(point);
            ensure!(!candidates.is_empty(), missing(i));
            if i == 0 {
                for (id, snap) in candidates {
                    if let Some(snap) = snap {
                        common.insert(id, vec![snap]);
                    }
                }
            } else {
                common.retain(|id, snaps| {
                    if let Some(&Some(snap)) = candidates.get(id) {
                        snaps.push(snap);
                        true
                    } else {
                        false
                    }
                });
            }
        }
        let distance = |snaps: &[Snap]| {
            snaps
                .iter()
                .map(|s| (s.distance_m * 1000.).round() as u64)
                .sum::<u64>()
        };
        common
            .into_values()
            .min_by(|a, b| {
                distance(a)
                    .cmp(&distance(b))
                    .then_with(|| a.iter().map(|s| s.segment).cmp(b.iter().map(|s| s.segment)))
            })
            .context(RouteError::NoPath)
    }
}

fn prefer(best: &mut Option<Snap>, snap: Snap) {
    let key = |s: Snap| (s.distance_m, s.segment, s.offset_mm);
    if best.is_none_or(|old| key(snap) < key(old)) {
        *best = Some(snap);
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
