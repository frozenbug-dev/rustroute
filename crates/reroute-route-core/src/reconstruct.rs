//! Reuse derived tables whose indices survived a splice.
use crate::{ArcId, Graph, GraphBuilder, Mode, Policy, SegmentId, Table, VertexId};
use anyhow::{Result, ensure};
use bytemuck::Pod;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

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
) -> Option<Table<u32>> {
    let Some((n, order)) = previous else {
        return crate::order_unless_sorted(rows, key);
    };
    if rows.len() == n {
        return order.map(|o| o.share_mapping().unwrap_or_else(|| o.to_vec().into()));
    }
    if order.is_none() && rows[n.saturating_sub(1)..].is_sorted_by_key(&key) {
        return None;
    }
    let mut extra: Vec<_> = (n..rows.len()).map(|i| (key(&rows[i]), i as u32)).collect();
    extra.sort_unstable();
    let mut out = Vec::with_capacity(rows.len());
    let mut start = 0;
    for (id, slot) in extra {
        if let Some(o) = order {
            let end = o.partition_point(|&i| key(&rows[i as usize]) <= id);
            out.extend_from_slice(&o[start..end]);
            start = end;
        } else {
            let end = rows[..n].partition_point(|r| key(r) <= id);
            out.extend(start as u32..end as u32);
            start = end;
        }
        out.push(slot);
    }
    if let Some(o) = order {
        out.extend_from_slice(&o[start..]);
    } else {
        out.extend(start as u32..n as u32);
    }
    Some(out.into())
}

/// A changed weak edge can only split a component at its surviving ends.
/// Prove those ends still meet using a subset of the undirected graph. A
/// missing reverse arc can make the proof fail, never make it unsound.
fn connected(policy: &Policy<'_>, mut ends: BTreeSet<VertexId>, budget: &mut usize) -> bool {
    let Some(start) = ends.pop_first() else {
        return true;
    };
    let mut queue = VecDeque::from([start]);
    let mut seen = HashSet::from([start]);
    while !ends.is_empty() {
        let Some(v) = queue.pop_front() else {
            return false;
        };
        for &a in policy.graph.outgoing(v) {
            if *budget == 0 {
                return false;
            }
            *budget -= 1;
            let to = policy.graph.segment(a).ends(a.reverse()).1;
            if !seen.contains(&to) && policy.eligible(a.segment()) {
                seen.insert(to);
                ends.remove(&to);
                queue.push_back(to);
            }
        }
    }
    true
}

fn edge(policy: &Policy<'_>, i: usize) -> Option<[VertexId; 2]> {
    let s = policy.graph.segments().get(i)?;
    (!s.retired() && policy.eligible(SegmentId(i as u32)))
        .then(|| [s.from.min(s.to), s.from.max(s.to)])
}

/// New vertices are numbered above every old root. Traverse just the new
/// subgraph and reject any connection between two distinct previous labels.
fn appended(labels: &[u32], n: usize, added: &[[VertexId; 2]]) -> Option<Vec<u32>> {
    let base = labels.len();
    let mut links = vec![Vec::new(); n - base];
    for &[a, b] in added {
        let (i, j) = (a.0 as usize, b.0 as usize);
        if j < base {
            if labels[i] != labels[j] {
                return None;
            }
        } else {
            links[j - base].push(i);
            if i >= base {
                links[i - base].push(j);
            }
        }
    }
    let mut extra = vec![u32::MAX; n - base];
    for start in 0..extra.len() {
        if extra[start] != u32::MAX {
            continue;
        }
        let mut group = vec![start];
        let mut root = None;
        extra[start] = (start + base) as u32;
        let mut k = 0;
        while k < group.len() {
            for &i in &links[group[k]] {
                if i < base {
                    if root.replace(labels[i]).is_some_and(|r| r != labels[i]) {
                        return None;
                    }
                } else if extra[i - base] == u32::MAX {
                    extra[i - base] = extra[start];
                    group.push(i - base);
                }
            }
            k += 1;
        }
        if let Some(r) = root {
            for i in group {
                extra[i] = r;
            }
        }
    }
    Some(extra)
}

impl Graph {
    pub(super) fn reuse_components(&self, old: &Graph, slots: &[usize]) -> Result<()> {
        if slots.len() > MAX_ROWS || self.vertices().len() - old.vertices().len() > MAX_ROWS {
            return Ok(());
        }
        let mut reused = 0;
        for mode in crate::access::MODES {
            if let Some(labels) = old.components[mode as usize].get()
                && let Some(mut table) = labels.share_mapping()
                && let Some((retired, extra)) = self.component_changes(old, mode, slots, labels)
            {
                if !extra.is_empty() {
                    table = Table::new_in(self.data.dir.as_deref())?;
                    table.copy_prefix(labels)?;
                    table.extend(&extra)?;
                }
                if !retired.is_empty() {
                    let ids = table.edit()?;
                    for v in retired {
                        ids[v.0 as usize] = v.0;
                    }
                }
                let _ = self.components[mode as usize].set(table);
                reused += 1;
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
    ) -> Option<(BTreeSet<VertexId>, Vec<u32>)> {
        let before = old.default_policy(mode);
        let after = self.default_policy(mode);
        let mut ends = BTreeMap::<u32, BTreeSet<VertexId>>::new();
        let mut retired = BTreeSet::new();
        let mut added = Vec::new();
        for &i in slots {
            let (a, b) = (edge(&before, i), edge(&after, i));
            if a == b {
                continue;
            }
            if let Some(pair) = a {
                for v in pair {
                    let root = labels[v.0 as usize];
                    if self.vertices()[v.0 as usize].retired() {
                        if root == v.0 {
                            return None;
                        }
                        retired.insert(v);
                    } else {
                        ends.entry(root).or_default().insert(v);
                    }
                }
            }
            if let Some(pair) = b {
                added.push(pair);
            }
        }
        let extra = appended(labels, self.vertices().len(), &added)?;
        let mut budget = 32_768;
        ends.into_values()
            .all(|group| connected(&after, group, &mut budget))
            .then_some((retired, extra))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserted_keys_keep_the_same_tie_order_as_a_complete_sort() {
        for keys in [[2, 5, 7, 8, 2, 1, 7, 10], [9, 1, 4, 4, 0, 9, 9, 4]] {
            let original = crate::order_unless_sorted(&keys[..4], |&id| id);
            let merged = order(&keys, |&id| id, Some((4, original.as_ref())));
            let full = crate::order_unless_sorted(&keys, |&id| id);
            assert_eq!(merged.as_deref(), full.as_deref());
        }
    }

    #[test]
    fn new_paths_must_not_silently_join_old_components() {
        let links = [
            [VertexId(0), VertexId(2)],
            [VertexId(1), VertexId(3)],
            [VertexId(2), VertexId(3)],
        ];
        assert_eq!(appended(&[0, 1], 4, &links), None);
        assert_eq!(appended(&[0, 0], 5, &links), Some(vec![0, 0, 4]));
    }
}
