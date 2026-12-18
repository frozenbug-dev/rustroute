//! Snapshot least-weight paths. A state includes the approach and any longer restriction history.
use super::{
    ArcId, Coord, Explanation, Graph, Mode, Policy, RouteError, Snap, Span, VertexId,
    policy::Phase, spatial::Position,
};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
};

#[derive(Debug, Serialize)]
pub struct Route {
    pub mode: Mode,
    pub distance_mm: u64,
    pub duration_ms: u64,
    pub weight: u64,
    pub geometry: Vec<[f64; 2]>,
    pub trace: Vec<Traversal>,
    pub snaps: Option<[Snap; 2]>,
    pub settled: usize,
}

#[derive(Debug, Serialize)]
pub struct Traversal {
    pub arc: ArcId,
    pub span: Span,
    pub reverse: bool,
    pub start_mm: u32,
    pub end_mm: u32,
    pub duration_ms: u64,
    pub weight: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<Box<Explanation>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
enum State {
    Start,
    Arrival(ArcId, u32, Phase),
    Goal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Default)]
struct Cost {
    weight: u64,
    ms: u64,
    mm: u64,
}

#[derive(Debug, Clone, Copy)]
struct Step {
    arc: ArcId,
    start: u32,
    end: u32,
    ms: u64,
    weight: u64,
}

#[derive(Debug)]
struct Label {
    cost: Cost,
    previous: State,
    step: Option<Step>,
}

#[derive(Default)]
struct Search {
    queue: BinaryHeap<Reverse<(Cost, State)>>,
    labels: HashMap<State, Label>,
}

impl Search {
    fn relax(&mut self, from: State, to: State, base: Cost, step: Option<Step>) -> Result<()> {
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
        if self.labels.get(&to).is_none_or(|old| cost < old.cost) {
            self.labels.insert(
                to,
                Label {
                    cost,
                    previous: from,
                    step,
                },
            );
            self.queue.push(Reverse((cost, to)));
        }
        Ok(())
    }

    fn result(
        &self,
        policy: &Policy<'_>,
        locations: [[f64; 2]; 2],
        settled: usize,
        explain: bool,
    ) -> Route {
        let graph = policy.graph;
        let mode = policy.mode;
        let cost = self.labels[&State::Goal].cost;
        let mut state = State::Goal;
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
            }
        }
        geometry.push(locations[1]);
        Route {
            mode,
            distance_mm: cost.mm,
            duration_ms: cost.ms,
            weight: cost.weight,
            geometry,
            trace,
            snaps: None,
            settled,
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
        )
    }

    fn search(
        &self,
        from: Position,
        to: Position,
        locations: [[f64; 2]; 2],
        explain: bool,
    ) -> Result<Route> {
        let mut search = Search::default();
        search.relax(State::Start, State::Start, Cost::default(), None)?;
        let mut settled = 0;
        while let Some(Reverse((cost, state))) = search.queue.pop() {
            if search.labels[&state].cost != cost {
                continue;
            }
            if state == State::Goal {
                return Ok(search.result(self, locations, settled, explain));
            }
            settled += 1;
            let (position, history, phase, incoming) = match state {
                State::Start => (from, 0, Phase::Origin, None),
                State::Arrival(arc, history, phase) => (
                    Position::Node(self.graph.segment(arc).ends(arc.reverse()).1),
                    history,
                    phase,
                    Some(arc),
                ),
                State::Goal => unreachable!(),
            };
            if position == to {
                search.relax(state, State::Goal, cost, None)?;
                continue;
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
                    let (ms, weight) = metric.cost(start, end);
                    Some(Step {
                        arc,
                        start,
                        end,
                        ms,
                        weight,
                    })
                };
                if let Position::Interior(id, end) = to
                    && arc.segment() == id
                    && (if reverse { end < start } else { end > start })
                {
                    search.relax(state, State::Goal, cost, travel(end))?;
                }
                let end = if reverse { 0 } else { segment.length_mm };
                search.relax(
                    state,
                    State::Arrival(arc, next, next_phase),
                    cost,
                    travel(end),
                )?;
            }
        }
        bail!(RouteError::NoPath)
    }
}
