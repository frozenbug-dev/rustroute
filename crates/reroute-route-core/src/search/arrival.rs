//! Keep the incoming movement when leaving a via or an ordered matrix stop.
use super::{
    Approach, ArcId, Cancel, Cost, Key, Labels, Lean, Phase, Policy, Position, Potential, Search,
    State, Step, Targets, VertexId, Visit,
};
use crate::profile::{Metric, turn_degrees};
use anyhow::Result;

/// The last movement into the first target of a matrix search. A junction
/// stores its actual arrival state. Inside a road, the last partial traversal
/// ends directly at the goal, so we retain its arc and the state before entry.
#[derive(Clone, Copy, Debug)]
pub(super) struct Arrival {
    pub(super) before: State,
    pub(super) partial: Option<ArcId>,
}

/// Only the approach search needs a predecessor. Ordinary matrix expansion
/// can discard it for every label, including the goals.
struct ApproachLabels<'a> {
    costs: &'a mut Lean,
    arrival: Option<Arrival>,
}

impl Labels for ApproachLabels<'_> {
    fn offer(&mut self, key: Key, cost: Cost, before: State, step: Option<Step>) -> bool {
        let improved = self.costs.offer(key, cost, before, step);
        if improved && key == Key::Exact(State::Goal(0)) {
            self.arrival = Some(Arrival {
                before,
                partial: step.map(|s| s.arc),
            });
        }
        improved
    }

    fn settle(&mut self, key: Key, state: State, cost: Cost) -> bool {
        self.costs.settle(key, state, cost)
    }

    fn bytes(&self) -> usize {
        self.costs.bytes()
    }
}

impl<L> Search<L> {
    pub(super) fn departure(
        &self,
        policy: &Policy<'_>,
        visit: Visit,
        arc: ArcId,
    ) -> Option<(Approach, Metric, u32, Phase)> {
        let mut state = visit.state;
        if state == State::Start
            && let Some(arrival) = self.arrival
        {
            state = arrival.before;
            if let Some(prev) = arrival.partial {
                if self.keep_direction && arc != prev {
                    return None;
                }
                let (incoming, history, phase) = state.approach();
                let (mut metric, next, phase) =
                    policy.transition(incoming, history, phase, prev).ok()?;
                if arc == prev {
                    // Continuing the same traversal must not pay for entry or
                    // advance a turn restriction a second time.
                    metric.delay = 0;
                    metric.penalty = 0;
                    return Some((Approach::Start, metric, next, phase));
                }
                state = State::TurnBack(prev, phase, 0);
            }
        }
        let (incoming, history, phase) = state.approach();
        let (metric, next, phase) = policy.transition(incoming, history, phase, arc).ok()?;
        if self.keep_direction
            && let Approach::Junction(prev) = incoming
            && turn_degrees(policy.graph, prev, arc).is_some_and(|angle| angle.abs() > 90.)
            && let Position::Node(v) = visit.position
            && (visit.state == State::Start || policy.has_forward_movement(v))
        {
            return None;
        }
        Some((incoming, metric, next, phase))
    }
}

impl Policy<'_> {
    /// If *every* approach requires turning back (e.g. at a dead end), allow
    /// that turn locally. Exhausting the graph first would also needlessly
    /// relax the direction at other vias. One-way arrivals may be absent from
    /// the outgoing list, so inspect the roads touching this junction.
    fn has_forward_movement(&self, v: VertexId) -> bool {
        let graph = self.graph;
        let point = graph.vertices()[v.0 as usize].coord;
        let (x, y) = (point.lon(), point.lat());
        let mut possible = false;
        graph.index().visit(graph, [x, y, x, y], |id| {
            let segment = &graph.segments()[id.0 as usize];
            for reverse in [false, true] {
                if possible || segment.ends(reverse).1 != v {
                    continue;
                }
                let prev = id.arc(reverse);
                if let Ok((_, history, phase)) =
                    self.transition(Approach::Start, 0, Phase::Origin, prev)
                {
                    possible = graph.outgoing(v).iter().any(|&arc| {
                        turn_degrees(graph, prev, arc).is_none_or(|a| a.abs() <= 90.)
                            && self
                                .transition(Approach::Junction(prev), history, phase, arc)
                                .is_ok()
                    });
                }
            }
        });
        possible
    }

    /// Reuse a worker's labels for the approach and the onward searches. Only
    /// the last movement of the approach is needed, never the full geometry.
    pub(crate) fn costs<'s>(
        &self,
        scratch: &'s mut Lean,
        (previous, from): (Option<Position>, Position),
        targets: &Targets,
        cancel: &Cancel,
    ) -> Result<&'s [Option<Cost>]> {
        if targets.len() == 0 {
            return Ok(&[]);
        }
        let arrival = if let Some(previous) = previous {
            scratch.reset(1);
            let labels = ApproachLabels {
                costs: scratch,
                arrival: None,
            };
            let mut approach = Search::new(labels, Potential::new(self, from));
            self.explore(&mut approach, previous, &Targets::One(from), cancel)?;
            let Some(arrival) = approach.labels.arrival else {
                scratch.reset(targets.len());
                return Ok(&scratch.goals);
            };
            Some(arrival)
        } else {
            None
        };
        let row = |scratch: &mut Lean, keep_direction| -> Result<usize> {
            scratch.reset(targets.len());
            let mut search = Search::new(std::mem::take(scratch), None);
            search.arrival = arrival;
            search.keep_direction = keep_direction;
            let result = self.explore(&mut search, from, targets, cancel);
            *scratch = search.labels;
            result.map(|(_, found)| found)
        };
        if row(scratch, arrival.is_some())? < targets.len() && arrival.is_some() {
            // The fallback is per destination. An unreachable column must
            // never undo the forward departure chosen for another column.
            let forward = std::mem::take(&mut scratch.goals);
            row(scratch, false)?;
            for (goal, preferred) in scratch.goals.iter_mut().zip(forward) {
                if preferred.is_some() {
                    *goal = preferred;
                }
            }
        }
        Ok(&scratch.goals)
    }
}
