//! Static fastest paths. A state includes the approach and any longer restriction history.
use super::{ArcId, Coord, Graph, Mode, Snap, Span, VertexId, spatial::Position};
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
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
enum State {
    Start,
    Arrival(ArcId, u32),
    Goal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Default)]
struct Cost {
    ms: u64,
    mm: u64,
}

#[derive(Debug, Clone, Copy)]
struct Step {
    arc: ArcId,
    start: u32,
    end: u32,
    ms: u64,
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

    fn result(&self, graph: &Graph, mode: Mode, locations: [[f64; 2]; 2], settled: usize) -> Route {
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
            geometry,
            trace,
            snaps: None,
            settled,
        }
    }
}

impl Graph {
    pub fn route(&self, from: Coord, to: Coord, mode: Mode, radius_m: f64) -> Result<Route> {
        let a = self
            .snap(from, mode, radius_m)
            .context("no snap at origin")?;
        let b = self
            .snap(to, mode, radius_m)
            .context("no snap at destination")?;
        self.between_snaps([a, b], mode)
    }

    /// Minimize combined snap distance within a shared weak component.
    pub fn route_connected(
        &self,
        from: Coord,
        to: Coord,
        mode: Mode,
        radius_m: f64,
    ) -> Result<Route> {
        self.between_snaps(self.connected_snaps(from, to, mode, radius_m)?, mode)
    }

    fn between_snaps(&self, [a, b]: [Snap; 2], mode: Mode) -> Result<Route> {
        let mut route = self.search(
            a.position(self),
            b.position(self),
            mode,
            [a.location, b.location],
        )?;
        route.snaps = Some([a, b]);
        Ok(route)
    }

    pub fn route_vertices(&self, from: VertexId, to: VertexId, mode: Mode) -> Result<Route> {
        let location = |v: VertexId| {
            self.vertices()
                .get(v.0 as usize)
                .map(|p| p.coord.position())
                .context("invalid vertex")
        };
        self.search(
            Position::Node(from),
            Position::Node(to),
            mode,
            [location(from)?, location(to)?],
        )
    }

    fn search(
        &self,
        from: Position,
        to: Position,
        mode: Mode,
        locations: [[f64; 2]; 2],
    ) -> Result<Route> {
        let mut search = Search::default();
        search.relax(State::Start, State::Start, Cost::default(), None)?;
        let mut settled = 0;
        while let Some(Reverse((cost, state))) = search.queue.pop() {
            if search.labels[&state].cost != cost {
                continue;
            }
            if state == State::Goal {
                return Ok(search.result(self, mode, locations, settled));
            }
            settled += 1;
            let (position, history) = match state {
                State::Start => (from, 0),
                State::Arrival(arc, history) => (
                    Position::Node(self.segment(arc).ends(arc.reverse()).1),
                    history,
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
                    if state != State::Start && self.vertices()[v.0 as usize].pass & mode.bit() == 0
                    {
                        continue;
                    }
                    self.outgoing(v)
                }
                Position::Interior(id, _) => {
                    candidates = [id.arc(false), id.arc(true)];
                    &candidates
                }
            };
            for &arc in arcs {
                let segment = self.segment(arc);
                let reverse = arc.reverse();
                let speed = segment.speeds[usize::from(reverse)][mode as usize];
                if speed == 0 {
                    continue;
                }
                let Some(next) = self.turns.step(history, arc, mode) else {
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
                // Difference of cumulative costs keeps partial traversals additive.
                let time =
                    |mm: u32| (u64::from(mm) * 36 + 5 * u64::from(speed)) / (10 * u64::from(speed));
                let travel = |end| {
                    Some(Step {
                        arc,
                        start,
                        end,
                        ms: time(start).abs_diff(time(end)),
                    })
                };
                if let Position::Interior(id, end) = to
                    && arc.segment() == id
                    && (if reverse { end < start } else { end > start })
                {
                    search.relax(state, State::Goal, cost, travel(end))?;
                }
                let end = if reverse { 0 } else { segment.length_mm };
                search.relax(state, State::Arrival(arc, next), cost, travel(end))?;
            }
        }
        bail!("no path for {mode:?}")
    }
}
