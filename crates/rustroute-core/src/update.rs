//! Splice newly cut ways into the previous network. Preserve row numbers when the topology
//! allows it, so both mapped file extents and cell prices can be reused.
use crate::{Graph, GraphBuilder, Segment, VertexId, table::Table};
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet, VecDeque};

impl GraphBuilder {
    /// The builder already contains the new fragments, all contextual nodes and relations.
    /// A node whose membership changed has had every incident way recut.
    pub fn splice(
        mut self,
        old: &Graph,
        recut: &HashSet<i64>,
        changed: &HashSet<i64>,
    ) -> Result<Graph> {
        self.format = Some(crate::storage::PATCHED);
        let (before, after) = self.merge_vertices(old, changed)?;
        let parts = std::mem::take(&mut self.segments);
        let shapes = std::mem::take(&mut self.points);
        self.segments = Table::new_in(self.dir.as_deref())?;
        self.points = Table::new_in(self.dir.as_deref())?;
        let mut replacements = HashMap::new();
        for (i, s) in parts.iter().enumerate() {
            replacements.insert((s.span.way, s.span.first), i);
        }
        let (classes, fresh_classes) = self.merge_classes(old, recut)?;
        let keep = self.retain_shapes(old, recut, shapes.len())?;
        for s in old.segments() {
            if recut.contains(&s.span.way) {
                if let Some(j) = replacements.remove(&(s.span.way, s.span.first)) {
                    let slot = (keep && parts[j].span.last <= s.span.last).then_some(s.offset);
                    self.append_part(parts[j], &shapes, &after, &fresh_classes, slot)?;
                }
                continue;
            }
            self.append_part(
                *s,
                &old.data.points,
                &before,
                &classes,
                keep.then_some(s.offset),
            )?;
        }
        for s in parts.iter() {
            if replacements.contains_key(&(s.span.way, s.span.first)) {
                self.append_part(*s, &shapes, &after, &fresh_classes, None)?;
            }
        }
        ensure!(!self.segments.is_empty(), "update removes the entire graph");
        let mut graph = self.build()?;
        graph.keep_group_numbers(old, recut);
        Ok(graph)
    }

    // Grow the old cells along new roads from their existing junctions. Ties follow
    // node order, then source way order. An isolated new component needs repartitioning.
    fn merge_vertices(
        &mut self,
        old: &Graph,
        changed: &HashSet<i64>,
    ) -> Result<(Vec<VertexId>, Vec<VertexId>)> {
        let fresh = std::mem::take(&mut self.vertices);
        let mut pending: HashMap<_, _> =
            fresh.iter().enumerate().map(|(i, v)| (v.node, i)).collect();
        ensure!(pending.len() == fresh.len(), "duplicate updated junction");
        let mut cells = vec![u32::MAX; fresh.len()];
        for v in old.vertices() {
            if let Some(&i) = pending.get(&v.node) {
                cells[i] = v.cell;
            }
        }
        let mut extra = Vec::new();
        if cells.contains(&u32::MAX) {
            let mut queue = VecDeque::new();
            let mut adjacent = vec![Vec::new(); fresh.len()];
            for s in self.segments.iter() {
                let (a, b) = (s.from.0 as usize, s.to.0 as usize);
                adjacent[a].push(b);
                adjacent[b].push(a);
            }
            for (i, &cell) in cells.iter().enumerate() {
                if cell == u32::MAX {
                    extra.push(i);
                } else {
                    queue.push_back(i);
                }
            }
            while let Some(i) = queue.pop_front() {
                for &j in &adjacent[i] {
                    if cells[j] == u32::MAX {
                        cells[j] = cells[i];
                        queue.push_back(j);
                    }
                }
            }
            extra.sort_unstable_by_key(|&i| (cells[i], i));
        }
        self.vertices = Table::new_in(self.dir.as_deref())?;
        let mut before = Vec::with_capacity(old.vertices().len());
        let mut after = vec![VertexId(0); fresh.len()];
        let mut extra = extra.into_iter();
        for v in old.vertices() {
            before.push(if let Some(i) = pending.remove(&v.node) {
                after[i] = self.placed(fresh[i], v.cell)?;
                after[i]
            } else if changed.contains(&v.node) {
                if let Some(i) = extra.next() {
                    after[i] = self.placed(fresh[i], cells[i])?;
                }
                VertexId(u32::MAX)
            } else {
                self.placed(*v, v.cell)?
            });
        }
        for i in extra {
            after[i] = self.placed(fresh[i], cells[i])?;
        }
        Ok((before, after))
    }

    fn placed(&mut self, v: crate::Vertex, cell: u32) -> Result<VertexId> {
        let id = self.vertex(v.node, v.coord, v.pass)?;
        self.vertices.make_mut()[id.0 as usize].cell = cell;
        Ok(id)
    }

    // Keep class numbers stable wherever possible. Renumbering shared classes dirties
    // almost every page of the segment table even for a single speed change.
    fn merge_classes(&mut self, old: &Graph, recut: &HashSet<i64>) -> Result<(Vec<u32>, Vec<u32>)> {
        let fresh = std::mem::replace(
            &mut self.classes,
            crate::TagStore::new_in(self.dir.as_deref())?,
        );
        self.potentials.clear();
        let mut before = vec![0; old.data.classes.len() + 1];
        let mut after = vec![0; fresh.len() + 1];
        for s in old.segments() {
            if !recut.contains(&s.span.way) {
                before[s.class as usize] = 1;
            }
        }
        let mut slots = Vec::new();
        for (i, facts) in old.data.classes.iter().enumerate() {
            let facts = facts.to_owned();
            let also = fresh.find(&facts);
            if before[i + 1] != 0 || also.is_some() {
                slots.push((Some(i + 1), also));
            } else {
                slots.push((None, None));
            }
            if let Some(id) = also {
                after[id as usize] = 1;
            }
        }
        let mut vacant = slots.iter_mut().filter(|s| **s == (None, None));
        for (id, &used) in after.iter().enumerate().skip(1) {
            if used == 0 {
                if let Some(slot) = vacant.next() {
                    slot.1 = Some(id as u32);
                } else {
                    break;
                }
            }
        }
        for (original, new) in slots {
            let id = if let Some(i) = original {
                let facts = old
                    .data
                    .classes
                    .get(i as u32)
                    .context("missing class")?
                    .to_owned();
                before[i] = self.add_class(&facts)?;
                before[i]
            } else if let Some(i) = new {
                self.add_class(&fresh.get(i).context("missing replacement")?.to_owned())?
            } else {
                continue;
            };
            if let Some(i) = new {
                after[i as usize] = id;
            }
        }
        for (i, id) in after.iter_mut().enumerate().skip(1) {
            if *id == 0 {
                *id = self.add_class(&fresh.get(i as u32).context("missing class")?.to_owned())?;
            }
        }
        Ok((before, after))
    }

    // A longer shape must not shift all subsequent offsets. Reuse slots until a
    // compact rewrite would recover at least 2% of this table, or capacity demands it.
    fn retain_shapes(&mut self, old: &Graph, recut: &HashSet<i64>, added: usize) -> Result<bool> {
        let n = old.data.points.len();
        if n + added > self.limits.shape_points as usize {
            return Ok(false);
        }
        let kept: usize = old
            .segments()
            .iter()
            .filter(|s| !recut.contains(&s.span.way))
            .map(|s| (s.span.last - s.span.first) as usize + 1)
            .sum();
        if kept < n.saturating_sub(n / 50) {
            return Ok(false);
        }
        self.points.reserve_exact(n)?;
        self.points.extend(&old.data.points)?;
        for s in old
            .segments()
            .iter()
            .filter(|s| recut.contains(&s.span.way))
        {
            let at = s.offset as usize;
            let end = at + (s.span.last - s.span.first) as usize;
            self.points.make_mut()[at..=end].fill(crate::Coord {
                lat_e7: 0,
                lon_e7: 0,
            });
        }
        Ok(true)
    }

    fn append_part(
        &mut self,
        mut s: Segment,
        shapes: &[crate::Coord],
        ids: &[VertexId],
        classes: &[u32],
        slot: Option<u32>,
    ) -> Result<()> {
        s.class = classes[s.class as usize];
        s.from = ids[s.from.0 as usize];
        s.to = ids[s.to.0 as usize];
        ensure!(
            s.from.0 != u32::MAX && s.to.0 != u32::MAX,
            "incomplete junction update"
        );
        let start = s.offset as usize;
        let end = start + (s.span.last - s.span.first) as usize;
        crate::capacity("segment", self.segments.len(), self.limits.segments)?;
        if let Some(slot) = slot {
            let at = slot as usize;
            self.points.make_mut()[at..=at + end - start].copy_from_slice(&shapes[start..=end]);
            s.offset = slot;
        } else {
            crate::capacity(
                "shape point",
                self.points.len() + end - start,
                self.limits.shape_points,
            )?;
            s.offset = self.points.len() as u32;
            self.points.extend(&shapes[start..=end])?;
        }
        // Restrictions are resolved again against the new adjacency.
        s.set_restriction_start(false, false);
        s.set_restriction_start(true, false);
        self.segments.push(s)
    }
}

impl Graph {
    /// Adding a policy group near the start of the class table would otherwise renumber
    /// millions of untouched segments. Keep the numbers used by surviving roads first.
    fn keep_group_numbers(&mut self, old: &Self, recut: &HashSet<i64>) {
        let mut ids = vec![0; self.groups.len() + 1];
        let mut taken = vec![false; ids.len()];
        for (s, prior) in self.segments().iter().zip(old.segments()) {
            let group = prior.group as usize;
            if s.span == prior.span
                && !recut.contains(&s.span.way)
                && group < taken.len()
                && !taken[group]
                && ids[s.group as usize] == 0
            {
                ids[s.group as usize] = prior.group;
                taken[group] = true;
            }
        }
        let mut free = (1..ids.len()).filter(|&i| !taken[i]);
        let groups = self.groups.clone();
        for (g, id) in groups.iter().zip(&mut ids[1..]) {
            if *id == 0 {
                *id = free.next().expect("one slot per group") as u32;
            }
            self.groups[*id as usize - 1] = *g;
        }
        for s in self.data.segments.make_mut() {
            s.group = ids[s.group as usize];
        }
        self.defaults = Default::default();
    }
}
