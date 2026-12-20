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
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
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
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum RouteError {
    NoOriginSnap,
    NoDestinationSnap,
    NoPath,
    IncompleteCoverage,
    RebuildRequired,
    /// The search passed its deadline or was cancelled.
    Cancelled,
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
            Self::Cancelled => "search cancelled or past its deadline",
        })
    }
}
impl std::error::Error for RouteError {}

#[derive(Debug, Default, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Coverage {
    pub unresolved_classes: usize,
    pub unresolved_nodes: usize,
    pub unresolved_turns: usize,
    pub example_way: Option<i64>,
    pub example_node: Option<i64>,
    pub example_relation: Option<i64>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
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
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Explanation {
    #[cfg_attr(feature = "openapi", schema(value_type = std::collections::BTreeMap<String, String>))]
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
    /// Base weight factor of the mode, in `profile::SCALE` units.
    bias: u64,
}

/// The mode's base weight factor in `profile::SCALE` units. A bike prefers its own
/// infrastructure: riding in mixed traffic weighs more per second, so a cycleway wins over
/// a somewhat shorter road. Never below 1, so A* stays admissible.
fn bias(mode: Mode, facts: &Facts) -> u64 {
    let factor = if mode == Mode::Walk {
        walk_bias(facts)
    } else if mode != Mode::Bike || facts.get("bicycle").is_some_and(|v| v == "designated") {
        1.
    } else {
        match profile::facility(facts) {
            "cycleway" | "track" => 1.,
            "lane" => 1.1,
            _ => match facts.get("highway").map_or("", String::as_str) {
                "path" | "footway" | "pedestrian" | "living_street" | "track" => 1.1,
                "residential" | "unclassified" | "service" | "road" => 1.2,
                _ => 1.4,
            },
        }
    };
    (factor * profile::SCALE as f64).round() as u64
}

/// A pedestrian keeps to sidewalks and footways: a road whose sidewalk is mapped as its
/// own way (`sidewalk=separate`, `foot=use_sidepath`) weighs much more, so the route
/// takes that way and only crosses or briefly follows the road where nothing else
/// connects. A road with its sidewalk on the way's tags is walked on that sidewalk.
fn walk_bias(facts: &Facts) -> f64 {
    let highway = facts.get("highway").map_or("", String::as_str);
    if matches!(
        highway,
        "footway" | "pedestrian" | "path" | "steps" | "corridor" | "living_street" | "track"
    ) {
        return 1.;
    }
    if facts.get("foot").is_some_and(|v| v == "use_sidepath") {
        return 2.;
    }
    let sides: Vec<&str> = [
        "sidewalk",
        "sidewalk:both",
        "sidewalk:left",
        "sidewalk:right",
    ]
    .iter()
    .filter_map(|k| facts.get(*k).map(String::as_str))
    .collect();
    let minor = matches!(highway, "residential" | "unclassified" | "service" | "road");
    if sides
        .iter()
        .any(|v| matches!(*v, "both" | "left" | "right" | "yes"))
    {
        1.
    } else if sides.contains(&"separate") {
        1.6
    } else if sides.iter().any(|v| matches!(*v, "no" | "none")) {
        if minor { 1.2 } else { 1.5 }
    } else if minor {
        1.1
    } else {
        1.3
    }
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
    pub(super) prediction: Option<Arc<crate::predict::Prediction>>,
    push: Option<PushTable>,
    top_speed: OnceLock<u8>,
    /// Use A* towards the target for single routes. Matrices always run Dijkstra.
    pub(super) accelerate: bool,
    pub(super) cancel: Cancel,
}

/// Stops a search at a deadline or when a shared flag is raised, checked every few
/// thousand settled states.
#[derive(Debug, Clone, Default)]
pub struct Cancel {
    pub deadline: Option<std::time::Instant>,
    pub flag: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl Cancel {
    pub(super) fn raised(&self) -> bool {
        self.deadline
            .is_some_and(|d| std::time::Instant::now() >= d)
            || self
                .flag
                .as_ref()
                .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed))
    }
}

/// Where a bike may be pushed: walking pace per class and direction, 0 where not allowed.
#[derive(Debug)]
struct PushTable {
    classes: Vec<[u8; 2]>,
    speed: u8,
    dismount_ms: u64,
}

/// Pushing follows pedestrian access, except where a road explicitly bans bicycles.
/// Steps without a ramp are slower: the bike is carried.
fn push_speed(facts: &Facts, speed: u8) -> u8 {
    let highway = facts.get("highway").map_or("", String::as_str);
    let walkway = matches!(
        highway,
        "footway" | "pedestrian" | "path" | "steps" | "sidewalk" | "corridor" | "living_street"
    );
    if facts.get("bicycle").is_some_and(|v| v == "no") && !walkway {
        return 0;
    }
    if highway == "steps" {
        let ramp = ["ramp:bicycle", "ramp", "ramp:stroller"]
            .iter()
            .any(|k| facts.get(*k).is_some_and(|v| v == "yes"));
        return if ramp { speed.min(3) } else { 1 };
    }
    speed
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
                bias: bias(mode, facts),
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
        let push = profile.push.map(|p| self.push_table(p, &snapshot));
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
            prediction: None,
            push,
            top_speed: OnceLock::new(),
            accelerate: true,
            cancel: Cancel::default(),
        })
    }

    fn push_table(&self, p: crate::Push, snapshot: &crate::condition::Snapshot) -> PushTable {
        PushTable {
            classes: self
                .data
                .classes
                .iter()
                .map(|(facts, _)| {
                    let walk = Tags(&access::pairs(facts)).resolve(Mode::Walk, snapshot, false);
                    let speed = push_speed(facts, p.speed_kph);
                    [0, 1].map(|d| {
                        if walk.unresolved[d] || walk.speed[d] == 0 {
                            0
                        } else {
                            speed
                        }
                    })
                })
                .collect(),
            speed: p.speed_kph,
            dismount_ms: u64::from(p.dismount_ms),
        }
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
        debug_assert!(
            self.prediction.is_none(),
            "live data of a prediction comes from its timeline"
        );
        // Closures change connectivity, so never share the mode's component cache.
        self.private_components = Some(OnceLock::new());
        self.live = Some(live);
        self
    }

    /// Search for the earliest arrival at the prediction's departure time. Live data then
    /// comes from the prediction's timeline, so it must not also be attached as a snapshot.
    pub fn with_prediction(mut self, prediction: Arc<crate::predict::Prediction>) -> Result<Self> {
        anyhow::ensure!(
            self.live.is_none(),
            "a time-dependent query takes live data from its prediction"
        );
        anyhow::ensure!(
            prediction.mode() == self.mode,
            "prediction built for another mode"
        );
        self.private_components = Some(OnceLock::new());
        self.prediction = Some(prediction);
        Ok(self)
    }

    pub fn prediction(&self) -> Option<&crate::predict::Prediction> {
        self.prediction.as_deref()
    }

    /// Choose plain Dijkstra (`false`) or A* (`true`, the default) for single routes.
    #[must_use]
    pub fn with_acceleration(mut self, on: bool) -> Self {
        self.accelerate = on;
        self
    }

    /// Give up with [`RouteError::Cancelled`] at a deadline or when the flag is raised.
    #[must_use]
    pub fn with_cancel(mut self, cancel: Cancel) -> Self {
        self.cancel = cancel;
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
        if self.pushable(id.arc(false)).is_some() || self.pushable(id.arc(true)).is_some() {
            return true;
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

    /// Bounds for an admissible A* potential: millimetres per millisecond at the fastest
    /// possible speed, and the smallest weight per millisecond.
    pub(super) fn search_bounds(&self) -> (f64, f64) {
        let top = *self.top_speed.get_or_init(|| {
            let classes = self
                .classes
                .iter()
                .map(|c| c.access.speed[0].max(c.access.speed[1]));
            let unclassified = self
                .graph
                .segments()
                .iter()
                .filter(|s| s.class == 0)
                .map(|s| s.speeds[0][self.mode as usize].max(s.speeds[1][self.mode as usize]));
            let push = self.push.as_ref().map(|p| p.speed);
            classes
                .chain(unclassified)
                .chain(push)
                .max()
                .unwrap_or(1)
                .max(1)
        });
        let (speed, weight) = self.program.bounds();
        // km/h to mm per ms.
        (f64::from(top) * speed / 3.6, weight)
    }

    /// Walking pace for pushing a bike along `arc`, if the profile allows it there.
    fn pushable(&self, arc: ArcId) -> Option<u8> {
        let push = self.push.as_ref()?;
        let s = self.graph.segment(arc);
        let dir = usize::from(arc.reverse());
        let speed = if s.class == 0 {
            if s.speeds[dir][Mode::Walk as usize] == 0 {
                0
            } else {
                push.speed
            }
        } else {
            push.classes[s.class as usize - 1][dir]
        };
        (speed != 0).then_some(speed)
    }

    /// The bike is pushed along `arc`: riding is not allowed there, walking is.
    pub(super) fn pushes(&self, arc: ArcId) -> bool {
        if self.push.is_none() {
            return false;
        }
        let s = self.graph.segment(arc);
        let dir = usize::from(arc.reverse());
        let ride = if s.class == 0 {
            s.speeds[dir][self.mode as usize]
        } else {
            let class = &self.classes[s.class as usize - 1];
            if class.access.unresolved[dir] {
                0
            } else {
                class.access.speed[dir]
            }
        };
        ride == 0 && self.pushable(arc).is_some()
    }

    /// Whether this mode may take `arc` after `incoming`, ignoring turn restrictions.
    pub(crate) fn usable(&self, incoming: Option<ArcId>, arc: ArcId) -> bool {
        self.movement(incoming, arc).is_ok()
    }

    fn movement(&self, incoming: Option<ArcId>, arc: ArcId) -> Result<Movement, Denied> {
        let s = self.graph.segment(arc);
        let dir = usize::from(arc.reverse());
        let (base, destination, mask, bias) = if s.class == 0 {
            (
                s.speeds[dir][self.mode as usize],
                false,
                self.unknown_mask,
                profile::SCALE,
            )
        } else {
            let class = &self.classes[s.class as usize - 1];
            if class.access.unresolved[dir] {
                return Err(Denied::Unresolved);
            }
            (
                class.access.speed[dir],
                class.access.destination[dir],
                class.mask,
                class.bias,
            )
        };
        if self.live.as_ref().is_some_and(|l| l.closed(arc, self.mode)) {
            return Err(Denied::Closed);
        }
        if base == 0 {
            let speed = self.pushable(arc).ok_or(Denied::Access)?;
            // Dismounting costs once per pushed stretch.
            let continued = incoming.is_some_and(|p| self.pushes(p));
            return Ok(Movement {
                metric: Metric {
                    speed: u64::from(speed) * profile::SCALE,
                    weight: profile::SCALE,
                    delay: 0,
                    penalty: if continued {
                        0
                    } else {
                        self.push.as_ref().map_or(0, |p| p.dismount_ms)
                    },
                },
                destination: false,
                base: speed,
                mask: 0,
            });
        }
        let mask = mask | self.program.dynamic(self.graph, incoming, arc);
        let mut metric = self
            .program
            .apply(mask, base)
            .ok_or(Denied::Profile(mask))?;
        metric.weight = profile::multiply(metric.weight, bias);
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
