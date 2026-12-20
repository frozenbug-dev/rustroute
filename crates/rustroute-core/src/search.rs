//! Snapshot least-weight paths. A state includes the approach and any longer restriction history.
mod legs;
mod potential;

pub(super) use potential::Bounds;
use potential::Potential;

use super::{
    ArcId, Cancel, Coord, Explanation, Graph, Mode, Policy, RouteError, Snap, Span, VertexId,
    policy::{Approach, Phase},
    spatial::Position,
};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
};

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Route {
    pub mode: Mode,
    pub distance_mm: u64,
    pub duration_ms: u64,
    pub weight: u64,
    pub geometry: Vec<[f64; 2]>,
    pub trace: Vec<Traversal>,
    pub snaps: Option<[Snap; 2]>,
    pub settled: usize,
    /// Index in `geometry` of the point where each traversal ends.
    #[serde(skip)]
    pub ends: Vec<usize>,
    /// State before entering the first traversal, for guidance across waypoints.
    #[serde(skip)]
    pub(super) initial: State,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Traversal {
    pub arc: ArcId,
    pub span: Span,
    pub reverse: bool,
    pub start_mm: u32,
    pub end_mm: u32,
    pub duration_ms: u64,
    pub weight: u64,
    /// The rider dismounted and pushed the bike along this traversal.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub push: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<Box<Explanation>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub(super) enum State {
    Start,
    // The final field counts ordered via points already crossed.
    Arrival(ArcId, u32, Phase, u8),
    // A reversal at an interior waypoint. Continuing straight is priced as
    // one traversal, without paying a second entry cost or advancing history.
    TurnBack(ArcId, Phase, u8),
    Goal(u32),
}

impl State {
    pub(super) fn approach(self) -> (Approach, u32, Phase) {
        match self {
            Self::Arrival(a, h, p, _) => (Approach::Junction(a), h, p),
            // A mid-segment U-turn never visits the junction ahead. Start a
            // fresh restriction prefix while retaining the profile's turn cost.
            Self::TurnBack(a, p, _) => (Approach::TurnBack(a), 0, p),
            _ => (Approach::Start, 0, Phase::Origin),
        }
    }
}

/// Totals for one path, compared by weight, then duration, then distance.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Default, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Cost {
    pub weight: u64,
    #[serde(rename = "duration_ms")]
    pub ms: u64,
    #[serde(rename = "distance_mm")]
    pub mm: u64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Step {
    arc: ArcId,
    start: u32,
    end: u32,
    ms: u64,
    weight: u64,
}

#[derive(Debug)]
pub(super) struct Label {
    cost: Cost,
    previous: State,
    step: Option<Step>,
}

/// Where a search keeps its best known cost per state. Routes keep back pointers;
/// matrices keep costs only, in a dense per-arc table for the common history-free case.
pub(super) trait Labels {
    /// Cheapest label that has used at most this much of a distance budget.
    fn cost(&self, state: State, mm: u64) -> Option<Cost>;
    fn record(&mut self, to: State, cost: Cost, from: State, step: Option<Step>);
}

impl Labels for HashMap<State, Label> {
    fn cost(&self, state: State, _: u64) -> Option<Cost> {
        self.get(&state).map(|l| l.cost)
    }
    fn record(&mut self, to: State, cost: Cost, previous: State, step: Option<Step>) {
        self.insert(
            to,
            Label {
                cost,
                previous,
                step,
            },
        );
    }
}

trait Backtrack: Labels {
    fn label(&self, state: State, mm: u64) -> &Label;
}

impl Backtrack for HashMap<State, Label> {
    fn label(&self, state: State, _: u64) -> &Label {
        &self[&state]
    }
}

/// A shorter, more expensive arrival may be the only one with enough distance
/// left to reach the goal. Keep the nondominated arrivals only for bounded trips.
#[derive(Default)]
struct Bounded(HashMap<State, Vec<Label>>);

impl Labels for Bounded {
    fn cost(&self, state: State, mm: u64) -> Option<Cost> {
        self.0
            .get(&state)?
            .iter()
            .map(|l| l.cost)
            .filter(|c| c.mm <= mm)
            .min()
    }

    fn record(&mut self, to: State, cost: Cost, previous: State, step: Option<Step>) {
        let labels = self.0.entry(to).or_default();
        labels.retain(|l| l.cost < cost || l.cost.mm < cost.mm);
        labels.push(Label {
            cost,
            previous,
            step,
        });
    }
}

impl Backtrack for Bounded {
    fn label(&self, state: State, mm: u64) -> &Label {
        self.0[&state]
            .iter()
            .find(|l| l.cost.mm == mm)
            .expect("retained predecessor")
    }
}

/// Reusable cost-only labels for many-target searches.
#[derive(Debug)]
pub(super) struct Lean {
    dense: Vec<Cost>,
    touched: Vec<u32>,
    sparse: HashMap<State, Cost>,
    goals: Vec<Option<Cost>>,
}

const UNSET: Cost = Cost {
    weight: u64::MAX,
    ms: u64::MAX,
    mm: u64::MAX,
};

impl Lean {
    pub(super) fn new(arcs: usize) -> Self {
        Self {
            dense: vec![UNSET; arcs],
            touched: Vec::new(),
            sparse: HashMap::new(),
            goals: Vec::new(),
        }
    }
    fn reset(&mut self, targets: usize) {
        for &i in &self.touched {
            self.dense[i as usize] = UNSET;
        }
        self.touched.clear();
        self.sparse.clear();
        self.goals.clear();
        self.goals.resize(targets, None);
    }
}

impl Labels for Lean {
    fn cost(&self, state: State, _: u64) -> Option<Cost> {
        match state {
            State::Arrival(arc, 0, Phase::Public, 0) => {
                Some(self.dense[arc.0 as usize]).filter(|c| *c != UNSET)
            }
            State::Goal(i) => self.goals[i as usize],
            _ => self.sparse.get(&state).copied(),
        }
    }
    fn record(&mut self, to: State, cost: Cost, _: State, _: Option<Step>) {
        match to {
            State::Arrival(arc, 0, Phase::Public, 0) => {
                let slot = &mut self.dense[arc.0 as usize];
                if *slot == UNSET {
                    self.touched.push(arc.0);
                }
                *slot = cost;
            }
            State::Goal(i) => self.goals[i as usize] = Some(cost),
            _ => {
                self.sparse.insert(to, cost);
            }
        }
    }
}

/// Queue entries order by estimated total, then by the cost so far.
struct Search<L> {
    queue: BinaryHeap<Reverse<(Cost, Cost, State)>>,
    labels: L,
    potential: Option<Potential>,
    limit_mm: u64,
    vias: Vec<Position>,
}

impl<L: Labels> Search<L> {
    fn new(labels: L, potential: Option<Potential>) -> Self {
        Self {
            queue: BinaryHeap::new(),
            labels,
            potential,
            limit_mm: u64::MAX,
            vias: Vec::new(),
        }
    }

    fn relax(
        &mut self,
        graph: &Graph,
        from: State,
        to: State,
        base: Cost,
        step: Option<Step>,
    ) -> Result<()> {
        let cost = if let Some(step) = step {
            Cost {
                weight: base
                    .weight
                    .checked_add(step.weight)
                    .context("weight overflow")?,
                ms: base.ms.checked_add(step.ms).context("duration overflow")?,
                mm: base
                    .mm
                    .checked_add(u64::from(step.end.abs_diff(step.start)))
                    .context("distance overflow")?,
            }
        } else {
            base
        };
        if cost.mm <= self.limit_mm && self.labels.cost(to, cost.mm).is_none_or(|old| cost < old) {
            self.labels.record(to, cost, from, step);
            let mut estimate = cost;
            if let Some(p) = &self.potential {
                estimate.weight = estimate.weight.saturating_add(p.at(graph, to));
            }
            self.queue.push(Reverse((estimate, cost, to)));
        }
        Ok(())
    }
}

impl<L: Backtrack> Search<L> {
    /// Backtracking visits the last traversal first. In a bounded search the
    /// distance identifies which nondominated label was used at each state.
    fn path(&self) -> Vec<(State, Step)> {
        let mut state = State::Goal(0);
        let mut mm = self
            .labels
            .cost(state, self.limit_mm)
            .expect("settled goal")
            .mm;
        let mut steps = Vec::new();
        while state != State::Start {
            let label = self.labels.label(state, mm);
            if let Some(step) = label.step {
                mm -= u64::from(step.end.abs_diff(step.start));
                steps.push((label.previous, step));
            }
            state = label.previous;
        }
        steps
    }

    fn result(
        &self,
        policy: &Policy<'_>,
        locations: [[f64; 2]; 2],
        settled: usize,
        explain: bool,
    ) -> Route {
        let trace = self
            .path()
            .into_iter()
            .rev()
            .map(|(before, step)| policy.traversal(before, step, explain))
            .collect();
        policy.describe(trace, locations, settled, State::Start)
    }
}

impl Policy<'_> {
    fn traversal(&self, before: State, step: Step, explain: bool) -> Traversal {
        Traversal {
            arc: step.arc,
            span: self.graph.segment(step.arc).span,
            reverse: step.arc.reverse(),
            start_mm: step.start,
            end_mm: step.end,
            duration_ms: step.ms,
            weight: step.weight,
            push: self.pushes(step.arc),
            explanation: explain.then(|| {
                let (incoming, history, phase) = before.approach();
                Box::new(self.explain(incoming, history, phase, step.arc, step.start))
            }),
        }
    }

    fn describe(
        &self,
        trace: Vec<Traversal>,
        locations: [[f64; 2]; 2],
        settled: usize,
        initial: State,
    ) -> Route {
        let graph = self.graph;
        let mut geometry = vec![locations[0]];
        let mut ends = Vec::with_capacity(trace.len());
        for (i, step) in trace.iter().enumerate() {
            let shape = graph.shape(step.arc.segment());
            let mut station = 0;
            let start = geometry.len();
            for pair in shape.windows(2) {
                station += pair[0].distance_mm(pair[1]) as u32;
                if station > step.start_mm.min(step.end_mm)
                    && station < step.start_mm.max(step.end_mm)
                {
                    geometry.push(pair[1].position());
                }
            }
            if step.reverse {
                geometry[start..].reverse();
            }
            if i + 1 < trace.len() {
                let v = graph.segment(step.arc).ends(step.reverse).1;
                geometry.push(graph.vertices()[v.0 as usize].coord.position());
                ends.push(geometry.len() - 1);
            }
        }
        geometry.push(locations[1]);
        if !trace.is_empty() {
            ends.push(geometry.len() - 1);
        }
        Route {
            mode: self.mode,
            initial,
            distance_mm: trace
                .iter()
                .map(|t| u64::from(t.start_mm.abs_diff(t.end_mm)))
                .sum(),
            duration_ms: trace.iter().map(|t| t.duration_ms).sum(),
            weight: trace.iter().map(|t| t.weight).sum(),
            geometry,
            trace,
            snaps: None,
            settled,
            ends,
        }
    }
}

impl Graph {
    pub fn route(&self, from: Coord, to: Coord, mode: Mode, radius_m: f64) -> Result<Route> {
        self.default_policy(mode)
            .route(from, to, radius_m, false, false)
    }

    pub fn route_connected(
        &self,
        from: Coord,
        to: Coord,
        mode: Mode,
        radius_m: f64,
    ) -> Result<Route> {
        self.default_policy(mode)
            .route(from, to, radius_m, true, false)
    }

    pub fn route_vertices(&self, from: VertexId, to: VertexId, mode: Mode) -> Result<Route> {
        self.default_policy(mode).route_vertices(from, to, false)
    }
}

impl Policy<'_> {
    pub fn route(
        &self,
        from: Coord,
        to: Coord,
        radius_m: f64,
        connected: bool,
        explain: bool,
    ) -> Result<Route> {
        self.route_until(from, to, radius_m, connected, explain, &self.cancel)
    }

    /// Like [`Policy::route`], with a per-call cancellation so one policy can serve
    /// concurrent requests with their own deadlines.
    pub fn route_until(
        &self,
        from: Coord,
        to: Coord,
        radius_m: f64,
        connected: bool,
        explain: bool,
        cancel: &Cancel,
    ) -> Result<Route> {
        let snaps = self.route_snaps(&[from, to], radius_m, connected)?;
        let (a, b) = (snaps[0], snaps[1]);
        let mut route = self.search(
            a.position(self.graph),
            b.position(self.graph),
            [a.location, b.location],
            explain,
            cancel,
        )?;
        route.snaps = Some([a, b]);
        Ok(route)
    }

    pub fn route_vertices(&self, from: VertexId, to: VertexId, explain: bool) -> Result<Route> {
        let location = |v: VertexId| {
            self.graph
                .vertices()
                .get(v.0 as usize)
                .map(|p| p.coord.position())
                .context("invalid vertex")
        };
        self.search(
            Position::Node(from),
            Position::Node(to),
            [location(from)?, location(to)?],
            explain,
            &self.cancel,
        )
    }

    fn search(
        &self,
        from: Position,
        to: Position,
        locations: [[f64; 2]; 2],
        explain: bool,
        cancel: &Cancel,
    ) -> Result<Route> {
        let potential = Potential::new(self, to);
        let mut search = Search::new(HashMap::new(), potential);
        let (settled, found) = self.explore(&mut search, from, &[to], cancel)?;
        if found == 0 {
            bail!(RouteError::NoPath)
        }
        Ok(search.result(self, locations, settled, explain))
    }

    /// Reuse the matrix snaps when the unrestricted optimum exceeded the budget.
    pub(super) fn bounded_route(&self, a: Snap, b: Snap, limit_mm: u64) -> Result<Option<Route>> {
        let to = b.position(self.graph);
        let mut search = Search::new(Bounded::default(), Potential::new(self, to));
        search.limit_mm = limit_mm;
        let (settled, found) =
            self.explore(&mut search, a.position(self.graph), &[to], &self.cancel)?;
        if found == 0 {
            return Ok(None);
        }
        let mut r = search.result(self, [a.location, b.location], settled, false);
        r.snaps = Some([a, b]);
        Ok(Some(r))
    }

    /// Least-weight totals from one position to each target, or `None` if unreachable.
    pub(super) fn costs(
        &self,
        scratch: &mut Lean,
        from: Position,
        targets: &[Position],
        cancel: &Cancel,
    ) -> Result<Vec<Option<Cost>>> {
        scratch.reset(targets.len());
        let mut search = Search::new(std::mem::replace(scratch, Lean::new(0)), None);
        let result = self.explore(&mut search, from, targets, cancel);
        *scratch = search.labels;
        result?;
        Ok(scratch.goals.clone())
    }

    /// Duration and weight of one traversal entered `t0` ms after departure. A time-dependent
    /// search minimises arrival, so its weight is the duration; `None` means closed by then.
    fn step_cost(
        &self,
        incoming: Approach,
        arc: ArcId,
        metric: &crate::profile::Metric,
        (start, end): (u32, u32),
        t0: u64,
    ) -> Option<(u64, u64)> {
        match &self.prediction {
            None => Some(metric.cost(start, end)),
            Some(p) => {
                let ms = p.elapsed(
                    self.graph,
                    incoming.junction(),
                    arc,
                    metric,
                    (start, end),
                    t0,
                )?;
                Some((ms, ms))
            }
        }
    }

    /// Settle states until every target goal is settled or the queue empties.
    fn explore<L: Labels>(
        &self,
        search: &mut Search<L>,
        from: Position,
        targets: &[Position],
        cancel: &Cancel,
    ) -> Result<(usize, usize)> {
        let graph = self.graph;
        search.relax(graph, State::Start, State::Start, Cost::default(), None)?;
        let mut settled = 0;
        let mut found = 0;
        while let Some(Reverse((_, cost, state))) = search.queue.pop() {
            if search.labels.cost(state, cost.mm) != Some(cost) {
                continue;
            }
            if let State::Goal(_) = state {
                found += 1;
                if found == targets.len() {
                    break;
                }
                continue;
            }
            settled += 1;
            if (settled == 1 || settled % 4096 == 0) && cancel.raised() {
                bail!(RouteError::Cancelled);
            }
            let (position, mut via) = match state {
                State::Start => (from, 0),
                State::Arrival(arc, _, _, via) => (
                    Position::Node(graph.segment(arc).ends(arc.reverse()).1),
                    via,
                ),
                State::TurnBack(_, _, via) => (search.vias[usize::from(via) - 1], via),
                State::Goal(_) => unreachable!(),
            };
            while search.vias.get(usize::from(via)) == Some(&position) {
                via += 1;
            }
            if usize::from(via) == search.vias.len() {
                for (i, &to) in targets.iter().enumerate() {
                    if position == to {
                        search.relax(graph, state, State::Goal(i as u32), cost, None)?;
                    }
                }
            }
            let candidates;
            let arcs = match position {
                Position::Node(v) => {
                    if state != State::Start && !self.pass(v) {
                        continue;
                    }
                    self.graph.outgoing(v)
                }
                Position::Interior(id, _) => {
                    candidates = [id.arc(false), id.arc(true)];
                    &candidates
                }
            };
            let visit = Visit {
                state,
                position,
                cost,
                via,
            };
            for &arc in arcs {
                if matches!(state, State::TurnBack(prev, ..) if prev == arc) {
                    continue;
                }
                self.expand(search, targets, visit, arc)?;
            }
        }
        Ok((settled, found))
    }

    fn expand<L: Labels>(
        &self,
        search: &mut Search<L>,
        targets: &[Position],
        visit: Visit,
        arc: ArcId,
    ) -> Result<()> {
        let Visit {
            state,
            position,
            cost,
            mut via,
        } = visit;
        let graph = self.graph;
        let (incoming, history, phase) = state.approach();
        let Ok((metric, next, next_phase)) = self.transition(incoming, history, phase, arc) else {
            return Ok(());
        };
        let segment = graph.segment(arc);
        let reverse = arc.reverse();
        let start = match position {
            Position::Interior(_, station) => station,
            Position::Node(_) => {
                if reverse {
                    segment.length_mm
                } else {
                    0
                }
            }
        };
        let travel = |end| {
            let (ms, weight) = self.step_cost(incoming, arc, &metric, (start, end), cost.ms)?;
            Some(Step {
                arc,
                start,
                end,
                ms,
                weight,
            })
        };
        // Visit all ordered interior points on this traversal, offering a reversal
        // at each one. The goal must be at or beyond the last point consumed.
        let mut station = start;
        let ahead = |a, b| if reverse { a >= b } else { a <= b };
        while let Some(&Position::Interior(id, end)) = search.vias.get(usize::from(via)) {
            if id != arc.segment() || !ahead(station, end) {
                break;
            }
            via += 1;
            station = end;
            if let Some(step) = travel(end) {
                search.relax(
                    graph,
                    state,
                    State::TurnBack(arc, next_phase, via),
                    cost,
                    Some(step),
                )?;
            }
        }
        if usize::from(via) == search.vias.len() {
            for (i, &to) in targets.iter().enumerate() {
                if let Position::Interior(id, end) = to
                    && arc.segment() == id
                    && end != start
                    && ahead(station, end)
                    && let Some(step) = travel(end)
                {
                    search.relax(graph, state, State::Goal(i as u32), cost, Some(step))?;
                }
            }
        }
        let end = if reverse { 0 } else { segment.length_mm };
        if let Some(step) = travel(end) {
            search.relax(
                graph,
                state,
                State::Arrival(arc, next, next_phase, via),
                cost,
                Some(step),
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Visit {
    state: State,
    position: Position,
    cost: Cost,
    via: u8,
}
