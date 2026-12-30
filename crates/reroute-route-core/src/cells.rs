//! Shortcuts through whole cells of the network, so that a long route does not look at every
//! street on its way.
//!
//! `partition.rs` cuts the vertices into nested cells. For every road into a cell and every road
//! out of it, the graph keeps the exact cost of the best way through. A search that enters a
//! cell without a destination in it then goes straight to the roads that leave it, at the
//! coarsest level where that holds. Afterwards every such leap is searched again, inside its
//! cell only, for the roads it stands for.
//!
//! The costs come from `Policy::transition` and hold for the built-in rules alone. A search with
//! other rules does not use them, and one with live data stays off the cells it affects.
use crate::{
    ArcId, Graph, Mode, Policy, SegmentId, VertexId,
    access::MODES,
    policy::{Approach, Phase},
    search::{Cost, Position},
    table::Table,
};
use anyhow::{Context, Result, ensure};
use bytemuck::{Pod, Zeroable};
use rayon::prelude::*;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet},
    ops::Range,
    path::Path,
};

/// The most vertices in a cell of each level, finest first.
const SIZES: [u32; 4] = [512, 1 << 13, 1 << 17, 1 << 21];
/// Cells priced before their costs are written out. Bounds the memory for a big graph.
const BATCH: usize = 1 << 12;

/// A state on a road from one cell into another: the arc and the turn restrictions under way.
/// Always on a public road, because a destination-only one leads nowhere but to its own area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Crossing {
    pub arc: ArcId,
    pub history: u32,
}

/// Weight, milliseconds and millimetres. A weight of `u32::MAX` means there is no way.
pub(crate) type Price = [u32; 3];
const NO_WAY: Price = [u32::MAX; 3];

pub(super) fn cost(price: Price) -> Option<Cost> {
    let [weight, ms, mm] = price.map(u64::from);
    (price != NO_WAY).then_some(Cost { weight, ms, mm })
}

/// `None` for a number of `limit` or more. In millimetres, `u32` ends at 4,295 km.
fn price(cost: Cost, limit: u32) -> Option<Price> {
    let fit = |n: u64| u32::try_from(n).ok().filter(|&n| n < limit);
    Some([fit(cost.weight)?, fit(cost.ms)?, fit(cost.mm)?])
}

/// Where the rows of a cell start. One more at the end of the table closes the last cell.
#[derive(Debug, Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct Row {
    prices: u64,
    entries: u32,
    exits: u32,
}

/// The ways through every cell of one level, for one mode. A cell so wide that a price does not
/// fit has no rows, and a search takes the finer cells in it instead.
#[derive(Debug, Default)]
pub(crate) struct Level {
    pub rows: Table<Row>,
    /// Roads into each cell, sorted within it.
    pub entries: Table<Crossing>,
    pub exits: Table<Crossing>,
    /// For each entry of a cell, the price up to the end of each of its exits.
    pub prices: Table<Price>,
}

impl Level {
    /// The exits of a cell and what they cost from this entry.
    fn through(&self, cell: u32, from: Crossing) -> Option<(&[Crossing], &[Price])> {
        let (row, end) = (self.rows[cell as usize], self.rows[cell as usize + 1]);
        let entries = &self.entries[row.entries as usize..end.entries as usize];
        let i = entries.binary_search(&from).ok()?;
        let exits = &self.exits[row.exits as usize..end.exits as usize];
        let start = row.prices as usize + i * exits.len();
        Some((exits, &self.prices[start..start + exits.len()]))
    }

    fn fits(&self, cells: usize, arcs: usize) -> bool {
        let inside = |c: &Crossing| (c.arc.0 as usize) < arcs;
        self.rows.len() == cells + 1
            && self.rows.windows(2).all(|w| {
                let exits = u64::from(w[1].exits.wrapping_sub(w[0].exits));
                let entries = u64::from(w[1].entries.wrapping_sub(w[0].entries));
                w[0].exits <= w[1].exits
                    && w[0].entries <= w[1].entries
                    && w[0].prices.checked_add(entries * exits) == Some(w[1].prices)
            })
            && self.rows.last().is_some_and(|end| {
                end.entries as usize == self.entries.len()
                    && end.exits as usize == self.exits.len()
                    && end.prices as usize == self.prices.len()
            })
            && self.entries.par_iter().all(inside)
            && self.exits.par_iter().all(inside)
    }
}

/// The ways through all cells, for one mode.
#[derive(Debug, Default)]
pub(crate) struct Overlay {
    pub levels: Vec<Level>,
    /// Destination-only areas that lie in more than one cell, as (cell, area) and as
    /// (area, cell), both sorted. A trip may enter such an area far from its destination.
    pub areas_by_cell: Table<[u32; 2]>,
    pub areas_by_area: Table<[u32; 2]>,
}

/// The cells of a graph. `Vertex::cell` has the finest one.
#[derive(Debug, Default)]
pub(crate) struct Cells {
    /// For each coarser level, the cell that a finest cell lies in.
    pub up: Vec<Table<u32>>,
    pub modes: [Overlay; 3],
}

/// Changes to the two sorted axes of a cell's matrix. An empty list still
/// removes previous crossings on the changed roads and translates histories.
#[derive(Default)]
struct Axes {
    entries: Vec<Crossing>,
    exits: Vec<Crossing>,
}

/// Built-in modes normally share the same two turn tries. Conditional
/// restrictions can give an individual policy a different numbering.
#[derive(Default)]
struct Numbering {
    ids: Option<Vec<u32>>,
    renamed: Vec<ArcId>,
    histories: HashMap<ArcId, Vec<u32>>,
}

impl Numbering {
    fn new(
        before: &Policy<'_>,
        after: &Policy<'_>,
        changed_rules: bool,
        changed: &HashSet<ArcId>,
    ) -> Self {
        let mut numbering = Self::default();
        if changed_rules {
            numbering.ids = Some(
                before
                    .turns()
                    .translate(after.turns(), &mut numbering.renamed),
            );
        }
        if !changed.is_empty() {
            numbering.histories = after.turns().histories_for(|arc| changed.contains(&arc));
        }
        numbering
    }
}

#[derive(Default)]
struct Boundaries {
    rows: BTreeMap<(usize, u32), Axes>,
}

impl Boundaries {
    /// An early restriction edit can renumber most of the turn trie. In that
    /// case read the packed axes in order instead of faulting in a segment and
    /// two vertices for each prefix, including all the roads inside a cell.
    fn translated_axes(&mut self, overlay: &Overlay, ids: &[u32]) {
        for (level, layer) in overlay.levels.iter().enumerate() {
            for (entering, axis) in [(true, &layer.entries), (false, &layer.exits)] {
                for (i, c) in axis.iter().enumerate() {
                    if c.history == 0 || ids.get(c.history as usize) == Some(&c.history) {
                        continue;
                    }
                    let end = layer.rows.partition_point(|r| {
                        let start = if entering { r.entries } else { r.exits };
                        start as usize <= i
                    });
                    self.rows.entry((level, (end - 1) as u32)).or_default();
                }
            }
        }
    }

    fn mark(&mut self, cells: &Cells, graph: &Graph, arc: ArcId, add: &[u32]) {
        let Some(s) = graph.segments().get(arc.segment().0 as usize) else {
            return;
        };
        if s.retired() {
            return;
        }
        let (from, to) = graph.crossed(arc);
        for level in 0..cells.levels() {
            let (a, b) = (cells.cell(level, from), cells.cell(level, to));
            if a == b {
                break;
            }
            let values = add.iter().map(|&history| Crossing { arc, history });
            self.rows
                .entry((level, a))
                .or_default()
                .exits
                .extend(values.clone());
            self.rows
                .entry((level, b))
                .or_default()
                .entries
                .extend(values);
        }
    }

    /// Only changed roads, changed restrictions and renumbered prefixes
    /// can change an axis. The other boundary roads survive in their slots.
    fn plan(
        cells: &Cells,
        policy: &Policy<'_>,
        before: &Policy<'_>,
        changed: &HashSet<ArcId>,
        numbering: &Numbering,
        overlay: &Overlay,
    ) -> Self {
        let mut plan = Self::default();
        if numbering.renamed.len() > crate::reconstruct::MAX_ROWS
            && let Some(ids) = &numbering.ids
        {
            plan.translated_axes(overlay, ids);
        } else {
            for &arc in &numbering.renamed {
                plan.mark(cells, before.graph, arc, &[]);
            }
        }
        for &arc in changed {
            if let Some(s) = before.graph.segments().get(arc.segment().0 as usize)
                && !s.retired()
                && before.public(arc)
            {
                plan.mark(cells, before.graph, arc, &[]);
            }
            if let Some(s) = policy.graph.segments().get(arc.segment().0 as usize)
                && !s.retired()
                && policy.public(arc)
            {
                let add = numbering
                    .histories
                    .get(&arc)
                    .map_or(&[0][..], Vec::as_slice);
                plan.mark(cells, policy.graph, arc, add);
            }
        }
        plan
    }

    /// Check every replacement before writing. A change in the length of
    /// either axis also moves the following matrices in the packed section.
    fn patch(
        self,
        overlay: &mut Overlay,
        changed: &HashSet<ArcId>,
        ids: Option<&[u32]>,
        dirty: &mut Open,
        dir: Option<&Path>,
        recover: impl Fn(&Overlay, usize, u32) -> Option<Axes>,
    ) -> Result<bool> {
        let mut patches = Vec::new();
        patches.resize_with(overlay.levels.len(), Vec::new);
        for ((level, cell), mut rows) in self.rows {
            let current = &overlay.levels[level];
            let [a, b] = [current.rows[cell as usize], current.rows[cell as usize + 1]];
            let entries = &current.entries[a.entries as usize..b.entries as usize];
            let exits = &current.exits[a.exits as usize..b.exits as usize];
            let recovered;
            let (old_entries, old_exits) =
                if entries.is_empty() && exits.is_empty() && dirty.contains(level, cell) {
                    let Some(axes) = recover(overlay, level, cell) else {
                        tracing::info!(level, cell, "rechecking a cell without stored crossings");
                        return Ok(false);
                    };
                    recovered = axes;
                    (recovered.entries.as_slice(), recovered.exits.as_slice())
                } else {
                    (entries, exits)
                };
            for (prior, next) in [
                (old_entries, &mut rows.entries),
                (old_exits, &mut rows.exits),
            ] {
                for mut crossing in prior.iter().copied() {
                    if changed.contains(&crossing.arc) {
                        continue;
                    }
                    if let Some(ids) = ids {
                        let id = ids
                            .get(crossing.history as usize)
                            .copied()
                            .unwrap_or(u32::MAX);
                        if id == u32::MAX {
                            tracing::info!(
                                level,
                                cell,
                                ?crossing,
                                "turn history could not be translated"
                            );
                            return Ok(false);
                        }
                        crossing.history = id;
                    }
                    next.push(crossing);
                }
                if !next.is_sorted() || next.len() != prior.len() {
                    next.sort_unstable();
                    // A pure renumbering can swap two histories of the same
                    // road. Only the cell with a reordered axis needs pricing.
                    dirty.0.resize_with(overlay.levels.len(), HashSet::new);
                    dirty.0[level].insert(cell);
                }
            }
            if rows.entries != entries || rows.exits != exits {
                patches[level].push((cell, rows));
            }
        }
        for (level, changes) in overlay.levels.iter_mut().zip(patches) {
            level.replace_axes(&changes, dir)?;
        }
        Ok(true)
    }
}

/// A replacement in a packed axis or matrix table. New matrices only need
/// space reserved here, as their prices are recomputed from the new axes.
struct Replacement<'a, T> {
    range: Range<usize>,
    len: usize,
    values: Option<&'a [T]>,
}

impl<'a, T> Replacement<'a, T> {
    fn axis(start: u32, end: u32, values: &'a [T]) -> Self {
        Self {
            range: start as usize..end as usize,
            len: values.len(),
            values: Some(values),
        }
    }
}

fn repack<T: Pod + PartialEq>(
    table: &mut Table<T>,
    changes: &[Replacement<'_, T>],
    dir: Option<&Path>,
) -> Result<()> {
    if changes.iter().all(|c| c.len == c.range.len()) {
        for c in changes {
            if let Some(values) = c.values
                && table[c.range.clone()] != *values
            {
                table.edit_range(c.range.clone())?.copy_from_slice(values);
            }
        }
        return Ok(());
    }

    // One insertion can move a long suffix. Share the unshifted ranges and
    // write shifted runs directly into the scratch file, never a heap copy.
    let mut next = Table::new_in(dir)?;
    next.copy_prefix(table)?;
    let len = changes
        .iter()
        .try_fold(table.len(), |len, c| {
            len.checked_sub(c.range.len())?.checked_add(c.len)
        })
        .context("packed cell table overflow")?;
    if len < next.len() {
        next.truncate(len)?;
    } else {
        next.reserve_exact(len - next.len())?;
        let zeros = [T::zeroed(); 1024];
        while next.len() < len {
            next.extend(&zeros[..zeros.len().min(len - next.len())])?;
        }
    }
    let (mut src, mut dst) = (0, 0);
    let mut moved = 0;
    for c in changes {
        let gap = c.range.start - src;
        if src != dst && gap > 0 {
            next.edit_range(dst..dst + gap)?
                .copy_from_slice(&table[src..c.range.start]);
            moved += gap;
        }
        dst += gap;
        if let Some(values) = c.values {
            next.edit_range(dst..dst + c.len)?.copy_from_slice(values);
        }
        dst += c.len;
        src = c.range.end;
    }
    if src != dst && src < table.len() {
        next.edit_range(dst..len)?.copy_from_slice(&table[src..]);
        moved += table.len() - src;
    }
    tracing::info!(
        before = table.len(),
        after = len,
        moved_bytes = moved * size_of::<T>(),
        "repacked cell table"
    );
    *table = next;
    Ok(())
}

impl Level {
    fn replace_axes(&mut self, changes: &[(u32, Axes)], dir: Option<&Path>) -> Result<()> {
        let (mut entries, mut exits, mut prices) = (Vec::new(), Vec::new(), Vec::new());
        for (cell, axes) in changes {
            let i = *cell as usize;
            let (a, b) = (self.rows[i], self.rows[i + 1]);
            entries.push(Replacement::axis(a.entries, b.entries, &axes.entries));
            exits.push(Replacement::axis(a.exits, b.exits, &axes.exits));
            prices.push(Replacement {
                range: a.prices as usize..b.prices as usize,
                len: axes
                    .entries
                    .len()
                    .checked_mul(axes.exits.len())
                    .context("cell matrix overflow")?,
                values: None,
            });
        }
        let mut delta = [0_i64; 3];
        for (i, (cell, _)) in changes.iter().enumerate() {
            delta[0] += entries[i].len as i64 - entries[i].range.len() as i64;
            delta[1] += exits[i].len as i64 - exits[i].range.len() as i64;
            delta[2] += prices[i].len as i64 - prices[i].range.len() as i64;
            if delta != [0; 3] {
                let end = changes
                    .get(i + 1)
                    .map_or(self.rows.len(), |&(next, _)| next as usize + 1);
                for row in self.rows.edit_range(*cell as usize + 1..end)? {
                    row.entries = u32::try_from(i64::from(row.entries) + delta[0])?;
                    row.exits = u32::try_from(i64::from(row.exits) + delta[1])?;
                    row.prices = row
                        .prices
                        .checked_add_signed(delta[2])
                        .context("cell matrix overflow")?;
                }
            }
        }
        repack(&mut self.entries, &entries, dir)?;
        repack(&mut self.exits, &exits, dir)?;
        // An axis may only have renamed histories, with its prices still
        // reusable. Move those matrices with the unmodified runs.
        prices.retain(|c| c.range.len() != c.len);
        repack(&mut self.prices, &prices, dir)
    }
}

/// Cells to search road by road, because something in them differs from the stored prices or
/// is a place the search looks for. One set per level.
#[derive(Debug, Clone, Default)]
pub(crate) struct Open(Vec<HashSet<u32>>);

impl Open {
    fn contains(&self, level: usize, cell: u32) -> bool {
        self.0.get(level).is_some_and(|cells| cells.contains(&cell))
    }
}

fn rows_of(pairs: &[[u32; 2]], key: u32) -> impl Iterator<Item = u32> {
    let start = pairs.partition_point(|p| p[0] < key);
    pairs[start..]
        .iter()
        .take_while(move |p| p[0] == key)
        .map(|p| p[1])
}

impl Cells {
    fn leaves(&self, level: usize, cell: u32) -> Range<usize> {
        if level == 0 {
            return cell as usize..cell as usize + 1;
        }
        let up = &self.up[level - 1];
        up.partition_point(|&c| c < cell)..up.partition_point(|&c| c <= cell)
    }

    /// An overflow discards both axes. Recover the old crossings from the
    /// next finer level before splicing the changed roads. Every internal
    /// crossing occurs once as an exit and once as an entry, with exactly
    /// the same arc and turn history even on one-way roads.
    fn recover_axes(
        &self,
        before: &Policy<'_>,
        overlay: &Overlay,
        level: usize,
        cell: u32,
    ) -> Option<Axes> {
        if level == 0 {
            return self.no_public_exit(before, level, cell).then(Axes::default);
        }
        let leaves = self.leaves(level, cell);
        let first = self.cell(level - 1, leaves.start as u32) as usize;
        let last = self.cell(level - 1, (leaves.end - 1) as u32) as usize;
        let children = &overlay.levels[level - 1];
        // An omitted child could hide either side of a crossing. Only use
        // its empty axes if a price overflow can be ruled out.
        for i in first..=last {
            let (a, b) = (children.rows[i], children.rows[i + 1]);
            if a.entries == b.entries
                && a.exits == b.exits
                && !self.no_public_exit(before, level - 1, i as u32)
            {
                return self.no_public_exit(before, level, cell).then(Axes::default);
            }
        }
        let (a, b) = (children.rows[first], children.rows[last + 1]);
        let entries: BTreeSet<_> = children.entries[a.entries as usize..b.entries as usize]
            .iter()
            .copied()
            .collect();
        let exits: BTreeSet<_> = children.exits[a.exits as usize..b.exits as usize]
            .iter()
            .copied()
            .collect();
        tracing::debug!(level, cell, "recovered cell boundary from child crossings");
        Some(Axes {
            entries: entries.difference(&exits).copied().collect(),
            exits: exits.difference(&entries).copied().collect(),
        })
    }

    /// Two empty axes mean either no crossings or a price overflow. A
    /// matrix can overflow only when it has both an entry and an exit.
    /// Check outgoing adjacency alone, including one-way roads.
    fn no_public_exit(&self, before: &Policy<'_>, level: usize, cell: u32) -> bool {
        let graph = before.graph;
        let Some(summary) = graph.data.summaries.as_ref() else {
            return false;
        };
        let leaves = self.leaves(level, cell);
        let Some(counts) = summary.counts.get(leaves.clone()) else {
            return false;
        };
        let count = counts.iter().map(|&n| n as usize).sum::<usize>();
        // Partitioning originally grouped vertices by leaf. Later appends and
        // repartitioning can break that ordering, so treat this only as a hint.
        // Confirm that both disjoint probes together covered every live slot.
        let vertices = graph.vertices();
        let start = vertices.partition_point(|v| (v.cell as usize) < leaves.start);
        let Some(&limit) = SIZES.get(level) else {
            return false;
        };
        let end = vertices.len().min(start + limit as usize);
        let tail = end.max(vertices.len().saturating_sub(crate::reconstruct::MAX_ROWS));
        let mut inside = (start..end).chain(tail..vertices.len()).filter(|&i| {
            let v = vertices[i];
            !v.retired() && leaves.contains(&(v.cell as usize))
        });
        count > 0
            && inside.clone().count() == count
            && inside.all(|i| {
                graph.outgoing(VertexId(i as u32)).iter().all(|&arc| {
                    let (_, head) = graph.segment(arc).ends(arc.reverse());
                    leaves.contains(&(graph.finest_cell(head) as usize)) || !before.public(arc)
                })
            })
    }

    /// The cell of `level` that a finest cell lies in.
    fn cell(&self, level: usize, finest: u32) -> u32 {
        level
            .checked_sub(1)
            .map_or(finest, |up| self.up[up][finest as usize])
    }

    fn levels(&self) -> usize {
        self.up.len() + 1
    }

    fn count(&self, level: usize, finest: usize) -> usize {
        let last = finest.checked_sub(1);
        last.map_or(0, |last| self.cell(level, last as u32) as usize + 1)
    }

    fn open(&self, set: &mut Open, finest: u32) {
        set.0.resize_with(self.levels(), HashSet::new);
        for (level, cells) in set.0.iter_mut().enumerate() {
            cells.insert(self.cell(level, finest));
        }
    }

    /// Whether every number that points into another table points inside it.
    pub(crate) fn fits(&self, graph: &Graph) -> bool {
        self.fits_with_count(graph, finest_cells(graph))
    }

    pub(super) fn fits_with_count(&self, graph: &Graph, finest: usize) -> bool {
        self.up
            .iter()
            .all(|up| up.len() == finest && up.windows(2).all(|w| w[0] == w[1] || w[0] + 1 == w[1]))
            && self.modes.iter().all(|m| {
                m.levels.len() == self.levels()
                    && m.levels.iter().enumerate().all(|(level, l)| {
                        l.fits(self.count(level, finest), graph.segments().len() * 2)
                    })
                    && m.areas_by_cell.is_sorted()
                    && m.areas_by_area.is_sorted()
                    && m.areas_by_area.iter().all(|p| (p[1] as usize) < finest)
            })
    }
}

pub(super) fn finest_cells(graph: &Graph) -> usize {
    // Only needed during construction and full verification. Updated graphs can append
    // junctions to any cell without renumbering the untouched roads.
    if graph.format_version() >= crate::storage::PATCHED {
        return graph
            .vertices()
            .iter()
            .map(|v| v.cell as usize + 1)
            .max()
            .unwrap_or(0);
    }
    graph.vertices().last().map_or(0, |v| v.cell as usize + 1)
}

impl Graph {
    /// Number the graph by cells and price the ways through them. Vertices within a cell are in
    /// Morton order, so that neighbours in space are neighbours in the tables at every scale.
    pub(super) fn with_cells(mut self, sizes: &[u32], limit: u32) -> Result<Self> {
        if let Some(summary) = self.data.summaries.as_mut() {
            summary.counts.clear();
        }
        // Worked out again for the new numbers, and too big to keep for nothing.
        let preserve = self.format_version() >= crate::storage::PATCHED;
        if !preserve {
            (self.offsets, self.arcs) = Default::default();
            (self.node_order, self.way_order) = (None, None);
        }
        // Partition only live junctions. Keep the extra dense numbering local
        // to repartitioning, never in the published graph.
        let mut dense = Vec::new();
        let coords: Vec<_> = if self.format_version() >= crate::storage::STABLE_VERTICES {
            dense.resize(self.vertices().len(), 0);
            self.active_vertices()
                .enumerate()
                .map(|(i, (slot, v))| {
                    dense[slot] = i as u32;
                    v.coord
                })
                .collect()
        } else {
            self.vertices().par_iter().map(|v| v.coord).collect()
        };
        let number = |id: VertexId| dense.get(id.0 as usize).copied().unwrap_or(id.0);
        let link = |i: usize| {
            let s = &self.segments()[i];
            // Most long trips are by car, so cut few roads for cars and rather more paths.
            let car = s.speeds.iter().any(|row| row[Mode::Car as usize] != 0);
            (number(s.from), number(s.to), if car { 2 } else { 1 })
        };
        let mut nest = crate::partition::partition(&coords, self.segments().len(), link, sizes);
        if !preserve {
            nest.leaves.par_iter_mut().for_each(|leaf| {
                leaf.sort_by_cached_key(|&v| (crate::spatial_index::morton(coords[v as usize]), v));
            });
        }
        drop(dense);
        drop(coords);
        tracing::debug!(cells = nest.leaves.len(), "cut the network into cells");
        let mut graph = if preserve {
            // A new partition only needs new cell membership. Rearranging
            // the segment rows here would invalidate every retained arc ID.
            let slots: Vec<_> = if self.format_version() >= crate::storage::STABLE_VERTICES {
                self.active_vertices().map(|(i, _)| i as u32).collect()
            } else {
                Vec::new()
            };
            let vertices = self.data.vertices.edit()?;
            for (i, leaf) in nest.leaves.iter().enumerate() {
                for &v in leaf {
                    let slot = slots.get(v as usize).copied().unwrap_or(v);
                    vertices[slot as usize].cell = i as u32;
                }
            }
            self.by_place = true;
            self
        } else {
            let mut cell = Vec::with_capacity(self.vertices().len());
            for (i, leaf) in nest.leaves.iter().enumerate() {
                cell.resize(cell.len() + leaf.len(), i as u32);
            }
            self.arrange(&nest.leaves.concat(), |v| cell[v])?
        };
        tracing::debug!("numbered the graph by place");
        let up = nest
            .uppers
            .iter()
            // One cell for everything has no way through it.
            .filter(|counts| counts.len() > 1)
            .map(|counts| {
                let numbered = counts.iter().enumerate();
                numbered
                    .flat_map(|(i, &n)| std::iter::repeat_n(i as u32, n as usize))
                    .collect()
            })
            .collect();
        drop(nest);
        let mut cells = Cells {
            up,
            ..Cells::default()
        };
        for mode in MODES {
            cells.modes[mode as usize] = price_mode(&graph, &cells, mode, limit, None)?;
        }
        graph.cells = Some(cells);
        Ok(graph)
    }

    /// Keep a detached addition or an overflow vertex near the edited roads. A cell
    /// is a partition of vertices, so placing disconnected roads together creates
    /// no new connections. Every previously numbered junction stays in its cell.
    fn nearby_cell(&self, point: crate::Coord, counts: &[u32]) -> Option<u32> {
        let [x, y] = point.position();
        for radius in [0.001, 0.01, 0.1] {
            let mut best = None;
            self.index().visit(
                self,
                [x - radius, y - radius, x + radius, y + radius],
                |id| {
                    let s = &self.segments()[id.0 as usize];
                    for end in [s.from, s.to] {
                        let v = &self.vertices()[end.0 as usize];
                        if counts[v.cell as usize] < SIZES[0] {
                            let key = (point.distance_mm(v.coord), v.cell);
                            if best.is_none_or(|old| key < old) {
                                best = Some(key);
                            }
                        }
                    }
                },
            );
            if let Some((_, cell)) = best {
                return Some(cell);
            }
        }
        None
    }

    fn fit_update(&mut self, old: &Self) -> Result<bool> {
        let prefix = old.vertices().len();
        if !old.by_place || old.cells.is_none() || self.vertices().len() < prefix {
            return Ok(false);
        }
        // A splice keeps every surviving junction in its previous slot and
        // cell. Account for retirements before placing any new junctions.
        let (mut counts, start) = if let Some(old_counts) = old.data.summaries.as_ref()
            && !old_counts.counts.is_empty()
        {
            let mut counts = old_counts.counts.clone();
            let changed: HashSet<_> = self.data.changed_vertices.iter().copied().collect();
            for id in changed {
                let i = id.0 as usize;
                if i < prefix && !old.vertices()[i].retired() && self.vertices()[i].retired() {
                    let Some(n) = counts.get_mut(old.finest_cell(id) as usize) else {
                        return Ok(false);
                    };
                    *n = n.checked_sub(1).context("inconsistent cell counts")?;
                }
            }
            (counts, prefix)
        } else {
            (vec![0_u32; finest_cells(old)], 0)
        };
        let mut pending = Vec::new();
        for (i, v) in self.vertices().iter().enumerate().skip(start) {
            if v.retired() {
                continue;
            }
            if let Some(n) = counts.get_mut(v.cell as usize)
                && *n < SIZES[0]
            {
                *n += 1;
            } else if i >= prefix && pending.len() < SIZES[0] as usize {
                pending.push(i);
            } else {
                return Ok(false);
            }
        }
        for i in pending {
            let Some(cell) = old.nearby_cell(self.vertices()[i].coord, &counts) else {
                return Ok(false);
            };
            self.data.vertices.edit_range(i..i + 1)?[0].cell = cell;
            counts[cell as usize] += 1;
        }
        if counts.contains(&0) {
            return Ok(false);
        }
        if let Some(summary) = self.data.summaries.as_mut() {
            summary.counts = counts;
        }
        Ok(true)
    }

    /// Reuse the old partition after splicing. Searches need nested, contiguous
    /// cell IDs, so empty cells or additions with no room nearby need a fresh cut.
    pub fn optimize_update(mut self, mut old: Self, recut: &HashSet<i64>) -> Result<Self> {
        if !self.fit_update(&old)? {
            tracing::info!("changed roads no longer fit, rebuilding the partition");
            return self.optimize();
        }
        let Some(mut cells) = old.cells.take() else {
            return self.optimize();
        };
        self.by_place = true;
        let mut dirty = Open::default();
        let mut changed = HashSet::new();
        let stable = self.internal_edits(&old, &cells, recut, &mut dirty, &mut changed);
        let changed_rules = self.rules != old.rules;
        self.control_edits(&old, &cells, &mut dirty, changed_rules, &mut changed);
        tracing::info!(stable, changed_rules, crossings = changed.len(), dirty_cells=?dirty.0.iter().map(HashSet::len).collect::<Vec<_>>(), "retained graph partition");
        let mut shared = None;
        for mode in MODES {
            let mut previous = std::mem::take(&mut cells.modes[mode as usize]);
            let policy = self.default_policy(mode);
            let before = old.default_policy(mode);
            let mut private = None;
            let cache = if std::ptr::eq(before.turns(), &raw const old.turns)
                && std::ptr::eq(policy.turns(), &raw const self.turns)
            {
                &mut shared
            } else {
                &mut private
            };
            let numbering = cache
                .get_or_insert_with(|| Numbering::new(&before, &policy, changed_rules, &changed));
            let mut dirty = dirty.clone();
            tracing::debug!(
                ?mode,
                histories = numbering.renamed.len(),
                "checking edited cell boundaries"
            );
            if stable
                && Boundaries::plan(&cells, &policy, &before, &changed, numbering, &previous)
                    .patch(
                        &mut previous,
                        &changed,
                        numbering.ids.as_deref(),
                        &mut dirty,
                        self.data.dir.as_deref(),
                        |overlay, level, cell| cells.recover_axes(&before, overlay, level, cell),
                    )?
            {
                previous.update_areas(&before, &policy, recut);
                cells.modes[mode as usize] =
                    self.reprice_cells(&cells, previous, &policy, &dirty)?;
                continue;
            }
            tracing::info!(?mode, "repacking cell boundaries");
            cells.modes[mode as usize] = price_mode(
                &self,
                &cells,
                mode,
                u32::MAX,
                Some(Reuse {
                    ids: numbering.ids.as_deref(),
                    previous: &previous,
                    dirty: &dirty,
                    old: &old,
                }),
            )?;
        }
        self.cells = Some(cells);
        Ok(self)
    }

    /// Signal suppression can change downstream of a recut. Turn rules may
    /// span several cells, including a via way outside the edited source roads.
    fn control_edits(
        &self,
        old: &Self,
        cells: &Cells,
        dirty: &mut Open,
        changed_rules: bool,
        changed: &mut HashSet<ArcId>,
    ) {
        for (graph, other) in [(old, self), (self, old)] {
            let mut mark = |arc| {
                let (from, to) = graph.crossed(arc);
                cells.open(dirty, from);
                cells.open(dirty, to);
                from == to
            };
            if graph.repeated_lights[..] != other.repeated_lights[..] {
                for &arc in graph.repeated_lights.iter() {
                    if other.repeated_lights.binary_search(&arc).is_err() {
                        mark(arc);
                    }
                }
            }
            if changed_rules {
                // Matching positions cancel immediately. Only moved or
                // changed restrictions need hashing to distinguish the two.
                let known = other
                    .rules
                    .iter()
                    .enumerate()
                    .filter(|&(i, rule)| graph.rules.get(i) != Some(rule))
                    .map(|(_, rule)| rule)
                    .collect::<HashSet<_>>();
                for (i, rule) in graph.rules.iter().enumerate() {
                    if other.rules.get(i) == Some(rule) || known.contains(rule) {
                        continue;
                    }
                    for &arc in &rule.arcs {
                        if !mark(arc) {
                            changed.insert(arc);
                        }
                    }
                }
            }
        }
    }

    /// Splicing emits untouched segments in their original order. If the recut
    /// slots match throughout the common prefix and any tail consists entirely
    /// of edited roads, every untouched crossing still has its original arc ID.
    fn internal_edits(
        &self,
        old: &Self,
        cells: &Cells,
        recut: &HashSet<i64>,
        dirty: &mut Open,
        changed: &mut HashSet<ArcId>,
    ) -> bool {
        let prefix = self.segments().len().min(old.segments().len());
        let mut fixed = true;
        for (graph, other) in [(old, self), (self, old)] {
            let mut tail = 0;
            for &way in recut {
                for (i, s) in graph.way_segments(way) {
                    let from = graph.finest_cell(s.from);
                    let to = graph.finest_cell(s.to);
                    cells.open(dirty, from);
                    cells.open(dirty, to);
                    if from != to {
                        changed.extend([false, true].map(|rev| SegmentId(i as u32).arc(rev)));
                    }
                    if i < prefix {
                        let prior = &other.segments()[i];
                        fixed &= prior.retired() || recut.contains(&prior.span.way);
                    } else {
                        tail += 1;
                    }
                }
            }
            fixed &= prefix + tail == graph.segments().len();
        }
        fixed
    }

    /// The cells of a graph big enough to have any use for them.
    pub(super) fn default_cells(self) -> Result<Self> {
        self.with_cells(&SIZES, u32::MAX)
    }

    pub(crate) fn finest_cell(&self, v: VertexId) -> u32 {
        self.vertices()[v.0 as usize].cell
    }

    /// The finest cells that an arc leaves and enters.
    fn crossed(&self, arc: ArcId) -> (u32, u32) {
        let (tail, head) = self.segment(arc).ends(arc.reverse());
        (self.finest_cell(tail), self.finest_cell(head))
    }
}

impl Graph {
    /// With fixed arc identities, access and histories, every boundary row stays
    /// valid. Recompute just the matrices touched by the new costs, bottom up.
    pub(super) fn reprice_speeds(&mut self, segments: &[usize]) -> Result<()> {
        let Some(mut cells) = self.cells.take() else {
            return Ok(());
        };
        let mut dirty = Open::default();
        for &i in segments {
            let s = &self.segments()[i];
            cells.open(&mut dirty, self.finest_cell(s.from));
            cells.open(&mut dirty, self.finest_cell(s.to));
        }
        // Only car costing reads maxspeed. Turn restrictions and controls are unchanged.
        let mode = Mode::Car;
        let overlay = std::mem::take(&mut cells.modes[mode as usize]);
        cells.modes[mode as usize] =
            self.reprice_cells(&cells, overlay, &self.default_policy(mode), &dirty)?;
        self.cells = Some(cells);
        Ok(())
    }

    fn reprice_cells(
        &self,
        cells: &Cells,
        mut overlay: Overlay,
        policy: &Policy<'_>,
        dirty: &Open,
    ) -> Result<Overlay> {
        let levels = std::mem::take(&mut overlay.levels);
        for (level, mut current) in levels.into_iter().enumerate() {
            let Some(ids) = dirty.0.get(level) else {
                overlay.levels.push(current);
                continue;
            };
            let mut ids: Vec<_> = ids.iter().copied().collect();
            ids.sort_unstable();
            let mut local = Local::new(policy, cells, &overlay);
            let mut overflows = Vec::new();
            for cell in ids {
                let [a, b] = [current.rows[cell as usize], current.rows[cell as usize + 1]];
                let entries = &current.entries[a.entries as usize..b.entries as usize];
                let exits = &current.exits[a.exits as usize..b.exits as usize];
                if entries.is_empty() || exits.is_empty() {
                    continue;
                }
                local.scope(level, cell);
                let Some(values) = local.matrix(entries, exits, u32::MAX) else {
                    // As in price_level, leave this cell to its finer levels.
                    // Drop its axes before pricing any parent that uses it.
                    overflows.push((cell, Axes::default()));
                    continue;
                };
                let range = a.prices as usize..b.prices as usize;
                if current.prices[range.clone()] != values {
                    current.prices.edit_range(range)?.copy_from_slice(&values);
                }
            }
            if !overflows.is_empty() {
                current.replace_axes(&overflows, self.data.dir.as_deref())?;
            }
            overlay.levels.push(current);
        }
        Ok(overlay)
    }
}

/// Everything a trip of this mode may do in each cell, priced from the finest level up.
fn price_mode(
    graph: &Graph,
    cells: &Cells,
    mode: Mode,
    limit: u32,
    reuse: Option<Reuse<'_>>,
) -> Result<Overlay> {
    let policy = graph.default_policy(mode);
    let histories = policy.histories();
    // Every state on a road between two finest cells, which are all there are on any level.
    let mut crossings: Vec<Crossing> = (0..graph.segments().len() as u32 * 2)
        .into_par_iter()
        .map(ArcId)
        .filter(|&arc| {
            let (from, to) = graph.crossed(arc);
            from != to && policy.public(arc)
        })
        .flat_map_iter(|arc| {
            let known = histories.get(&arc).map_or(&[0][..], Vec::as_slice);
            known.iter().map(move |&history| Crossing { arc, history })
        })
        .collect();
    crossings.par_sort_unstable();
    let finest = finest_cells(graph);
    let mut overlay = Overlay::default();
    (overlay.areas_by_cell, overlay.areas_by_area) = areas(graph, &policy);
    for level in 0..cells.levels() {
        crossings.retain(|c| {
            let (from, to) = graph.crossed(c.arc);
            cells.cell(level, from) != cells.cell(level, to)
        });
        let count = cells.count(level, finest);
        let plan = Pricing { limit, reuse };
        let next = price_level(&policy, cells, &overlay, level, count, &crossings, &plan)?;
        tracing::debug!(
            ?mode,
            level,
            cells = count,
            entries = next.entries.len(),
            prices = next.prices.len(),
            "priced cells"
        );
        overlay.levels.push(next);
    }
    Ok(overlay)
}

/// The entries of one cell, its exits and the prices between them.
type Ways = (Vec<Crossing>, Vec<Crossing>, Vec<Price>);

#[derive(Clone, Copy)]
struct Reuse<'a> {
    ids: Option<&'a [u32]>,
    previous: &'a Overlay,
    dirty: &'a Open,
    old: &'a Graph,
}

struct Pricing<'a> {
    limit: u32,
    reuse: Option<Reuse<'a>>,
}

impl Pricing<'_> {
    fn unchanged(
        &self,
        graph: &Graph,
        level: usize,
        cell: u32,
        entries: &[Crossing],
        exits: &[Crossing],
    ) -> Option<Vec<Price>> {
        let Reuse {
            previous,
            dirty,
            old: prior,
            ids,
        } = self.reuse?;
        let old = &previous.levels[level];
        if dirty.contains(level, cell) {
            return None;
        }
        let a = old.rows[cell as usize];
        let b = old.rows[cell as usize + 1];
        // A deletion before the cell can shift all its arc IDs. Preserve the matrix
        // only if both axes still refer to the same directed spans in the same order.
        let same = |was: &[Crossing], now: &[Crossing]| {
            was.len() == now.len()
                && was.iter().zip(now).all(|(x, y)| {
                    ids.map_or(Some(x.history), |map| map.get(x.history as usize).copied())
                        == Some(y.history)
                        && x.arc.reverse() == y.arc.reverse()
                        && prior.segment(x.arc).span == graph.segment(y.arc).span
                })
        };
        if !same(
            &old.entries[a.entries as usize..b.entries as usize],
            entries,
        ) || !same(&old.exits[a.exits as usize..b.exits as usize], exits)
        {
            return None;
        }
        Some(old.prices[a.prices as usize..b.prices as usize].to_vec())
    }
}

fn price_level(
    policy: &Policy<'_>,
    cells: &Cells,
    finer: &Overlay,
    level: usize,
    count: usize,
    crossings: &[Crossing],
    plan: &Pricing<'_>,
) -> Result<Level> {
    let graph = policy.graph;
    let dir = graph.data.dir.as_deref();
    let sorted = |entering: bool| {
        let mut rows: Vec<(u32, Crossing)> = crossings
            .par_iter()
            .map(|&c| {
                let (from, to) = graph.crossed(c.arc);
                (cells.cell(level, if entering { to } else { from }), c)
            })
            .collect();
        rows.par_sort_unstable();
        rows
    };
    let (entries, exits) = (sorted(true), sorted(false));
    let of = |all: &[(u32, Crossing)], cell: u32| -> Vec<Crossing> {
        let start = all.partition_point(|e| e.0 < cell);
        let own = all[start..].iter().take_while(|e| e.0 == cell);
        own.map(|e| e.1).collect()
    };
    let mut rows = Vec::with_capacity(count + 1);
    rows.push(Row::default());
    let mut level_entries = Table::new_in(dir)?;
    let mut level_exits = Table::new_in(dir)?;
    let mut prices = Table::new_in(dir)?;
    let all: Vec<u32> = (0..count as u32).collect();
    for batch in all.chunks(BATCH) {
        let found: Vec<Option<Ways>> = batch
            .par_iter()
            .map_init(
                || Local::new(policy, cells, finer),
                |local, &cell| {
                    let (entries, exits) = (of(&entries, cell), of(&exits, cell));
                    if let Some(prices) = plan.unchanged(graph, level, cell, &entries, &exits) {
                        return Some((entries, exits, prices));
                    }
                    local.scope(level, cell);
                    let found = local.matrix(&entries, &exits, plan.limit)?;
                    Some((entries, exits, found))
                },
            )
            .collect();
        for (cell, found) in batch.iter().zip(found) {
            if let Some((entries, exits, found)) = found {
                level_entries.extend(&entries)?;
                level_exits.extend(&exits)?;
                prices.extend(&found)?;
            } else {
                tracing::debug!(level, cell, "too wide to leap over");
            }
            rows.push(Row {
                prices: prices.len() as u64,
                entries: level_entries.len() as u32,
                exits: level_exits.len() as u32,
            });
        }
    }
    Ok(Level {
        rows: rows.into(),
        entries: level_entries,
        exits: level_exits,
        prices,
    })
}

/// Destination-only links form undirected components. Only components
/// meeting an endpoint of a changed link can gain or lose cells.
fn area_rows(policy: &Policy<'_>, ends: &HashSet<VertexId>) -> Option<Vec<[u32; 2]>> {
    let graph = policy.graph;
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for &start in ends {
        if graph
            .vertices()
            .get(start.0 as usize)
            .is_none_or(crate::Vertex::retired)
            || !seen.insert(start)
        {
            continue;
        }
        let mut pending = vec![start];
        let mut root = start.0;
        let mut cells = HashSet::new();
        while let Some(v) = pending.pop() {
            if seen.len() > crate::reconstruct::MAX_ROWS {
                return None;
            }
            root = root.min(v.0);
            cells.insert(graph.finest_cell(v));
            for id in graph.incident(v) {
                let s = &graph.segments()[id.0 as usize];
                let to = if s.from == v { s.to } else { s.from };
                if !seen.contains(&to) && policy.destination_only(id) {
                    seen.insert(to);
                    pending.push(to);
                }
            }
        }
        if cells.len() > 1 {
            rows.extend(cells.into_iter().map(|cell| [root, cell]));
        }
    }
    rows.sort_unstable();
    Some(rows)
}

impl Overlay {
    fn update_areas(&mut self, before: &Policy<'_>, after: &Policy<'_>, recut: &HashSet<i64>) {
        let edges = |policy: &Policy<'_>| {
            recut
                .iter()
                .flat_map(|&way| policy.graph.way_segments(way))
                .filter(|&(i, _)| policy.destination_only(SegmentId(i as u32)))
                .map(|(_, s)| [s.from.min(s.to), s.from.max(s.to)])
                .collect::<HashSet<_>>()
        };
        let (old, new) = (edges(before), edges(after));
        let ends = old
            .symmetric_difference(&new)
            .flatten()
            .copied()
            .collect::<HashSet<_>>();
        if ends.is_empty() {
            return;
        }
        let (Some(remove), Some(add)) = (area_rows(before, &ends), area_rows(after, &ends)) else {
            // An exceptionally large component needs a complete union-find.
            tracing::info!("rebuilding large destination-only area");
            (self.areas_by_cell, self.areas_by_area) = areas(after.graph, after);
            return;
        };
        if remove == add {
            return;
        }
        let mut by_area = self
            .areas_by_area
            .iter()
            .copied()
            .filter(|p| remove.binary_search(p).is_err())
            .chain(add)
            .collect::<Vec<_>>();
        by_area.sort_unstable();
        let mut by_cell = by_area.iter().map(|&[a, c]| [c, a]).collect::<Vec<_>>();
        by_cell.sort_unstable();
        self.areas_by_cell = by_cell.into();
        self.areas_by_area = by_area.into();
    }
}

/// The destination-only areas in more than one cell, by cell and by area.
fn areas(graph: &Graph, policy: &Policy<'_>) -> (Table<[u32; 2]>, Table<[u32; 2]>) {
    fn root(parent: &mut HashMap<u32, u32>, v: u32) -> u32 {
        let mut top = v;
        while let Some(&next) = parent.get(&top)
            && next != top
        {
            top = next;
        }
        let mut at = v;
        while let Some(next) = parent.insert(at, top)
            && next != top
        {
            at = next;
        }
        top
    }
    let mut parent = HashMap::new();
    for (i, s) in graph.segments().iter().enumerate() {
        if policy.destination_only(SegmentId(i as u32)) {
            let (a, b) = (root(&mut parent, s.from.0), root(&mut parent, s.to.0));
            parent.insert(a.max(b), a.min(b));
        }
    }
    let mut vertices: Vec<u32> = parent.keys().copied().collect();
    vertices.sort_unstable();
    let mut by_area: Vec<[u32; 2]> = vertices
        .into_iter()
        .map(|v| [root(&mut parent, v), graph.finest_cell(VertexId(v))])
        .collect();
    by_area.sort_unstable();
    by_area.dedup();
    let by_area: Vec<_> = by_area
        .chunk_by(|a, b| a[0] == b[0])
        .filter(|area| area.len() > 1)
        .flatten()
        .copied()
        .collect();
    let mut by_cell: Vec<_> = by_area.iter().map(|&[area, cell]| [cell, area]).collect();
    by_cell.sort_unstable();
    (by_cell.into(), by_area.into())
}

const UNSEEN: Cost = Cost {
    weight: u64::MAX,
    ms: u64::MAX,
    mm: u64::MAX,
};

/// A search that stays inside one cell. It works out the roads or finer leaps from each state
/// once, however many searches of the same cell pass it.
struct Local<'p, 'g> {
    policy: &'p Policy<'g>,
    cells: &'p Cells,
    overlay: &'p Overlay,
    level: usize,
    cell: u32,
    numbers: HashMap<Crossing, u32, crate::search::QuickHash>,
    states: Vec<Crossing>,
    /// Range in `hops` for each state, once worked out.
    rows: Vec<Option<(u32, u32)>>,
    hops: Vec<(u32, Cost)>,
    costs: Vec<Cost>,
    from: Vec<u32>,
    source: u32,
    queue: BinaryHeap<Reverse<(Cost, u32)>>,
}

impl<'p, 'g> Local<'p, 'g> {
    fn new(policy: &'p Policy<'g>, cells: &'p Cells, overlay: &'p Overlay) -> Self {
        Self {
            policy,
            cells,
            overlay,
            level: 0,
            cell: 0,
            numbers: HashMap::default(),
            states: Vec::new(),
            rows: Vec::new(),
            hops: Vec::new(),
            costs: Vec::new(),
            from: Vec::new(),
            source: 0,
            queue: BinaryHeap::new(),
        }
    }

    /// Search inside this cell from now on.
    fn scope(&mut self, level: usize, cell: u32) {
        (self.level, self.cell) = (level, cell);
        self.numbers.clear();
        self.states.clear();
        self.rows.clear();
        self.hops.clear();
        self.costs.clear();
        self.from.clear();
    }

    fn matrix(
        &mut self,
        entries: &[Crossing],
        exits: &[Crossing],
        limit: u32,
    ) -> Option<Vec<Price>> {
        let mut found = Vec::with_capacity(entries.len() * exits.len());
        for &from in entries {
            self.run(from, None);
            for &to in exits {
                found.push(match self.cost(to) {
                    Some(cost) => price(cost, limit)?,
                    None => NO_WAY,
                });
            }
        }
        Some(found)
    }

    fn number(&mut self, state: Crossing) -> u32 {
        let next = self.states.len() as u32;
        let id = *self.numbers.entry(state).or_insert(next);
        if id == next {
            self.states.push(state);
            self.rows.push(None);
            self.costs.push(UNSEEN);
            self.from.push(u32::MAX);
        }
        id
    }

    /// Everywhere to go from a state, or nowhere once it has left the cell.
    fn hops(&mut self, id: u32) -> (u32, u32) {
        if let Some(row) = self.rows[id as usize] {
            return row;
        }
        let start = self.hops.len() as u32;
        let state = self.states[id as usize];
        let (policy, graph) = (self.policy, self.policy.graph);
        let head = graph.segment(state.arc).ends(state.arc.reverse()).1;
        let finest = graph.finest_cell(head);
        if self.cells.cell(self.level, finest) == self.cell {
            // The next finer level, unless its cell is too wide. A way out of a smaller cell can
            // then end inside the wide one, where only smaller cells begin.
            let leap = (0..self.level).rev().find_map(|finer| {
                let cell = self.cells.cell(finer, finest);
                self.overlay.levels[finer].through(cell, state)
            });
            if let Some((exits, prices)) = leap {
                for (&exit, &price) in exits.iter().zip(prices) {
                    if let Some(cost) = cost(price) {
                        let to = self.number(exit);
                        self.hops.push((to, cost));
                    }
                }
            } else if policy.pass(head) {
                for &arc in graph.outgoing(head) {
                    let approach = Approach::Junction(state.arc);
                    // A destination-only road does not lead back out to a public one.
                    let Ok((metric, history, Phase::Public)) =
                        policy.transition(approach, state.history, Phase::Public, arc)
                    else {
                        continue;
                    };
                    let mm = graph.segment(arc).length_mm;
                    let (ms, weight) = metric.cost(0, mm);
                    let to = self.number(Crossing { arc, history });
                    let mm = u64::from(mm);
                    self.hops.push((to, Cost { weight, ms, mm }));
                }
            }
        }
        let row = (start, self.hops.len() as u32);
        self.rows[id as usize] = Some(row);
        row
    }

    /// Find the cost of every state in reach, or stop at `goal`.
    fn run(&mut self, source: Crossing, goal: Option<Crossing>) {
        self.costs.fill(UNSEEN);
        self.queue.clear();
        let source = self.number(source);
        let goal = goal.map(|g| self.number(g));
        self.source = source;
        self.costs[source as usize] = Cost::default();
        self.queue.push(Reverse((Cost::default(), source)));
        while let Some(Reverse((here, id))) = self.queue.pop() {
            if here != self.costs[id as usize] {
                continue;
            }
            if goal == Some(id) {
                break;
            }
            let (start, end) = self.hops(id);
            for i in start as usize..end as usize {
                let (to, step) = self.hops[i];
                let total = here.plus(step);
                if total < self.costs[to as usize] {
                    self.costs[to as usize] = total;
                    self.from[to as usize] = id;
                    self.queue.push(Reverse((total, to)));
                }
            }
        }
    }

    fn cost(&self, state: Crossing) -> Option<Cost> {
        let id = *self.numbers.get(&state)?;
        Some(self.costs[id as usize]).filter(|&c| c != UNSEEN)
    }

    /// The states on the way found to `goal`, from the source on, with their costs.
    fn path(&self, goal: Crossing) -> Vec<(Crossing, Cost)> {
        let mut path = Vec::new();
        let mut id = self.numbers[&goal];
        loop {
            let cost = self.costs[id as usize];
            path.push((self.states[id as usize], cost));
            if id == self.source {
                break;
            }
            id = self.from[id as usize];
        }
        path.reverse();
        path
    }
}

impl<'g> Policy<'g> {
    fn overlay(&self) -> Option<(&'g Cells, &'g Overlay)> {
        let cells = self.graph.cells.as_ref()?;
        self.leaps()
            .then(|| (cells, &cells.modes[self.mode as usize]))
    }

    /// The cells a search for these places must look into road by road. `None` when it cannot
    /// leap over any.
    pub(super) fn opened(&self, places: impl Iterator<Item = Position>) -> Option<Open> {
        let (cells, overlay) = self.overlay()?;
        let mut open = Open::default();
        let mut seen = HashSet::new();
        let mut opened = |v: VertexId| {
            let finest = self.graph.finest_cell(v);
            if !seen.insert(finest) {
                return;
            }
            cells.open(&mut open, finest);
            for area in rows_of(&overlay.areas_by_cell, finest) {
                for cell in rows_of(&overlay.areas_by_area, area) {
                    cells.open(&mut open, cell);
                }
            }
        };
        for place in places {
            match place {
                Position::Node(v) => opened(v),
                Position::Interior(id, _) => {
                    let s = &self.graph.segments()[id.0 as usize];
                    opened(s.from);
                    opened(s.to);
                }
            }
        }
        Some(open)
    }

    /// The roads out of the cell that `arc` leads into, and what they cost, at the coarsest
    /// level where that cell is not open. `None` where the search has to go on road by road.
    pub(super) fn leap(
        &self,
        open: &Open,
        arc: ArcId,
        history: u32,
    ) -> Option<(usize, &'g [Crossing], &'g [Price])> {
        let (from, to) = self.graph.crossed(arc);
        if from == to {
            return None;
        }
        let (cells, overlay) = self.overlay()?;
        for level in (0..cells.levels()).rev() {
            let cell = cells.cell(level, to);
            let changed = |c: &std::sync::Arc<Open>| c.contains(level, cell);
            if cell != cells.cell(level, from)
                && !open.contains(level, cell)
                && !self.changed.as_ref().is_some_and(changed)
                && let Some((exits, prices)) =
                    overlay.levels[level].through(cell, Crossing { arc, history })
            {
                return Some((level, exits, prices));
            }
        }
        None
    }

    /// The states along the way that a leap stands for, both ends included, with their costs
    /// from the first.
    pub(super) fn retrace(
        &self,
        level: usize,
        from: Crossing,
        to: Crossing,
    ) -> Result<Vec<(Crossing, Cost)>> {
        let (cells, overlay) = self.overlay().context("a leap without cells")?;
        let mut local = Local::new(self, cells, overlay);
        local.scope(level, cells.cell(level, self.graph.crossed(from.arc).1));
        local.run(from, Some(to));
        let path = local.path(to);
        ensure!(path[0].0 == from, "a leap that cannot be retraced");
        let Some(finer) = level.checked_sub(1) else {
            return Ok(path);
        };
        let parts: Vec<Vec<(Crossing, Cost)>> = path
            .par_windows(2)
            .map(|pair| {
                let ((a, before), (b, after)) = (pair[0], pair[1]);
                let mut part = self.retrace(finer, a, b)?;
                for (_, cost) in &mut part {
                    *cost = cost.plus(before);
                }
                debug_assert_eq!(part.last(), Some(&(b, after)));
                Ok(part)
            })
            .collect::<Result<_>>()?;
        let mut all = vec![path[0]];
        for part in parts {
            all.extend_from_slice(&part[1..]);
        }
        Ok(all)
    }

    /// Cells in which live data changes what an arc or a turn costs. Both are paid at the
    /// vertex where the arc starts, and so is a U-turn there, which depends on what is open.
    pub(super) fn changed_cells(&self, arcs: impl Iterator<Item = ArcId>) -> Open {
        let mut open = Open::default();
        if let Some(cells) = &self.graph.cells {
            for arc in arcs {
                cells.open(&mut open, self.graph.crossed(arc).0);
            }
        }
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Coord, GraphBuilder, Restriction, SegmentId, Span,
        access::{Facts, LIGHT},
        live::{Feed, Live, Revision},
    };

    /// Numbers that look random and are the same on every run.
    struct Dice(u64);
    impl Dice {
        fn roll(&mut self, sides: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) % sides
        }
    }

    const SIDE: u32 = 14;

    /// A town of crooked streets with every kind of rule the router knows, in cells of a few
    /// vertices each.
    fn town(seed: u64) -> Graph {
        town_with(seed, u32::MAX)
    }

    /// The same with a lower limit for the price of crossing a cell.
    fn town_with(seed: u64, limit: u32) -> Graph {
        let mut dice = Dice(seed);
        let mut b = GraphBuilder::default();
        let kinds: [&[(&str, &str)]; 9] = [
            &[("highway", "residential")],
            &[("highway", "primary"), ("maxspeed", "70")],
            &[("highway", "secondary"), ("oneway", "yes")],
            &[("highway", "service"), ("access", "destination")],
            &[("highway", "footway")],
            &[("highway", "cycleway")],
            &[("highway", "track")],
            &[("highway", "residential"), ("oneway", "yes")],
            // Faster than anything a bike or a pedestrian meets on land.
            &[
                ("route", "ferry"),
                ("ferry:kph", "60"),
                ("ferry:wait_min", "2"),
            ],
        ];
        let classes: Vec<u32> = kinds
            .iter()
            .map(|tags| {
                let owned = tags.iter().map(|&(k, v)| (k.to_owned(), v.to_owned()));
                b.add_class(&owned.collect::<Facts>()).unwrap()
            })
            .collect();
        for v in 0..SIDE * SIDE {
            let mut place = |n: u32| (n * 9_000 + dice.roll(5_000) as u32) as i32;
            let at = Coord {
                lat_e7: 450_000_000 + place(v / SIDE),
                lon_e7: 260_000_000 + place(v % SIDE),
            };
            let pass = match dice.roll(30) {
                0 => 0b110,
                1 => 0,
                2 | 3 => 0b111 | LIGHT[0] | LIGHT[1],
                _ => 0b111,
            };
            b.vertex(i64::from(v), at, pass).unwrap();
        }
        let mut way = 0;
        for v in 0..SIDE * SIDE {
            for (there, to) in [
                (v % SIDE + 1 < SIDE, v + 1),
                (v / SIDE + 1 < SIDE, v + SIDE),
            ] {
                if !there || dice.roll(12) == 0 {
                    continue;
                }
                // Mostly plain streets, and destination-only ones next to each other.
                let private = (v / 3 + v / SIDE / 3).is_multiple_of(5) && dice.roll(3) > 0;
                let class = if private { 3 } else { dice.roll(16) as usize };
                let class = classes.get(class).unwrap_or(&classes[0]);
                let (from, to) = if dice.roll(2) == 0 { (v, to) } else { (to, v) };
                way += 1;
                let span = Span {
                    way,
                    first: 0,
                    last: 1,
                };
                b.classified_segment(VertexId(from), VertexId(to), span, &[], *class)
                    .unwrap();
            }
        }
        let mut graph = b.build().unwrap();
        let mut rules = Vec::new();
        while rules.len() < 60 {
            // A walk of two to four arcs, forbidden or compulsory.
            let mut arcs = vec![ArcId(dice.roll(graph.segments().len() as u64 * 2) as u32)];
            for _ in 0..=dice.roll(3) {
                let last = arcs[arcs.len() - 1];
                let next = graph.outgoing(graph.segment(last).ends(last.reverse()).1);
                if next.is_empty() {
                    break;
                }
                arcs.push(next[dice.roll(next.len() as u64) as usize]);
            }
            if arcs.len() > 1 && graph.segment(arcs[0]).enabled(arcs[0].reverse()) {
                rules.push(Restriction {
                    relation: rules.len() as i64,
                    modes: crate::ALL,
                    only: dice.roll(4) == 0,
                    arcs,
                    condition: None,
                });
            }
        }
        graph.set_restrictions(rules).unwrap();
        graph.with_cells(&[6, 24, 70], limit).unwrap()
    }

    #[test]
    fn mapped_speed_edits_match_complete_cell_pricing() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("town.rr");
        town(81).save(&base).unwrap();
        let original = std::fs::read(&base).unwrap();
        let mut graph = Graph::verify(&base).unwrap();
        let ways: Vec<_> = graph
            .segments()
            .iter()
            .filter(|s| graph.data.classes.get(s.class).unwrap().get("maxspeed") == Some("70"))
            .map(|s| s.span.way)
            .take(4)
            .collect();
        assert_eq!(ways.len(), 4);
        for (i, speed) in [Some("10"), Some("90"), None, Some("70")]
            .into_iter()
            .enumerate()
        {
            let edits = ways
                .iter()
                .map(|&way| {
                    let mut tags = vec![("highway".to_owned(), "primary".to_owned())];
                    if let Some(value) = speed {
                        tags.push(("maxspeed".into(), value.into()));
                    }
                    (way, tags.into_iter().collect::<Facts>())
                })
                .collect();
            assert!(graph.patch_speed_limits(&edits).unwrap());
            assert_eq!(
                graph.bounds,
                crate::search::Bounds::build(graph.segments(), &graph.data.classes)
            );
            let next = dir.path().join(format!("patch-{i}.rr"));
            graph.save_revision(&next, Some(&base), u64::MAX).unwrap();
            graph = Graph::verify(&next).unwrap();
            for &way in &ways {
                for (_, s) in graph.way_segments(way) {
                    assert_eq!(
                        graph.data.classes.get(s.class).unwrap().get("maxspeed"),
                        speed
                    );
                }
            }
            let cells = graph.cells.as_ref().unwrap();
            for mode in MODES {
                let rebuilt = price_mode(&graph, cells, mode, u32::MAX, None).unwrap();
                for (a, b) in cells.modes[mode as usize].levels.iter().zip(rebuilt.levels) {
                    assert_eq!(&*a.prices, &*b.prices);
                }
            }
            compare(&graph, None, 81);
        }
        assert_eq!(std::fs::read(&base).unwrap(), original);
    }

    fn places(dice: &mut Dice, graph: &Graph, count: usize) -> Vec<Coord> {
        (0..count)
            .map(|_| {
                let shape = graph.shape(SegmentId(dice.roll(graph.segments().len() as u64) as u32));
                // On a road, at one of its ends, or somewhere between.
                let share = dice.roll(4) as i32;
                let between = |a: i32, b: i32| a + (b - a) / 3 * share;
                Coord {
                    lat_e7: between(shape[0].lat_e7, shape[1].lat_e7),
                    lon_e7: between(shape[0].lon_e7, shape[1].lon_e7),
                }
            })
            .collect()
    }

    /// Compare every search with one that looks at every road. Returns how many found a way.
    fn compare(graph: &Graph, live: Option<&std::sync::Arc<Live>>, seed: u64) -> usize {
        let mut dice = Dice(seed);
        let mut found = 0;
        for mode in MODES {
            let policy = |leap| {
                let policy = graph.default_policy(mode).with_acceleration(leap);
                match live {
                    Some(live) => policy.with_live(std::sync::Arc::clone(live)),
                    None => policy,
                }
            };
            let (quick, plain) = (policy(true), policy(false));
            assert!(quick.leaps() && !plain.leaps());
            let stops = places(&mut dice, graph, 24);
            let all: Vec<usize> = (0..stops.len()).collect();
            let costs = |p: &Policy<'_>| p.matrix(&stops, &all, &all, 100.).unwrap().cells;
            let cells = costs(&quick);
            assert_eq!(cells, costs(&plain), "{mode:?} matrix, seed {seed}");
            for (i, row) in cells.iter().enumerate() {
                for (j, cell) in row.iter().enumerate() {
                    let route = quick.route(stops[i], stops[j], 100., false, false);
                    let Some(cost) = cell.cost else {
                        assert!(route.is_err());
                        continue;
                    };
                    found += 1;
                    let route = route.unwrap();
                    let total = Cost {
                        weight: route.weight,
                        ms: route.duration_ms,
                        mm: route.distance_mm,
                    };
                    assert_eq!(total, cost, "{mode:?} {i} to {j}, seed {seed}");
                    // The roads that leaps stand for join up.
                    for pair in route.trace.windows(2) {
                        let end = |t: &crate::Traversal| graph.segment(t.arc).ends(t.reverse);
                        assert_eq!(end(&pair[0]).1, end(&pair[1]).0);
                    }
                }
            }
            for via in stops.chunks(4) {
                let through = |p: &Policy<'_>| {
                    let legs = p.route_through(via, 100., false, false, &p.cancel).ok()?;
                    Some(
                        legs.iter()
                            .map(|l| (l.weight, l.duration_ms))
                            .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)),
                    )
                };
                assert_eq!(
                    through(&quick),
                    through(&plain),
                    "{mode:?} via, seed {seed}"
                );
            }
        }
        found
    }

    fn check_prices(graph: &Graph) {
        let cells = graph.cells.as_ref().unwrap();
        for mode in MODES {
            let rebuilt = price_mode(graph, cells, mode, u32::MAX, None).unwrap();
            let actual = &cells.modes[mode as usize];
            assert_eq!(&*actual.areas_by_cell, &*rebuilt.areas_by_cell);
            assert_eq!(&*actual.areas_by_area, &*rebuilt.areas_by_area);
            for (a, b) in actual.levels.iter().zip(rebuilt.levels) {
                assert_eq!(&*a.entries, &*b.entries);
                assert_eq!(&*a.exits, &*b.exits);
                assert_eq!(&*a.prices, &*b.prices);
            }
        }
    }

    #[test]
    fn child_crossings_recover_the_same_directed_turn_states_as_full_pricing() {
        let graph = town(81);
        let cells = graph.cells.as_ref().unwrap();
        let mut with_history = false;
        for mode in MODES {
            let policy = graph.default_policy(mode);
            let overlay = &cells.modes[mode as usize];
            for (level, table) in overlay.levels.iter().enumerate().skip(1) {
                for (i, pair) in table.rows.windows(2).enumerate() {
                    let Some(axes) = cells.recover_axes(&policy, overlay, level, i as u32) else {
                        continue;
                    };
                    let (a, b) = (pair[0], pair[1]);
                    assert_eq!(
                        axes.entries,
                        table.entries[a.entries as usize..b.entries as usize]
                    );
                    assert_eq!(axes.exits, table.exits[a.exits as usize..b.exits as usize]);
                    with_history |= axes.entries.iter().any(|c| c.history != 0);
                }
            }
        }
        assert!(with_history);
    }

    #[test]
    fn a_missing_child_can_hide_an_internal_crossing() {
        let mut graph = long_road(1.);
        let mut cells = graph.cells.take().unwrap();
        let overlay = &mut cells.modes[Mode::Car as usize];
        // All the children have crossings. Dropping one would make its
        // sibling's internal roads look like crossings of the parent.
        overlay.levels[1]
            .replace_axes(&[(0, Axes::default())], None)
            .unwrap();
        let policy = graph.default_policy(Mode::Car);
        assert!(
            cells
                .recover_axes(&policy, &cells.modes[Mode::Car as usize], 2, 0)
                .is_none()
        );
    }

    /// Three segments at 13 degrees each on the equator overflow a stored
    /// distance in millimetres. Each segment and each finer cell still fits.
    fn long_road(degrees: f64) -> Graph {
        let mut builder = GraphBuilder::default();
        for n in 0..16 {
            let point = Coord::from_degrees(0., (f64::from(n) - 8.) * degrees);
            let to = builder.vertex(i64::from(n), point, crate::ALL).unwrap();
            if n > 0 {
                let span = Span {
                    way: i64::from(n),
                    first: 0,
                    last: 1,
                };
                builder
                    .segment(VertexId(n - 1), to, span, &[], [[80; 3]; 2])
                    .unwrap();
            }
        }
        builder
            .build()
            .unwrap()
            .with_cells(&[1, 2, 4], u32::MAX)
            .unwrap()
    }

    #[test]
    fn prices_can_overflow_stay_omitted_and_fit_again_during_local_updates() {
        let dir = tempfile::tempdir().unwrap();
        let recut = (1..16).collect();
        let mut graph = long_road(1.);
        let top = |g: &Graph| g.cells.as_ref().unwrap().modes[0].levels[2].entries.len();
        let full = top(&graph);
        for (i, degrees) in [13., 13., 1.].into_iter().enumerate() {
            let next = long_road(degrees);
            let fresh = dir.path().join(format!("fresh-{i}.rr"));
            let updated = dir.path().join(format!("update-{i}.rr"));
            next.save(&fresh).unwrap();
            graph = next.optimize_update(graph, &recut).unwrap();
            assert_eq!(top(&graph) < full, degrees > 1.);
            graph.save(&updated).unwrap();
            assert!(std::fs::read(fresh).unwrap() == std::fs::read(&updated).unwrap());
            graph = Graph::verify(&updated).unwrap();
        }
    }

    #[test]
    fn empty_axes_only_prove_isolation_after_checking_every_vertex() {
        let mut builder = GraphBuilder::default();
        let class = builder
            .add_class(&Facts::from([("highway".into(), "footway".into())]))
            .unwrap();
        for id in 0..8 {
            let v = builder
                .vertex(
                    id,
                    Coord::from_degrees(45., 26. + id as f64 / 1000.),
                    crate::ALL,
                )
                .unwrap();
            if id != 0 {
                let span = Span {
                    way: id,
                    first: 0,
                    last: 1,
                };
                builder
                    .classified_segment(VertexId(v.0 - 1), v, span, &[], class)
                    .unwrap();
            }
        }
        let mut graph = builder.build().unwrap().with_cells(&[2, 4], 1).unwrap();
        let mut summary = Vec::new();
        graph.write_update_summary(&mut summary).unwrap();
        graph.read_update_summary(summary.as_slice()).unwrap();
        let leaf = graph.finest_cell(VertexId(0));
        let cells = graph.cells.as_ref().unwrap();
        assert_eq!(cells.levels(), 2);
        for level in 0..cells.levels() {
            let cell = cells.cell(level, leaf);
            assert!(cells.no_public_exit(&graph.default_policy(Mode::Car), level, cell));
            assert!(!cells.no_public_exit(&graph.default_policy(Mode::Walk), level, cell));
        }
        graph.data.summaries.as_mut().unwrap().counts[leaf as usize] += 1;
        assert!(!cells.no_public_exit(&graph.default_policy(Mode::Car), 0, leaf));
    }

    #[test]
    fn translated_axes_find_all_renamed_histories_in_packed_rows() {
        let graph = town(81);
        let cells = graph.cells.as_ref().unwrap();
        let overlay = &cells.modes[Mode::Car as usize];
        let mut plan = Boundaries::default();
        plan.translated_axes(overlay, &[0]);
        let mut found = 0;
        for (level, layer) in overlay.levels.iter().enumerate() {
            for (cell, pair) in layer.rows.windows(2).enumerate() {
                let (a, b) = (pair[0], pair[1]);
                let entries = &layer.entries[a.entries as usize..b.entries as usize];
                let exits = &layer.exits[a.exits as usize..b.exits as usize];
                if entries.iter().chain(exits).any(|c| c.history != 0) {
                    assert!(plan.rows.contains_key(&(level, cell as u32)));
                    found += 1;
                }
            }
        }
        assert!(found > 0);
        assert_eq!(found, plan.rows.len());
    }

    #[test]
    fn changed_control_prices_match_full_rebuilds() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("town.rr");
        town(81).save(&base).unwrap();
        for internal in [true, false] {
            let old = Graph::verify(&base).unwrap();
            let mut next = Graph::verify(&base).unwrap();
            let mut rules = old.rules.clone();
            let changed = rules
                .iter()
                .position(|r| {
                    r.arcs.iter().all(|&a| {
                        let (from, to) = old.crossed(a);
                        from == to
                    }) == internal
                })
                .unwrap();
            rules.remove(changed);
            next.set_restrictions(rules).unwrap();
            let mut dirty = Open::default();
            let mut changed = HashSet::new();
            next.control_edits(
                &old,
                old.cells.as_ref().unwrap(),
                &mut dirty,
                true,
                &mut changed,
            );
            assert_eq!(changed.is_empty(), internal);
            assert!(!dirty.0[0].is_empty() && dirty.0[0].len() < finest_cells(&old));
            let next = next.optimize_update(old, &HashSet::new()).unwrap();
            check_prices(&next);
            let restored = Graph::verify(&base)
                .unwrap()
                .optimize_update(next, &HashSet::new())
                .unwrap();
            check_prices(&restored);
        }

        let old = Graph::verify(&base).unwrap();
        let mut next = Graph::verify(&base).unwrap();
        let arc = *old
            .arcs
            .iter()
            .find(|&&a| {
                let head = old.segment(a).ends(a.reverse()).1;
                old.vertices()[head.0 as usize].pass & (LIGHT[0] | LIGHT[1]) != 0
                    && old.repeated_lights.binary_search(&a).is_err()
            })
            .unwrap();
        let mut lights = old.repeated_lights.to_vec();
        lights.push(arc);
        lights.sort_unstable();
        next.repeated_lights = lights.into();
        let mut dirty = Open::default();
        let mut changed = HashSet::new();
        next.control_edits(
            &old,
            old.cells.as_ref().unwrap(),
            &mut dirty,
            false,
            &mut changed,
        );
        assert!(changed.is_empty());
        assert!(dirty.contains(0, old.crossed(arc).1));
        let next = next.optimize_update(old, &HashSet::new()).unwrap();
        check_prices(&next);
        check_prices(
            &Graph::verify(&base)
                .unwrap()
                .optimize_update(next, &HashSet::new())
                .unwrap(),
        );
    }

    #[test]
    fn removing_an_interior_vertex_keeps_the_other_ids() {
        let old = town(11);
        let id = VertexId(42);
        let node = old.vertices()[42].node;
        let recut = old
            .segments()
            .iter()
            .filter(|s| s.from == id || s.to == id)
            .map(|s| s.span.way)
            .collect();
        let deleted = GraphBuilder::default()
            .splice(&old, &recut, &HashSet::from([node]))
            .unwrap()
            .with_cells(&[8, 24, 70], u32::MAX)
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deleted.rr");
        deleted.save(&path).unwrap();
        let deleted = Graph::verify(&path).unwrap();
        assert_eq!(deleted.format_version(), 8);
        assert!(deleted.vertices()[42].retired());
        assert_eq!(deleted.junction(node), None);
        assert!(
            deleted
                .default_policy(Mode::Car)
                .route_vertices(id, id, false)
                .is_err()
        );
        assert_eq!(deleted.active_vertices().count(), old.vertices().len() - 1);
        for (i, v) in deleted.active_vertices() {
            assert_eq!(deleted.junction(v.node), Some(VertexId(i as u32)));
            assert_eq!(v.node, old.vertices()[i].node);
        }
        let mut patch = GraphBuilder::default();
        patch
            .vertex(node, old.vertices()[42].coord, crate::ALL)
            .unwrap();
        let restored = patch
            .splice(&deleted, &HashSet::new(), &HashSet::from([node]))
            .unwrap();
        assert_eq!(
            restored.junction(node),
            Some(VertexId(old.vertices().len() as u32))
        );
        assert!(restored.vertices()[42].retired());
    }

    #[test]
    fn deleted_arc_slots_survive_reopening_repartition_and_another_update() {
        let dir = tempfile::tempdir().unwrap();
        let base = town(11);
        let removed = base.segments().len() / 2;
        let way = base.segments()[removed].span.way;
        let recut = HashSet::from([way]);
        let deleted = GraphBuilder::default()
            .splice(&base, &recut, &HashSet::new())
            .unwrap()
            .with_cells(&[8, 32, 90], u32::MAX)
            .unwrap();
        let path = dir.path().join("deleted.rr");
        deleted.save(&path).unwrap();
        let deleted = Graph::verify(&path).unwrap();
        assert_eq!(deleted.format_version(), 8);
        assert!(deleted.segments()[removed].retired());
        assert_eq!(deleted.way_segments(way).count(), 0);
        assert_eq!(deleted.active_segments().count(), base.segments().len() - 1);
        assert!(
            !deleted
                .arcs
                .iter()
                .any(|a| a.segment().0 as usize == removed)
        );
        deleted
            .index()
            .visit(&deleted, [-180., -90., 180., 90.], |id| {
                assert_ne!(id.0 as usize, removed);
            });

        let mut patch = GraphBuilder::default();
        let [a, b] = [0, 1].map(|i| {
            let v = deleted.vertices()[i];
            patch.vertex(v.node, v.coord, v.pass).unwrap()
        });
        patch
            .segment(
                a,
                b,
                Span {
                    way,
                    first: 0,
                    last: 1,
                },
                &[],
                [[10; 3]; 2],
            )
            .unwrap();
        let next = patch
            .splice(&deleted, &recut, &HashSet::new())
            .unwrap()
            .optimize_update(deleted, &recut)
            .unwrap();
        assert!(next.segments()[removed].retired());
        assert_eq!(
            next.way_segments(way).next().unwrap().0,
            base.segments().len()
        );
        for (i, s) in base.active_segments().filter(|(i, _)| *i != removed) {
            assert_eq!(next.segments()[i].span, s.span);
            for reverse in [false, true] {
                let arc = SegmentId(i as u32).arc(reverse);
                assert_eq!(next.segment(arc).span, base.segment(arc).span);
            }
        }
    }

    #[test]
    fn internal_road_addition_and_removal_match_full_pricing() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base.rr");
        town(11).save(&base).unwrap();
        let mut old = Graph::verify(&base).unwrap();
        let recut = HashSet::from([5000]);
        for add in [true, false] {
            let mut summary = Vec::new();
            old.write_update_summary(&mut summary).unwrap();
            old.read_update_summary(summary.as_slice()).unwrap();
            let mut patch = GraphBuilder::new_in(dir.path()).unwrap();
            let mut changed = HashSet::from([5000]);
            if add {
                let v = old.vertices()[0];
                changed.insert(v.node);
                let from = patch.vertex(v.node, v.coord, v.pass).unwrap();
                let to = patch
                    .vertex(5000, Coord::from_degrees(26.004, 45.004), crate::ALL)
                    .unwrap();
                let class = patch
                    .add_class(&Facts::from([("highway".into(), "residential".into())]))
                    .unwrap();
                patch
                    .classified_segment(
                        from,
                        to,
                        Span {
                            way: 5000,
                            first: 0,
                            last: 1,
                        },
                        &[],
                        class,
                    )
                    .unwrap();
            }
            let graph = patch
                .splice_resolved(&old, &recut, &changed, |g| {
                    (old.rules.clone(), g.diagnostics().clone())
                })
                .unwrap();
            assert!(graph.internal_edits(
                &old,
                old.cells.as_ref().unwrap(),
                &recut,
                &mut Open::default(),
                &mut HashSet::new()
            ));
            let updated = graph.optimize_update(old, &recut).unwrap();
            let mut counts = vec![0_u32; finest_cells(&updated)];
            for (_, v) in updated.active_vertices() {
                counts[v.cell as usize] += 1;
            }
            assert_eq!(updated.data.summaries.as_ref().unwrap().counts, counts);
            let path = dir.path().join(if add { "added.rr" } else { "removed.rr" });
            updated.save(&path).unwrap();
            old = Graph::verify(&path).unwrap();
            assert_eq!(old.junction(5000).is_some(), add);
            check_prices(&old);
        }
        let no_rules = GraphBuilder::default()
            .splice(&old, &HashSet::new(), &HashSet::new())
            .unwrap();
        assert!(
            no_rules
                .segments()
                .iter()
                .all(|s| !s.starts_restriction(false) && !s.starts_restriction(true))
        );
        assert_eq!(
            Graph::verify(&base).unwrap().restrictions(),
            old.restrictions()
        );
    }

    #[test]
    fn destination_only_link_merges_and_splits_areas_across_cells() {
        let mut old = town(11);
        let recut = HashSet::from([5_000]);
        for add in [true, false] {
            let mut patch = GraphBuilder::default();
            if add {
                let [a, b] = [old.vertices()[0], *old.vertices().last().unwrap()]
                    .map(|v| patch.vertex(v.node, v.coord, v.pass).unwrap());
                let class = patch
                    .add_class(&Facts::from([
                        ("highway".into(), "service".into()),
                        ("access".into(), "destination".into()),
                    ]))
                    .unwrap();
                patch
                    .classified_segment(
                        a,
                        b,
                        Span {
                            way: 5_000,
                            first: 0,
                            last: 1,
                        },
                        &[],
                        class,
                    )
                    .unwrap();
            }
            let mut next = patch.splice(&old, &recut, &HashSet::new()).unwrap();
            next.set_restrictions(old.rules.clone()).unwrap();
            let previous = old.cells.as_ref().unwrap().modes[Mode::Car as usize]
                .areas_by_area
                .to_vec();
            old = next.optimize_update(old, &recut).unwrap();
            assert_ne!(
                old.cells.as_ref().unwrap().modes[Mode::Car as usize].areas_by_area[..],
                previous
            );
            check_prices(&old);
        }
    }

    #[test]
    fn detached_road_keeps_existing_cells_without_connecting_to_them() {
        let old = town(11);
        let mut patch = GraphBuilder::default();
        let a = patch
            .vertex(5000, Coord::from_degrees(45.004, 26.004), crate::ALL)
            .unwrap();
        let b = patch
            .vertex(5001, Coord::from_degrees(45.0041, 26.0041), crate::ALL)
            .unwrap();
        let class = patch
            .add_class(&Facts::from([("highway".into(), "primary".into())]))
            .unwrap();
        patch
            .classified_segment(
                a,
                b,
                Span {
                    way: 5000,
                    first: 0,
                    last: 1,
                },
                &[],
                class,
            )
            .unwrap();
        let recut = HashSet::from([5000]);
        let mut next = patch.splice(&old, &recut, &HashSet::new()).unwrap();
        next.set_restrictions(old.rules.clone()).unwrap();
        let before: Vec<_> = old.vertices().iter().map(|v| (v.node, v.cell)).collect();
        let updated = next.optimize_update(old, &recut).unwrap();
        assert!(
            updated
                .vertices()
                .iter()
                .take(before.len())
                .map(|v| (v.node, v.cell))
                .eq(before)
        );
        let policy = updated.default_policy(Mode::Car);
        let start = updated.junction(5000).unwrap();
        assert!(
            policy
                .route_vertices(start, updated.junction(5001).unwrap(), false)
                .is_ok()
        );
        assert!(policy.route_vertices(start, VertexId(0), false).is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("detached.rr");
        updated.save(&path).unwrap();
        Graph::verify(&path).unwrap();
    }

    #[test]
    fn new_road_preserves_neighbouring_cells_and_exact_costs() {
        let old = town(11);
        let mut patch = GraphBuilder::default();
        let a = old.vertices()[0];
        let b = *old.vertices().last().unwrap();
        let start = patch.vertex(a.node, a.coord, a.pass).unwrap();
        let end = patch.vertex(b.node, b.coord, b.pass).unwrap();
        let mid = patch
            .vertex(5000, Coord::from_degrees(45.004, 26.004), crate::ALL)
            .unwrap();
        let class = patch
            .add_class(&Facts::from([("highway".into(), "primary".into())]))
            .unwrap();
        for (i, (from, to)) in [(start, mid), (mid, end)].into_iter().enumerate() {
            patch
                .classified_segment(
                    from,
                    to,
                    Span {
                        way: 5000,
                        first: i as u32,
                        last: i as u32 + 1,
                    },
                    &[],
                    class,
                )
                .unwrap();
        }
        let recut = HashSet::from([5000]);
        let mut next = patch.splice(&old, &recut, &HashSet::new()).unwrap();
        next.set_restrictions(old.rules.clone()).unwrap();
        let n = finest_cells(&old);
        let updated = next.optimize_update(old, &recut).unwrap();
        assert_eq!(finest_cells(&updated), n);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("patched.rr");
        updated.save(&file).unwrap();
        let reopened = Graph::verify(&file).unwrap();
        assert_eq!(reopened.format_version(), 5);
        assert!(compare(&reopened, None, 55) > 0);
    }

    #[test]
    fn leaping_over_cells_costs_the_same_as_following_every_road() {
        let mut found = 0;
        for seed in 0..12 {
            let graph = town(seed);
            assert!(graph.cells.as_ref().unwrap().fits(&graph));
            let leaps = &graph.cells.as_ref().unwrap().modes[0].levels;
            assert!(leaps.len() == 3 && !leaps[2].entries.is_empty());
            found += compare(&graph, None, seed);
        }
        assert!(found > 5_000, "only {found} pairs are connected");
    }

    #[test]
    fn the_earliest_arrival_may_be_by_a_ferry_faster_than_any_road() {
        let mut aboard = 0;
        for seed in 60..68 {
            let graph = town(seed);
            let mut dice = Dice(seed);
            for mode in MODES {
                let depart = "2026-12-24T10:00:00Z".parse().unwrap();
                let hours = 24 * 3_600_000;
                let prediction =
                    crate::predict::Prediction::new(&graph, mode, depart, hours, None, None);
                let prediction = std::sync::Arc::new(prediction.unwrap());
                let policy = |quick| {
                    let policy = graph.default_policy(mode).with_acceleration(quick);
                    policy.with_prediction(prediction.clone()).unwrap()
                };
                let (quick, plain) = (policy(true), policy(false));
                for ends in places(&mut dice, &graph, 60).chunks(2) {
                    let route = |p: &Policy<'_>| p.route(ends[0], ends[1], 100., false, false);
                    let (a, b) = (route(&quick), route(&plain));
                    assert_eq!(a.is_ok(), b.is_ok());
                    if let (Ok(a), Ok(b)) = (a, b) {
                        assert_eq!(a.duration_ms, b.duration_ms, "{mode:?}, seed {seed}");
                        aboard += usize::from(a.trace.iter().any(|t| t.ferry));
                    }
                }
            }
        }
        assert!(aboard > 50, "only {aboard} routes take a ferry");
    }

    #[test]
    fn cells_too_wide_to_price_are_crossed_by_smaller_ones() {
        // How many cells of each level have prices, and how many of those lost them.
        let mut wide = [(0, 0); 3];
        for seed in 40..52 {
            let limits = [500_000, 1_000_000, 2_000_000];
            let graph = town_with(seed, limits[seed as usize % 3]);
            assert!(graph.cells.as_ref().unwrap().fits(&graph));
            let priced = |graph: &Graph, mode: usize, level: usize| -> Vec<bool> {
                let rows = &graph.cells.as_ref().unwrap().modes[mode].levels[level].rows;
                rows.windows(2).map(|w| w[0].prices < w[1].prices).collect()
            };
            let whole = town(seed);
            for (level, wide) in wide.iter_mut().enumerate() {
                for mode in 0..3 {
                    let kept = priced(&graph, mode, level);
                    for (before, after) in priced(&whole, mode, level).into_iter().zip(kept) {
                        wide.0 += usize::from(before);
                        wide.1 += usize::from(before && !after);
                    }
                }
            }
            compare(&graph, None, seed);
        }
        for (level, (all, lost)) in wide.into_iter().enumerate() {
            assert!(
                lost > 20 && lost < all,
                "level {level}: {lost} of {all} too wide"
            );
        }
    }

    #[test]
    fn live_data_opens_the_cells_it_changes() {
        for seed in 20..28 {
            let graph = town(seed);
            let feed = Feed::parse(
                br#"{"schema":1,"source":"test","issued_at":"2026-12-24T10:00:00Z","observations":[
                {"id":"a","type":"closure","way":40,"direction":"both","modes":["car","bike","walk"],
                 "observed_at":"2026-12-24T09:59:00Z","valid_until":"2026-12-24T12:00:00Z"},
                {"id":"b","type":"speed","way":90,"direction":"both","speed_kmh":3,"modes":["car"],
                 "observed_at":"2026-12-24T09:59:00Z","valid_until":"2026-12-24T12:00:00Z"},
                {"id":"c","type":"closure","way":200,"direction":"both","modes":["car"],
                 "observed_at":"2026-12-24T09:59:00Z","valid_until":"2026-12-24T12:00:00Z"}]}"#,
            )
            .unwrap();
            let revision = Revision {
                schema: 1,
                revision: 1,
                parent: None,
                published_at: feed.issued_at.clone(),
                sources: vec![],
                observations: feed.observations,
            };
            let at = "2026-12-24T11:00:00Z".parse().unwrap();
            let live = Live::compile(&graph, &revision, at);
            assert!(live.report().closed_arcs > 0 && live.report().speed_arcs > 0);
            compare(&graph, Some(&std::sync::Arc::new(live)), seed);
        }
    }

    #[test]
    fn cells_survive_saving_and_are_dropped_with_new_restrictions() {
        let graph = town(3);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("town.rr");
        graph.save(&path).unwrap();
        let mut saved = Graph::verify(&path).unwrap();
        assert!(saved.cells.is_some());
        compare(&saved, None, 3);
        saved.set_restrictions(vec![]).unwrap();
        assert!(saved.cells.is_none());
    }
}
