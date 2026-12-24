//! Cut the road network into nested cells with few roads between them, for `cells.rs`.
//!
//! Rivers, railways, mountains and the countryside between towns leave places where few roads
//! cross. An inertial flow finds them: take the vertices farthest to one side as sources and
//! those farthest to the other as sinks, and the smallest cut between the two runs along such a
//! place. Try four directions, keep the best cut, and repeat on both halves.
use crate::Coord;
use rayon::prelude::*;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// A road between two vertices, and how much it counts when a cut goes through it.
pub(crate) type Link = (u32, u32, u32);

/// A partition of vertices into nested cells.
#[derive(Debug, Default)]
pub(crate) struct Nest {
    /// The vertices of each finest cell. Cells that make up a coarser one follow each other.
    pub leaves: Vec<Vec<u32>>,
    /// For each coarser level, finest first, how many of the `leaves` each of its cells has.
    pub uppers: Vec<Vec<u32>>,
}

impl Nest {
    fn append(mut self, mut other: Self) -> Self {
        self.leaves.append(&mut other.leaves);
        for (a, b) in self.uppers.iter_mut().zip(&mut other.uppers) {
            a.append(b);
        }
        self
    }
}

/// Above this many vertices, cut the coarsest cells out of a coarser network, made once: the
/// roads of a whole continent would not fit in memory several times over.
const COARSE_ABOVE: usize = 1 << 21;
/// Most vertices that one vertex of that network stands for.
const CLUSTER: u32 = 128;
/// Above this many vertices, look for a cut in a coarser network too. The best places to cut a
/// country show just as well without its side streets, and a flow takes far less time there.
const SIMPLIFY_ABOVE: usize = 1 << 16;
/// Most vertices that one vertex stands for when looking for a single cut.
const SIMPLE_CLUSTER: u32 = 24;
/// Parts below this many vertices are not worth another thread.
const PARALLEL: usize = 4096;
/// Share of the vertices on either side that a cut may not go through, as a divisor.
const FIXED: u64 = 4;

/// Cut a network into cells of at most `sizes` vertices, finest level first. The links are asked
/// for by number, more than once: those of the planet take gigabytes to keep.
pub(crate) fn partition(
    coords: &[Coord],
    count: usize,
    link: impl Fn(usize) -> Link,
    sizes: &[u32],
) -> Nest {
    partition_above(coords, count, link, sizes, COARSE_ABOVE)
}

fn partition_above(
    coords: &[Coord],
    count: usize,
    link: impl Fn(usize) -> Link,
    sizes: &[u32],
    coarse: usize,
) -> Nest {
    let top = sizes.len() - 1;
    let links = || (0..count).map(&link);
    if coords.len() <= coarse {
        let ids = (0..coords.len() as u32).collect();
        let links: Vec<Link> = links().collect();
        let part = Part::new(ids, coords.to_vec(), vec![1; coords.len()], &links);
        return part.divide(top, sizes);
    }
    let clusters = Clusters::new(coords, vec![1; coords.len()], links(), CLUSTER);
    let ids = (0..clusters.sizes.len() as u32).collect();
    let part = Part::new(ids, clusters.coords, clusters.sizes, &clusters.links);
    // The coarsest cells, as lists of clusters, then as lists of vertices.
    let cells = part.divide(0, &sizes[top..]).leaves;
    let mut cell_of = vec![0; clusters.count];
    for (i, cell) in cells.iter().enumerate() {
        for &c in cell {
            cell_of[c as usize] = i as u32;
        }
    }
    let mut members = vec![Vec::new(); cells.len()];
    let mut local = vec![0; coords.len()];
    for (v, &c) in clusters.of.iter().enumerate() {
        let cell: &mut Vec<u32> = &mut members[cell_of[c as usize] as usize];
        local[v] = cell.len() as u32;
        cell.push(v as u32);
    }
    let cell = |v: u32| cell_of[clusters.of[v as usize] as usize];
    let inside = || links().filter(|&(a, b, _)| cell(a) == cell(b));
    let mut counts = vec![0; cells.len()];
    for (a, _, _) in inside() {
        counts[cell(a) as usize] += 1;
    }
    let mut inner: Vec<Vec<Link>> = counts.into_iter().map(Vec::with_capacity).collect();
    for (a, b, w) in inside() {
        inner[cell(a) as usize].push((local[a as usize], local[b as usize], w));
    }
    drop(local);
    let parts: Vec<Nest> = members
        .into_par_iter()
        .zip(inner)
        .map(|(ids, mut links)| {
            links.par_sort_unstable();
            let at = ids.iter().map(|&v| coords[v as usize]).collect();
            let sizes_of = vec![1; ids.len()];
            // A cell of the coarsest level by construction, whatever its size came to.
            Part::new(ids, at, sizes_of, &links).nest(top, sizes)
        })
        .collect();
    parts.into_iter().reduce(Nest::append).unwrap_or_default()
}

/// Vertices merged into small groups along their roads.
struct Clusters {
    of: Vec<u32>,
    count: usize,
    coords: Vec<Coord>,
    sizes: Vec<u32>,
    links: Vec<Link>,
}

/// Mixes the ends of a link, the same from both sides, to choose among equally good ones.
/// Taking the lowest number instead would merge long chains one pair at a time.
fn mix(a: u32, b: u32) -> u64 {
    let key = u64::from(a.min(b)) << 32 | u64::from(a.max(b));
    let key = (key ^ key >> 31).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    key ^ key >> 29
}

/// Sort by both ends and add up the weights of links between the same two.
fn tidy(links: &mut Vec<Link>) {
    links.par_sort_unstable();
    links.dedup_by(|next, kept| {
        let same = (next.0, next.1) == (kept.0, kept.1);
        if same {
            kept.2 += next.2;
        }
        same
    });
}

impl Clusters {
    /// `links` name every road once.
    fn new(
        coords: &[Coord],
        sizes: Vec<u32>,
        links: impl Iterator<Item = Link>,
        most: u32,
    ) -> Self {
        // Reserved at once: a table that doubles as it grows would briefly take twice as much.
        let mut both = Vec::with_capacity(2 * links.size_hint().0);
        both.extend(
            links
                .filter(|l| l.0 != l.1)
                .flat_map(|(a, b, w)| [(a, b, w), (b, a, w)]),
        );
        let mut all = Self {
            of: (0..coords.len() as u32).collect(),
            count: coords.len(),
            coords: coords.to_vec(),
            sizes,
            links: both,
        };
        tidy(&mut all.links);
        // Each round merges the pairs that prefer each other. The last rounds find few.
        while all.merge(most) > all.count / 50 {}
        all.links.retain(|l| l.0 < l.1);
        all
    }

    /// Merge every pair of groups that are each other's best neighbour, into groups of `most`
    /// vertices or fewer. Returns how many.
    fn merge(&mut self, most: u32) -> usize {
        let sizes = &self.sizes;
        // Each group writes its own, so the order does not matter.
        let best: Vec<AtomicU32> = (0..self.count)
            .into_par_iter()
            .map(|_| AtomicU32::new(u32::MAX))
            .collect();
        self.links.par_chunk_by(|x, y| x.0 == y.0).for_each(|row| {
            let a = row[0].0;
            let choice = row
                .iter()
                .filter(|l| sizes[a as usize] + sizes[l.1 as usize] <= most)
                .map(|l| {
                    // Many roads between two small groups belong together.
                    let both = u64::from(sizes[a as usize]) * u64::from(sizes[l.1 as usize]);
                    ((u64::from(l.2) << 32) / both, mix(a, l.1), l.1)
                })
                .max();
            if let Some((_, _, b)) = choice {
                best[a as usize].store(b, Relaxed);
            }
        });
        let best: Vec<u32> = best.into_iter().map(AtomicU32::into_inner).collect();
        let mut number = vec![0; self.count];
        let mut count = 0;
        // Reserved at once, like the links. Rows that stay unused take no memory.
        let mut coords = Vec::with_capacity(self.count);
        let mut merged = Vec::with_capacity(self.count);
        for a in 0..self.count {
            let b = best[a] as usize;
            let mutual = best[a] != u32::MAX && best[b] as usize == a;
            if mutual && b < a {
                number[a] = number[b];
                continue;
            }
            number[a] = count;
            count += 1;
            coords.push(self.coords[a]);
            merged.push(self.sizes[a] + if mutual { self.sizes[b] } else { 0 });
        }
        let found = self.count - count as usize;
        self.of
            .par_iter_mut()
            .for_each(|c| *c = number[*c as usize]);
        self.links
            .par_iter_mut()
            .for_each(|l| (l.0, l.1) = (number[l.0 as usize], number[l.1 as usize]));
        self.links.retain(|l| l.0 != l.1);
        tidy(&mut self.links);
        self.links.shrink_to_fit();
        self.count = count as usize;
        self.coords = coords;
        self.sizes = merged;
        found
    }
}

#[derive(Clone, Copy)]
struct Edge {
    to: u32,
    /// The same road from its other end.
    back: u32,
    weight: u32,
}

/// Some of the vertices, numbered from zero, and the roads between them.
struct Part {
    ids: Vec<u32>,
    coords: Vec<Coord>,
    sizes: Vec<u32>,
    starts: Vec<u32>,
    edges: Vec<Edge>,
}

impl Part {
    fn new(ids: Vec<u32>, coords: Vec<Coord>, sizes: Vec<u32>, links: &[Link]) -> Self {
        let mut starts = vec![0; ids.len() + 1];
        for &(a, b, _) in links.iter().filter(|l| l.0 != l.1) {
            starts[a as usize] += 1;
            starts[b as usize] += 1;
        }
        let mut end = 0;
        for start in &mut starts {
            end += *start;
            *start = end;
        }
        let empty = Edge {
            to: 0,
            back: 0,
            weight: 0,
        };
        let mut edges = vec![empty; end as usize];
        // Fill each row from its end, which leaves its start behind.
        for &(a, b, weight) in links.iter().filter(|l| l.0 != l.1) {
            starts[a as usize] -= 1;
            starts[b as usize] -= 1;
            let (i, j) = (starts[a as usize], starts[b as usize]);
            edges[i as usize] = Edge {
                to: b,
                back: j,
                weight,
            };
            edges[j as usize] = Edge {
                to: a,
                back: i,
                weight,
            };
        }
        Self {
            ids,
            coords,
            sizes,
            starts,
            edges,
        }
    }

    fn row(&self, v: usize) -> std::ops::Range<usize> {
        self.starts[v] as usize..self.starts[v + 1] as usize
    }

    fn size(&self) -> u64 {
        self.sizes.iter().map(|&s| u64::from(s)).sum()
    }

    /// Cut until every piece fits a cell of `level`, then go on with the finer levels.
    fn divide(self, level: usize, sizes: &[u32]) -> Nest {
        if self.size() <= u64::from(sizes[level]) || self.ids.len() < 2 {
            return self.nest(level, sizes);
        }
        let parallel = self.ids.len() > PARALLEL;
        let (a, b) = self.split();
        let (a, b) = if parallel {
            rayon::join(|| a.divide(level, sizes), || b.divide(level, sizes))
        } else {
            (a.divide(level, sizes), b.divide(level, sizes))
        };
        a.append(b)
    }

    /// This part as one cell of `level`, with the finer cells in it.
    fn nest(self, level: usize, sizes: &[u32]) -> Nest {
        if level == 0 {
            return Nest {
                leaves: vec![self.ids],
                uppers: Vec::new(),
            };
        }
        let mut nest = self.divide(level - 1, sizes);
        nest.uppers.push(vec![nest.leaves.len() as u32]);
        nest
    }

    fn split(self) -> (Self, Self) {
        let side = self.cut();
        let mut local = vec![0; self.ids.len()];
        let mut counts = [0; 2];
        for (v, &s) in side.iter().enumerate() {
            local[v] = counts[usize::from(s)];
            counts[usize::from(s)] += 1;
        }
        let half = |which: bool| {
            fn pick<T: Copy>(rows: &[T], side: &[bool], which: bool) -> Vec<T> {
                let mine = rows.iter().zip(side).filter(|(_, s)| **s == which);
                mine.map(|(&row, _)| row).collect()
            }
            let mut links = Vec::new();
            for v in (0..self.ids.len()).filter(|&v| side[v] == which) {
                let mine = self.roads(v).filter(|l| side[l.1 as usize] == which);
                links.extend(mine.map(|(_, to, w)| (local[v], local[to as usize], w)));
            }
            Self::new(
                pick(&self.ids, &side, which),
                pick(&self.coords, &side, which),
                pick(&self.sizes, &side, which),
                &links,
            )
        };
        (half(false), half(true))
    }

    /// Which side of the best cut each vertex is on.
    fn cut(&self) -> Vec<bool> {
        if self.ids.len() > SIMPLIFY_ABOVE {
            let links = (0..self.ids.len()).flat_map(|v| self.roads(v));
            let c = Clusters::new(&self.coords, self.sizes.clone(), links, SIMPLE_CLUSTER);
            let simple = Self::new(vec![0; c.count], c.coords, c.sizes, &c.links);
            // It may still be big when little of it could be merged.
            let side = simple.flows();
            return c.of.iter().map(|&c| side[c as usize]).collect();
        }
        self.flows()
    }

    /// The roads whose edge at `v` comes first, which names every road once.
    fn roads(&self, v: usize) -> impl Iterator<Item = Link> + '_ {
        self.row(v)
            .map(move |i| (i, self.edges[i]))
            .filter(|(i, e)| *i < e.back as usize)
            .map(move |(_, e)| (v as u32, e.to, e.weight))
    }

    fn flows(&self) -> Vec<bool> {
        let cos = self.coords[0].lat().to_radians().cos();
        let total = self.size();
        let mut flow = Flow::new(self);
        let mut best: Option<(f64, Vec<bool>)> = None;
        for [dx, dy] in [[1., 0.], [0., 1.], [1., 1.], [1., -1.]] {
            let mut order: Vec<(i64, u32)> = self
                .coords
                .iter()
                .enumerate()
                .map(|(v, c)| {
                    let along = f64::from(c.lon_e7) * cos * dx + f64::from(c.lat_e7) * dy;
                    (along as i64, v as u32)
                })
                .collect();
            order.sort_unstable();
            // Roads cut per vertex on the smaller side. Even halves are the best case.
            let limit = best.as_ref().map_or(u64::MAX, |(score, _)| {
                (score * total as f64 / 2.) as u64 + 1
            });
            let Some((cut, side, smaller)) = flow.run(&order, total, limit) else {
                continue;
            };
            let score = cut as f64 / smaller as f64;
            if best.as_ref().is_none_or(|(old, _)| score < *old) {
                best = Some((score, side));
            }
        }
        best.expect("the first direction has no limit").1
    }
}

const FREE: u8 = 0;
const SOURCE: u8 = 1;
const SINK: u8 = 2;
const UNSEEN: u32 = u32::MAX;

/// Dinic's maximum flow, from the vertices on one side to those on the other.
struct Flow<'p> {
    part: &'p Part,
    /// What each edge can still carry.
    left: Vec<u32>,
    role: Vec<u8>,
    depth: Vec<u32>,
    next: Vec<u32>,
    queue: Vec<u32>,
}

impl<'p> Flow<'p> {
    fn new(part: &'p Part) -> Self {
        let n = part.ids.len();
        Self {
            part,
            left: vec![0; part.edges.len()],
            role: vec![FREE; n],
            depth: vec![UNSEEN; n],
            next: vec![0; n],
            queue: Vec::with_capacity(n),
        }
    }

    /// The smallest cut for vertices in this order: its weight, the side of each vertex and
    /// the size of the smaller side. `None` once the cut is known to weigh `limit` or more.
    fn run(
        &mut self,
        order: &[(i64, u32)],
        total: u64,
        limit: u64,
    ) -> Option<(u64, Vec<bool>, u64)> {
        for (left, e) in self.left.iter_mut().zip(&self.part.edges) {
            *left = e.weight;
        }
        self.role.fill(FREE);
        let sizes = &self.part.sizes;
        let fixed = |order: &mut dyn Iterator<Item = u32>, role: &mut [u8], kind| {
            let mut size = 0;
            for v in order {
                // At least one vertex, and never one of the other side's.
                if role[v as usize] != FREE || size * FIXED >= total {
                    break;
                }
                role[v as usize] = kind;
                size += u64::from(sizes[v as usize]);
            }
        };
        fixed(&mut order.iter().map(|o| o.1), &mut self.role, SOURCE);
        fixed(&mut order.iter().rev().map(|o| o.1), &mut self.role, SINK);
        let mut cut = 0;
        while self.layers(SOURCE) {
            cut += self.push(order);
            if cut >= limit {
                return None;
            }
        }
        // The cut nearest the sources and the one nearest the sinks weigh the same. Keep the
        // one that divides the vertices more evenly.
        let near = self.reached();
        self.layers(SINK);
        let far = self.reached();
        let (near_small, far_small) = (near.min(total - near), far.min(total - far));
        if near_small > far_small {
            self.layers(SOURCE);
        }
        let side = self.depth.iter().map(|&d| d == UNSEEN).collect();
        Some((cut, side, near_small.max(far_small)))
    }

    fn reached(&self) -> u64 {
        self.depth
            .iter()
            .zip(&self.part.sizes)
            .filter(|(d, _)| **d != UNSEEN)
            .map(|(_, &s)| u64::from(s))
            .sum()
    }

    /// Number vertices by how many edges away they are from the sources, over edges that can
    /// carry more, or from the sinks against those. Returns whether the other side was reached.
    fn layers(&mut self, from: u8) -> bool {
        self.depth.fill(UNSEEN);
        self.queue.clear();
        for (v, &role) in self.role.iter().enumerate() {
            if role == from {
                self.depth[v] = 0;
                self.queue.push(v as u32);
            }
        }
        let mut found = false;
        let mut at = 0;
        while let Some(&v) = self.queue.get(at) {
            at += 1;
            for i in self.part.row(v as usize) {
                let e = self.part.edges[i];
                let open = self.left[if from == SOURCE { i } else { e.back as usize }];
                let to = e.to as usize;
                if open == 0 || self.depth[to] != UNSEEN {
                    continue;
                }
                self.depth[to] = self.depth[v as usize] + 1;
                if self.role[to] == FREE {
                    self.queue.push(e.to);
                } else {
                    found = true;
                }
            }
        }
        found
    }

    /// Send as much as fits along the shortest paths of the current layers.
    fn push(&mut self, order: &[(i64, u32)]) -> u64 {
        let part = self.part;
        self.next.copy_from_slice(&part.starts[..part.ids.len()]);
        let mut sent = 0;
        let mut path: Vec<usize> = Vec::new();
        for &(_, source) in order {
            if self.role[source as usize] != SOURCE {
                break;
            }
            let mut v = source as usize;
            loop {
                if self.role[v] == SINK {
                    let most = path.iter().map(|&i| self.left[i]).min().unwrap_or(0);
                    for &i in &path {
                        self.left[i] -= most;
                        self.left[part.edges[i].back as usize] += most;
                    }
                    sent += u64::from(most);
                    path.clear();
                    v = source as usize;
                }
                let end = part.starts[v + 1];
                let step = (self.next[v]..end).find(|&i| {
                    let to = part.edges[i as usize].to as usize;
                    self.left[i as usize] > 0 && self.depth[to] == self.depth[v] + 1
                });
                self.next[v] = step.unwrap_or(end);
                if let Some(i) = step {
                    path.push(i as usize);
                    v = part.edges[i as usize].to as usize;
                } else if let Some(i) = path.pop() {
                    // A dead end: go back, and do not try this edge again.
                    v = part.edges[part.edges[i].back as usize].to as usize;
                    self.next[v] += 1;
                } else {
                    break;
                }
            }
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two towns of `side` × `side` streets, joined by one road.
    fn towns(side: u32) -> (Vec<Coord>, Vec<Link>) {
        let mut coords = Vec::new();
        let mut links = Vec::new();
        for town in 0..2 {
            for y in 0..side {
                for x in 0..side {
                    let v = coords.len() as u32;
                    coords.push(Coord {
                        lat_e7: (y * 1000) as i32,
                        lon_e7: ((x + town * (side + 5)) * 1000) as i32,
                    });
                    if x > 0 {
                        links.push((v - 1, v, 1));
                    }
                    if y > 0 {
                        links.push((v - side, v, 1));
                    }
                }
            }
        }
        links.push((side - 1, side * side, 1));
        (coords, links)
    }

    fn check(nest: &Nest, n: usize, sizes: &[u32]) {
        let mut all: Vec<u32> = nest.leaves.concat();
        assert_eq!(all.len(), n);
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), n);
        assert!(nest.leaves.iter().all(|l| l.len() <= sizes[0] as usize));
        assert_eq!(nest.uppers.len(), sizes.len() - 1);
        for (upper, &size) in nest.uppers.iter().zip(&sizes[1..]) {
            assert_eq!(upper.iter().sum::<u32>() as usize, nest.leaves.len());
            let mut leaves = nest.leaves.iter();
            for &count in upper {
                let cell = leaves.by_ref().take(count as usize);
                assert!(cell.map(Vec::len).sum::<usize>() <= size as usize);
            }
        }
    }

    #[test]
    fn cells_nest_and_the_road_between_two_towns_is_cut() {
        let (coords, links) = towns(12);
        for coarse in [usize::MAX, 0] {
            let sizes = [10, 40, 144];
            let nest = partition_above(&coords, links.len(), |i| links[i], &sizes, coarse);
            check(&nest, coords.len(), &sizes);
            if coarse == usize::MAX {
                let first = nest.uppers[1][0] as usize;
                let mut town = nest.leaves[..first].concat();
                town.sort_unstable();
                assert!(town == (0..144).collect::<Vec<_>>() || town[0] == 144);
                assert_eq!(nest.uppers[1].len(), 2);
            }
            let again = partition_above(&coords, links.len(), |i| links[i], &sizes, coarse);
            assert_eq!(nest.leaves, again.leaves);
        }
    }

    #[test]
    fn scattered_and_equal_places_still_divide() {
        let coords = vec![
            Coord {
                lat_e7: 5,
                lon_e7: 5
            };
            50
        ];
        let sizes = [3, 9];
        check(&partition(&coords, 1, |_| (0, 0, 1), &sizes), 50, &sizes);
    }
}
