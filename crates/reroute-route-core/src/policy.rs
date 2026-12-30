//! A query pins one mode, profile and set of contextual OSM permissions.
use crate::{
    ArcId, Graph, Mode, Profile, SegmentId, TripContext, VertexId,
    access::{self, Access, Facts, FactsRef, Tags},
    live::Live,
    profile::{self, Metric, Program, Turn},
    table::Table,
    turn_angle,
    turns::Turns,
};
use anyhow::{Result, ensure};
use rayon::prelude::*;
use serde::Serialize;
use std::{
    borrow::Cow,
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
    /// The searches running at this moment need more memory than they may use.
    SearchTooLarge,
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
            Self::SearchTooLarge => "the search looks at too many roads for the memory allowed",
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

/// Raise this when code changes what a built-in policy allows or costs in a way that
/// [`Graph::default_rules`] does not see, such as how turns are told apart.
const RULES: u32 = 1;

/// Weight added when a car turns back on the same road at a junction or dead end. A
/// preference, not a delay: OSRM's car profile uses the same 20 s.
const U_TURN_PENALTY_MS: u64 = 20_000;

/// Average wait of a car at a traffic light, counting the times it is green. Main roads have
/// the most lights and also the most green, so a longer wait sends cars round them through
/// side streets.
const LIGHT_MS: u64 = 8_000;
/// A light this soon after another belongs to the same junction, usually the far side of a
/// dual carriageway, and is crossed on the same green.
const SAME_LIGHT_MM: u32 = 70_000;
/// Stopping at a stop sign, looking and setting off again.
const STOP_MS: u64 = 8_000;
/// Slowing down for a right turn.
const RIGHT_TURN_MS: u64 = 3_000;
/// Slowing down for a left turn and giving way to oncoming traffic, or turning back.
const LEFT_TURN_MS: u64 = 6_000;
/// Bends below 45 degrees are not turns. In 1/128 turns.
const TURN_ANGLE: i32 = 16;
/// From 150 degrees either way, a turn back. In 1/128 turns.
const SHARP_ANGLE: i32 = 54;

#[derive(Debug)]
pub(super) enum Denied {
    Access,
    Unresolved,
    Restriction,
    Destination,
    Profile(u64),
    Closed,
    UTurn,
}

impl Denied {
    fn reason(&self) -> &'static str {
        match self {
            Self::Access => "access",
            Self::Unresolved => "unresolved_condition",
            Self::Restriction => "turn_restriction",
            Self::Destination => "destination_only",
            Self::UTurn => "u_turn",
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

#[derive(Debug, Clone, Copy)]
pub(crate) struct Class {
    access: Access,
    pushes: [bool; 2],
    mask: u64,
    /// Base weight factor of the mode, in `profile::SCALE` units.
    bias: u64,
    /// How long one waits for it, if it is a ferry.
    ferry_wait_ms: Option<u32>,
}

/// The mode's base weight factor in `profile::SCALE` units. A bike prefers its own
/// infrastructure: riding in mixed traffic weighs more per second, so a cycleway wins over
/// a somewhat shorter road. Never below 1, so A* stays admissible.
fn bias(mode: Mode, facts: FactsRef<'_>) -> u64 {
    let factor = if facts.get("route").is_some() {
        Tags(&access::pairs(facts)).ferry_bias(mode)
    } else if mode == Mode::Walk {
        walk_bias(facts)
    } else if mode == Mode::Car {
        car_bias(facts)
    } else if mode != Mode::Bike || facts.get("bicycle").is_some_and(|v| v == "designated") {
        1.
    } else {
        match profile::facility(facts) {
            "cycleway" | "track" => 1.,
            "lane" => 1.1,
            _ => match facts.get("highway").unwrap_or_default() {
                "path" | "footway" | "pedestrian" | "living_street" | "track" => 1.1,
                "residential" | "unclassified" | "service" | "road" => 1.2,
                _ => 1.4,
            },
        }
    };
    (factor * profile::SCALE as f64).round() as u64
}

/// Weight factors for a car by [`Tags::roughness`], on top of the slower speed.
const ROUGH_CAR_FACTOR: [f64; 4] = [1., 1.5, 2., 3.];

/// Weight factor for a car on a tertiary road. In town every road has the same limit, so by
/// time alone a side street without lights beats the main road beside it. Drivers stay on the
/// main road unless leaving it saves real time.
const TERTIARY_CAR_FACTOR: f64 = 1.2;
/// Weight factor for a car on residential streets and other roads that only serve what is on
/// them. Above [`TERTIARY_CAR_FACTOR`], so that a trip leaves them by the nearest bigger road.
const LOCAL_CAR_FACTOR: f64 = 1.3;

/// A car keeps to main roads, so each second on a smaller road weighs a little more. It
/// also keeps off tracks and unpaved roads wherever a paved road serves: each second on a
/// track weighs 5 (2 on a paved or `grade1` track), and each second on a rough road up to 3,
/// on top of the factor for its class.
/// They stay usable, so a trip can still start or end on one, or use one when nothing else
/// connects.
fn car_bias(facts: FactsRef<'_>) -> f64 {
    let tags = Tags(&access::pairs(facts));
    let rough = ROUGH_CAR_FACTOR[tags.roughness()];
    let class = match tags.get("highway") {
        Some("tertiary" | "tertiary_link") => TERTIARY_CAR_FACTOR,
        Some("residential" | "unclassified" | "road" | "living_street" | "service" | "track") => {
            LOCAL_CAR_FACTOR
        }
        _ => 1.,
    };
    if tags.get("highway") != Some("track") {
        return rough * class;
    }
    let paved = tags.get("tracktype") == Some("grade1")
        || tags.get("surface").is_some_and(|s| {
            s.starts_with("concrete")
                || matches!(
                    s,
                    "asphalt" | "paved" | "paving_stones" | "sett" | "cobblestone"
                )
        });
    rough.max(if paved { 2. } else { 5. }) * class
}

/// Weight factor for a pedestrian on a road whose sidewalk is mapped as its own way.
const SEPARATE_WALK_FACTOR: f64 = 1.6;

/// A pedestrian keeps to sidewalks and footways: a road whose sidewalk is mapped as its
/// own way (`sidewalk=separate`, `foot=use_sidepath`) weighs much more, so the route
/// takes that way and only crosses or briefly follows the road where nothing else
/// connects. A road with its sidewalk on the way's tags is walked on that sidewalk.
fn walk_bias(facts: FactsRef<'_>) -> f64 {
    let highway = facts.get("highway").unwrap_or_default();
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
    .filter_map(|k| facts.get(k))
    .collect();
    let minor = matches!(highway, "residential" | "unclassified" | "service" | "road");
    if sides
        .iter()
        .any(|v| matches!(*v, "both" | "left" | "right" | "yes"))
    {
        1.
    } else if sides.contains(&"separate") {
        SEPARATE_WALK_FACTOR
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
    pub(super) private_components: Option<OnceLock<Table<u32>>>,
    classes: Cow<'g, [Class]>,
    unknown_mask: u64,
    program: Program,
    // Whether this mode may pass, by the number of a barrier's tags. Zero stands for no tags.
    barriers: Vec<bool>,
    turns: Option<Turns>,
    coverage: Coverage,
    live: Option<Arc<Live>>,
    pub(super) prediction: Option<Arc<crate::predict::Prediction>>,
    push: Option<crate::Push>,
    /// Built from nothing but the built-in rules, which the ways through cells are priced with.
    built_in: bool,
    /// Cells where live data changes those prices.
    pub(super) changed: Option<Arc<crate::cells::Open>>,
    /// Use A* towards the target for single routes, and the ways through cells for all.
    pub(super) accelerate: bool,
    pub(super) cancel: Cancel,
}

/// Stops a search at a deadline or when a shared flag is raised, checked every few
/// thousand settled states.
#[derive(Debug, Clone, Default)]
pub struct Cancel {
    pub deadline: Option<std::time::Instant>,
    pub flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Shared by every search that has to fit in it.
    pub memory: Option<Arc<SearchMemory>>,
}

/// Memory for the roads that running searches have looked at. A place that cannot be reached
/// makes a search look at a whole continent, and many of those at once would not fit.
#[derive(Debug)]
pub struct SearchMemory {
    limit: usize,
    used: std::sync::atomic::AtomicUsize,
}

impl SearchMemory {
    pub fn new(limit_bytes: usize) -> Self {
        Self {
            limit: limit_bytes,
            used: 0.into(),
        }
    }
}

/// What one search has claimed of a [`SearchMemory`]. Given back when it ends.
pub(super) struct Claim<'a> {
    memory: Option<&'a SearchMemory>,
    bytes: usize,
}

impl<'a> Claim<'a> {
    pub(super) fn new(cancel: &'a Cancel) -> Self {
        Self {
            memory: cancel.memory.as_deref(),
            bytes: 0,
        }
    }

    /// Raise the claim to `bytes`. Returns whether all searches together still fit.
    pub(super) fn raise(&mut self, bytes: usize) -> bool {
        let Some(memory) = self.memory else {
            return true;
        };
        let more = bytes.saturating_sub(self.bytes);
        self.bytes += more;
        let before = memory
            .used
            .fetch_add(more, std::sync::atomic::Ordering::Relaxed);
        before + more <= memory.limit
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if let Some(memory) = self.memory {
            memory
                .used
                .fetch_sub(self.bytes, std::sync::atomic::Ordering::Relaxed);
        }
    }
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

/// Pushing follows pedestrian access, except where a road explicitly bans bicycles.
/// Steps without a ramp are slower: the bike is carried.
fn push_speed(facts: FactsRef<'_>, speed: u8) -> u8 {
    let highway = facts.get("highway").unwrap_or_default();
    let walkway = matches!(
        highway,
        "footway" | "pedestrian" | "path" | "steps" | "sidewalk" | "corridor" | "living_street"
    );
    // Not on a ferry either: its crew decides whether it takes bikes.
    if facts.get("route").is_some() || facts.get("bicycle").is_some_and(|v| v == "no") && !walkway {
        return 0;
    }
    if highway == "steps" {
        let ramp = ["ramp:bicycle", "ramp", "ramp:stroller"]
            .iter()
            .any(|k| facts.get(k).is_some_and(|v| v == "yes"));
        return if ramp { speed.min(3) } else { 1 };
    }
    speed
}

/// Resolve ride and push together so snaps, search and explanations agree on
/// the effective speed and access in each direction.
fn class_access(
    facts: FactsRef<'_>,
    profile: &Profile,
    snapshot: &crate::condition::Snapshot,
) -> (Access, [bool; 2]) {
    let pairs = access::pairs(facts);
    let tags = Tags(&pairs);
    let mut access = tags.resolve(profile.base, snapshot, false);
    let mut pushes = [false; 2];
    if let Some(p) = profile.push
        && access.speed.contains(&0)
    {
        let speed = push_speed(facts, p.speed_kph);
        let walk = tags.resolve(Mode::Walk, snapshot, false);
        for (dir, pushing) in pushes.iter_mut().enumerate() {
            if access.speed[dir] != 0 || access.unresolved[dir] || speed == 0 {
                continue;
            }
            access.unresolved[dir] = walk.unresolved[dir];
            if walk.speed[dir] != 0 {
                access.speed[dir] = speed;
                access.destination[dir] = walk.destination[dir];
                *pushing = true;
            }
        }
    }
    (access, pushes)
}

/// Profile turn rules apply to any reversal. Live turn observations refer to
/// a specific junction, which a rider turning back mid-segment never reaches.
#[derive(Clone, Copy)]
pub(super) enum Approach {
    Start,
    Junction(ArcId),
    TurnBack(ArcId),
}

impl Approach {
    fn incoming(self) -> Option<ArcId> {
        match self {
            Self::Start => None,
            Self::Junction(a) | Self::TurnBack(a) => Some(a),
        }
    }

    pub(super) fn junction(self) -> Option<ArcId> {
        match self {
            Self::Junction(a) => Some(a),
            Self::Start | Self::TurnBack(_) => None,
        }
    }
}

#[derive(Debug)]
struct Movement {
    pub metric: Metric,
    pub destination: bool,
    base: u8,
    mask: u64,
}

impl Class {
    fn resolve(
        facts: FactsRef<'_>,
        profile: &Profile,
        snapshot: &crate::condition::Snapshot,
    ) -> Self {
        let (access, pushes) = class_access(facts, profile, snapshot);
        Self {
            access,
            pushes,
            mask: 0,
            bias: bias(profile.base, facts),
            ferry_wait_ms: Tags(&access::pairs(facts)).ferry_wait_ms(),
        }
    }
}

impl Graph {
    /// Whether the end of `arc` has this control, `access::LIGHT` or `access::STOP`, for
    /// traffic arriving on it.
    fn faces(&self, arc: ArcId, control: [u8; 2]) -> bool {
        let head = self.segment(arc).ends(arc.reverse()).1;
        self.vertices()[head.0 as usize].pass & control[usize::from(arc.reverse())] != 0
    }

    /// The arcs ending at a light that a car meets within [`SAME_LIGHT_MM`] of another one,
    /// sorted. Side roads often join between the two, so this follows the roads on from every
    /// light over as many arcs as it takes. Done once on open: the graph keeps no incoming
    /// arcs, so a query cannot look back along a one-way road.
    pub(super) fn find_repeated_lights(&self) -> Vec<ArcId> {
        let mut arcs: Vec<ArcId> = (0..self.segments().len() as u32)
            .into_par_iter()
            .flat_map_iter(|i| [false, true].map(|reverse| SegmentId(i).arc(reverse)))
            .filter(|&arc| self.drivable(arc) && self.faces(arc, access::LIGHT))
            .flat_map_iter(|arc| self.next_lights(arc))
            .collect();
        arcs.par_sort_unstable();
        arcs.dedup();
        arcs
    }

    /// A changed road can be anywhere between two lights. Include the first
    /// light downstream on both sides of the edit, even if the road itself
    /// ends at an unlit junction. Unchanged lights keep their sorted slots.
    pub(super) fn updated_lights(&self, old: &Graph, changed: &[usize]) -> Vec<ArcId> {
        let mut targets = Vec::new();
        for &i in changed {
            for reverse in [false, true] {
                let arc = SegmentId(i as u32).arc(reverse);
                targets.push(arc);
                for graph in [old, self] {
                    if graph.segments().get(i).is_some_and(|s| !s.retired()) && graph.drivable(arc)
                    {
                        targets.extend(graph.next_lights(arc));
                    }
                }
            }
        }
        targets.sort_unstable();
        targets.dedup();
        let mut retained = &old.repeated_lights[..];
        let mut updated = Vec::with_capacity(retained.len());
        for target in targets {
            let n = retained.partition_point(|&arc| arc < target);
            updated.extend_from_slice(&retained[..n]);
            retained = &retained[n..];
            if retained.first() == Some(&target) {
                retained = &retained[1..];
            }
            if !self.segment(target).retired()
                && self.drivable(target)
                && self.faces(target, access::LIGHT)
                && self.has_previous_light(target)
            {
                updated.push(target);
            }
        }
        updated.extend_from_slice(retained);
        updated
    }

    /// Search incoming roads, including one-way arrivals. The distance
    /// between the signals includes the target arc and excludes the arc
    /// arriving at the earlier signal, just as in `next_lights`.
    fn has_previous_light(&self, target: ArcId) -> bool {
        let mut reached: Vec<(ArcId, u32)> = Vec::new();
        let mut open = vec![(target, 0u32)];
        while let Some((arc, distance)) = open.pop() {
            let segment = self.segment(arc);
            let distance = segment.length_mm.saturating_add(distance);
            if distance > SAME_LIGHT_MM {
                continue;
            }
            let tail = segment.ends(arc.reverse()).0;
            for id in self.incident(tail) {
                if id == arc.segment() {
                    continue;
                }
                for reverse in [false, true] {
                    let prev = id.arc(reverse);
                    if self.segment(prev).ends(reverse).1 != tail || !self.drivable(prev) {
                        continue;
                    }
                    if self.faces(prev, access::LIGHT) {
                        return true;
                    }
                    match reached.iter_mut().find(|(a, _)| *a == prev) {
                        Some((_, best)) if *best <= distance => continue,
                        Some((_, best)) => *best = distance,
                        None => reached.push((prev, distance)),
                    }
                    open.push((prev, distance));
                }
            }
        }
        false
    }

    /// The arcs ending at the first light on each way on from the light at the end of `light`,
    /// within [`SAME_LIGHT_MM`].
    fn next_lights(&self, light: ArcId) -> Vec<ArcId> {
        let mut found = vec![];
        // Shortest distance in mm from the light to the end of each arc reached. An arc is
        // followed again only when reached by a shorter way, so loops end.
        let mut reached: Vec<(ArcId, u32)> = vec![];
        let mut open = vec![(light, 0)];
        while let Some((prev, distance)) = open.pop() {
            let head = self.segment(prev).ends(prev.reverse()).1;
            for &arc in self.outgoing(head) {
                let distance = self.segment(arc).length_mm.saturating_add(distance);
                if arc.segment() == prev.segment()
                    || distance > SAME_LIGHT_MM
                    || !self.drivable(arc)
                {
                    continue;
                }
                match reached.iter_mut().find(|(a, _)| *a == arc) {
                    Some((_, best)) if *best <= distance => continue,
                    Some((_, best)) => *best = distance,
                    None => reached.push((arc, distance)),
                }
                if self.faces(arc, access::LIGHT) {
                    found.push(arc);
                } else {
                    open.push((arc, distance));
                }
            }
        }
        found
    }

    /// Whether this is a road that takes some effort to cross on foot: any public road for
    /// cars bigger than a service road.
    pub(super) fn carriageway(&self, id: SegmentId) -> bool {
        self.facts(id)
            .and_then(|f| f.get("highway"))
            .is_some_and(|h| {
                matches!(
                    h.trim_end_matches("_link"),
                    "motorway"
                        | "trunk"
                        | "primary"
                        | "secondary"
                        | "tertiary"
                        | "unclassified"
                        | "residential"
                        | "road"
                        | "busway"
                )
            })
    }

    /// Whether some car could use this arc, whatever the trip.
    fn drivable(&self, arc: ArcId) -> bool {
        self.segment(arc).speeds[usize::from(arc.reverse())][Mode::Car as usize] != 0
    }

    /// What the built-in policies are made of. A graph file keeps results that depend on it,
    /// such as which roads are connected, and they are only used while it is the same.
    pub(super) fn default_rules(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        hash.update(RULES.to_le_bytes());
        for n in [
            U_TURN_PENALTY_MS,
            LIGHT_MS,
            u64::from(SAME_LIGHT_MM),
            STOP_MS,
        ] {
            hash.update(n.to_le_bytes());
        }
        for n in [
            RIGHT_TURN_MS,
            LEFT_TURN_MS,
            TURN_ANGLE as u64,
            SHARP_ANGLE as u64,
        ] {
            hash.update(n.to_le_bytes());
        }
        let snapshot = crate::condition::Snapshot::default();
        for mode in access::MODES {
            for class in self.default_classes(mode) {
                let a = class.access;
                for d in 0..2 {
                    let flags = [a.destination[d], a.unresolved[d], class.pushes[d]].map(u8::from);
                    hash.update([a.speed[d], a.limit[d]]);
                    hash.update(flags);
                }
                hash.update(class.bias.to_le_bytes());
                if let Some(wait) = class.ferry_wait_ms {
                    hash.update(wait.to_le_bytes());
                }
            }
            for facts in self.data.barriers.iter() {
                let access = Tags(&access::pairs(facts)).resolve(mode, &snapshot, true);
                hash.update([access.speed[0]]);
            }
        }
        hash.finalize().into()
    }

    /// Resolve the built-in rules of all modes at once, on all cores. `default_classes` cannot do
    /// that when it is first asked: a worker waiting for its own lock would never finish.
    pub(super) fn resolve_defaults(&self) {
        for mode in access::MODES {
            let snapshot = crate::condition::Snapshot::default();
            let default = Profile::new(mode);
            let classes = self
                .groups
                .par_iter()
                .map(|g| Class::resolve(self.group_facts(g), &default, &snapshot))
                .collect();
            // Keeps what is there if a query was faster, which is the same.
            let _ = self.defaults[mode as usize].set(classes);
        }
    }

    /// Every group of road classes under the built-in rules of `mode`, resolved once.
    fn default_classes(&self, mode: Mode) -> &[Class] {
        self.defaults[mode as usize].get_or_init(|| {
            let snapshot = crate::condition::Snapshot::default();
            let default = Profile::new(mode);
            self.groups
                .iter()
                .map(|g| Class::resolve(self.group_facts(g), &default, &snapshot))
                .collect()
        })
    }

    fn group_facts(&self, group: &crate::policy_groups::Group) -> FactsRef<'_> {
        self.data
            .classes
            .get(group.representative)
            .expect("class of a group")
    }

    /// Resolve default access once per mode. A different trip context only
    /// affects schedules and delivery access. Profile predicates stay private.
    fn policy_classes(
        &self,
        profile: &Profile,
        snapshot: &crate::condition::Snapshot,
        default_context: bool,
        program: &Program,
    ) -> Cow<'_, [Class]> {
        let default = Profile::new(profile.base);
        let facts = |i: usize| self.group_facts(&self.groups[i]);
        let base = (profile.push == default.push).then(|| self.default_classes(profile.base));
        if let Some(classes) = base
            && default_context
            && !program.has_class_tests()
        {
            return Cow::Borrowed(classes);
        }
        let classes = self
            .groups
            .iter()
            .enumerate()
            .map(|(i, group)| {
                let mut class = if let Some(classes) = base
                    && (default_context || group.contextual == 0)
                {
                    classes[i]
                } else {
                    Class::resolve(facts(i), profile, snapshot)
                };
                class.mask = program.class(facts(i));
                class
            })
            .collect();
        Cow::Owned(classes)
    }

    /// Resolve class predicates and schedules once. A policy can be reused for several trips.
    pub fn policy(&self, profile: &Profile, context: &TripContext) -> Result<Policy<'_>> {
        let program = profile.program()?;
        let snapshot = context.snapshot()?;
        let mode = profile.base;
        let default_context = context.instant.is_none()
            && context.wet.is_none()
            && context.purpose == crate::Purpose::General;
        ensure!(
            !self.legacy() || (default_context && profile.built_in()),
            RouteError::RebuildRequired
        );
        // Cost-only rules and a change of pushing pace cannot remove a road.
        let shared_access =
            default_context && !program.has_bans && (mode != Mode::Bike || profile.push.is_some());
        let mut coverage = Coverage::default();
        let classes = self.policy_classes(profile, &snapshot, default_context, &program);
        let mut first = i64::MAX;
        for (group, class) in self.groups.iter().zip(classes.iter()) {
            if class.access.unresolved.contains(&true) {
                coverage.unresolved_classes += group.count as usize;
                first = first.min(group.first_way);
            }
        }
        coverage.example_way = (first != i64::MAX).then_some(first);
        let mut barriers = vec![false];
        for (facts, used) in self.data.barriers.iter().zip(self.barrier_use.iter()) {
            let access = Tags(&access::pairs(facts)).resolve(mode, &snapshot, true);
            if access.unresolved[0] {
                coverage.unresolved_nodes += used.nodes as usize;
                let first = coverage.example_node.unwrap_or(i64::MAX);
                coverage.example_node = Some(first.min(used.first_node));
            }
            barriers.push(access.speed[0] != 0);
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
                    && (!self.legacy() || d.conditional_objects == 0)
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
            Some(Turns::compile(active)?)
        };
        Ok(Policy {
            graph: self,
            mode,
            classes,
            unknown_mask: program.class(Facts::new().view()),
            program,
            barriers,
            turns,
            private_components: (!shared_access).then(OnceLock::new),
            coverage,
            live: None,
            prediction: None,
            push: profile.push,
            built_in: default_context && profile.built_in(),
            changed: None,
            accelerate: true,
            cancel: Cancel::default(),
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
        debug_assert!(
            self.prediction.is_none(),
            "live data of a prediction comes from its timeline"
        );
        // A replacement snapshot must also invalidate any previous private cache.
        if self.private_components.is_some() || live.closed_arcs(self.mode).next().is_some() {
            self.private_components = Some(OnceLock::new());
        }
        self.changed = self
            .leaps()
            .then(|| Arc::new(self.changed_cells(live.changed_arcs(self.graph))));
        self.live = Some(live);
        self
    }

    /// Whether searches may leap over whole cells instead of following their roads.
    pub(super) fn leaps(&self) -> bool {
        self.accelerate && self.built_in && self.prediction.is_none()
    }

    /// The turn restrictions that can be under way on each arc.
    pub(super) fn histories(&self) -> std::collections::HashMap<ArcId, Vec<u32>> {
        self.turns().histories()
    }

    /// Whether this mode may use an arc on any trip, not only one that ends beside it.
    pub(super) fn public(&self, arc: ArcId) -> bool {
        self.movement(Approach::Start, arc)
            .is_ok_and(|m| !m.destination)
    }

    /// Whether either direction is open only to trips that start or end there.
    pub(super) fn destination_only(&self, id: SegmentId) -> bool {
        [false, true].into_iter().any(|reverse| {
            self.movement(Approach::Start, id.arc(reverse))
                .is_ok_and(|m| m.destination)
        })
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

    /// Choose plain Dijkstra over every road (`false`), or A* and leaps over whole cells
    /// (`true`, the default). Costs are the same.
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

    /// A car may not turn back where the road simply continues, such as where OSM splits
    /// a street into two ways or a tram line crosses it: nobody turns round in the middle
    /// of a street, and it would let a route dodge a turn restriction at the junction
    /// before. Turning back at a real junction or a dead end is allowed but penalised.
    /// Walkers and cyclists turn round anywhere.
    fn u_turn(&self, arc: ArcId) -> Result<u64, Denied> {
        if self.mode != Mode::Car {
            return Ok(0);
        }
        let s = self.graph.segment(arc);
        let tail = s.ends(arc.reverse()).0;
        let exits = self
            .graph
            .outgoing(tail)
            .iter()
            .filter(|&&c| c.segment() != arc.segment() && self.usable(None, c))
            .count();
        if exits == 1 {
            Err(Denied::UTurn)
        } else {
            Ok(U_TURN_PENALTY_MS)
        }
    }

    /// Time a car loses between `prev` and `arc`: a light or stop sign at the end of `prev`,
    /// and the turn itself. Depends on nothing else, so matrices and routes agree.
    fn junction_delay(&self, prev: ArcId, arc: ArcId) -> u64 {
        if self.mode != Mode::Car {
            return 0;
        }
        let from = self.graph.segment(prev);
        let angle = turn_angle(from, prev.reverse(), self.graph.segment(arc), arc.reverse());
        let turn = match angle {
            TURN_ANGLE..SHARP_ANGLE => RIGHT_TURN_MS,
            _ if angle.abs() >= TURN_ANGLE => LEFT_TURN_MS,
            _ => 0,
        };
        let control = if self.graph.faces(prev, access::LIGHT) {
            let repeated = self.graph.repeated_lights.binary_search(&prev).is_ok();
            if repeated { 0 } else { LIGHT_MS }
        } else if self.graph.faces(prev, access::STOP) {
            STOP_MS
        } else {
            0
        };
        turn + control
    }

    /// How long one waits for the ferry this arc is part of. `None` for a road.
    fn ferry_wait_ms(&self, arc: ArcId) -> Option<u32> {
        let group = self.graph.segment(arc).group as usize;
        self.classes[group.checked_sub(1)?].ferry_wait_ms
    }

    pub(super) fn ferry(&self, arc: ArcId) -> bool {
        self.ferry_wait_ms(arc).is_some()
    }

    /// The wait before this arc, if it is a ferry that leaves a port with it. Charged by where
    /// the arc starts and not by how one gets there, so that a search need not remember it.
    /// Staying on board while the ship calls at a port costs a wait too.
    fn boarding(&self, arc: ArcId) -> u64 {
        let Some(wait) = self.ferry_wait_ms(arc) else {
            return 0;
        };
        let tail = self.graph.segment(arc).ends(arc.reverse()).0;
        let leaving = self.graph.outgoing(tail);
        // Where lines only meet or part at sea there are several ways on and no road. With a
        // single way on, a one-way lane leads onto the ship.
        let port = leaving.len() == 1 || leaving.iter().any(|&other| !self.ferry(other));
        if port { u64::from(wait) } else { 0 }
    }

    /// With no active restriction prefix, two arrivals at a vertex have the same legal
    /// continuations at the same cost. Not for a car, whose turns take time.
    pub(super) fn merge_arrivals(&self) -> bool {
        self.mode != Mode::Car && self.turns_are_free()
    }

    /// Whether no profile rule, live effect or departure time makes the cost of a road
    /// itself depend on the road before it.
    fn turns_are_free(&self) -> bool {
        self.program.turns == [0; 4]
            && self.prediction.is_none()
            && self
                .live
                .as_ref()
                .is_none_or(|live| !live.has_turn_effects())
    }

    pub(super) fn pass(&self, id: VertexId) -> bool {
        let v = &self.graph.vertices()[id.0 as usize];
        v.pass & self.mode.bit() != 0 || self.barriers[v.barrier() as usize]
    }

    pub(super) fn turns(&self) -> &Turns {
        self.turns.as_ref().unwrap_or(&self.graph.turns)
    }

    /// After crossing a public waypoint in a given direction, future costs
    /// are independent of its approach unless a longer restriction can span it.
    pub(super) fn via_directions(&self, id: SegmentId) -> Option<[bool; 2]> {
        if !self.turns_are_free() || self.turns().via(id) {
            return None;
        }
        let mut open = [false; 2];
        for (d, flag) in open.iter_mut().enumerate() {
            if let Ok(m) = self.movement(Approach::Start, id.arc(d == 1)) {
                if m.destination {
                    return None;
                }
                *flag = true;
            }
        }
        Some(open)
    }

    pub(super) fn eligible(&self, id: SegmentId) -> bool {
        let segment = &self.graph.segments()[id.0 as usize];
        if self.program.has_bans {
            return [false, true].into_iter().any(|rev| {
                let arc = id.arc(rev);
                self.prediction.as_ref().is_none_or(|p| !p.closed(arc, 0)) && self.usable(None, arc)
            });
        }
        let speeds = if segment.group == 0 {
            [false, true].map(|rev| self.unclassified(id.arc(rev)).0)
        } else {
            self.classes[segment.group as usize - 1].access.speed
        };
        // A closure and a one-way rule can each remove a different direction.
        speeds.into_iter().enumerate().any(|(dir, speed)| {
            let arc = id.arc(dir == 1);
            speed != 0
                && !self.closed(arc)
                && self.prediction.as_ref().is_none_or(|p| !p.closed(arc, 0))
        })
    }

    /// Whether a trip can start along this way in either direction.
    pub(super) fn both_ways(&self, id: SegmentId) -> bool {
        [false, true]
            .into_iter()
            .all(|reverse| self.usable(None, id.arc(reverse)))
    }

    /// Whether this is a walk and the road's sidewalk is mapped as its own way.
    pub(super) fn has_separate_sidewalk(&self, id: SegmentId) -> bool {
        let group = self.graph.segments()[id.0 as usize].group as usize;
        self.mode == Mode::Walk
            && group.checked_sub(1).is_some_and(|c| {
                self.classes[c].bias >= (SEPARATE_WALK_FACTOR * profile::SCALE as f64) as u64
            })
    }

    fn closed(&self, arc: ArcId) -> bool {
        self.live.as_ref().is_some_and(|l| l.closed(arc, self.mode))
    }

    /// Departure-time queries always minimise time. A discounted snapshot weight can
    /// round to zero even on long segments, so use Dijkstra for those profiles.
    pub(super) fn time_bound_applies(&self) -> bool {
        self.accelerate && (self.prediction.is_some() || !self.program.discounts_weight())
    }

    /// Legacy graphs and synthetic segments have speed rows but no class.
    fn unclassified(&self, arc: ArcId) -> (u8, bool) {
        let speeds = self.graph.segment(arc).speeds[usize::from(arc.reverse())];
        let base = speeds[self.mode as usize];
        if base == 0
            && speeds[Mode::Walk as usize] != 0
            && let Some(p) = self.push
        {
            (p.speed_kph, true)
        } else {
            (base, false)
        }
    }

    pub(super) fn pushes(&self, arc: ArcId) -> bool {
        let s = self.graph.segment(arc);
        if s.group == 0 {
            self.unclassified(arc).1
        } else {
            self.classes[s.group as usize - 1].pushes[usize::from(arc.reverse())]
        }
    }

    /// The posted limit in km/h, for a car only. `None` where the tags give none, and on
    /// legacy graphs, which keep no tags.
    pub(super) fn posted_limit(&self, arc: ArcId) -> Option<u8> {
        let group = self.graph.segment(arc).group as usize;
        let class = &self.classes[group.checked_sub(1)?];
        let limit = class.access.limit[usize::from(arc.reverse())];
        (limit != 0).then_some(limit)
    }

    /// Whether this mode may take `arc` after `incoming`, ignoring turn restrictions.
    pub(crate) fn usable(&self, incoming: Option<ArcId>, arc: ArcId) -> bool {
        self.movement(incoming.map_or(Approach::Start, Approach::Junction), arc)
            .is_ok()
    }

    fn movement(&self, approach: Approach, arc: ArcId) -> Result<Movement, Denied> {
        let incoming = approach.incoming();
        let s = self.graph.segment(arc);
        let dir = usize::from(arc.reverse());
        let (base, destination, pushing, mask, bias) = if s.group == 0 {
            let (base, pushing) = self.unclassified(arc);
            (base, false, pushing, self.unknown_mask, profile::SCALE)
        } else {
            let class = &self.classes[s.group as usize - 1];
            if class.access.unresolved[dir] {
                return Err(Denied::Unresolved);
            }
            (
                class.access.speed[dir],
                class.access.destination[dir],
                class.pushes[dir],
                class.mask,
                class.bias,
            )
        };
        if self.closed(arc) {
            return Err(Denied::Closed);
        }
        if base == 0 {
            return Err(Denied::Access);
        }
        let u_turn = match approach.junction() {
            Some(prev) if prev.segment() == arc.segment() && prev != arc => self.u_turn(arc)?,
            _ => 0,
        };
        let mask = mask | self.program.dynamic(self.graph, incoming, arc);
        let mut metric = self
            .program
            .apply(mask, base)
            .ok_or(Denied::Profile(mask))?;
        metric.penalty += u_turn;
        if let Some(prev) = approach.junction() {
            metric.delay += self.junction_delay(prev, arc);
        }
        metric.delay += self.boarding(arc);
        if pushing {
            if !incoming.is_some_and(|p| self.pushes(p)) {
                metric.penalty += self.push.map_or(0, |p| u64::from(p.dismount_ms));
            }
        } else if metric.weight == profile::SCALE {
            metric.weight = bias;
        } else if bias != profile::SCALE {
            metric.weight = profile::multiply(metric.weight, bias);
        }
        if let Some(live) = &self.live {
            metric.speed = live.speed(self.graph, arc, self.mode, metric.speed).max(1);
            if let Some(prev) = approach.junction()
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
        approach: Approach,
        history: u32,
        phase: Phase,
        arc: ArcId,
    ) -> Result<(Metric, u32, Phase), Denied> {
        // The vast majority of roads cannot start a restriction. An active
        // prefix must always be checked, even on an otherwise ordinary road.
        let next = if history == 0 && !self.graph.segment(arc).starts_restriction(arc.reverse()) {
            0
        } else {
            self.turns()
                .step(history, arc, self.mode)
                .ok_or(Denied::Restriction)?
        };
        let movement = self.movement(approach, arc)?;
        let next_phase = phase
            .advance(movement.destination)
            .ok_or(Denied::Destination)?;
        Ok((movement.metric, next, next_phase))
    }

    pub(super) fn explain(
        &self,
        approach: Approach,
        history: u32,
        phase: Phase,
        arc: ArcId,
        start: u32,
    ) -> Explanation {
        let movement = self.movement(approach, arc).expect("routed movement");
        // Replay only junctions along the chosen path, without keeping an exploration log.
        let s = self.graph.segment(arc);
        let mut rejected = Vec::new();
        if start == if arc.reverse() { s.length_mm } else { 0 } {
            for &candidate in self.graph.outgoing(s.ends(arc.reverse()).0) {
                if let Err(denial) = self.transition(approach, history, phase, candidate) {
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
            facts: self
                .graph
                .facts(arc.segment())
                .map(FactsRef::to_owned)
                .unwrap_or_default(),
            turn: approach
                .incoming()
                .and_then(|prev| profile::turn(self.graph, prev, arc)),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ALL, Coord, GraphBuilder, Segment, Span};
    use bytemuck::Zeroable;

    // One-way roads in travel order. Store the segment in increasing node
    // order to exercise both directions. A zero length retires that slot.
    fn signals(lights: &[(usize, usize)], roads: &[(usize, usize, u32)]) -> Graph {
        let mut builder = GraphBuilder::default();
        let mut controls = [ALL; 8];
        for &(node, direction) in lights {
            controls[node] |= access::LIGHT[direction];
        }
        let vertices: Vec<_> = controls
            .into_iter()
            .enumerate()
            .map(|(i, pass)| {
                builder
                    .vertex(
                        i as i64,
                        Coord {
                            lat_e7: 0,
                            lon_e7: i as i32 * 1000,
                        },
                        pass,
                    )
                    .unwrap()
            })
            .collect();
        for (i, &(from, to, length_mm)) in roads.iter().enumerate() {
            let mut speeds = [[0; 3]; 2];
            speeds[usize::from(from > to)] = [30; 3];
            builder
                .segment(
                    vertices[from.min(to)],
                    vertices[from.max(to)],
                    Span {
                        way: i as i64 + 1,
                        first: 0,
                        last: 1,
                    },
                    &[],
                    speeds,
                )
                .unwrap();
            let road = &mut builder.segments.make_mut()[i];
            if length_mm == 0 {
                *road = Segment::zeroed();
            } else {
                road.length_mm = length_mm;
            }
        }
        builder.build().unwrap()
    }

    fn check_change(old: &Graph, new: &Graph, slots: &[usize]) {
        assert_eq!(new.updated_lights(old, slots), new.find_repeated_lights());
        assert_eq!(old.updated_lights(new, slots), old.find_repeated_lights());
    }

    #[test]
    fn updated_lights_track_one_way_links_between_signals() {
        let mut roads = [
            (0, 1, 100_000),
            (1, 3, 30_000),
            (3, 2, 40_000),
            (2, 4, 50_000),
            (5, 6, 80_000),
            (6, 7, 50_000),
        ];
        let lights = [(1, 0), (2, 1), (4, 0), (6, 0), (7, 0)];
        let old = signals(&lights, &roads);
        assert_eq!(&old.repeated_lights[..], &[ArcId(5), ArcId(6), ArcId(10)]);
        // The middle road has no signal. One extra millimetre breaks the pair.
        roads[1].2 += 1;
        check_change(&old, &signals(&lights, &roads), &[1]);
        roads[1].2 = 0;
        check_change(&old, &signals(&lights, &roads), &[1]);
        roads[1].2 = 30_000;
        roads[2].2 = 0;
        check_change(&old, &signals(&lights, &roads), &[2]);
    }

    #[test]
    fn updated_lights_track_control_changes_loops_and_new_incoming_roads() {
        let roads = [
            (0, 1, 20_000),
            (1, 2, 20_000),
            (2, 3, 20_000),
            (2, 0, 20_000),
        ];
        let lights = [(1, 0), (3, 0)];
        let old = signals(&lights, &roads[..3]);
        let new = signals(&lights, &roads);
        assert_eq!(&old.repeated_lights[..], &[ArcId(4)]);
        assert_eq!(&new.repeated_lights[..], &[ArcId(0), ArcId(4)]);
        assert_eq!(new.updated_lights(&old, &[3]), new.find_repeated_lights());
        let reversed = signals(&[(1, 1), (3, 0)], &roads);
        check_change(&new, &reversed, &[0, 1]);
    }
}
