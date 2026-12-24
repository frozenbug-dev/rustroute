//! Number vertices and segments by place. A search moves over the ground, so neighbours should
//! be neighbours in the tables too: a route then reads few pages of a mapped graph and misses
//! the processor's caches less.
use crate::{ArcId, Graph, Segment, SegmentId, Vertex, VertexId, table::Table};
use anyhow::Result;
use rayon::prelude::*;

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
        let mut vertices = Table::<Vertex>::new_in(dir)?;
        vertices.reserve_exact(order.len())?;
        for (new, &old) in order.iter().enumerate() {
            vertices.push(Vertex {
                cell: cell(new),
                ..self.data.vertices[old as usize]
            })?;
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
        let mut segments = Table::<Segment>::new_in(dir)?;
        let mut points = Table::new_in(dir)?;
        segments.reserve_exact(sorted.len())?;
        points.reserve_exact(self.data.points.len())?;
        let mut renamed = vec![0; sorted.len()];
        for (new, &(from, old)) in sorted.iter().enumerate() {
            renamed[old as usize] = new as u32;
            let s = self.segments()[old as usize];
            segments.push(Segment {
                from: VertexId(from),
                to: VertexId(place[s.to.0 as usize]),
                offset: points.len() as u32,
                ..s
            })?;
            points.extend(self.shape(SegmentId(old)))?;
        }
        drop(sorted);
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
        self.turns = crate::turns::Turns::compile(&self, &self.rules)?;
        self.node_order = crate::order_unless_sorted(self.vertices(), |v| v.node);
        self.way_order = crate::order_unless_sorted(self.segments(), |s| s.span.way);
        self.repeated_lights = self.find_repeated_lights().into();
        self.by_place = true;
        // Worked out from the old numbers, if at all.
        self.spatial = std::sync::OnceLock::new();
        self.components = Default::default();
        Ok(self)
    }

    /// Finish an imported graph for saving: number it by place.
    pub fn optimize(self) -> Result<Self> {
        let mut order: Vec<_> = (0..self.vertices().len() as u32).collect();
        order.par_sort_by_cached_key(|&i| {
            crate::spatial_index::morton(self.vertices()[i as usize].coord)
        });
        self.arrange(&order, |_| 0)
    }
}
