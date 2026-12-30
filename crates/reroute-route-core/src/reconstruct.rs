//! Reuse derived tables whose indices survived a splice.
use crate::{ArcId, Graph, GraphBuilder, Mode, Policy, SegmentId, Table, VertexId};
use anyhow::{Result, ensure};
use bytemuck::Pod;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet};

/// Bound both the work per splice and the number of exceptions a reader loads.
pub(super) const MAX_ROWS: usize = 16_384;
/// Limit the decoded on-disk exceptions to one MiB even for very high degrees.
const MAX_WORDS: usize = 1 << 18;
/// One bit per low 16 bits of the vertex ID keeps most lookups off the tree.
const WORDS: usize = 1024;

#[derive(Debug, Default)]
pub(super) struct Edits {
    rows: BTreeMap<u32, Vec<ArcId>>,
    mask: Vec<u64>,
    pub(super) delta: isize,
}

impl Edits {
    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn new(rows: BTreeMap<u32, Vec<ArcId>>, offsets: &[u32], count: usize) -> Result<Self> {
        if rows.is_empty() {
            return Ok(Self::default());
        }
        ensure!(rows.len() <= MAX_ROWS, "too many adjacency edits");
        let mut mask = vec![0; WORDS];
        let mut total = count as i64;
        for (&v, row) in &rows {
            let i = v as usize;
            ensure!(
                i + 1 < offsets.len()
                    && offsets[i] <= offsets[i + 1]
                    && offsets[i + 1] as usize <= count,
                "invalid adjacency range"
            );
            total += row.len() as i64 - i64::from(offsets[i + 1] - offsets[i]);
            mask[i / 64 % WORDS] |= 1 << (i % 64);
        }
        ensure!(u32::try_from(total).is_ok(), "invalid arc count");
        Ok(Self {
            rows,
            mask,
            delta: total as isize - count as isize,
        })
    }

    pub(super) fn get(&self, i: usize) -> Option<&[ArcId]> {
        if self.mask.is_empty() || self.mask[i / 64 % WORDS] & (1 << (i % 64)) == 0 {
            return None;
        }
        self.rows.get(&(i as u32)).map(Vec::as_slice)
    }

    pub(super) fn vertices(&self) -> impl Iterator<Item = u32> + '_ {
        self.rows.keys().copied()
    }

    pub(super) fn encode(&self) -> Vec<u32> {
        let mut out = Vec::new();
        for (&v, row) in &self.rows {
            out.extend([v, row.len() as u32]);
            out.extend(row.iter().map(|a| a.0));
        }
        out
    }

    pub(super) fn decode(mut words: &[u32], graph: &Graph) -> Result<Self> {
        ensure!(words.len() <= MAX_WORDS, "oversized adjacency edits");
        let mut rows = BTreeMap::new();
        while !words.is_empty() {
            ensure!(
                words.len() >= 2 && (words[1] as usize) <= words.len() - 2 && rows.len() < MAX_ROWS,
                "invalid adjacency edit"
            );
            let v = words[0];
            let (row, rest) = words[2..].split_at(words[1] as usize);
            ensure!(
                rows.last_key_value().is_none_or(|(&k, _)| k < v)
                    && row.windows(2).all(|p| p[0] < p[1])
                    && row
                        .iter()
                        .all(|&a| (ArcId(a).segment().0 as usize) < graph.segments().len()),
                "invalid adjacency row"
            );
            rows.insert(v, bytemuck::cast_slice(row).to_vec());
            words = rest;
        }
        Self::new(rows, &graph.offsets, graph.arcs.len())
    }
}

type Adjacency = (Table<u32>, Table<ArcId>, Edits);
impl GraphBuilder {
    pub(super) fn updated_adjacency(
        &self,
        old: &Graph,
        changed: &[usize],
    ) -> Result<Option<Adjacency>> {
        let (Some(mut offsets), Some(arcs)) =
            (old.offsets.share_mapping(), old.arcs.share_mapping())
        else {
            return Ok(None);
        };
        if changed.len() > MAX_ROWS || self.vertices.len() - old.vertices().len() > MAX_ROWS {
            return Ok(None);
        }
        let mut rows = old.edits.rows.clone();
        for &i in changed {
            for rev in [false, true] {
                let tail = |s: &crate::Segment| s.enabled(rev).then(|| s.ends(rev).0);
                let before = old.segments().get(i).and_then(tail);
                let after = tail(&self.segments[i]);
                if before == after {
                    continue;
                }
                let arc = SegmentId(i as u32).arc(rev);
                for v in [before, after].into_iter().flatten() {
                    let row = rows.entry(v.0).or_insert_with(|| {
                        if (v.0 as usize) < old.vertices().len() {
                            old.outgoing(v).to_vec()
                        } else {
                            Vec::new()
                        }
                    });
                    match row.binary_search(&arc) {
                        Ok(k) if Some(v) == before => {
                            row.remove(k);
                        }
                        Err(k) if Some(v) == after => row.insert(k, arc),
                        _ => anyhow::bail!("inconsistent previous adjacency"),
                    }
                }
            }
        }
        if rows.len() > MAX_ROWS {
            return Ok(None);
        }
        let extra = self.vertices.len() - old.vertices().len();
        if extra > 0 {
            offsets = Table::new_in(self.dir.as_deref())?;
            offsets.copy_prefix(&old.offsets)?;
            offsets.extend(&vec![arcs.len() as u32; extra])?;
        }
        rows.retain(|&v, row| {
            let i = v as usize;
            row[..] != arcs[offsets[i] as usize..offsets[i + 1] as usize]
        });
        if rows.values().map(|row| row.len() + 2).sum::<usize>() > MAX_WORDS {
            return Ok(None);
        }
        let edits = Edits::new(rows, &offsets, arcs.len())?;
        ensure!(
            arcs.len().wrapping_add_signed(edits.delta) as u64 <= self.limits.arcs,
            "capacity exceeded: arc table"
        );
        Ok(Some((offsets, arcs, edits)))
    }
}

/// Old slots keep their sort key even when retired. Locate each insertion by
/// binary search so an append only reads scattered keys, then copy runs in order.
pub(super) fn order<T: Pod + Sync>(
    rows: &[T],
    key: impl Fn(&T) -> i64 + Sync,
    previous: Option<(usize, Option<&Table<u32>>)>,
    dir: Option<&std::path::Path>,
) -> Result<Option<Table<u32>>> {
    let Some((n, order)) = previous else {
        return Ok(crate::order_unless_sorted(rows, key));
    };
    if rows.len() == n {
        return Ok(order.map(|o| o.share_mapping().unwrap_or_else(|| o.to_vec().into())));
    }
    if order.is_none() && rows[n.saturating_sub(1)..].is_sorted_by_key(&key) {
        return Ok(None);
    }
    let mut extra: Vec<_> = (n..rows.len()).map(|i| (key(&rows[i]), i as u32)).collect();
    extra.sort_unstable();
    let mut out = Table::new_in(dir)?;
    // Most edits append IDs near the end. Share the untouched prefix through
    // the same range copy used for vertex and segment tables.
    if let Some(o) = order {
        out.copy_prefix(o)?;
        out.extend(&vec![0; extra.len()])?;
        let mut start = 0;
        for (shift, (id, slot)) in extra.into_iter().enumerate() {
            let end = o.partition_point(|&i| key(&rows[i as usize]) <= id);
            if shift > 0 && end > start {
                out.edit_range(start + shift..end + shift)?
                    .copy_from_slice(&o[start..end]);
            }
            out.edit_range(end + shift..end + shift + 1)?[0] = slot;
            start = end;
        }
        let shift = rows.len() - n;
        if start < n {
            out.edit_range(start + shift..rows.len())?
                .copy_from_slice(&o[start..]);
        }
    } else {
        let mut extras = extra.into_iter().peekable();
        out.reserve_exact(rows.len())?;
        for (i, row) in rows[..n].iter().enumerate() {
            while let Some((_, slot)) = extras.next_if(|&(id, _)| id < key(row)) {
                out.push(slot)?;
            }
            out.push(i as u32)?;
        }
        for (_, slot) in extras {
            out.push(slot)?;
        }
    }
    Ok(Some(out))
}

/// Explore the weak graph, including one-way roads entering a sink.
struct Frontier {
    // Distances only order the probes. A positive result always has a real
    // path, and a negative result requires exhausting the entire island.
    target: crate::Coord,
    queue: BinaryHeap<Reverse<(u64, VertexId)>>,
    seen: HashSet<VertexId>,
}

impl Frontier {
    fn new(start: VertexId, target: crate::Coord) -> Self {
        Self {
            target,
            queue: BinaryHeap::from([Reverse((0, start))]),
            seen: HashSet::from([start]),
        }
    }

    fn step(&mut self, policy: &Policy<'_>, budget: &mut usize) -> Option<()> {
        let Reverse((_, v)) = self.queue.pop()?;
        let edges = policy.graph.incident(v);
        *budget = budget.checked_sub(edges.len())?;
        for id in edges {
            let s = &policy.graph.segments()[id.0 as usize];
            let to = if s.from == v { s.to } else { s.from };
            if !self.seen.contains(&to) && policy.eligible(id) {
                self.seen.insert(to);
                let distance = policy.graph.vertices()[to.0 as usize]
                    .coord
                    .distance_mm(self.target);
                self.queue.push(Reverse((distance, to)));
            }
        }
        Some(())
    }
}

enum Cut {
    Connected,
    Detached(HashSet<VertexId>),
}

/// Race the searches from both ends of a cut. A short detour proves
/// connectivity. Exhausting either side proves an entire island is known.
/// The side with the previous minimum ID already has the right label.
fn probe(
    policy: &Policy<'_>,
    root: VertexId,
    a: VertexId,
    b: VertexId,
    budget: &mut usize,
) -> Option<Cut> {
    let towards = |v: VertexId| policy.graph.vertices()[v.0 as usize].coord;
    let (mut left, mut right) = (Frontier::new(a, towards(b)), Frontier::new(b, towards(a)));
    loop {
        if let Some(&Reverse((_, v))) = left.queue.peek() {
            if right.seen.contains(&v) {
                return Some(Cut::Connected);
            }
            left.step(policy, budget)?;
        } else if !left.seen.contains(&root) {
            return Some(Cut::Detached(left.seen));
        }
        std::mem::swap(&mut left, &mut right);
    }
}

/// Leave at most one representative of an unresolved side in `ends`. All
/// other ends either reach it or belong to an island labelled in full.
fn repair(
    policy: &Policy<'_>,
    root: VertexId,
    ends: &mut BTreeSet<VertexId>,
    changed: &mut BTreeMap<VertexId, u32>,
    budget: &mut usize,
) -> Option<bool> {
    let mut split = false;
    while ends.len() > 1 {
        match probe(policy, root, *ends.first()?, *ends.last()?, budget)? {
            Cut::Connected => {
                ends.pop_last();
            }
            Cut::Detached(vertices) => {
                let label = vertices.iter().min()?.0;
                for v in vertices {
                    ends.remove(&v);
                    changed.insert(v, label);
                }
                split = true;
            }
        }
    }
    Some(split)
}

fn edge(policy: &Policy<'_>, i: usize) -> Option<[VertexId; 2]> {
    let s = policy.graph.segments().get(i)?;
    (!s.retired() && policy.eligible(SegmentId(i as u32)))
        .then(|| [s.from.min(s.to), s.from.max(s.to)])
}

/// A recut road can replace an entire chain of edges. Endpoints joined by
/// the new pieces already have a path, even if a junction in between was
/// retired. Keep one representative per such path before exploring detours.
fn replacements(added: &[[VertexId; 2]]) -> BTreeMap<VertexId, VertexId> {
    let mut links = BTreeMap::<VertexId, Vec<VertexId>>::new();
    for &[a, b] in added {
        links.entry(a).or_default().push(b);
        links.entry(b).or_default().push(a);
    }
    let mut roots = BTreeMap::new();
    while let Some((root, mut pending)) = links.pop_first() {
        roots.insert(root, root);
        while let Some(v) = pending.pop() {
            if let Some(neighbors) = links.remove(&v) {
                roots.insert(v, root);
                pending.extend(neighbors);
            }
        }
    }
    roots
}

/// Connect the labels touched by additions. Only old components that lose
/// their minimum label need to be traversed, subject to the same budget.
fn appended(
    labels: &[u32],
    n: usize,
    added: &[[VertexId; 2]],
    mut members: impl FnMut(VertexId) -> Option<HashSet<VertexId>>,
    changed: &mut BTreeMap<VertexId, u32>,
) -> Option<Vec<u32>> {
    let prior = |v: VertexId| labels.get(v.0 as usize).copied().unwrap_or(v.0);
    let mut links = BTreeMap::<u32, Vec<u32>>::new();
    for pair in added {
        let [a, b] = pair.map(prior);
        if a != b {
            links.entry(a).or_default().push(b);
            links.entry(b).or_default().push(a);
        }
    }
    let mut extra: Vec<_> = (labels.len() as u32..n as u32).collect();
    // Roots are the lowest numbered vertex, exactly as in a fresh union-find.
    while let Some((root, mut pending)) = links.pop_first() {
        while let Some(id) = pending.pop() {
            if let Some(neighbors) = links.remove(&id) {
                pending.extend(neighbors);
                let i = id as usize;
                if i < labels.len() {
                    for v in members(VertexId(id))? {
                        changed.insert(v, root);
                    }
                } else {
                    extra[i - labels.len()] = root;
                }
            }
        }
    }
    Some(extra)
}

impl Graph {
    /// Include incoming one-way roads that have no outgoing arc at this
    /// vertex. Each incident shape contains the endpoint in its bounding box.
    pub(super) fn incident(&self, v: VertexId) -> Vec<SegmentId> {
        let [x, y] = self.vertices()[v.0 as usize].coord.position();
        let mut result = Vec::new();
        self.index().visit(self, [x, y, x, y], |id| {
            let s = &self.segments()[id.0 as usize];
            if s.from == v || s.to == v {
                result.push(id);
            }
        });
        result
    }

    pub(super) fn reuse_components(&self, old: &Graph, slots: &[usize]) -> Result<()> {
        if slots.len() > MAX_ROWS || self.vertices().len() - old.vertices().len() > MAX_ROWS {
            tracing::info!(slots = slots.len(), "too many roads to patch connectivity");
            return Ok(());
        }
        let mut reused = 0;
        for mode in crate::access::MODES {
            if let Some(labels) = old.components[mode as usize].get()
                && let Some(mut table) = labels.share_mapping()
                && let Some((changed, extra)) = self.component_changes(old, mode, slots, labels)
            {
                if !extra.is_empty() {
                    table = Table::new_in(self.data.dir.as_deref())?;
                    table.copy_prefix(labels)?;
                    table.extend(&extra)?;
                }
                tracing::debug!(
                    ?mode,
                    relabeled = changed.len(),
                    appended = extra.len(),
                    "patching component labels"
                );
                for (v, label) in changed {
                    let i = v.0 as usize;
                    table.edit_range(i..i + 1)?[0] = label;
                }
                let _ = self.components[mode as usize].set(table);
                reused += 1;
            } else {
                tracing::info!(
                    ?mode,
                    "rebuilding connectivity without a reusable component table"
                );
            }
        }
        tracing::info!(reused, "reused mode connectivity tables");
        Ok(())
    }

    fn component_changes(
        &self,
        old: &Graph,
        mode: Mode,
        slots: &[usize],
        labels: &[u32],
    ) -> Option<(BTreeMap<VertexId, u32>, Vec<u32>)> {
        let before = old.default_policy(mode);
        let after = self.default_policy(mode);
        let mut removed = BTreeMap::<VertexId, Vec<VertexId>>::new();
        let mut changed = BTreeMap::new();
        let mut added = Vec::new();
        for &i in slots {
            let (a, b) = (edge(&before, i), edge(&after, i));
            if a == b {
                continue;
            }
            if let Some([a, b]) = a {
                removed.entry(a).or_default().push(b);
                removed.entry(b).or_default().push(a);
            }
            if let Some(pair) = b {
                added.push(pair);
            }
        }
        let mut budget = 32_768;
        let extra = appended(
            labels,
            self.vertices().len(),
            &added,
            |v| {
                let mut side = Frontier::new(v, old.vertices()[v.0 as usize].coord);
                while !side.queue.is_empty() {
                    if side.step(&before, &mut budget).is_none() {
                        tracing::info!(?mode, ?v, "large components joined by new edges");
                        return None;
                    }
                }
                Some(side.seen)
            },
            &mut changed,
        )?;
        let joined = replacements(&added);
        let mut repaired = BTreeMap::new();
        let mut splits = BTreeMap::<VertexId, BTreeSet<VertexId>>::new();
        // Certify each connected group of removed edges independently. Two
        // unrelated cuts in the same continent need no path between them.
        while let Some((&start, _)) = removed.first_key_value() {
            let root = VertexId(
                changed
                    .get(&start)
                    .copied()
                    .unwrap_or(labels[start.0 as usize]),
            );
            let mut pending = vec![start];
            let mut ends = BTreeSet::new();
            while let Some(v) = pending.pop() {
                if let Some(neighbors) = removed.remove(&v) {
                    pending.extend(neighbors);
                    if self.vertices()[v.0 as usize].retired() {
                        if root == v {
                            tracing::info!(?mode, ?v, "removed the component root");
                            return None;
                        }
                        repaired.insert(v, v.0);
                    } else {
                        ends.insert(v);
                    }
                }
            }
            let mut seen = HashSet::new();
            ends.retain(|v| seen.insert(*joined.get(v).unwrap_or(v)));
            let Some(split) = repair(&after, root, &mut ends, &mut repaired, &mut budget) else {
                tracing::info!(
                    ?mode,
                    ?start,
                    "large or distant components across removed edges"
                );
                return None;
            };
            if split {
                splits.entry(root).or_default().extend(ends);
            }
        }
        // Two independent cuts can split off the same island. In that case
        // the surviving sides must also be connected or relabelled.
        for (root, mut ends) in splits {
            repair(&after, root, &mut ends, &mut repaired, &mut budget)?;
        }
        changed.extend(repaired);
        Some((changed, extra))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserted_keys_keep_the_same_tie_order_as_a_complete_sort() {
        for keys in [[2, 5, 7, 8, 2, 1, 7, 10], [9, 1, 4, 4, 0, 9, 9, 4]] {
            let original = crate::order_unless_sorted(&keys[..4], |&id| id);
            let merged = order(&keys, |&id| id, Some((4, original.as_ref())), None).unwrap();
            let full = crate::order_unless_sorted(&keys, |&id| id);
            assert_eq!(merged.as_deref(), full.as_deref());
        }
    }

    #[test]
    fn detour_probe_reaches_the_other_end_before_exploring_side_roads() {
        let mut b = GraphBuilder::default();
        for (i, x) in [0, 30, -10, -20, -30, 40, 50, 60, 10, 20]
            .into_iter()
            .enumerate()
        {
            b.vertex(
                i as i64,
                crate::Coord {
                    lon_e7: x * 1000,
                    lat_e7: 0,
                },
                crate::ALL,
            )
            .unwrap();
        }
        // Every road is one-way. Connectivity may follow it either way.
        for (i, (a, to)) in [
            (0, 2),
            (0, 3),
            (0, 4),
            (1, 5),
            (1, 6),
            (1, 7),
            (0, 8),
            (9, 8),
            (1, 9),
        ]
        .into_iter()
        .enumerate()
        {
            b.segment(
                VertexId(a),
                VertexId(to),
                crate::Span {
                    way: i as i64 + 1,
                    first: 0,
                    last: 1,
                },
                &[],
                [[40; 3], [0; 3]],
            )
            .unwrap();
        }
        let graph = b.build().unwrap();
        let policy = graph.default_policy(Mode::Car);
        let search =
            |mut budget| probe(&policy, VertexId(0), VertexId(0), VertexId(1), &mut budget);
        assert!(search(9).is_none());
        assert!(matches!(search(10), Some(Cut::Connected)));
    }

    #[test]
    fn splits_and_joins_of_one_way_islands_match_a_full_union_find() {
        let graph = || {
            let mut b = GraphBuilder::default();
            for i in 0..8 {
                b.vertex(
                    i,
                    crate::Coord {
                        lon_e7: i as i32,
                        lat_e7: 0,
                    },
                    crate::ALL,
                )
                .unwrap();
            }
            // One-way sinks, a bypass and a middle island that can be split
            // from both sides in a single change.
            for (i, (a, b_id)) in [
                (0, 1),
                (2, 1),
                (2, 3),
                (4, 3),
                (4, 5),
                (6, 5),
                (6, 7),
                (0, 4),
            ]
            .into_iter()
            .enumerate()
            {
                let span = crate::Span {
                    way: i as i64 + 1,
                    first: 0,
                    last: 1,
                };
                b.segment(VertexId(a), VertexId(b_id), span, &[], [[40; 3], [0; 3]])
                    .unwrap();
            }
            b.build().unwrap()
        };
        let slots = [1, 2, 3, 5, 7];
        let set = |g: &mut Graph, mask: usize| {
            for (i, &slot) in slots.iter().enumerate() {
                g.data.segments.make_mut()[slot].speeds[0][Mode::Car as usize] =
                    if mask & (1 << i) == 0 { 0 } else { 40 };
            }
        };
        let (mut old, mut new) = (graph(), graph());
        for a in 0..1 << slots.len() {
            set(&mut old, a);
            let labels = old.default_policy(Mode::Car).components();
            for b in 0..1 << slots.len() {
                set(&mut new, b);
                let (changed, extra) = new
                    .component_changes(&old, Mode::Car, &slots, &labels)
                    .unwrap();
                assert_eq!(extra, [] as [u32; 0]);
                let mut patched = labels.to_vec();
                for (id, label) in changed {
                    patched[id.0 as usize] = label;
                }
                assert_eq!(
                    patched,
                    &*new.default_policy(Mode::Car).components(),
                    "{a} -> {b}"
                );
            }
        }
    }

    #[test]
    fn new_paths_must_not_silently_join_old_components() {
        let links = [
            [VertexId(0), VertexId(2)],
            [VertexId(1), VertexId(3)],
            [VertexId(2), VertexId(3)],
        ];
        let mut changed = BTreeMap::new();
        assert_eq!(appended(&[0, 1], 4, &links, |_| None, &mut changed), None);
        assert_eq!(
            appended(&[0, 0], 5, &links, |_| None, &mut changed),
            Some(vec![0, 0, 4])
        );
        assert_eq!(
            appended(
                &[0, 1],
                4,
                &links,
                |v| (v.0 == 1).then(|| HashSet::from([v])),
                &mut changed
            ),
            Some(vec![0, 0])
        );
        assert_eq!(changed, BTreeMap::from([(VertexId(1), 0)]));
    }
}
