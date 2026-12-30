//! Check inherited references by induction from a verified graph. If a
//! reconstruction loses its mapped prefix, use the full verifier instead.
use super::{Graph, Segment, Table};
use crate::{class_usage::Usage, reconstruct::MAX_ROWS};
use anyhow::{Result, ensure};
use bytemuck::Pod;
use std::{collections::BTreeSet, sync::Arc};

/// Reference counts at the end of a table. A short update can shrink that
/// table only if it revisits every segment referring to the removed slots.
#[derive(Debug)]
struct Tail {
    len: usize,
    counts: Vec<usize>,
}
impl Tail {
    fn new(len: usize) -> Self {
        Self {
            len,
            counts: vec![0; len.min(MAX_ROWS)],
        }
    }
    fn add(&mut self, slot: u32, n: u32) {
        if let Some(i) = self.len.checked_sub(slot as usize)
            && let Some(count) = self.counts.get_mut(i)
        {
            *count += n as usize;
        }
    }
    fn removed(&self, len: usize) -> Option<usize> {
        Some(
            self.counts
                .get(..self.len.saturating_sub(len))?
                .iter()
                .sum(),
        )
    }
}

#[derive(Debug)]
pub(crate) struct Base {
    segments: Table<Segment>,
    vertices: usize,
    points: usize,
    arcs: usize,
    edits: Vec<u32>,
    classes: Tail,
    groups: Tail,
}

impl Base {
    pub(crate) fn verified(graph: &Graph, usage: &Usage) -> Option<Arc<Self>> {
        let segments = graph.data.segments.share_mapping()?;
        let mut classes = Tail::new(graph.data.classes.len());
        let mut groups = Tail::new(graph.groups.len());
        for (i, c) in usage.classes.iter().enumerate() {
            classes.add(i as u32, c.count());
            groups.add(c.group, c.count());
        }
        Some(Arc::new(Self {
            segments,
            vertices: graph.vertices().len(),
            points: graph.data.points.len(),
            arcs: graph.arc_count(),
            edits: graph.edits.vertices().collect(),
            classes,
            groups,
        }))
    }

    pub(super) fn inherited<'a, T: Pod>(
        &self,
        t: &'a Table<T>,
    ) -> Option<&'a crate::table::Origin> {
        let origin = t.origin()?;
        Arc::ptr_eq(&origin.map, &self.segments.origin()?.map).then_some(origin)
    }

    fn changes<T: Pod>(&self, t: &Table<T>, n: usize) -> Option<BTreeSet<usize>> {
        let origin = self.inherited(t)?;
        if origin.bytes != n * size_of::<T>() || t.len() < n {
            return None;
        }
        let mut slots = BTreeSet::new();
        for range in origin
            .edits
            .iter()
            .cloned()
            .chain(std::iter::once(n..t.len()))
        {
            if range.len().saturating_add(slots.len()) > MAX_ROWS * 2 {
                return None;
            }
            slots.extend(range);
        }
        Some(slots)
    }

    fn valid_order(&self, order: Option<&Table<u32>>, n: usize) -> bool {
        let Some(order) = order else {
            return true;
        };
        let inside = |&i: &u32| (i as usize) < n;
        if let Some(origin) = self.inherited(order) {
            origin
                .edits
                .iter()
                .all(|range| order[range.clone()].iter().all(inside))
                && order[origin.bytes / size_of::<u32>()..].iter().all(inside)
        } else {
            order.iter().all(inside)
        }
    }

    fn changes_fit(&self, built: &Graph, graph: &Graph, finest: usize) -> Option<bool> {
        let offsets = self.inherited(&built.offsets)?;
        let arcs = self.inherited(&built.arcs)?;
        if !offsets.edits.is_empty()
            || !arcs.edits.is_empty()
            || offsets.bytes != (self.vertices + 1) * size_of::<u32>()
            || arcs.bytes != size_of_val(&built.arcs[..])
            || self.points > graph.data.points.len()
        {
            return None;
        }
        let vertices = self.changes(&built.data.vertices, self.vertices)?;
        let segments = self.changes(&built.data.segments, self.segments.len())?;
        let mut outgoing: BTreeSet<_> = self
            .edits
            .iter()
            .copied()
            .chain(graph.edits.vertices())
            .collect();
        let mut expected = self.arcs;
        let mut classes = 0;
        let mut groups = 0;
        for i in segments {
            let after = &graph.segments()[i];
            if !graph.valid_segment(after) {
                return Some(false);
            }
            let before = self.segments.get(i);
            if let Some(s) = before {
                classes += usize::from(s.class as usize > graph.data.classes.len());
                groups += usize::from(s.group as usize > graph.groups.len());
            }
            for reverse in [false, true] {
                if let Some(s) = before.filter(|s| s.enabled(reverse)) {
                    expected = expected.checked_sub(1)?;
                    outgoing.insert(s.ends(reverse).0.0);
                }
                if after.enabled(reverse) {
                    expected += 1;
                    outgoing.insert(after.ends(reverse).0.0);
                }
            }
        }
        if classes != self.classes.removed(graph.data.classes.len())?
            || groups != self.groups.removed(graph.groups.len())?
        {
            return None;
        }
        Some(
            expected == graph.arc_count()
                && graph.offsets[self.vertices..]
                    .iter()
                    .all(|&end| end as usize == graph.arcs.len())
                && vertices.into_iter().all(|i| {
                    let cell = graph.vertices()[i].cell as usize;
                    graph.valid_vertex(i)
                        && cell < graph.vertices().len()
                        && (graph.cells.is_none() || cell < finest)
                })
                && outgoing
                    .into_iter()
                    .all(|i| graph.valid_outgoing(i as usize))
                && self.valid_order(built.node_order.as_ref(), graph.vertices().len())
                && self.valid_order(built.way_order.as_ref(), graph.segments().len())
                && graph.valid_stores()
                && graph.rules == built.rules
                && graph
                    .cells
                    .as_ref()
                    .is_none_or(|c| c.fits_with_count(graph, finest)),
        )
    }
}

impl Graph {
    /// The writer has already checked every byte that did not come from
    /// the verified mapping. Recheck all new or edited references and both
    /// ends of each adjacency change, including removed overrides.
    pub(super) fn check_changes(&self, saved: &Self) -> Result<bool> {
        if let Some(summary) = self.data.summaries.as_ref()
            && let Some(base) = summary.base.as_ref()
            && (saved.cells.is_none() || !summary.counts.is_empty())
            && let Some(valid) = base.changes_fit(self, saved, summary.counts.len())
        {
            ensure!(valid, "graph revision references do not fit");
            return Ok(true);
        }
        Ok(false)
    }
}
