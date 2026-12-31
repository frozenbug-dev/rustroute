//! Snapshot least-weight paths. A state includes the approach and any longer restriction history.
mod arrival;
mod labels;
mod legs;
mod potential;
mod targets;

use arrival::Arrival;
use labels::{Backtrack, Bounded, Key, Labels, RouteLabels};
pub(super) use labels::{Lean, QuickHash};
pub(super) use targets::Targets;

pub(super) use potential::Bounds;
use potential::Potential;

pub(super) use super::spatial::Position;
use super::{
    ArcId, Cancel, Coord, Explanation, Graph, Heading, Mode, Policy, RouteError, Snap, Span,
    VertexId,
    cells::{Crossing, Price},
    policy::{Approach, Claim, Phase},
};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{cmp::Reverse, collections::BinaryHeap};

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
    /// On board a ferry. Its first traversal after a port includes the wait for it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ferry: bool,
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

impl Cost {
    /// The sum with a step inside a cell, far too small to overflow.
    pub(super) fn plus(self, other: Self) -> Self {
        Self {
            weight: self.weight + other.weight,
            ms: self.ms + other.ms,
            mm: self.mm + other.mm,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Step {
    arc: ArcId,
    start: u32,
    end: u32,
    ms: u64,
    weight: u64,
    /// One more than the level of the cell that this leaps over, up to the end of `arc`. Zero
    /// for a step along `arc` alone.
    leap: u8,
}

/// Only weight has a potential. Use the actual duration and distance
/// for ties, then the weight so far and the deterministic state order.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Entry {
    estimate: u64,
    ms: u64,
    mm: u64,
    weight: u64,
    state: State,
}

struct Search<L> {
    queue: BinaryHeap<Reverse<Entry>>,
    labels: L,
    potential: Option<Potential>,
    limit_mm: u64,
    /// Constrains only edges leaving the start state, including partial traversals.
    heading: Option<Heading>,
    /// Prefer continuing in the direction in which a waypoint was reached.
    keep_direction: bool,
    /// A matrix row can start partway through a journey.
    arrival: Option<Arrival>,
    /// Leap over whole cells where the policy allows it.
    leaps: bool,
    vias: Vec<Position>,
    // Best weight to each interior waypoint, separately for both directions.
    via_costs: Vec<Option<[u64; 2]>>,
}

impl<L: Labels> Search<L> {
    fn new(labels: L, potential: Option<Potential>) -> Self {
        Self {
            queue: BinaryHeap::new(),
            labels,
            potential,
            limit_mm: u64::MAX,
            heading: None,
            keep_direction: false,
            arrival: None,
            leaps: true,
            vias: Vec::new(),
            via_costs: Vec::new(),
        }
    }

    fn relax(
        &mut self,
        policy: &Policy<'_>,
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
        self.offer(policy, from, to, cost, step);
        Ok(())
    }

    fn offer(
        &mut self,
        policy: &Policy<'_>,
        from: State,
        to: State,
        cost: Cost,
        step: Option<Step>,
    ) {
        if cost.mm <= self.limit_mm && self.labels.offer(self.key(policy, to), cost, from, step) {
            let h = self
                .potential
                .as_ref()
                .map_or(0, |p| p.at(policy.graph, to));
            self.queue.push(Reverse(Entry {
                estimate: cost.weight.saturating_add(h),
                ms: cost.ms,
                mm: cost.mm,
                weight: cost.weight,
                state: to,
            }));
        }
    }

    /// Offer every way out of a cell, from the state that entered it.
    fn leap(
        &mut self,
        policy: &Policy<'_>,
        (from, via, base): (State, u8, Cost),
        (level, exits, prices): (usize, &[Crossing], &[Price]),
    ) {
        for (exit, &price) in exits.iter().zip(prices) {
            let Some(cost) = crate::cells::cost(price) else {
                continue;
            };
            let length = policy.graph.segment(exit.arc).length_mm;
            let (start, end) = if exit.arc.reverse() {
                (length, 0)
            } else {
                (0, length)
            };
            let step = Step {
                arc: exit.arc,
                start,
                end,
                ms: cost.ms,
                weight: cost.weight,
                leap: level as u8 + 1,
            };
            let to = State::Arrival(exit.arc, exit.history, Phase::Public, via);
            self.offer(policy, from, to, base.plus(cost), Some(step));
        }
    }
}

impl<L: Backtrack> Search<L> {
    /// Backtracking visits the last traversal first. In a bounded search the
    /// distance identifies which nondominated label was used at each state.
    fn path(&self, policy: &Policy<'_>) -> Result<Vec<(State, Step)>> {
        let mut state = State::Goal(0);
        let mut label = self.labels.label(Key::Exact(state), self.limit_mm);
        let mut steps = Vec::new();
        loop {
            let before = label.previous;
            // A search with a distance limit does not leap.
            let mm = label.cost.mm - label.span.map_or(0, |(_, a, b)| u64::from(a.abs_diff(b)));
            let prev = self.labels.label(self.key(policy, before), mm);
            if let Some(level) = label.leap.checked_sub(1) {
                let way = policy.expand_leap(usize::from(level), before, state)?;
                debug_assert_eq!(
                    way.iter().map(|(_, s)| s.weight).sum::<u64>(),
                    label.cost.weight - prev.cost.weight
                );
                steps.extend(way.into_iter().rev());
            } else if let Some((arc, start, end)) = label.span {
                steps.push((
                    before,
                    Step {
                        arc,
                        start,
                        end,
                        ms: label.cost.ms - prev.cost.ms,
                        weight: label.cost.weight - prev.cost.weight,
                        leap: 0,
                    },
                ));
            }
            if before == State::Start {
                return Ok(steps);
            }
            state = before;
            label = prev;
        }
    }

    fn result(
        &self,
        policy: &Policy<'_>,
        locations: [[f64; 2]; 2],
        settled: usize,
        explain: bool,
    ) -> Result<Route> {
        let trace = self
            .path(policy)?
            .into_iter()
            .rev()
            .map(|(before, step)| policy.traversal(before, step, explain))
            .collect();
        Ok(policy.describe(trace, locations, settled, State::Start))
    }
}

impl Policy<'_> {
    /// The steps along the roads that a leap stands for.
    fn expand_leap(&self, level: usize, from: State, to: State) -> Result<Vec<(State, Step)>> {
        let (State::Arrival(a, h, _, via), State::Arrival(b, k, ..)) = (from, to) else {
            bail!("a leap between places that are not on roads");
        };
        let ends = [(a, h), (b, k)].map(|(arc, history)| Crossing { arc, history });
        let way = self.retrace(level, ends[0], ends[1])?;
        let steps = way.windows(2).map(|pair| {
            let ((before, base), (after, total)) = (pair[0], pair[1]);
            let length = self.graph.segment(after.arc).length_mm;
            let reverse = after.arc.reverse();
            let step = Step {
                arc: after.arc,
                start: if reverse { length } else { 0 },
                end: if reverse { 0 } else { length },
                ms: total.ms - base.ms,
                weight: total.weight - base.weight,
                leap: 0,
            };
            let state = State::Arrival(before.arc, before.history, Phase::Public, via);
            (state, step)
        });
        Ok(steps.collect())
    }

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
            ferry: self.ferry(step.arc),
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
        let snaps = self.route_snaps(&[from, to], radius_m, connected, None)?;
        self.route_pair([snaps[0], snaps[1]], None, explain, cancel)
    }

    fn route_pair(
        &self,
        [a, b]: [Snap; 2],
        heading: Option<Heading>,
        explain: bool,
        cancel: &Cancel,
    ) -> Result<Route> {
        let mut route = self.search(
            a.position(self.graph),
            b.position(self.graph),
            [a.location, b.location],
            heading,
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
                .filter(|p| !p.retired())
                .map(|p| p.coord.position())
                .context("invalid vertex")
        };
        self.search(
            Position::Node(from),
            Position::Node(to),
            [location(from)?, location(to)?],
            None,
            explain,
            &self.cancel,
        )
    }

    fn search(
        &self,
        from: Position,
        to: Position,
        locations: [[f64; 2]; 2],
        heading: Option<Heading>,
        explain: bool,
        cancel: &Cancel,
    ) -> Result<Route> {
        let potential = Potential::new(self, to);
        let mut search = Search::new(RouteLabels::default(), potential);
        search.heading = heading;
        let (settled, found) = self.explore(&mut search, from, &Targets::One(to), cancel)?;
        if found == 0 {
            bail!(RouteError::NoPath)
        }
        search.result(self, locations, settled, explain)
    }

    /// Reuse the matrix snaps when the unrestricted optimum exceeded the budget.
    pub(super) fn bounded_route(&self, a: Snap, b: Snap, limit_mm: u64) -> Result<Option<Route>> {
        let to = b.position(self.graph);
        let mut search = Search::new(Bounded::default(), Potential::new(self, to));
        search.limit_mm = limit_mm;
        // The stored ways are the least-weight ones, and a shorter one may be needed.
        search.leaps = false;
        let (settled, found) = self.explore(
            &mut search,
            a.position(self.graph),
            &Targets::One(to),
            &self.cancel,
        )?;
        if found == 0 {
            return Ok(None);
        }
        let mut r = search.result(self, [a.location, b.location], settled, false)?;
        r.snaps = Some([a, b]);
        Ok(Some(r))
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
        targets: &Targets,
        cancel: &Cancel,
    ) -> Result<(usize, usize)> {
        let graph = self.graph;
        let places = targets.positions().chain(search.vias.iter().copied());
        let open = search.leaps.then(|| self.opened(places)).flatten();
        search.relax(self, State::Start, State::Start, Cost::default(), None)?;
        let mut claim = Claim::new(cancel);
        let mut settled = 0;
        let mut found = 0;
        while let Some(Reverse(Entry {
            estimate,
            ms,
            mm,
            weight,
            state,
        })) = search.queue.pop()
        {
            let cost = Cost { weight, ms, mm };
            if !search.labels.settle(search.key(self, state), state, cost) {
                continue;
            }
            if let State::Goal(_) = state {
                found += 1;
                if found == targets.len() {
                    break;
                }
                continue;
            }
            if let State::Arrival(_, _, _, via) = state
                && search.past_waypoint(usize::from(via), estimate)
            {
                continue;
            }
            settled += 1;
            if settled == 1 || settled % 4096 == 0 {
                if cancel.raised() {
                    bail!(RouteError::Cancelled);
                }
                let queue = search.queue.capacity() * size_of::<Reverse<Entry>>();
                if !claim.raise(queue + search.labels.bytes()) {
                    bail!(RouteError::SearchTooLarge);
                }
            }
            if let State::Arrival(arc, history, Phase::Public, via) = state
                && let Some(open) = &open
                && let Some(ways) = self.leap(open, arc, history)
            {
                search.leap(self, (state, via, cost), ways);
                continue;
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
            let arrived = via;
            while search.vias.get(usize::from(via)) == Some(&position) {
                via += 1;
            }
            if usize::from(via) == search.vias.len()
                && let Some(i) = targets.at(position)
            {
                search.relax(self, state, State::Goal(i), cost, None)?;
            }
            let candidates;
            let arcs = match position {
                Position::Node(v) => {
                    if (state != State::Start || search.arrival.is_some()) && !self.pass(v) {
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
                at_stop: (search.keep_direction && via != arrived)
                    || (state == State::Start && search.arrival.is_some()),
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
        targets: &Targets,
        visit: Visit,
        arc: ArcId,
    ) -> Result<()> {
        let Visit {
            state,
            position,
            cost,
            mut via,
            at_stop,
        } = visit;
        let graph = self.graph;
        let (incoming, metric, next, next_phase) = if at_stop {
            let Some(departure) = search.departure(self, visit, arc) else {
                return Ok(());
            };
            departure
        } else {
            let (incoming, history, phase) = state.approach();
            let Ok((metric, next, phase)) = self.transition(incoming, history, phase, arc) else {
                return Ok(());
            };
            (incoming, metric, next, phase)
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
        if state == State::Start
            && let Some(heading) = search.heading
            && !heading.permits(graph, arc, start)
        {
            return Ok(());
        }
        let travel = |end| {
            let (ms, weight) = self.step_cost(incoming, arc, &metric, (start, end), cost.ms)?;
            Some(Step {
                arc,
                start,
                end,
                ms,
                weight,
                leap: 0,
            })
        };
        // Staying on the same directed arc continues through an interior via,
        // even at a bend. Only the fallback may turn around at the snap itself.
        let mut station = start;
        let ahead = |a, b| if reverse { a >= b } else { a <= b };
        while let Some(&Position::Interior(id, end)) = search.vias.get(usize::from(via)) {
            if id != arc.segment() || !ahead(station, end) {
                break;
            }
            via += 1;
            station = end;
            if let Some(step) = travel(end) {
                if let Some(best) = &mut search.via_costs[usize::from(via) - 1] {
                    let slot = &mut best[usize::from(reverse)];
                    *slot = (*slot).min(cost.weight.saturating_add(step.weight));
                }
                if !search.keep_direction {
                    search.relax(
                        self,
                        state,
                        State::TurnBack(arc, next_phase, via),
                        cost,
                        Some(step),
                    )?;
                }
            }
        }
        if usize::from(via) == search.vias.len() {
            for (i, end) in targets.along(arc.segment()) {
                if end != start
                    && ahead(station, end)
                    && let Some(step) = travel(end)
                {
                    search.relax(self, state, State::Goal(i), cost, Some(step))?;
                }
            }
        }
        let end = if reverse { 0 } else { segment.length_mm };
        if let Some(step) = travel(end) {
            search.relax(
                self,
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
    at_stop: bool,
}
