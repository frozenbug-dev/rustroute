//! A coarse posting list is enough for the building pass. Union intersecting bounds only
//! for scheduling. Exact ownership tests run after the corresponding shapes have been read.
use super::{Record, WorldPoint};
use reroute_tile_geom::WORLD_METERS;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug)]
pub(super) struct Bounds([u32; 4]);

impl Bounds {
    pub(super) fn of<'a>(points: impl Iterator<Item = &'a WorldPoint>) -> Self {
        let mut b = [u32::MAX, u32::MAX, 0, 0];
        for p in points {
            for i in 0..2 {
                let v = (p[i] * f64::from(u32::MAX)) as u32;
                b[i] = b[i].min(v.saturating_sub(12));
                b[i + 2] = b[i + 2].max(v.saturating_add(12));
            }
        }
        Self(b)
    }
    pub(super) fn meets(self, other: Self) -> bool {
        (0..2).all(|i| self.0[i] <= other.0[i + 2] && other.0[i] <= self.0[i + 2])
    }
    fn cells(self) -> Option<impl Iterator<Item = [u32; 2]>> {
        let [x, y, a, b] = self.0.map(|v| v >> 14);
        // Long or malformed ways use the separate range scan, without filling a dense grid.
        (u64::from(a.saturating_sub(x) + 1) * u64::from(b.saturating_sub(y) + 1) <= 256)
            .then(|| (x..=a).flat_map(move |i| (y..=b).map(move |j| [i, j])))
    }
}

/// Web Mercator world units to local ground metres.
pub(super) fn scale(y: f64) -> f64 {
    WORLD_METERS / ((1. - 2. * y) * std::f64::consts::PI).cosh()
}

#[derive(Debug)]
pub(super) struct Groups {
    bounds: Vec<Bounds>,
    cells: HashMap<[u32; 2], Vec<usize>>,
    large: Vec<usize>,
}

impl Groups {
    pub(super) fn new(records: &[Record]) -> Self {
        let mut groups = Self {
            bounds: records.iter().map(|r| r.bounds).collect(),
            cells: HashMap::new(),
            large: Vec::new(),
        };
        for (i, b) in groups.bounds.iter().enumerate() {
            if let Some(cells) = b.cells() {
                for cell in cells {
                    groups.cells.entry(cell).or_default().push(i);
                }
            } else {
                groups.large.push(i);
            }
        }
        groups
    }
    pub(super) fn len(&self) -> usize {
        self.bounds.len()
    }
    pub(super) fn is_empty(&self) -> bool {
        self.bounds.is_empty()
    }
    fn search(&self, b: Bounds, mut visit: impl FnMut(usize) -> bool) -> bool {
        let mut hit = |i: usize| self.bounds[i].meets(b) && visit(i);
        let Some(cells) = b.cells() else {
            return (0..self.bounds.len()).any(hit);
        };
        cells
            .filter_map(|cell| self.cells.get(&cell))
            .flatten()
            .chain(&self.large)
            .copied()
            .any(&mut hit)
    }
    pub(super) fn near(&self, b: Bounds) -> bool {
        self.search(b, |_| true)
    }
    pub(super) fn partition(&self, records: &[Record]) -> BTreeMap<usize, Vec<usize>> {
        let mut sets = Sets::new(records.len());
        for (i, r) in records.iter().enumerate() {
            self.search(r.bounds, |j| {
                if j < i {
                    sets.join(i, j);
                }
                false
            });
        }
        let mut batches = BTreeMap::<_, Vec<_>>::new();
        for i in 0..records.len() {
            batches.entry(sets.root(i)).or_default().push(i);
        }
        batches
    }
}

pub(super) struct Sets(Vec<usize>);
impl Sets {
    pub(super) fn new(len: usize) -> Self {
        Self((0..len).collect())
    }
    pub(super) fn root(&mut self, mut i: usize) -> usize {
        while self.0[i] != i {
            self.0[i] = self.0[self.0[i]];
            i = self.0[i];
        }
        i
    }
    pub(super) fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.root(a), self.root(b));
        self.0[a.max(b)] = a.min(b);
    }
}
