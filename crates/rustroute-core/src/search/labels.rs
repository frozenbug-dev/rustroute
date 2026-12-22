//! Storage for the shared search. Keep the actual incoming arc in the queue
//! and trace even when several arrivals have identical legal continuations.

use super::{ArcId, Cost, Phase, Policy, State, Step, VertexId};
use std::collections::{HashMap, hash_map::Entry};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum Key {
    Exact(State),
    // Vertex, destination access, progress through waypoints, bike was pushed.
    Vertex(VertexId, Phase, u8, bool),
}

impl Policy<'_> {
    pub(super) fn key(&self, state: State) -> Key {
        if let State::Arrival(arc, 0, phase, via) = state
            && self.merge_arrivals()
        {
            let v = self.graph.segment(arc).ends(arc.reverse()).1;
            return Key::Vertex(
                v,
                phase,
                via,
                self.mode == crate::Mode::Bike && self.pushes(arc),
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
}

/// Travel time and weight follow from consecutive totals on the winning path.
/// Storing just the stations saves two u64s for every explored state.
#[derive(Debug)]
pub(super) struct Label {
    pub cost: Cost,
    pub previous: State,
    pub span: Option<(ArcId, u32, u32)>,
    settled: bool,
}

impl Label {
    fn new(cost: Cost, previous: State, step: Option<Step>) -> Self {
        Self {
            cost,
            previous,
            span: step.map(|s| (s.arc, s.start, s.end)),
            settled: false,
        }
    }
}

pub(super) trait Backtrack: Labels {
    fn label(&self, key: Key, limit_mm: u64) -> &Label;
}

impl Labels for HashMap<Key, Label> {
    fn offer(&mut self, to: Key, cost: Cost, previous: State, step: Option<Step>) -> bool {
        match self.entry(to) {
            Entry::Vacant(slot) => {
                slot.insert(Label::new(cost, previous, step));
            }
            Entry::Occupied(mut slot) => {
                let old = slot.get();
                // The heap would settle the smaller arc first on a tie. Never
                // rewrite a settled tie, which could create a zero-cost cycle.
                let tie = !old.settled
                    && matches!(to, Key::Vertex(..))
                    && step.map(|s| s.arc) < old.span.map(|s| s.0);
                if cost > old.cost || cost == old.cost && !tie {
                    return false;
                }
                slot.insert(Label::new(cost, previous, step));
            }
        }
        true
    }

    fn settle(&mut self, key: Key, state: State, cost: Cost) -> bool {
        let label = self.get_mut(&key).expect("queued label");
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
}

impl Backtrack for HashMap<Key, Label> {
    fn label(&self, key: Key, _: u64) -> &Label {
        &self[&key]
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
    sparse: HashMap<Key, Cost>,
    pub(super) goals: Vec<Option<Cost>>,
}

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

    // A search always uses either vertex or arc keys for ordinary arrivals.
    fn slot(key: Key) -> Option<u32> {
        match key {
            Key::Vertex(v, Phase::Public, 0, false) => Some(v.0),
            Key::Exact(State::Arrival(arc, 0, Phase::Public, 0)) => Some(arc.0),
            _ => None,
        }
    }

    fn promote(&mut self) {
        self.dense.resize(self.slots, UNSET);
        for (key, cost) in std::mem::take(&mut self.sparse) {
            if let Some(i) = Self::slot(key) {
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
        if self.dense.is_empty() && self.sparse.len() >= (self.slots / 8).max(1) {
            self.promote();
        }
        let old = if !self.dense.is_empty()
            && let Some(i) = Self::slot(key)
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
            && let Some(i) = Self::slot(key)
        {
            self.dense[i as usize] == cost
        } else {
            self.sparse.get(&key) == Some(&cost)
        }
    }
}
