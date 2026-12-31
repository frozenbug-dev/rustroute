//! Storage for the shared search. Keep the actual incoming arc in the queue
//! and trace even when several arrivals have identical legal continuations.

use super::{ArcId, Cost, Phase, Policy, Position, Search, State, Step, VertexId};
use std::{
    collections::{HashMap, hash_map::Entry},
    hash::{BuildHasherDefault, Hasher},
};

/// Hashes the numbers of roads and vertices. They come from the graph, not from the request, so
/// the standard library's guard against chosen keys would only cost time.
#[derive(Default)]
pub(crate) struct Quick(u64);
pub(crate) type QuickHash = BuildHasherDefault<Quick>;

impl Hasher for Quick {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u8(&mut self, n: u8) {
        self.write_u64(u64::from(n));
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0.rotate_left(26) ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
    fn write_isize(&mut self, n: isize) {
        self.write_u64(n as u64);
    }
    fn finish(&self) -> u64 {
        // The table picks a bucket by the low bits, which multiplying mixes the least.
        self.0 ^ self.0 >> 32
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum Key {
    Exact(State),
    // Vertex, destination access, progress through waypoints, bike was pushed.
    Vertex(VertexId, Phase, u8, bool),
    // Keep distinct approaches without mixing arc IDs into vertex slots.
    // History is always zero here, so this fits without widening every key.
    AtVia(ArcId, Phase, u8),
}

impl<L> Search<L> {
    pub(super) fn key(&self, policy: &Policy<'_>, state: State) -> Key {
        if let State::Arrival(arc, 0, phase, via) = state
            && policy.merge_arrivals()
        {
            let v = policy.graph.segment(arc).ends(arc.reverse()).1;
            if self.keep_direction && self.vias.get(usize::from(via)) == Some(&Position::Node(v)) {
                return Key::AtVia(arc, phase, via);
            }
            return Key::Vertex(
                v,
                phase,
                via,
                policy.mode == crate::Mode::Bike && policy.pushes(arc),
            );
        }
        Key::Exact(state)
    }
}

/// Relax a label and discard stale queue entries. A cheaper arrival can
/// reopen a state, including when its previous label was already settled.
pub(super) trait Labels {
    fn offer(&mut self, to: Key, cost: Cost, from: State, step: Option<Step>) -> bool;
    fn settle(&mut self, key: Key, state: State, cost: Cost) -> bool;
    /// About how much memory the labels take, or are about to.
    fn bytes(&self) -> usize;
}

/// What a hash map takes: its buckets and one byte of control data for each.
fn map_bytes<K, V, S>(map: &HashMap<K, V, S>) -> usize {
    map.capacity() * (size_of::<(K, V)>() + 1) * 8 / 7
}

/// Travel time and weight follow from consecutive totals on the winning path.
/// Storing just the stations saves two u64s for every explored state.
#[derive(Debug)]
pub(super) struct Label {
    pub cost: Cost,
    pub previous: State,
    pub span: Option<(ArcId, u32, u32)>,
    /// See [`Step::leap`].
    pub leap: u8,
    settled: bool,
}

impl Label {
    fn new(cost: Cost, previous: State, step: Option<Step>) -> Self {
        Self {
            cost,
            previous,
            span: step.map(|s| (s.arc, s.start, s.end)),
            leap: step.map_or(0, |s| s.leap),
            settled: false,
        }
    }
}

pub(super) trait Backtrack: Labels {
    fn label(&self, key: Key, limit_mm: u64) -> &Label;
}

impl Key {
    // A search always uses either vertex or arc keys for ordinary arrivals.
    fn slot(self) -> Option<u32> {
        match self {
            Key::Vertex(v, Phase::Public, 0, false) => Some(v.0),
            Key::Exact(State::Arrival(arc, 0, Phase::Public, 0)) => Some(arc.0),
            _ => None,
        }
    }
}

/// Only the lookup table needs spare buckets and a second allocation as it grows.
/// Keep the much larger predecessor records in pages, one per reached state.
#[derive(Default)]
pub(super) struct RouteLabels {
    index: HashMap<u32, u32, QuickHash>,
    pages: Vec<Vec<Label>>,
    // Restriction prefixes, via points and other states without a single slot.
    special: HashMap<Key, Label, QuickHash>,
}

/// A small request grows just its first page.
const PAGE: usize = 1024;

impl RouteLabels {
    fn lookup(&mut self, key: Key) -> &mut Label {
        if let Some(slot) = key.slot() {
            let i = self.index[&slot] as usize;
            &mut self.pages[i / PAGE][i % PAGE]
        } else {
            self.special.get_mut(&key).expect("queued label")
        }
    }
}

impl Labels for RouteLabels {
    fn offer(&mut self, to: Key, cost: Cost, previous: State, step: Option<Step>) -> bool {
        let new = Label::new(cost, previous, step);
        let old = if let Some(slot) = to.slot() {
            // At most one index per distinct u32 slot, so a new entry always fits.
            let i = self.index.len();
            match self.index.entry(slot) {
                Entry::Vacant(entry) => {
                    entry.insert(i as u32);
                    if i.is_multiple_of(PAGE) {
                        self.pages.push(if i == 0 {
                            Vec::new()
                        } else {
                            Vec::with_capacity(PAGE)
                        });
                    }
                    self.pages[i / PAGE].push(new);
                    return true;
                }
                Entry::Occupied(entry) => {
                    let i = *entry.get() as usize;
                    &mut self.pages[i / PAGE][i % PAGE]
                }
            }
        } else {
            match self.special.entry(to) {
                Entry::Vacant(entry) => {
                    entry.insert(new);
                    return true;
                }
                Entry::Occupied(entry) => entry.into_mut(),
            }
        };
        // The heap would settle the smaller arc first on a tie. Never
        // rewrite a settled tie, which could create a zero-cost cycle.
        let tie = !old.settled
            && matches!(to, Key::Vertex(..))
            && step.map(|s| s.arc) < old.span.map(|s| s.0);
        if cost > old.cost || cost == old.cost && !tie {
            return false;
        }
        *old = new;
        true
    }

    fn settle(&mut self, key: Key, state: State, cost: Cost) -> bool {
        let label = self.lookup(key);
        if label.cost != cost || label.settled {
            return false;
        }
        if let State::Arrival(arc, ..) = state
            && label.span.is_some_and(|(winner, ..)| arc != winner)
        {
            return false;
        }
        label.settled = true;
        true
    }

    fn bytes(&self) -> usize {
        self.pages.len() * PAGE * size_of::<Label>()
            + map_bytes(&self.index)
            + map_bytes(&self.special)
    }
}

impl Backtrack for RouteLabels {
    fn label(&self, key: Key, _: u64) -> &Label {
        if let Some(slot) = key.slot() {
            let i = self.index[&slot] as usize;
            &self.pages[i / PAGE][i % PAGE]
        } else {
            &self.special[&key]
        }
    }
}

/// A shorter, more expensive arrival may be the only one with enough distance
/// left to reach the goal. Keep the nondominated arrivals only for bounded trips.
#[derive(Default)]
pub(super) struct Bounded(HashMap<Key, Vec<Label>>);

impl Labels for Bounded {
    fn offer(&mut self, key: Key, cost: Cost, previous: State, step: Option<Step>) -> bool {
        let labels = self.0.entry(key).or_default();
        if labels
            .iter()
            .any(|l| l.cost.mm <= cost.mm && l.cost <= cost)
        {
            return false;
        }
        labels.retain(|l| l.cost < cost || l.cost.mm < cost.mm);
        labels.push(Label::new(cost, previous, step));
        true
    }

    fn settle(&mut self, key: Key, _: State, cost: Cost) -> bool {
        self.0[&key].iter().any(|l| l.cost == cost)
    }

    fn bytes(&self) -> usize {
        // Most states have a single label.
        map_bytes(&self.0) + self.0.len() * size_of::<Label>()
    }
}

impl Backtrack for Bounded {
    fn label(&self, key: Key, limit_mm: u64) -> &Label {
        self.0[&key]
            .iter()
            .filter(|l| l.cost.mm <= limit_mm)
            .min_by_key(|l| l.cost)
            .expect("retained predecessor")
    }
}

/// Many-target searches start sparse. Only allocate a full cost table once
/// enough of the graph has actually been reached to justify it.
#[derive(Debug, Default)]
pub(crate) struct Lean {
    slots: usize,
    dense: Vec<Cost>,
    touched: Vec<u32>,
    sparse: HashMap<Key, Cost, QuickHash>,
    pub(super) goals: Vec<Option<Cost>>,
}

/// A search gets a full table once it has reached one in this many of the graph's roads.
const DENSE_SHARE: usize = 8;

const UNSET: Cost = Cost {
    weight: u64::MAX,
    ms: u64::MAX,
    mm: u64::MAX,
};

impl Lean {
    pub(crate) fn new(policy: &Policy<'_>) -> Self {
        let slots = if policy.merge_arrivals() {
            policy.graph.vertices().len()
        } else {
            policy.graph.segments().len() * 2
        };
        Self {
            slots,
            ..Self::default()
        }
    }

    pub(super) fn reset(&mut self, targets: usize) {
        for &i in &self.touched {
            self.dense[i as usize] = UNSET;
        }
        self.touched.clear();
        self.sparse.clear();
        self.goals.clear();
        self.goals.resize(targets, None);
    }

    fn promote(&mut self) {
        self.dense.resize(self.slots, UNSET);
        for (key, cost) in std::mem::take(&mut self.sparse) {
            if let Some(i) = key.slot() {
                self.dense[i as usize] = cost;
                self.touched.push(i);
            } else {
                self.sparse.insert(key, cost);
            }
        }
    }
}

impl Labels for Lean {
    fn offer(&mut self, key: Key, cost: Cost, _: State, _: Option<Step>) -> bool {
        if let Key::Exact(State::Goal(i)) = key {
            let slot = &mut self.goals[i as usize];
            if slot.is_some_and(|old| cost >= old) {
                return false;
            }
            *slot = Some(cost);
            return true;
        }
        if self.dense.is_empty() && self.sparse.len() >= (self.slots / DENSE_SHARE).max(1) {
            self.promote();
        }
        let old = if !self.dense.is_empty()
            && let Some(i) = key.slot()
        {
            let slot = &mut self.dense[i as usize];
            if *slot == UNSET {
                self.touched.push(i);
            }
            slot
        } else {
            self.sparse.entry(key).or_insert(UNSET)
        };
        if cost >= *old {
            return false;
        }
        *old = cost;
        true
    }

    fn settle(&mut self, key: Key, _: State, cost: Cost) -> bool {
        if let Key::Exact(State::Goal(i)) = key {
            self.goals[i as usize] == Some(cost)
        } else if !self.dense.is_empty()
            && let Some(i) = key.slot()
        {
            self.dense[i as usize] == cost
        } else {
            self.sparse.get(&key) == Some(&cost)
        }
    }

    fn bytes(&self) -> usize {
        // Count the full table a little before it is allocated, because that is one big step.
        let full = !self.dense.is_empty() || self.sparse.len() >= self.slots / DENSE_SHARE / 2;
        map_bytes(&self.sparse)
            + self.touched.capacity() * size_of::<u32>()
            + if full {
                self.slots * size_of::<Cost>()
            } else {
                0
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_survive_page_growth_reopening_and_overlapping_arc_histories() {
        let mut labels = RouteLabels::default();
        let arrival = |i, h| State::Arrival(ArcId(i), h, Phase::Public, 0);
        let cost = |weight| Cost {
            weight,
            ..Cost::default()
        };
        for i in 0..(2 * PAGE + 3) as u32 {
            let key = Key::Exact(arrival(i, 0));
            assert!(labels.offer(key, cost(u64::from(i)), State::Start, None));
        }
        let a = arrival(PAGE as u32, 0);
        let key = Key::Exact(a);
        let restricted = Key::Exact(arrival(PAGE as u32, 1));
        assert!(labels.offer(restricted, cost(20), a, None));
        assert!(labels.settle(key, a, cost(PAGE as u64)));
        assert!(labels.offer(key, cost(7), arrival(1, 0), None));
        assert!(!labels.settle(key, a, cost(PAGE as u64)));
        assert!(labels.settle(key, a, cost(7)));
        assert!(!labels.settle(key, a, cost(7)));
        assert_eq!(labels.label(key, u64::MAX).previous, arrival(1, 0));
        assert_eq!(labels.label(restricted, u64::MAX).cost, cost(20));
        assert_eq!(
            labels.label(Key::Exact(arrival(1, 0)), u64::MAX).cost,
            cost(1)
        );
    }
}
