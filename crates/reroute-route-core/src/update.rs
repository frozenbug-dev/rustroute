//! Splice newly cut ways into the previous network. Preserve row numbers when the topology
//! allows it, so both mapped file extents and cell prices can be reused.
use crate::{Graph, GraphBuilder, Segment, VertexId, table::Table};
use anyhow::{Context, Result, ensure};
use bytemuck::Zeroable;
use std::collections::{HashMap, HashSet, VecDeque};

impl GraphBuilder {
    /// The builder already contains the new fragments, all contextual nodes and relations.
    /// A node whose membership changed has had every incident way recut.
    pub fn splice(
        self,
        old: &Graph,
        recut: &HashSet<i64>,
        changed: &HashSet<i64>,
    ) -> Result<Graph> {
        self.splice_resolved(old, recut, changed, |graph| {
            (Vec::new(), graph.diagnostics().clone())
        })
    }

    /// Resolve turn relations against the new adjacency before reconciling
    /// start flags, so unchanged restrictions never dirty their segment pages.
    pub fn splice_resolved(
        mut self,
        old: &Graph,
        recut: &HashSet<i64>,
        changed: &HashSet<i64>,
        resolve: impl FnOnce(&Graph) -> (Vec<crate::Restriction>, crate::Diagnostics),
    ) -> Result<Graph> {
        self.format = Some(old.format_version().max(crate::storage::PATCHED));
        let after = self.merge_vertices(old, changed)?;
        let parts = std::mem::take(&mut self.segments);
        let shapes = std::mem::take(&mut self.points);
        self.segments = Table::new_in(self.dir.as_deref())?;

        self.points = Table::new_in(self.dir.as_deref())?;
        let mut replacements = HashMap::new();
        for (i, s) in parts.iter().enumerate() {
            replacements.insert((s.span.way, s.span.first), i);
        }
        let (classes, fresh_classes) = self.merge_classes(old, recut)?;
        // Every replacement must fit its old slot before sharing a fixed-length mapping.
        let fixed = recut
            .iter()
            .flat_map(|&way| old.way_segments(way))
            .filter(|(_, s)| {
                replacements
                    .get(&(s.span.way, s.span.first))
                    .is_some_and(|&i| parts[i].span.last <= s.span.last)
            })
            .count()
            == parts.len();
        let keep = self.retain_shapes(old, recut, shapes.len(), fixed)?;
        let local = keep
            && fixed
            && classes
                .iter()
                .enumerate()
                .all(|(i, &new)| new == 0 || new as usize == i);
        if local {
            self.segments.copy_prefix(&old.data.segments)?;
        } else {
            self.segments.seed(&old.data.segments)?;
        }
        // Only replacements that fit existing shapes and preserve class numbers
        // can skip every unrelated segment. The fallback handles reordering.
        let rows: Box<dyn Iterator<Item = usize>> = if local {
            Box::new(recut.iter().flat_map(|&way| old.way_rows(way)))
        } else {
            Box::new(0..old.segments().len())
        };
        // Preserve the slot of every surviving source span. Never recycle a
        // retired pair of arc IDs for another road within this update chain.
        for i in rows {
            let s = &old.segments()[i];
            if s.retired() {
                self.segments.push_checked(*s)?;
                continue;
            }
            if recut.contains(&s.span.way) {
                if let Some(j) = replacements.remove(&(s.span.way, s.span.first)) {
                    let slot = (keep && parts[j].span.last <= s.span.last).then_some(s.offset);
                    self.append_part(
                        parts[j],
                        Some(&shapes),
                        Some(&after),
                        &fresh_classes,
                        slot,
                        local.then_some(i),
                    )?;
                } else {
                    self.format = Some(crate::storage::INCREMENTAL);
                    let mut retired = Segment::zeroed();
                    retired.span.way = s.span.way;
                    self.put_segment(retired, local.then_some(i))?;
                }
                continue;
            }
            self.append_part(
                *s,
                (!keep).then_some(&old.data.points[..]),
                None,
                &classes,
                keep.then_some(s.offset),
                None,
            )?;
        }
        for s in parts.iter() {
            if replacements.contains_key(&(s.span.way, s.span.first)) {
                self.append_part(*s, Some(&shapes), Some(&after), &fresh_classes, None, None)?;
            }
        }
        ensure!(
            self.segments.iter().any(|s| !s.retired()),
            "update removes the entire graph"
        );
        let slots: Vec<_> = recut
            .iter()
            .flat_map(|&way| old.way_rows(way))
            .chain(old.segments().len()..self.segments.len())
            .take(crate::reconstruct::MAX_ROWS + 1)
            .collect();
        let mut graph = self.finish_build(Some(old), &slots)?;
        let (rules, diagnostics) = resolve(&graph);
        graph.set_diagnostics(diagnostics);
        graph.set_restrictions(rules)?;
        graph.reuse_components(old, &slots)?;
        graph.clear_old_starts(old);
        Ok(graph)
    }

    // Grow the old cells along new roads from their existing junctions. Ties follow
    // node order, then source way order. Detached components are placed after counting free slots.
    fn merge_vertices(&mut self, old: &Graph, changed: &HashSet<i64>) -> Result<Vec<VertexId>> {
        let fresh = std::mem::take(&mut self.vertices);
        let pending: HashMap<_, _> = fresh.iter().enumerate().map(|(i, v)| (v.node, i)).collect();
        ensure!(pending.len() == fresh.len(), "duplicate updated junction");
        let mut cells = vec![u32::MAX; fresh.len()];
        for (i, v) in fresh.iter().enumerate() {
            if let Some(id) = old.junction(v.node) {
                cells[i] = old.vertices()[id.0 as usize].cell;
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
        // A vertex that is already indexed keeps its slot. Only touching affected
        // IDs avoids walking and comparing every junction during a local update.
        if extra.is_empty()
            && let Some(mapped) = old.data.vertices.share_mapping()
        {
            self.vertices = mapped;
        } else {
            self.vertices.copy_prefix(&old.data.vertices)?;
        }
        let mut after = vec![VertexId(0); fresh.len()];
        for &node in changed {
            if !pending.contains_key(&node)
                && let Some(id) = old.junction(node)
            {
                self.format = Some(crate::storage::INCREMENTAL);
                self.vertices.edit()?[id.0 as usize] = crate::Vertex {
                    node,
                    pass: 128,
                    ..crate::Vertex::zeroed()
                };
            }
        }
        for (i, &v) in fresh.iter().enumerate() {
            if let Some(id) = old.junction(v.node) {
                after[i] = id;
                self.vertices.edit()?[id.0 as usize] = crate::Vertex {
                    cell: old.vertices()[id.0 as usize].cell,
                    ..v
                };
            }
        }
        for i in extra {
            after[i] = self.placed(fresh[i], cells[i])?;
        }
        Ok(after)
    }

    fn placed(&mut self, mut v: crate::Vertex, cell: u32) -> Result<VertexId> {
        crate::capacity("vertex", self.vertices.len(), self.limits.vertices)?;
        let id = VertexId(self.vertices.len() as u32);
        v.cell = cell;
        self.vertices.push_checked(v)?;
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
            if s.class != 0 && !recut.contains(&s.span.way) {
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
        // Fill remaining holes from the tail. Sliding later classes down would
        // change the class number on potentially millions of untouched arcs.
        for i in (0..slots.len()).rev() {
            if slots[i] == (None, None) {
                slots.swap_remove(i);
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
    fn retain_shapes(
        &mut self,
        old: &Graph,
        recut: &HashSet<i64>,
        added: usize,
        fixed: bool,
    ) -> Result<bool> {
        let n = old.data.points.len();
        if n + added > self.limits.shape_points as usize {
            return Ok(false);
        }
        let kept: usize = old
            .segments()
            .iter()
            .filter(|s| !s.retired() && !recut.contains(&s.span.way))
            .map(|s| (s.span.last - s.span.first) as usize + 1)
            .sum();
        if kept < n.saturating_sub(n / 50) {
            return Ok(false);
        }
        if fixed && let Some(shared) = old.data.points.share_mapping() {
            self.points = shared;
        } else {
            self.points.copy_prefix(&old.data.points)?;
        }
        for (_, s) in recut.iter().flat_map(|&way| old.way_segments(way)) {
            let at = s.offset as usize;
            let end = at + (s.span.last - s.span.first) as usize;
            self.points.edit()?[at..=end].fill(crate::Coord {
                lat_e7: 0,
                lon_e7: 0,
            });
        }
        Ok(true)
    }

    fn append_part(
        &mut self,
        mut s: Segment,
        shapes: Option<&[crate::Coord]>,
        ids: Option<&[VertexId]>,
        classes: &[u32],
        slot: Option<u32>,
        replace: Option<usize>,
    ) -> Result<()> {
        s.class = classes[s.class as usize];
        if let Some(ids) = ids {
            s.from = ids[s.from.0 as usize];
            s.to = ids[s.to.0 as usize];
        }
        ensure!(
            !self.vertices[s.from.0 as usize].retired()
                && !self.vertices[s.to.0 as usize].retired(),
            "incomplete junction update"
        );
        let start = s.offset as usize;
        let end = start + (s.span.last - s.span.first) as usize;

        if let Some(slot) = slot {
            let at = slot as usize;
            // The retained table already holds every unaffected segment.
            if let Some(shapes) = shapes {
                self.points.edit()?[at..=at + end - start].copy_from_slice(&shapes[start..=end]);
            }
            s.offset = slot;
        } else {
            crate::capacity(
                "shape point",
                self.points.len() + end - start,
                self.limits.shape_points,
            )?;
            s.offset = self.points.len() as u32;
            self.points
                .extend(&shapes.context("missing replacement geometry")?[start..=end])?;
        }
        // Only replacements have new geometry. Old headings survive renumbering.
        if let Some(shapes) = shapes {
            s.set_headings(&shapes[start..=end]);
        }
        self.put_segment(s, replace)
    }

    fn put_segment(&mut self, s: Segment, replace: Option<usize>) -> Result<()> {
        if let Some(i) = replace {
            self.segments.make_mut()[i] = s;
            Ok(())
        } else {
            crate::capacity("segment", self.segments.len(), self.limits.segments)?;
            self.segments.push_checked(s)
        }
    }
}

impl Graph {
    fn clear_old_starts(&mut self, old: &Graph) {
        // Surviving segments carry their old flags. Remove only obsolete ones.
        for rule in &old.rules {
            let arc = rule.arcs[0];
            if !self.turns.starts(arc) {
                let slot = arc.segment().0 as usize;
                if self.segments()[slot].starts_restriction(arc.reverse()) {
                    self.data.segments.make_mut()[slot].set_restriction_start(arc.reverse(), false);
                }
            }
        }
    }

    /// Apply replacements whose source node lists have already been checked by
    /// the importer. Return false without modifying the graph for other edits.
    pub fn patch_speed_limits(
        &mut self,
        ways: &std::collections::BTreeMap<i64, crate::access::Facts>,
    ) -> Result<bool> {
        use crate::access::{Tags, pairs};
        if ways.is_empty() || !self.by_place || self.cells.is_none() {
            return Ok(false);
        }
        let mut fresh = Vec::new();
        let mut numbers = HashMap::new();
        let mut updates = std::collections::BTreeMap::new();
        let car = crate::Mode::Car as usize;
        let mut bound = Some(self.bounds[car]);
        for (&way, facts) in ways {
            let tags = pairs(facts.view());
            let tags = Tags(&tags);
            if tags.ferry() || tags.conditional() {
                return Ok(false);
            }
            let Some(speeds) = tags.potential() else {
                return Ok(false);
            };
            let class = *numbers.entry(facts).or_insert_with(|| {
                fresh.push(facts.clone());
                fresh.len() - 1
            });
            let mut found = false;
            for (i, s) in self.way_segments(way) {
                found = true;
                let Some(old) = self.data.classes.get(s.class) else {
                    return Ok(false);
                };
                // A zero limit can disable a direction. The public crossings,
                // repeated signals and component labels must remain identical.
                if !old
                    .iter()
                    .filter(|(k, _)| *k != "maxspeed")
                    .eq(facts.view().iter().filter(|(k, _)| *k != "maxspeed"))
                    || old.get("maxspeed") == facts.get("maxspeed")
                    || s.speeds
                        .iter()
                        .flatten()
                        .zip(speeds.iter().flatten())
                        .any(|(a, b)| (*a == 0) != (*b == 0))
                {
                    return Ok(false);
                }
                if Tags(&pairs(old)).potential() != Some(s.speeds)
                    || s.speeds.iter().zip(speeds).any(|(a, b)| a[1..] != b[1..])
                {
                    return Ok(false);
                }
                bound = bound.and_then(|b| b.changed_road(s, speeds));
                updates.insert(i, (class, speeds));
            }
            if !found {
                return Ok(false);
            }
        }
        let mut used = vec![false; self.data.classes.len() + 1];
        for s in self.segments() {
            if !used[s.class as usize] && !ways.contains_key(&s.span.way) {
                used[s.class as usize] = true;
            }
        }
        let (before, after) = self.data.classes.patch_classes(&used, &fresh)?;
        ensure!(
            self.data.classes.len() <= self.data.limits.classes as usize,
            "road class capacity exceeded"
        );
        self.regroup(&used, &before, &after, &updates)?;
        self.defaults = Default::default();
        if let Some(bound) = bound {
            self.bounds[car] = bound;
        } else {
            self.bounds = crate::search::Bounds::build(self.segments(), &self.data.classes);
        }
        self.reprice_speeds(&updates.keys().copied().collect::<Vec<_>>())?;
        self.data.format = Some(self.format_version().max(crate::storage::PATCHED));
        tracing::info!(
            ways = ways.len(),
            segments = updates.len(),
            "patched speed limits on mapped graph"
        );
        Ok(true)
    }

    fn regroup(
        &mut self,
        used: &[bool],
        before: &[u32],
        after: &[u32],
        updates: &std::collections::BTreeMap<usize, (usize, crate::Speeds)>,
    ) -> Result<()> {
        let (mut groups, ids) = crate::policy_groups::classify(&self.data.classes);
        let mut mapping = vec![0; groups.len() + 1];
        let mut taken = vec![false; mapping.len()];
        for s in self.segments() {
            if s.class == 0 || !used[s.class as usize] {
                continue;
            }
            let group = ids[before[s.class as usize] as usize - 1] as usize;
            if mapping[group] == 0 && (s.group as usize) < taken.len() && !taken[s.group as usize] {
                mapping[group] = s.group;
                taken[s.group as usize] = true;
            }
        }
        let mut free = (1..mapping.len()).filter(|&i| !taken[i]);
        for id in &mut mapping[1..] {
            if *id == 0 {
                *id = free.next().context("missing policy group")? as u32;
            }
        }
        for (&i, &(class, speeds)) in updates {
            let s = &mut self.data.segments.edit()?[i];
            s.class = after[class];
            s.speeds = speeds;
        }
        let mut changed = updates.keys().copied().peekable();
        for (i, s) in self.data.segments.edit()?.iter_mut().enumerate() {
            if s.class == 0 {
                continue;
            }
            if changed.next_if_eq(&i).is_none() && before[s.class as usize] != s.class {
                s.class = before[s.class as usize];
            }
            let group = ids[s.class as usize - 1];
            let first = &mut groups[group as usize - 1].first_way;
            *first = (*first).min(s.span.way);
            let id = mapping[group as usize];
            if id != s.group {
                s.group = id;
            }
        }
        self.groups.clone_from(&groups);
        for (g, &id) in groups.into_iter().zip(&mapping[1..]) {
            self.groups[id as usize - 1] = g;
        }
        Ok(())
    }

    pub fn set_source_fingerprint(&mut self, digest: [u8; 32]) {
        self.data.source_sha256 = digest;
    }
}
