//! Snapshot least-weight paths. A state includes the approach and any longer restriction history.
use super::{
    ArcId, Cancel, Coord, Explanation, Graph, Mode, Policy, RouteError, Snap, Span, VertexId,
    policy::Phase, spatial::Position,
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
    Arrival(ArcId, u32, Phase),
    Goal(u32),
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
    fn cost(&self, state: State) -> Option<Cost>;
    fn record(&mut self, to: State, cost: Cost, from: State, step: Option<Step>);
}

impl Labels for HashMap<State, Label> {
    fn cost(&self, state: State) -> Option<Cost> {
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
    fn cost(&self, state: State) -> Option<Cost> {
        match state {
            State::Arrival(arc, 0, Phase::Public) => {
                Some(self.dense[arc.0 as usize]).filter(|c| *c != UNSET)
            }
            State::Goal(i) => self.goals[i as usize],
            _ => self.sparse.get(&state).copied(),
        }
    }
    fn record(&mut self, to: State, cost: Cost, _: State, _: Option<Step>) {
        match to {
            State::Arrival(arc, 0, Phase::Public) => {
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
}

/// An admissible lower bound on the remaining cost to one target point (A*). Rounding of
/// per-traversal costs is covered by a small slack, and settled states may be reopened.
#[derive(Debug, Clone, Copy)]
pub(super) struct Potential {
    target: Coord,
    ms_per_mm: f64,
    weight_per_ms: f64,
}

/// Fraction of the straight-line bound used, leaving room for integer rounding per step.
const SLACK: f64 = 0.98;

impl Potential {
    fn at(&self, graph: &Graph, state: State) -> Cost {
        let State::Arrival(arc, ..) = state else {
            return Cost::default();
        };
        let v = graph.segment(arc).ends(arc.reverse()).1;
        let mm = graph.vertices()[v.0 as usize]
            .coord
            .distance_mm(self.target) as f64
            * SLACK;
        let ms = mm * self.ms_per_mm;
        Cost {
            weight: (ms * self.weight_per_ms) as u64,
            ms: ms as u64,
            mm: mm as u64,
        }
    }
}

fn plus(a: Cost, b: Cost) -> Cost {
    Cost {
        weight: a.weight.saturating_add(b.weight),
        ms: a.ms.saturating_add(b.ms),
        mm: a.mm.saturating_add(b.mm),
    }
}

impl<L: Labels> Search<L> {
    fn new(labels: L, potential: Option<Potential>) -> Self {
        Self {
            queue: BinaryHeap::new(),
            labels,
            potential,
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
        if self.labels.cost(to).is_none_or(|old| cost < old) {
            self.labels.record(to, cost, from, step);
            let estimate = self.potential.map_or(cost, |p| plus(cost, p.at(graph, to)));
            self.queue.push(Reverse((estimate, cost, to)));
        }
        Ok(())
    }
}

impl Search<HashMap<State, Label>> {
    fn result(
        &self,
        policy: &Policy<'_>,
        locations: [[f64; 2]; 2],
        settled: usize,
        explain: bool,
    ) -> Route {
        let graph = policy.graph;
        let mode = policy.mode;
        let cost = self.labels[&State::Goal(0)].cost;
        let mut state = State::Goal(0);
        let mut trace = Vec::new();
        while state != State::Start {
            let label = &self.labels[&state];
            if let Some(step) = label.step {
                trace.push(Traversal {
                    arc: step.arc,
                    span: graph.segment(step.arc).span,
                    reverse: step.arc.reverse(),
                    start_mm: step.start,
                    end_mm: step.end,
                    duration_ms: step.ms,
                    weight: step.weight,
                    push: policy.pushes(step.arc),
                    explanation: explain.then(|| {
                        let (incoming, history, phase) = match label.previous {
                            State::Arrival(arc, history, phase) => (Some(arc), history, phase),
                            _ => (None, 0, Phase::Origin),
                        };
                        Box::new(policy.explain(incoming, history, phase, step.arc, step.start))
                    }),
                });
            }
            state = label.previous;
        }
        trace.reverse();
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
            mode,
            distance_mm: cost.mm,
            duration_ms: cost.ms,
            weight: cost.weight,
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
        let [a, b] = if connected {
            self.connected_snaps(from, to, radius_m)?
        } else {
            [
                self.snap(from, radius_m)
                    .context(RouteError::NoOriginSnap)?,
                self.snap(to, radius_m)
                    .context(RouteError::NoDestinationSnap)?,
            ]
        };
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
        let potential = self.accelerate.then(|| {
            let (mm_per_ms, weight_per_ms) = self.search_bounds();
            // Time-dependent searches minimise arrival time: weight equals elapsed time.
            let weight_per_ms = if self.prediction.is_some() {
                1.
            } else {
                weight_per_ms
            };
            Potential {
                target: Coord::from_degrees(locations[1][1], locations[1][0]),
                ms_per_mm: 1. / mm_per_ms,
                weight_per_ms,
            }
        });
        let mut search = Search::new(HashMap::new(), potential);
        let (settled, found) = self.explore(&mut search, from, &[to], cancel)?;
        if found == 0 {
            bail!(RouteError::NoPath)
        }
        Ok(search.result(self, locations, settled, explain))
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
        incoming: Option<ArcId>,
        arc: ArcId,
        metric: &crate::profile::Metric,
        (start, end): (u32, u32),
        t0: u64,
    ) -> Option<(u64, u64)> {
        match &self.prediction {
            None => Some(metric.cost(start, end)),
            Some(p) => {
                let ms = p.elapsed(self.graph, incoming, arc, metric, (start, end), t0)?;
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
            if search.labels.cost(state) != Some(cost) {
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
            let (position, history, phase, incoming) = match state {
                State::Start => (from, 0, Phase::Origin, None),
                State::Arrival(arc, history, phase) => (
                    Position::Node(self.graph.segment(arc).ends(arc.reverse()).1),
                    history,
                    phase,
                    Some(arc),
                ),
                State::Goal(_) => unreachable!(),
            };
            for (i, &to) in targets.iter().enumerate() {
                if position == to {
                    search.relax(graph, state, State::Goal(i as u32), cost, None)?;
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
            for &arc in arcs {
                let segment = self.graph.segment(arc);
                let reverse = arc.reverse();
                let Ok((metric, next, next_phase)) = self.transition(incoming, history, phase, arc)
                else {
                    continue;
                };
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
                    let (ms, weight) =
                        self.step_cost(incoming, arc, &metric, (start, end), cost.ms)?;
                    Some(Step {
                        arc,
                        start,
                        end,
                        ms,
                        weight,
                    })
                };
                for (i, &to) in targets.iter().enumerate() {
                    if let Position::Interior(id, end) = to
                        && arc.segment() == id
                        && (if reverse { end < start } else { end > start })
                    {
                        // A closed arc (time-dependent only) has no step and must not relax.
                        if let Some(step) = travel(end) {
                            search.relax(graph, state, State::Goal(i as u32), cost, Some(step))?;
                        }
                    }
                }
                let end = if reverse { 0 } else { segment.length_mm };
                if let Some(step) = travel(end) {
                    search.relax(
                        graph,
                        state,
                        State::Arrival(arc, next, next_phase),
                        cost,
                        Some(step),
                    )?;
                }
            }
        }
        Ok((settled, found))
    }
}
