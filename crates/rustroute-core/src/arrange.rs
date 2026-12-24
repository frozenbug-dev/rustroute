//! Number vertices and segments by place. A search moves over the ground, so neighbours should
//! be neighbours in the tables too: a route then reads few pages of a mapped graph and misses
//! the processor's caches less.
use crate::{ArcId, Coord, Graph, Segment, SegmentId, Vertex, VertexId, table::Table};
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;
use std::ops::Range;

/// Parts of a table put in their new order one after the other. The old tables of a planet do
/// not fit in memory, and fetching their rows in the new order would wait for the disk at every
/// other one. Each pass reads them from start to end instead and keeps the rows of its part.
const PASSES: usize = 4;

fn passes(rows: usize) -> impl Iterator<Item = Range<usize>> {
    let size = rows.div_ceil(PASSES).max(1);
    let start = (0..rows).step_by(size);
    start.map(move |start| start..(start + size).min(rows))
}

/// The rows whose new number is in `range`, in that order.
fn gather<T: Pod>(rows: &[T], numbers: &[u32], range: Range<usize>) -> Vec<T> {
    let mut found = vec![T::zeroed(); range.len()];
    for (row, &new) in rows.iter().zip(numbers) {
        if range.contains(&(new as usize)) {
            found[new as usize - range.start] = *row;
        }
    }
    found
}

impl Graph {
    /// The same graph with its vertices in `order`, and the segments ordered by the vertex they
    /// start from. `cell` gives each vertex's cell, in the new order.
    pub(super) fn arrange(mut self, order: &[u32], cell: impl Fn(usize) -> u32) -> Result<Self> {
        let dir = self.data.dir.clone();
        let dir = dir.as_deref();
        let mut place = vec![0; order.len()];
        for (new, &old) in order.iter().enumerate() {
            place[old as usize] = new as u32;
        }
        self.data.vertices.read_in_order()?;
        self.data.segments.read_in_order()?;
        self.data.points.read_in_order()?;
        let mut vertices = Table::<Vertex>::new_in(dir)?;
        vertices.reserve_exact(order.len())?;
        for range in passes(order.len()) {
            let mut rows = gather(&self.data.vertices, &place, range.clone());
            for (new, row) in range.zip(&mut rows) {
                row.cell = cell(new);
            }
            vertices.extend(&rows)?;
        }
        self.data.vertices = vertices;

        // Ordered by where a segment starts, then as before, which keeps the pieces of a way
        // that leave one junction in order.
        let mut sorted: Vec<(u32, u32)> = self
            .segments()
            .par_iter()
            .enumerate()
            .map(|(i, s)| (place[s.from.0 as usize], i as u32))
            .collect();
        sorted.par_sort_unstable();
        let mut renamed = vec![0; sorted.len()];
        for (new, &(_, old)) in sorted.iter().enumerate() {
            renamed[old as usize] = new as u32;
        }
        drop(sorted);
        let mut segments = Table::<Segment>::new_in(dir)?;
        let mut points = Table::new_in(dir)?;
        segments.reserve_exact(renamed.len())?;
        points.reserve_exact(self.data.points.len())?;
        for range in passes(renamed.len()) {
            let mut rows = gather(self.segments(), &renamed, range.clone());
            let base = points.len();
            let mut end = base;
            for s in &mut rows {
                s.from = VertexId(place[s.from.0 as usize]);
                s.to = VertexId(place[s.to.0 as usize]);
                s.offset = end as u32;
                end += (s.span.last - s.span.first) as usize + 1;
            }
            let mut shapes = vec![Coord::zeroed(); end - base];
            for (old, &new) in renamed.iter().enumerate() {
                if range.contains(&(new as usize)) {
                    let shape = self.shape(SegmentId(old as u32));
                    let start = rows[new as usize - range.start].offset as usize - base;
                    shapes[start..start + shape.len()].copy_from_slice(shape);
                }
            }
            segments.extend(&rows)?;
            points.extend(&shapes)?;
        }
        drop(place);
        self.data.segments = segments;
        self.data.points = points;
        let arc = |a: ArcId| SegmentId(renamed[a.segment().0 as usize]).arc(a.reverse());
        for rule in &mut self.rules {
            for a in &mut rule.arcs {
                *a = arc(*a);
            }
        }
        (self.offsets, self.arcs) = self.data.adjacency()?;
        self.turns = crate::turns::Turns::compile(&self.rules)?;
        self.node_order = crate::order_unless_sorted(self.vertices(), |v| v.node);
        self.way_order = crate::order_unless_sorted(self.segments(), |s| s.span.way);
        self.repeated_lights = self.find_repeated_lights().into();
        self.by_place = true;
        // Worked out from the old numbers, if at all.
        self.spatial = std::sync::OnceLock::new();
        self.components = Default::default();
        self.cells = None;
        Ok(self)
    }

    /// Finish an imported graph for saving: number it by place and price the ways through its
    /// cells, which long routes and matrices use. Takes about as long as the import itself.
    pub fn optimize(self) -> Result<Self> {
        self.default_cells()
    }
}
