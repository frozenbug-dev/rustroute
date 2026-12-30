//! Reusable metadata for a verified, immutable graph revision.
use crate::{Graph, Restriction, class_usage::Usage};
use anyhow::{Result, ensure};
use std::io::{Read, Write};

#[derive(Debug)]
pub(super) struct Summaries {
    pub(super) classes: Usage,
    pub(super) counts: Vec<u32>,
    barriers: Vec<u32>,
    pub(super) base: Option<std::sync::Arc<crate::storage::Base>>,
}

impl Summaries {
    pub(super) fn new(classes: Usage) -> Self {
        Self {
            classes,
            counts: Vec::new(),
            barriers: Vec::new(),
            base: None,
        }
    }
}

impl Graph {
    pub(super) fn set_updated_restrictions(
        &mut self,
        old: &Self,
        rules: Vec<Restriction>,
        slots: &[usize],
    ) -> Result<()> {
        if slots.len() > crate::reconstruct::MAX_RECUT_ROWS || self.legacy() {
            return self.set_restrictions(rules);
        }
        let changed: std::collections::HashSet<_> = slots.iter().copied().collect();
        // Rechecking a saved restriction touches scattered segment pages. Its
        // connectivity is identical unless it changed or uses a recut segment.
        let verified = old
            .data
            .summaries
            .as_ref()
            .is_some_and(|s| s.base.is_some());
        // Most entries retain their position. Only index rules which may
        // have moved, including reordered paths within the same relation.
        let moved: std::collections::HashSet<_> = old
            .rules
            .iter()
            .enumerate()
            .filter_map(|(i, r)| (rules.get(i) != Some(r)).then_some(r))
            .collect();
        for (position, r) in rules.iter().enumerate() {
            let kept = old.rules.get(position) == Some(r) || moved.contains(r);
            if !verified
                || !kept
                || r.arcs
                    .iter()
                    .any(|a| changed.contains(&(a.segment().0 as usize)))
            {
                crate::turns::check(self, std::slice::from_ref(r))?;
            }
            let arc = r.arcs[0];
            let i = arc.segment().0 as usize;
            if changed.contains(&i) || (!kept && !old.turns.starts(arc)) {
                self.data.segments.edit_range(i..i + 1)?[0]
                    .set_restriction_start(arc.reverse(), true);
            }
        }
        drop(moved);
        self.turns = crate::turns::Turns::compile(&rules)?;
        self.rules = rules;
        Ok(())
    }
}

impl Summaries {
    fn build(graph: &Graph) -> Result<Self> {
        let mut summary = Self::new(Usage::build(graph));
        for (i, v) in graph.active_vertices() {
            if graph.cells.is_some() {
                let slot = v.cell as usize;
                ensure!(slot < graph.vertices().len(), "invalid finest cell");
                if slot >= summary.counts.len() {
                    summary.counts.resize(slot + 1, 0);
                }
                summary.counts[slot] += 1;
            }
            if v.barrier() != 0 {
                summary.barriers.push(i as u32);
            }
        }
        Ok(summary)
    }
}

/// A cache can always be regenerated from a verified graph. No query or
/// validation depends on the cache being present.
impl Graph {
    /// Write the auxiliary tables used to localize later graph updates.
    pub fn write_update_summary(&self, mut file: impl Write) -> Result<()> {
        let rebuilt;
        let summary = if let Some(s) = self.data.summaries.as_ref()
            && (self.cells.is_none() || !s.counts.is_empty())
        {
            s
        } else {
            rebuilt = Summaries::build(self)?;
            &rebuilt
        };
        file.write_all(b"RRSUM001")?;
        file.write_all(&self.data.source_sha256)?;
        summary.classes.write(&mut file)?;
        for rows in [&summary.counts, &summary.barriers] {
            file.write_all(&(rows.len() as u64).to_le_bytes())?;
            file.write_all(bytemuck::cast_slice(rows))?;
        }
        Ok(())
    }

    /// Restore a trusted cache from the same verified graph revision. Callers
    /// must check its digest against the manifest before applying any edits.
    pub fn read_update_summary(&mut self, mut file: impl Read) -> Result<()> {
        let mut header = [0; 40];
        file.read_exact(&mut header)?;
        ensure!(
            &header[..8] == b"RRSUM001" && header[8..] == self.data.source_sha256,
            "wrong graph summary"
        );
        let classes = Usage::read(&mut file, self)?;
        let mut read_rows = || -> Result<Vec<u32>> {
            let mut size = [0; 8];
            file.read_exact(&mut size)?;
            let n = usize::try_from(u64::from_le_bytes(size))?;
            ensure!(n <= self.vertices().len(), "invalid summary length");
            let mut rows = vec![0; n];
            file.read_exact(bytemuck::cast_slice_mut(&mut rows))?;
            Ok(rows)
        };
        let counts = read_rows()?;
        let barriers = read_rows()?;
        ensure!(
            barriers.is_sorted()
                && barriers
                    .last()
                    .is_none_or(|&i| (i as usize) < self.vertices().len())
                && file.read(&mut [0])? == 0,
            "invalid graph summary"
        );
        let base = crate::storage::Base::verified(self, &classes);
        self.data.summaries = Some(Summaries {
            classes,
            counts,
            barriers,
            base,
        });
        Ok(())
    }
}

impl crate::GraphBuilder {
    pub(super) fn set_barriers(&mut self, old: Option<&Graph>, changed: &[usize]) -> Result<()> {
        // Every newly contextual junction is rebuilt by the splice. Previously
        // contextual junctions may also change numbers when a tag set vanishes.
        if let Some(old) = old
            && old.by_place
            && let Some(prior) = old.data.summaries.as_ref()
            && let Some(s) = self.summaries.as_mut()
            && changed.len() <= crate::reconstruct::MAX_RECUT_ROWS
        {
            let slots: std::collections::HashSet<_> = changed.iter().copied().collect();
            // The old spatial index also includes incoming one-way roads.
            // None may still refer to a now retired junction.
            if self.changed_vertices.iter().all(|&v| {
                !self.vertices[v.0 as usize].retired()
                    || old
                        .incident(v)
                        .iter()
                        .all(|id| slots.contains(&(id.0 as usize)))
            }) {
                s.base.clone_from(&prior.base);
            }
        }
        let mut sparse = old
            .and_then(|g| g.data.summaries.as_ref())
            .map(|s| s.barriers.clone());
        if let Some(slots) = &mut sparse {
            slots.extend(self.changed_vertices.iter().map(|id| id.0));
            slots.sort_unstable();
            slots.dedup();
        }
        let count = sparse.as_ref().map_or(self.vertices.len(), Vec::len);
        for at in 0..count {
            let i = sparse.as_ref().map_or(at, |rows| rows[at] as usize);
            let v = &self.vertices[i];
            if v.retired() {
                continue;
            }
            let set = self.nodes.get(&v.node).copied().unwrap_or_default();
            if v.barrier() != set {
                self.vertices.edit_range(i..i + 1)?[0]
                    .barrier
                    .copy_from_slice(&set.to_le_bytes()[..3]);
            }
            if set != 0
                && let Some(s) = &mut self.summaries
            {
                s.barriers.push(i as u32);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::{ALL, Coord, GraphBuilder, Span, reconstruct, search::Bounds};
    use std::collections::HashSet;

    fn short_segments(way: i64, n: usize) -> GraphBuilder {
        let mut builder = GraphBuilder::default();
        let mut a = builder.vertex(1, Coord::from_degrees(0., 0.), ALL).unwrap();
        let mut b = builder
            .vertex(2, Coord::from_degrees(0., 0.000_000_2), ALL)
            .unwrap();
        for first in 0..n as u32 {
            let span = Span {
                way,
                first,
                last: first + 1,
            };
            // Only the last 22 mm segment needs a rounding allowance at the
            // existing 12 km/h ceiling. Losing the tail of the edit is observable.
            let speed = if first + 1 == n as u32 { 12 } else { 11 };
            builder
                .segment(a, b, span, &[], [[0, speed, 0]; 2])
                .unwrap();
            std::mem::swap(&mut a, &mut b);
        }
        builder
    }

    #[test]
    fn recut_bounds_use_every_slot_or_fall_back_to_the_full_graph() {
        let mut old = short_segments(1, 1).build().unwrap();
        old.by_place = true;
        for n in [reconstruct::MAX_ROWS + 2, reconstruct::MAX_RECUT_ROWS + 2] {
            let graph = short_segments(2, n)
                .splice(&old, &HashSet::from([2]), &HashSet::new())
                .unwrap();
            assert_ne!(graph.bounds, old.bounds);
            assert_eq!(
                graph.bounds,
                Bounds::build(graph.segments(), &graph.data.classes)
            );
            // Only a complete edit list can patch the packed index in place.
            assert_eq!(
                graph.spatial.get().is_some(),
                n <= reconstruct::MAX_RECUT_ROWS
            );
        }
    }
}
