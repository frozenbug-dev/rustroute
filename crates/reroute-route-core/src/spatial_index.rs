//! A packed R-tree over groups of nearby segments. Only the segment IDs and
//! parent boxes stay resident. At a leaf, recover each exact box from the shape
//! before handing the segment to snapping (including pedestrian detours).
use crate::{Coord, Graph, SegmentId, table::Table};
use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;

/// Children per parent. At 16, boxes add about 16 / 15 bytes per segment.
const FANOUT: usize = 16;

#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub(super) struct Bounds {
    lo: Coord,
    hi: Coord,
}

impl Bounds {
    fn shape(points: &[Coord]) -> Self {
        // A retired slot contributes nothing to the enclosing leaf.
        if points.is_empty() {
            let at = |n| Coord {
                lon_e7: n,
                lat_e7: n,
            };
            return Self {
                lo: at(i32::MAX),
                hi: at(i32::MIN),
            };
        }
        let mut lo = points[0];
        let mut hi = lo;
        for p in &points[1..] {
            lo.lon_e7 = lo.lon_e7.min(p.lon_e7);
            lo.lat_e7 = lo.lat_e7.min(p.lat_e7);
            hi.lon_e7 = hi.lon_e7.max(p.lon_e7);
            hi.lat_e7 = hi.lat_e7.max(p.lat_e7);
        }
        // A shape crossing the date line can be hit on either side.
        if hi.lon() - lo.lon() > 180. {
            lo.lon_e7 = -1_800_000_000;
            hi.lon_e7 = 1_800_000_000;
        }
        Self { lo, hi }
    }

    fn union(mut self, other: Self) -> Self {
        self.lo.lon_e7 = self.lo.lon_e7.min(other.lo.lon_e7);
        self.lo.lat_e7 = self.lo.lat_e7.min(other.lo.lat_e7);
        self.hi.lon_e7 = self.hi.lon_e7.max(other.hi.lon_e7);
        self.hi.lat_e7 = self.hi.lat_e7.max(other.hi.lat_e7);
        self
    }

    fn intersects(self, [west, south, east, north]: [f64; 4]) -> bool {
        self.hi.lon() >= west
            && self.hi.lat() >= south
            && self.lo.lon() <= east
            && self.lo.lat() <= north
    }
}

/// Interleave coordinate bits for Morton order. This only affects locality,
/// never which segments intersect a query.
fn spread(value: i32) -> u64 {
    let mut x = u64::from((value as u32) ^ (1 << 31));
    x = (x | x << 16) & 0x0000_ffff_0000_ffff;
    x = (x | x << 8) & 0x00ff_00ff_00ff_00ff;
    x = (x | x << 4) & 0x0f0f_0f0f_0f0f_0f0f;
    x = (x | x << 2) & 0x3333_3333_3333_3333;
    (x | x << 1) & 0x5555_5555_5555_5555
}

/// Position of a point along a curve that keeps near points together.
pub(super) fn morton(p: Coord) -> u64 {
    spread(p.lon_e7) | (spread(p.lat_e7) << 1)
}

#[derive(Debug)]
pub(super) struct Index {
    // Segments grouped by place. `None` when the graph's own order already groups them.
    pub ids: Option<Table<SegmentId>>,
    // Bottom up. Parent i always covers children i * FANOUT .. (i + 1) * FANOUT.
    pub levels: Vec<Table<Bounds>>,
}

impl Graph {
    /// The index, built by the first request that needs it.
    ///
    /// That request may run on a rayon worker, as the stops of a matrix do. A worker that
    /// waits for parallel work steals other jobs meanwhile, and another stop's job would wait
    /// for this very index: a deadlock. So the build runs on threads of its own, and the
    /// caller only blocks.
    pub(super) fn index(&self) -> &Index {
        self.spatial.get_or_init(|| {
            std::thread::scope(|scope| {
                scope
                    .spawn(|| match rayon::ThreadPoolBuilder::new().build() {
                        Ok(pool) => pool.install(|| self.build_index()),
                        // Without threads to spare, this plain thread uses the shared pool,
                        // whose workers may all be waiting. Fail instead of hanging.
                        Err(e) => panic!("cannot start the threads to index the graph: {e}"),
                    })
                    .join()
                    .unwrap_or_else(|e| std::panic::resume_unwind(e))
            })
        })
    }

    fn build_index(&self) -> Index {
        if self.by_place {
            return Index {
                ids: None,
                levels: self.box_levels(None),
            };
        }
        let mut order: Vec<_> = self
            .segments()
            .par_iter()
            .enumerate()
            .map(|(i, segment)| {
                let a = self.vertices()[segment.from.0 as usize].coord;
                let b = self.vertices()[segment.to.0 as usize].coord;
                let middle = Coord {
                    lat_e7: a.lat_e7.midpoint(b.lat_e7),
                    lon_e7: a.lon_e7.midpoint(b.lon_e7),
                };
                (morton(middle), SegmentId(i as u32))
            })
            .collect();
        order.par_sort_unstable();
        let ids: Vec<_> = order.into_iter().map(|(_, id)| id).collect();
        Index {
            levels: self.box_levels(Some(&ids)),
            ids: Some(ids.into()),
        }
    }

    fn box_levels(&self, ids: Option<&[SegmentId]>) -> Vec<Table<Bounds>> {
        let count = self.segments().len();
        let leaves: Vec<_> = (0..count.div_ceil(FANOUT))
            .into_par_iter()
            .map(|leaf| {
                (leaf * FANOUT..((leaf + 1) * FANOUT).min(count))
                    .map(|i| Bounds::shape(self.shape(ids.map_or(SegmentId(i as u32), |v| v[i]))))
                    .reduce(Bounds::union)
                    .unwrap()
            })
            .collect();
        let mut levels = vec![Table::from(leaves)];
        while levels.last().unwrap().len() > FANOUT {
            let parents = levels
                .last()
                .unwrap()
                .chunks(FANOUT)
                .map(|chunk| chunk.iter().copied().reduce(Bounds::union).unwrap())
                .collect();
            levels.push(parents);
        }
        levels
    }
}

impl Index {
    /// An index read from a graph file, whose box counts must fit the graph.
    pub(super) fn stored(
        ids: Option<Table<SegmentId>>,
        boxes: impl Fn(usize, usize) -> Result<Table<Bounds>>,
        segments: usize,
    ) -> Result<Self> {
        ensure!(
            ids.as_ref().is_none_or(|ids| ids.len() == segments),
            "wrong size of the graph's spatial index"
        );
        let mut levels = Vec::new();
        let (mut first, mut count) = (0, segments.div_ceil(FANOUT));
        loop {
            levels.push(boxes(first, count)?);
            if count <= FANOUT {
                return Ok(Self { ids, levels });
            }
            first += count;
            count = count.div_ceil(FANOUT);
        }
    }

    pub(super) fn visit(&self, graph: &Graph, query: [f64; 4], mut hit: impl FnMut(SegmentId)) {
        self.descend(graph, query, self.levels.len() - 1, 0, &mut hit);
    }

    fn descend(
        &self,
        graph: &Graph,
        query: [f64; 4],
        level: usize,
        first: usize,
        hit: &mut impl FnMut(SegmentId),
    ) {
        let boxes = &self.levels[level];
        for (i, bounds) in boxes.iter().enumerate().skip(first).take(FANOUT) {
            if !bounds.intersects(query) {
                continue;
            }
            let start = i * FANOUT;
            if level > 0 {
                self.descend(graph, query, level - 1, start, hit);
            } else {
                for i in start..(start + FANOUT).min(graph.segments().len()) {
                    let id = self.ids.as_ref().map_or(SegmentId(i as u32), |ids| ids[i]);
                    if Bounds::shape(graph.shape(id)).intersects(query) {
                        hit(id);
                    }
                }
            }
        }
    }
}

impl Graph {
    /// Segment slots survive a local splice. Replace the boxes on each
    /// changed leaf's path to the root, including any newly appended levels.
    pub(super) fn patch_index(&mut self, old: &Self, changed: &[usize]) -> Result<()> {
        let mut touched = changed.to_vec();
        let mut count = self.segments().len();
        let mut levels: Vec<Table<Bounds>> = Vec::new();
        loop {
            let n = count.div_ceil(FANOUT);
            let prev = old.index().levels.get(levels.len());
            let mut rows = if let Some(mapped) =
                prev.filter(|v| v.len() == n).and_then(Table::share_mapping)
            {
                mapped
            } else {
                let mut rows = Table::new_in(self.data.dir.as_deref())?;
                if let Some(v) = prev {
                    rows.copy_prefix(v)?;
                }
                touched.extend((rows.len()..n).map(|i| i * FANOUT));
                rows.extend(&vec![Bounds::zeroed(); n - rows.len()])?;
                rows
            };
            for i in &mut touched {
                *i /= FANOUT;
            }
            touched.sort_unstable();
            touched.dedup();
            for &i in &touched {
                let bounds = (i * FANOUT..((i + 1) * FANOUT).min(count))
                    .map(|j| {
                        levels.last().map_or_else(
                            || Bounds::shape(self.shape(SegmentId(j as u32))),
                            |children| children[j],
                        )
                    })
                    .reduce(Bounds::union)
                    .unwrap();
                rows.edit_range(i..i + 1)?[0] = bounds;
            }
            levels.push(rows);
            if n <= FANOUT {
                break;
            }
            count = n;
        }
        self.spatial = Index { ids: None, levels }.into();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{ALL, Coord, GraphBuilder, Mode, SegmentId, Span};
    use rayon::prelude::*;

    #[test]
    fn workers_that_all_need_the_index_first_do_not_deadlock() {
        let point = |x| Coord {
            lon_e7: x,
            lat_e7: 0,
        };
        let graph = move || {
            let mut b = GraphBuilder::default();
            for i in 0..2000 {
                let [from, to] = [0, 50].map(|x| {
                    let node = i64::from(2 * i + x / 50);
                    b.vertex(node, point(i * 100 + x), ALL).unwrap()
                });
                let span = Span {
                    way: i64::from(i),
                    first: 0,
                    last: 1,
                };
                b.segment(from, to, span, &[], [[30; 3]; 2]).unwrap();
            }
            b.build().unwrap()
        };
        let (done, finished) = std::sync::mpsc::channel();
        // Not joined on a timeout, so that a deadlock fails the test instead of hanging it.
        std::thread::spawn(move || {
            // A deadlock depends on timing, so give it many chances. It needs both waiting jobs
            // to steal and idle workers to steal parts of the build: vary the number of jobs.
            for round in 0..200 {
                let g = graph();
                let jobs = 2 + round % 40;
                let found = (0..jobs)
                    .into_par_iter()
                    .filter(|&i| g.snap(point(i * 100), Mode::Car, 10.).is_some())
                    .count();
                assert_eq!(found, jobs as usize);
            }
            done.send(()).unwrap();
        });
        let wait = std::time::Duration::from_secs(60);
        assert_eq!(finished.recv_timeout(wait), Ok(()));
    }

    #[test]
    fn packed_tree_matches_a_scan_including_interior_points_and_partial_groups() {
        let mut b = GraphBuilder::default();
        let empty = GraphBuilder::default().build().unwrap();
        empty
            .index()
            .visit(&empty, [-180., -90., 180., 90.], |_| panic!("empty index"));
        let point = |x, y| Coord {
            lon_e7: x,
            lat_e7: y,
        };
        // Enough for multiple levels. The middle point lies outside both ends.
        for i in 0..777 {
            let way = i64::from(i);
            let x = i * 1000 - 400_000;
            let y = (i % 31 - 15) * 1000;
            let from = b.vertex(2 * way, point(x, y), ALL).unwrap();
            let to = b.vertex(2 * way + 1, point(x + 500, y), ALL).unwrap();
            b.segment(
                from,
                to,
                Span {
                    way,
                    first: 0,
                    last: 2,
                },
                &[point(x + 250, y + 5000)],
                [[30; 3]; 2],
            )
            .unwrap();
        }
        let g = b.build().unwrap();
        let index = g.index();
        for [west, south, east, north] in [
            [-180., -90., 180., 90.],
            [-0.001, -0.001, 0.001, 0.001],
            [-0.04, -0.001, -0.04, -0.001],
            [0.02, 0.0019, 0.04, 0.002],
            [-1., -1., -0.5, -0.5],
        ] {
            let expected: Vec<_> = (0..777)
                .map(SegmentId)
                .filter(|&id| {
                    let shape = g.shape(id);
                    shape.iter().any(|p| p.lon() >= west)
                        && shape.iter().any(|p| p.lon() <= east)
                        && shape.iter().any(|p| p.lat() >= south)
                        && shape.iter().any(|p| p.lat() <= north)
                })
                .collect();
            let mut found = Vec::new();
            index.visit(&g, [west, south, east, north], |id| found.push(id));
            found.sort_unstable();
            assert_eq!(found, expected);
        }
    }
}
