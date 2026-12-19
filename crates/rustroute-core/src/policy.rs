//! A query pins one mode, profile and set of contextual OSM permissions.
use crate::{
    ArcId, Graph, Mode, Profile, SegmentId, TripContext, VertexId,
    access::{self, Access, Facts, Tags},
    live::Live,
    profile::{self, Metric, Program, Turn},
    turns::Turns,
};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
};

// A destination-only network may be traversed as a contiguous prefix and/or
// suffix. Once a trip re-enters it from a public road it must finish there.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Origin,
    Public,
    Destination,
}
impl Phase {
    fn advance(self, restricted: bool) -> Option<Self> {
        match (self, restricted) {
            (Self::Origin, true) => Some(Self::Origin),
            (Self::Destination, false) => None,
            (_, false) => Some(Self::Public),
            (_, true) => Some(Self::Destination),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteError {
    NoOriginSnap,
    NoDestinationSnap,
    NoPath,
    IncompleteCoverage,
    RebuildRequired,
}
impl std::fmt::Display for RouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoOriginSnap => "no snap at origin",
            Self::NoDestinationSnap => "no snap at destination",
            Self::NoPath => "no path between locations",
            Self::IncompleteCoverage => {
                "incomplete graph or unresolved condition under strict routing"
            }
            Self::RebuildRequired => "rebuild the graph from its PBF to use policies",
        })
    }
}
impl std::error::Error for RouteError {}

#[derive(Debug, Default, Serialize)]
pub struct Coverage {
    pub unresolved_classes: usize,
    pub unresolved_nodes: usize,
    pub unresolved_turns: usize,
    pub example_way: Option<i64>,
    pub example_node: Option<i64>,
    pub example_relation: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct Rejection {
    pub arc: ArcId,
    pub way: i64,
    pub reason: &'static str,
    pub rules: Vec<String>,
}

#[derive(Debug)]
pub(super) enum Denied {
    Access,
    Unresolved,
    Restriction,
    Destination,
    Profile(u64),
    Closed,
}

impl Denied {
    fn reason(&self) -> &'static str {
        match self {
            Self::Access => "access",
            Self::Unresolved => "unresolved_condition",
            Self::Restriction => "turn_restriction",
            Self::Destination => "destination_only",
            Self::Profile(_) => "profile",
            Self::Closed => "live_closure",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Explanation {
    pub facts: Facts,
    pub turn: Option<Turn>,
    pub rules: Vec<String>,
    pub rejected: Vec<Rejection>,
    pub destination_only: bool,
    pub base_kph: u8,
    pub speed_kph: f64,
    pub weight_factor: f64,
    pub delay_ms: u64,
    pub penalty_ms: u64,
    /// Live observations that changed this traversal.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub live: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wet: bool,
}

#[derive(Debug)]
struct Class {
    access: Access,
    mask: u64,
}

#[derive(Debug)]
pub struct Policy<'g> {
    pub(super) graph: &'g Graph,
    pub(super) mode: Mode,
    // A non-default access policy must never populate the shared mode cache.
    pub(super) private_components: Option<OnceLock<Vec<u32>>>,
    classes: Vec<Class>,
    unknown_mask: u64,
    program: Program,
    nodes: HashMap<i64, bool>,
    turns: Option<Turns>,
    coverage: Coverage,
    live: Option<Arc<Live>>,
}

#[derive(Debug)]
struct Movement {
    pub metric: Metric,
    pub destination: bool,
    base: u8,
    mask: u64,
}

impl Graph {
    /// Resolve class predicates and schedules once. A policy can be reused for several trips.
    pub fn policy(&self, profile: &Profile, context: &TripContext) -> Result<Policy<'_>> {
        let program = profile.program()?;
        let snapshot = context.snapshot()?;
        let mode = profile.base;
        let built_in = profile.built_in()
            && context.instant.is_none()
            && context.wet.is_none()
            && context.purpose == crate::Purpose::General;
        ensure!(!self.data.legacy || built_in, RouteError::RebuildRequired);
        let mut coverage = Coverage::default();
        let mut classes = Vec::with_capacity(self.data.classes.len());
        for (facts, _) in &self.data.classes {
            let access = Tags(&access::pairs(facts)).resolve(mode, &snapshot, false);
            coverage.unresolved_classes += usize::from(access.unresolved.contains(&true));
            classes.push(Class {
                access,
                mask: program.class(facts),
            });
        }
        if coverage.unresolved_classes > 0 {
            coverage.example_way = self
                .segments()
                .iter()
                .find(|s| {
                    s.class > 0
                        && classes[s.class as usize - 1]
                            .access
                            .unresolved
                            .contains(&true)
                })
                .map(|s| s.span.way);
        }
        let mut nodes = HashMap::new();
        for (&node, facts) in &self.data.nodes {
            let access = Tags(&access::pairs(facts)).resolve(mode, &snapshot, true);
            if access.unresolved[0] {
                coverage.unresolved_nodes += 1;
                coverage.example_node.get_or_insert(node);
            }
            nodes.insert(node, access.speed[0] != 0);
        }
        let mut inactive = Vec::new();
        for (i, r) in self.rules.iter().enumerate() {
            if r.modes & mode.bit() != 0
                && let Some(condition) = &r.condition
            {
                match condition.active(&snapshot) {
                    Ok(false) => inactive.push(i),
                    Ok(true) => (),
                    Err(()) => {
                        // Keep the restriction active if the schedule is uncertain.
                        coverage.unresolved_turns += 1;
                        coverage.example_relation.get_or_insert(r.relation);
                    }
                }
            }
        }
        let d = self.diagnostics();
        if context.strict {
            ensure!(
                d.missing_refs == 0
                    && d.unresolved_restrictions == 0
                    && d.unsupported_restrictions == 0
                    && (!self.data.legacy || d.conditional_objects == 0)
                    && coverage.unresolved_classes == 0
                    && coverage.unresolved_nodes == 0
                    && coverage.unresolved_turns == 0,
                RouteError::IncompleteCoverage
            );
        }
        let turns = if inactive.is_empty() {
            None
        } else {
            let active = self
                .rules
                .iter()
                .enumerate()
                .filter(|(i, _)| inactive.binary_search(i).is_err())
                .map(|(_, r)| r);
            Some(Turns::compile(self, active)?)
        };
        Ok(Policy {
            graph: self,
            mode,
            classes,
            unknown_mask: program.class(&Facts::new()),
            program,
            nodes,
            turns,
            private_components: (!built_in).then(OnceLock::new),
            coverage,
            live: None,
        })
    }

    pub(super) fn default_policy(&self, mode: Mode) -> Policy<'_> {
        self.policy(&Profile::new(mode), &TripContext::default())
            .expect("valid default profile")
    }
}

impl Policy<'_> {
    pub fn coverage(&self) -> &Coverage {
        &self.coverage
    }

    /// Evaluate every movement against a pinned live snapshot compiled for this graph.
    #[must_use]
    pub fn with_live(mut self, live: Arc<Live>) -> Self {
        // Closures change connectivity, so never share the mode's component cache.
        self.private_components = Some(OnceLock::new());
        self.live = Some(live);
        self
    }

    pub fn live(&self) -> Option<&Live> {
        self.live.as_deref()
    }

    pub(super) fn pass(&self, id: VertexId) -> bool {
        let v = self.graph.vertices()[id.0 as usize];
        v.pass & self.mode.bit() != 0 || self.nodes.get(&v.node).copied().unwrap_or(false)
    }

    fn turns(&self) -> &Turns {
        self.turns.as_ref().unwrap_or(&self.graph.turns)
    }

    pub(super) fn eligible(&self, id: SegmentId) -> bool {
        if let Some(live) = &self.live
            && live.closed(id.arc(false), self.mode)
            && live.closed(id.arc(true), self.mode)
        {
            return false;
        }
        // Preferences, caps and delays cannot change whether a point is snappable.
        if !self.program.has_bans {
            let segment = &self.graph.segments()[id.0 as usize];
            return if segment.class == 0 {
                segment.speeds.iter().any(|d| d[self.mode as usize] != 0)
            } else {
                self.classes[segment.class as usize - 1].access.speed != [0, 0]
            };
        }
        self.movement(None, id.arc(false)).is_ok() || self.movement(None, id.arc(true)).is_ok()
    }

    fn movement(&self, incoming: Option<ArcId>, arc: ArcId) -> Result<Movement, Denied> {
        let s = self.graph.segment(arc);
        let dir = usize::from(arc.reverse());
        let (base, destination, mask) = if s.class == 0 {
            (s.speeds[dir][self.mode as usize], false, self.unknown_mask)
        } else {
            let class = &self.classes[s.class as usize - 1];
            if class.access.unresolved[dir] {
                return Err(Denied::Unresolved);
            }
            (
                class.access.speed[dir],
                class.access.destination[dir],
                class.mask,
            )
        };
        if base == 0 {
            return Err(Denied::Access);
        }
        if self.live.as_ref().is_some_and(|l| l.closed(arc, self.mode)) {
            return Err(Denied::Closed);
        }
        let mask = mask | self.program.dynamic(self.graph, incoming, arc);
        let mut metric = self
            .program
            .apply(mask, base)
            .ok_or(Denied::Profile(mask))?;
        if let Some(live) = &self.live {
            metric.speed = live.speed(self.graph, arc, self.mode, metric.speed).max(1);
            if let Some(prev) = incoming
                && let Some(turn) = live.turn(prev, arc, self.mode)
            {
                metric.delay += turn.map_err(|()| Denied::Closed)?;
            }
        }
        Ok(Movement {
            metric,
            destination,
            base,
            mask,
        })
    }

    pub(super) fn transition(
        &self,
        incoming: Option<ArcId>,
        history: u32,
        phase: Phase,
        arc: ArcId,
    ) -> Result<(Metric, u32, Phase), Denied> {
        let next = self
            .turns()
            .step(history, arc, self.mode)
            .ok_or(Denied::Restriction)?;
        let movement = self.movement(incoming, arc)?;
        let next_phase = phase
            .advance(movement.destination)
            .ok_or(Denied::Destination)?;
        Ok((movement.metric, next, next_phase))
    }

    pub(super) fn explain(
        &self,
        incoming: Option<ArcId>,
        history: u32,
        phase: Phase,
        arc: ArcId,
        start: u32,
    ) -> Explanation {
        let movement = self.movement(incoming, arc).expect("routed movement");
        // Replay only junctions along the chosen path, without keeping an exploration log.
        let s = self.graph.segment(arc);
        let mut rejected = Vec::new();
        if start == if arc.reverse() { s.length_mm } else { 0 } {
            for &candidate in self.graph.outgoing(s.ends(arc.reverse()).0) {
                if let Err(denial) = self.transition(incoming, history, phase, candidate) {
                    rejected.push(Rejection {
                        arc: candidate,
                        way: self.graph.segment(candidate).span.way,
                        reason: denial.reason(),
                        rules: match denial {
                            Denied::Profile(mask) => self.program.bans(mask),
                            _ => vec![],
                        },
                    });
                }
            }
        }
        let metric = movement.metric;
        Explanation {
            facts: self.graph.facts(arc.segment()).cloned().unwrap_or_default(),
            turn: incoming.and_then(|prev| profile::turn(self.graph, prev, arc)),
            rules: self.program.ids(movement.mask),
            rejected,
            destination_only: movement.destination,
            base_kph: movement.base,
            speed_kph: metric.speed as f64 / profile::SCALE as f64,
            weight_factor: metric.weight as f64 / profile::SCALE as f64,
            delay_ms: metric.delay,
            penalty_ms: metric.penalty,
            live: self
                .live
                .as_ref()
                .map(|l| l.sources(arc).to_vec())
                .unwrap_or_default(),
            wet: self.live.as_ref().is_some_and(|l| l.is_wet(arc.segment())),
        }
    }
}
