//! Through points constrain the search, then divide its winning path into display legs.
use super::{
    Cancel, Coord, Heading, Policy, Position, Potential, Route, RouteError, RouteLabels, Search,
    Snap, State, Step, Targets,
};
use anyhow::{Context, Result, ensure};

impl<L> Search<L> {
    /// The estimate includes a fixed lower bound for all legs after this via.
    /// Subtract it before comparing to the known cost of reaching the via.
    /// Only discard a strict loss against *every* usable direction. Ties can
    /// still improve duration, distance or the deterministic approach choice.
    pub(super) fn past_waypoint(&self, via: usize, estimate: u64) -> bool {
        let Some(&Some([a, b])) = self.via_costs.get(via) else {
            return false;
        };
        let tail = self.potential.as_ref().map_or(0, |p| p.tail(via));
        estimate.saturating_sub(tail) > a.max(b)
    }
}

impl Policy<'_> {
    /// Route through every point in order, retaining the approach, turn obligations,
    /// access phase and elapsed time. The first leg reports the whole search's work.
    pub fn route_through(
        &self,
        points: &[Coord],
        radius_m: f64,
        connected: bool,
        explain: bool,
        cancel: &Cancel,
    ) -> Result<Vec<Route>> {
        self.route_through_with_heading(points, radius_m, connected, explain, None, cancel)
    }

    /// Prefer a matching road at the origin and start within 90° of the supplied
    /// direction. Try continuing forward at vias before relaxing the origin.
    pub fn route_through_with_heading(
        &self,
        points: &[Coord],
        radius_m: f64,
        connected: bool,
        explain: bool,
        heading: Option<Heading>,
        cancel: &Cancel,
    ) -> Result<Vec<Route>> {
        ensure!(
            (2..=25).contains(&points.len()),
            "expected 2 to 25 locations"
        );
        let attempt = |heading| {
            let snaps = self.route_snaps(points, radius_m, connected, heading)?;
            if let &[a, b] = snaps.as_slice() {
                return Ok(vec![self.route_pair([a, b], heading, explain, cancel)?]);
            }
            match self.route_snapped(&snaps, heading, true, explain, cancel) {
                Err(e) if e.downcast_ref() == Some(&RouteError::NoPath) => {
                    self.route_snapped(&snaps, heading, false, explain, cancel)
                }
                result => result,
            }
        };
        // A better-aligned carriageway may itself lead nowhere. Reconsider
        // the snap too, without masking cancellation or resource limits.
        let result = attempt(heading);
        if heading.is_some()
            && let Err(error) = &result
            && error.downcast_ref() == Some(&RouteError::NoPath)
        {
            return attempt(None);
        }
        result
    }

    fn route_snapped(
        &self,
        snaps: &[Snap],
        heading: Option<Heading>,
        keep_direction: bool,
        explain: bool,
        cancel: &Cancel,
    ) -> Result<Vec<Route>> {
        let from = snaps[0].position(self.graph);
        let to = snaps[snaps.len() - 1].position(self.graph);
        let vias: Vec<_> = snaps[1..snaps.len() - 1]
            .iter()
            .map(|s| s.position(self.graph))
            .collect();
        let mut search = Search::new(RouteLabels::default(), Potential::through(self, to, &vias));
        search.heading = heading;
        search.keep_direction = keep_direction;
        search.via_costs = vias
            .iter()
            .map(|&v| match v {
                Position::Node(_) => None,
                Position::Interior(id, _) => self
                    .via_directions(id)
                    .map(|open| open.map(|allowed| if allowed { u64::MAX } else { 0 })),
            })
            .collect();
        search.vias = vias;
        let (settled, found) = self.explore(&mut search, from, &Targets::One(to), cancel)?;
        ensure!(found != 0, RouteError::NoPath);
        self.split_legs(search.path(self)?, snaps, settled, explain)
    }

    fn split_legs(
        &self,
        mut path: Vec<(State, Step)>,
        snaps: &[Snap],
        settled: usize,
        explain: bool,
    ) -> Result<Vec<Route>> {
        let mut legs = Vec::with_capacity(snaps.len() - 1);
        let mut elapsed = 0;
        // A waypoint can cut through a traversal. Price each prefix from the
        // original entry instant so rounding, waits and dismounts are paid once.
        let mut prefix: Option<Step> = None;
        for pair in snaps.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let initial = path.last().map_or(State::Start, |p| p.0);
            let mut trace = Vec::new();
            let mut at = a.position(self.graph);
            let target = b.position(self.graph);
            while at != target {
                let &(before, step) = path.last().context("missing traversal to waypoint")?;
                let start = prefix.map_or(step.start, |p| p.end);
                let mut part = step;
                if let Position::Interior(id, end) = target
                    && id == step.arc.segment()
                    && (start.min(step.end)..=start.max(step.end)).contains(&end)
                {
                    if end != step.end {
                        let (incoming, h, p) = before.approach();
                        let (metric, _, _) = self
                            .transition(incoming, h, p, step.arc)
                            .expect("routed movement");
                        let (ms, weight) = self
                            .step_cost(incoming, step.arc, &metric, (step.start, end), elapsed)
                            .context("closed routed traversal")?;
                        part = Step {
                            end,
                            ms,
                            weight,
                            ..step
                        };
                    }
                    at = target;
                } else {
                    at = Position::Node(self.graph.segment(step.arc).ends(step.arc.reverse()).1);
                }
                let previous = prefix.take();
                if part.end == step.end {
                    path.pop();
                    elapsed += step.ms;
                } else {
                    prefix = Some(part);
                }
                if let Some(prev) = previous {
                    part.start = start;
                    part.ms -= prev.ms;
                    part.weight -= prev.weight;
                }
                let mut t = self.traversal(before, part, explain);
                if previous.is_some()
                    && let Some(e) = &mut t.explanation
                {
                    e.delay_ms = 0;
                    e.penalty_ms = 0;
                    e.turn = None;
                }
                trace.push(t);
            }
            let work = if legs.is_empty() { settled } else { 0 };
            let mut leg = self.describe(trace, [a.location, b.location], work, initial);
            leg.snaps = Some([a, b]);
            legs.push(leg);
        }
        ensure!(path.is_empty(), "unused waypoints in route");
        Ok(legs)
    }
}
