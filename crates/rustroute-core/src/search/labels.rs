//! Storage for the shared search. Keep the actual incoming arc in the queue
//! and trace even when several arrivals have identical legal continuations.
//!
//! Arrivals at a vertex with no active restriction prefix are merged into one label
//! when nothing about the incoming arc changes what may follow. A car's U-turn rule
//! breaks that: an arrival may not (or only at a penalty) turn back along its own road,
//! while an arrival from another road may take that road freely. Such vertices keep a
//! second label, the cheapest arrival from a different road than the best one, which
//! only continues back along the best arrival's road. Everything else the best label
//! already reaches at least as cheaply, so the search stays exact.

use super::{ArcId, Cost, Phase, Policy, State, Step, VertexId};
use std::collections::{HashMap, hash_map::Entry};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum Key {
    Exact(State),
    // Vertex, destination access, progress through waypoints, bike was pushed.
    Vertex(VertexId, Phase, u8, bool),
    // As `Vertex`, for a mode whose U-turn rule depends on the incoming arc.
    Turning(VertexId, Phase, u8, bool),
    // The second label of a `Turning` vertex. Only used inside the label stores.
    Alternate(VertexId, Phase, u8, bool),
}

impl Key {
    fn alternate(self) -> Self {
        match self {
            Self::Turning(v, phase, via, pushed) => Self::Alternate(v, phase, via, pushed),
            _ => unreachable!("only turning vertices have alternates"),
        }
    }

    /// The exact state of an arrival on `arc` at this turning vertex.
    fn arrival(self, arc: ArcId) -> State {
        match self {
            Self::Turning(_, phase, via, _) => State::Arrival(arc, 0, phase, via),
            _ => unreachable!("only turning vertices merge arrivals"),
        }
    }
}

impl Policy<'_> {
    pub(super) fn key(&self, state: State) -> Key {
        if let State::Arrival(arc, 0, phase, via) = state
            && self.merge_arrivals()
        {
            let v = self.graph.segment(arc).ends(arc.reverse()).1;
            let pushed = self.mode == crate::Mode::Bike && self.pushes(arc);
            return if self.turns_back_by_rule() {
                Key::Turning(v, phase, via, pushed)
            } else {
                Key::Vertex(v, phase, via, pushed)
            };
        }
        Key::Exact(state)
    }
}

/// What a settled queue entry may expand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Settle {
    /// A stale entry: skip it.
    Skip,
    /// Every outgoing arc.
    All,
    /// A turning vertex's second label: only this arc, back along the best arrival's road.
    Only(ArcId),
}

fn back(arc: ArcId) -> ArcId {
    arc.segment().arc(!arc.reverse())
}

fn arrived(state: State) -> ArcId {
    match state {
        State::Arrival(arc, ..) => arc,
        _ => unreachable!("vertex keys hold arrivals"),
    }
}

/// Relax a label and discard stale queue entries. A cheaper arrival can
/// reopen a state, including when its previous label was already settled.
pub(super) trait Labels {
    fn offer(&mut self, to: Key, cost: Cost, from: State, step: Option<Step>) -> bool;
    fn settle(&mut self, key: Key, state: State, cost: Cost) -> Settle;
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

    fn arc(&self) -> Option<ArcId> {
        self.span.map(|s| s.0)
    }
}

pub(super) trait Backtrack: Labels {
    /// The label a path used at `state`, whose key is `key`.
    fn label(&self, key: Key, state: State, limit_mm: u64) -> &Label;
}

impl Labels for HashMap<Key, Label> {
    fn offer(&mut self, to: Key, cost: Cost, previous: State, step: Option<Step>) -> bool {
        let label = Label::new(cost, previous, step);
        if let Key::Turning(..) = to {
            return offer_turning(self, to, label);
        }
        match self.entry(to) {
            Entry::Vacant(slot) => {
                slot.insert(label);
            }
            Entry::Occupied(mut slot) => {
                let old = slot.get();
                // The heap would settle the smaller arc first on a tie. Never
                // rewrite a settled tie, which could create a zero-cost cycle.
                let tie = !old.settled && matches!(to, Key::Vertex(..)) && label.arc() < old.arc();
                if cost > old.cost || cost == old.cost && !tie {
                    return false;
                }
                slot.insert(label);
            }
        }
        true
    }

    fn settle(&mut self, key: Key, state: State, cost: Cost) -> Settle {
        if let Key::Turning(..) = key {
            return settle_turning(self, key, state, cost);
        }
        let label = self.get_mut(&key).expect("queued label");
        if label.cost != cost || label.settled {
            return Settle::Skip;
        }
        if let State::Arrival(arc, ..) = state
            && label.arc().is_some_and(|winner| arc != winner)
        {
            return Settle::Skip;
        }
        label.settled = true;
        Settle::All
    }
}

/// Offer an arrival at a turning vertex: it may become the best label, the alternate
/// (cheapest from another road), or neither.
fn offer_turning(map: &mut HashMap<Key, Label>, key: Key, label: Label) -> bool {
    let Some(best) = map.get(&key) else {
        map.insert(key, label);
        return true;
    };
    if best.arc() == label.arc() {
        if label.cost >= best.cost {
            return false;
        }
        map.insert(key, label);
        return true;
    }
    let tie = !best.settled && label.arc() < best.arc();
    if label.cost < best.cost || label.cost == best.cost && tie {
        let arc = label.arc();
        let old = map.insert(key, label).expect("best label");
        alternate(map, key, old, arc);
        return true;
    }
    let arc = best.arc();
    alternate(map, key, label, arc)
}

/// Make `label` the alternate if it beats the current one, or if the current one now
/// arrives on the best label's road. A settled label that loses its place moves to its
/// exact key, so paths already built through it still backtrack.
fn alternate(map: &mut HashMap<Key, Label>, key: Key, label: Label, best: Option<ArcId>) -> bool {
    let slot = key.alternate();
    if let Some(alt) = map.get(&slot)
        && alt.arc() != best
    {
        let tie = !alt.settled && label.arc() < alt.arc();
        if label.cost > alt.cost || label.cost == alt.cost && !tie {
            retire(map, key, label);
            return false;
        }
    }
    let arc = label.arc();
    if let Some(old) = map.insert(slot, label)
        && old.arc() != arc
    {
        retire(map, key, old);
    }
    true
}

fn retire(map: &mut HashMap<Key, Label>, key: Key, label: Label) {
    if label.settled
        && let Some(arc) = label.arc()
    {
        map.insert(Key::Exact(key.arrival(arc)), label);
    }
}

fn settle_turning(map: &mut HashMap<Key, Label>, key: Key, state: State, cost: Cost) -> Settle {
    let arc = Some(arrived(state));
    let best = map.get_mut(&key).expect("queued label");
    if best.arc() == arc {
        if best.cost != cost || best.settled {
            return Settle::Skip;
        }
        best.settled = true;
        return Settle::All;
    }
    let winner = best.arc().expect("arrival label");
    match map.get_mut(&key.alternate()) {
        Some(alt) if alt.arc() == arc && alt.cost == cost && !alt.settled => {
            alt.settled = true;
            Settle::Only(back(winner))
        }
        _ => Settle::Skip,
    }
}

impl Backtrack for HashMap<Key, Label> {
    fn label(&self, key: Key, state: State, _: u64) -> &Label {
        if let Key::Turning(..) = key {
            let arc = Some(arrived(state));
            return [key, key.alternate()]
                .into_iter()
                .filter_map(|k| self.get(&k))
                .find(|l| l.arc() == arc)
                .unwrap_or_else(|| &self[&Key::Exact(state)]);
        }
        &self[&key]
    }
}

/// A shorter, more expensive arrival may be the only one with enough distance
/// left to reach the goal. Keep the nondominated arrivals only for bounded trips.
/// At turning vertices, arrivals on different arcs never dominate each other.
#[derive(Default)]
pub(super) struct Bounded(HashMap<Key, Vec<Label>>);

impl Labels for Bounded {
    fn offer(&mut self, key: Key, cost: Cost, previous: State, step: Option<Step>) -> bool {
        let label = Label::new(cost, previous, step);
        let per_arc = matches!(key, Key::Turning(..));
        let rival = |l: &Label| !per_arc || l.arc() == label.arc();
        let labels = self.0.entry(key).or_default();
        if labels
            .iter()
            .any(|l| rival(l) && l.cost.mm <= cost.mm && l.cost <= cost)
        {
            return false;
        }
        labels.retain(|l| !rival(l) || l.cost < cost || l.cost.mm < cost.mm);
        labels.push(label);
        true
    }

    fn settle(&mut self, key: Key, state: State, cost: Cost) -> Settle {
        let per_arc = matches!(key, Key::Turning(..));
        if self.0[&key]
            .iter()
            .any(|l| l.cost == cost && (!per_arc || l.arc() == Some(arrived(state))))
        {
            Settle::All
        } else {
            Settle::Skip
        }
    }
}

impl Backtrack for Bounded {
    fn label(&self, key: Key, state: State, limit_mm: u64) -> &Label {
        let per_arc = matches!(key, Key::Turning(..));
        self.0[&key]
            .iter()
            .filter(|l| l.cost.mm <= limit_mm && (!per_arc || l.arc() == Some(arrived(state))))
            .min_by_key(|l| l.cost)
            .expect("retained predecessor")
    }
}

/// Many-target searches start sparse. Only allocate a full cost table once
/// enough of the graph has actually been reached to justify it.
#[derive(Debug, Default)]
pub(crate) struct Lean {
    slots: usize,
    // Turning keys also track arcs and an alternate per vertex.
    turning: bool,
    dense: Vec<Cost>,
    extra: Vec<Extra>,
    touched: Vec<u32>,
    sparse: HashMap<Key, (Cost, Extra)>,
    pub(super) goals: Vec<Option<Cost>>,
}

/// The arcs of a turning vertex's best label and its alternate, with the alternate's cost.
#[derive(Clone, Copy, Debug)]
struct Extra {
    best_arc: u32,
    alt_arc: u32,
    alt: Cost,
}

const UNSET: Cost = Cost {
    weight: u64::MAX,
    ms: u64::MAX,
    mm: u64::MAX,
};

const NO_ARC: u32 = u32::MAX;

const NO_EXTRA: Extra = Extra {
    best_arc: NO_ARC,
    alt_arc: NO_ARC,
    alt: UNSET,
};

impl Extra {
    /// The same rules as [`offer_turning`], without ties or settled flags: a matrix
    /// only needs costs, and Dijkstra never reopens a settled state.
    fn offer(&mut self, best: &mut Cost, cost: Cost, arc: u32) -> bool {
        if self.best_arc == arc {
            if cost >= *best {
                return false;
            }
            *best = cost;
            return true;
        }
        if cost < *best {
            if self.best_arc != NO_ARC {
                self.alt = *best;
                self.alt_arc = self.best_arc;
            }
            *best = cost;
            self.best_arc = arc;
            return true;
        }
        if cost >= self.alt {
            return false;
        }
        self.alt = cost;
        self.alt_arc = arc;
        true
    }

    fn settle(self, best: Cost, cost: Cost, arc: u32) -> Settle {
        if self.best_arc == arc && best == cost {
            Settle::All
        } else if self.alt_arc == arc && self.alt == cost {
            Settle::Only(back(ArcId(self.best_arc)))
        } else {
            Settle::Skip
        }
    }
}

impl Lean {
    pub(crate) fn new(policy: &Policy<'_>) -> Self {
        let merge = policy.merge_arrivals();
        let slots = if merge {
            policy.graph.vertices().len()
        } else {
            policy.graph.segments().len() * 2
        };
        Self {
            slots,
            turning: merge && policy.turns_back_by_rule(),
            ..Self::default()
        }
    }

    pub(super) fn reset(&mut self, targets: usize) {
        for &i in &self.touched {
            self.dense[i as usize] = UNSET;
            if let Some(e) = self.extra.get_mut(i as usize) {
                *e = NO_EXTRA;
            }
        }
        self.touched.clear();
        self.sparse.clear();
        self.goals.clear();
        self.goals.resize(targets, None);
    }

    // A search always uses either vertex or arc keys for ordinary arrivals.
    fn slot(key: Key) -> Option<u32> {
        match key {
            Key::Vertex(v, Phase::Public, 0, false) | Key::Turning(v, Phase::Public, 0, false) => {
                Some(v.0)
            }
            Key::Exact(State::Arrival(arc, 0, Phase::Public, 0)) => Some(arc.0),
            _ => None,
        }
    }

    fn promote(&mut self) {
        self.dense.resize(self.slots, UNSET);
        if self.turning {
            self.extra.resize(self.slots, NO_EXTRA);
        }
        for (key, (cost, extra)) in std::mem::take(&mut self.sparse) {
            if let Some(i) = Self::slot(key) {
                self.dense[i as usize] = cost;
                if let Some(e) = self.extra.get_mut(i as usize) {
                    *e = extra;
                }
                self.touched.push(i);
            } else {
                self.sparse.insert(key, (cost, extra));
            }
        }
    }

    /// The best cost of a key and, at turning vertices, its arcs and alternate.
    fn entry(&mut self, key: Key) -> (&mut Cost, Option<&mut Extra>) {
        if !self.dense.is_empty()
            && let Some(i) = Self::slot(key)
        {
            let i = i as usize;
            // The best label is always set first, so an unset cost means untouched.
            if self.dense[i] == UNSET {
                self.touched.push(i as u32);
            }
            return (&mut self.dense[i], self.extra.get_mut(i));
        }
        let (cost, extra) = self.sparse.entry(key).or_insert((UNSET, NO_EXTRA));
        (cost, Some(extra))
    }

    fn get(&self, key: Key) -> Option<(Cost, Extra)> {
        if !self.dense.is_empty()
            && let Some(i) = Self::slot(key)
        {
            let extra = self.extra.get(i as usize).copied().unwrap_or(NO_EXTRA);
            return Some((self.dense[i as usize], extra));
        }
        self.sparse.get(&key).copied()
    }
}

impl Labels for Lean {
    fn offer(&mut self, key: Key, cost: Cost, _: State, step: Option<Step>) -> bool {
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
        let turning = matches!(key, Key::Turning(..));
        let (best, extra) = self.entry(key);
        if turning {
            let arc = step.expect("arrival step").arc.0;
            return extra.expect("turning slots").offer(best, cost, arc);
        }
        if cost >= *best {
            return false;
        }
        *best = cost;
        true
    }

    fn settle(&mut self, key: Key, state: State, cost: Cost) -> Settle {
        let found = if let Key::Exact(State::Goal(i)) = key {
            self.goals[i as usize] == Some(cost)
        } else {
            let Some((best, extra)) = self.get(key) else {
                return Settle::Skip;
            };
            if let Key::Turning(..) = key {
                return extra.settle(best, cost, arrived(state).0);
            }
            best == cost
        };
        if found { Settle::All } else { Settle::Skip }
    }
}
