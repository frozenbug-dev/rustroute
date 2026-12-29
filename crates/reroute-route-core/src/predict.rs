//! Time-dependent earliest arrival: typical speeds by local time of week, plus live
//! observations evaluated at the moment each arc is entered.
//!
//! Every arc's arrival function `A(t) = t + elapsed(t)` is nondecreasing (FIFO), so a
//! label-setting search on arrival time is exact:
//!
//! - speeds are integrated over the time bands an arc is driven through, so a later entry
//!   never leaves earlier;
//! - a closure applies from the moment it starts and stays closed for the rest of the query,
//!   because waiting for a closure to lift is not modelled;
//! - a turn delay never makes a later arrival leave earlier: a vehicle arriving just before a
//!   delay ends leaves no later than one arriving when it has ended.
//!
//! Live observations apply up to the forecast horizon; after it only typical speeds and the
//! static profile do. Typical speeds and live data may only lower the profile speed, which
//! keeps the A* bound admissible.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use jiff::{Timestamp, ToSpan, civil::Weekday, tz::TimeZone};
use serde::{Deserialize, Serialize};

use crate::live::{Direction, Live, Revision};
use crate::profile::{Metric, SCALE};
use crate::{ArcId, Graph, Mode};

/// Typical (historical) speeds as factors of the profile speed by local time of week.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Typical {
    pub schema: u32,
    /// IANA zone the bands are written in, e.g. `Europe/Bucharest`.
    pub timezone: String,
    /// Modes the patterns slow down. Defaults to car: traffic seldom slows walkers.
    #[serde(default = "car_only")]
    pub modes: Vec<Mode>,
    /// Named weekly patterns.
    pub profiles: BTreeMap<String, Vec<Band>>,
    /// Pattern per `highway` value.
    #[serde(default)]
    pub highways: BTreeMap<String, String>,
    /// Pattern per oriented way span. Overrides `highways`.
    #[serde(default)]
    pub ways: Vec<WayPattern>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Band {
    /// Two-letter days: `mo` … `su`.
    pub days: Vec<String>,
    /// Local `HH:MM`, inclusive.
    pub from: String,
    /// Local `HH:MM`, exclusive. `24:00` ends the day.
    pub to: String,
    /// Fraction of the profile speed, in (0, 1].
    pub speed_factor: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct WayPattern {
    pub way: i64,
    pub from_node: Option<i64>,
    pub to_node: Option<i64>,
    pub direction: Option<Direction>,
    pub profile: String,
}

fn car_only() -> Vec<Mode> {
    vec![Mode::Car]
}

const DAYS: [(&str, Weekday); 7] = [
    ("mo", Weekday::Monday),
    ("tu", Weekday::Tuesday),
    ("we", Weekday::Wednesday),
    ("th", Weekday::Thursday),
    ("fr", Weekday::Friday),
    ("sa", Weekday::Saturday),
    ("su", Weekday::Sunday),
];

/// Typical bands are laid out this far past departure. Beyond it the profile speed applies.
pub const WINDOW_MS: u64 = 48 * 3_600_000;

fn minutes(raw: &str) -> Result<i32> {
    let (h, m) = raw
        .split_once(':')
        .with_context(|| format!("expected HH:MM, got {raw:?}"))?;
    let (h, m): (i32, i32) = (h.parse()?, m.parse()?);
    ensure!(
        (0..=24).contains(&h) && (0..60).contains(&m) && h * 60 + m <= 1440,
        "time {raw:?} out of range"
    );
    Ok(h * 60 + m)
}

impl Typical {
    pub fn validate(&self) -> Result<TimeZone> {
        ensure!(self.schema == 1, "unsupported typical schema");
        let zone = TimeZone::get(&self.timezone).context("unknown IANA timezone")?;
        for (name, bands) in &self.profiles {
            for b in bands {
                ensure!(
                    b.speed_factor > 0. && b.speed_factor <= 1.,
                    "profile {name}: speed_factor must be in (0, 1]"
                );
                ensure!(
                    minutes(&b.from)? < minutes(&b.to)?,
                    "profile {name}: band must end after it starts"
                );
                ensure!(!b.days.is_empty(), "profile {name}: band without days");
                for d in &b.days {
                    ensure!(
                        DAYS.iter().any(|(n, _)| n == d),
                        "profile {name}: unknown day {d:?}"
                    );
                }
            }
        }
        for p in self
            .highways
            .values()
            .chain(self.ways.iter().map(|w| &w.profile))
        {
            ensure!(self.profiles.contains_key(p), "unknown profile {p:?}");
        }
        Ok(zone)
    }
}

/// Inputs of a time-dependent query, kept apart from the policy so one prediction is built
/// per request.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PredictionReport {
    pub depart_at: String,
    pub horizon_end: String,
    /// Live snapshots used inside the horizon (0 without live data).
    pub live_snapshots: usize,
    /// Live revision, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_revision: Option<u64>,
    /// Arcs and turns with a closure that starts during the horizon.
    pub closures: usize,
    pub typical_profiles: usize,
    /// Arcs with a typical pattern by way, plus classes by highway.
    pub typical_ways: usize,
    pub typical_classes: usize,
    /// Static OSM conditions are evaluated at departure.
    pub conditions_at: &'static str,
}

#[derive(Debug)]
pub struct Prediction {
    mode: Mode,
    depart: Timestamp,
    horizon_ms: u64,
    /// Per profile: sorted, disjoint `(start, end, factor)` in ms after departure, factor < 1.
    bands: Vec<Vec<(u64, u64, f64)>>,
    class_profile: Vec<Option<u16>>,
    arc_profile: HashMap<ArcId, u16>,
    /// `(start ms, snapshot)`, the first at 0, all before the horizon.
    snapshots: Vec<(u64, Arc<Live>)>,
    turn_effects: bool,
    closed_from: HashMap<ArcId, u64>,
    turn_closed_from: HashMap<(ArcId, ArcId), u64>,
    report: PredictionReport,
}

impl Prediction {
    /// Lay out typical bands and compile one live snapshot per change inside the horizon.
    pub fn new(
        graph: &Graph,
        mode: Mode,
        depart: Timestamp,
        horizon_ms: u64,
        typical: Option<&Typical>,
        live: Option<&Revision>,
    ) -> Result<Self> {
        let horizon_end = depart
            .checked_add((horizon_ms as i64).milliseconds())
            .context("horizon out of range")?;
        let mut report = PredictionReport {
            depart_at: depart.to_string(),
            horizon_end: horizon_end.to_string(),
            live_snapshots: 0,
            live_revision: live.map(|r| r.revision),
            closures: 0,
            typical_profiles: 0,
            typical_ways: 0,
            typical_classes: 0,
            conditions_at: "departure",
        };
        let (bands, class_profile, arc_profile) = match typical.filter(|t| t.modes.contains(&mode))
        {
            Some(t) => layout(graph, depart, t, &mut report)?,
            None => (Vec::new(), Vec::new(), HashMap::new()),
        };
        let mut snapshots = Vec::new();
        if let Some(revision) = live {
            let mut at: Vec<Timestamp> = revision
                .observations
                .iter()
                .flat_map(|o| o.changes(depart, horizon_end))
                .collect();
            at.push(depart);
            at.sort_unstable();
            at.dedup();
            for t in at {
                let offset = (t.as_millisecond() - depart.as_millisecond()) as u64;
                snapshots.push((offset, Arc::new(Live::compile(graph, revision, t))));
            }
        }
        let mut closed_from = HashMap::new();
        let mut turn_closed_from = HashMap::new();
        for (t, live) in &snapshots {
            for arc in live.closed_arcs(mode) {
                closed_from.entry(arc).or_insert(*t);
            }
            for turn in live.closed_turns(mode) {
                turn_closed_from.entry(turn).or_insert(*t);
            }
        }
        report.live_snapshots = snapshots.len();
        report.closures = closed_from.len() + turn_closed_from.len();
        Ok(Self {
            mode,
            depart,
            horizon_ms,
            bands,
            class_profile,
            arc_profile,
            turn_effects: snapshots.iter().any(|(_, l)| l.has_turn_effects()),
            snapshots,
            closed_from,
            turn_closed_from,
            report,
        })
    }

    pub fn report(&self) -> &PredictionReport {
        &self.report
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn depart(&self) -> Timestamp {
        self.depart
    }

    /// The live snapshot in force at `t` ms after departure, before the horizon.
    fn snapshot(&self, t: f64) -> Option<(usize, &Live)> {
        if self.snapshots.is_empty() || t >= self.horizon_ms as f64 {
            return None;
        }
        let i = self.snapshots.partition_point(|(s, _)| (*s as f64) <= t) - 1;
        Some((i, &self.snapshots[i].1))
    }

    fn profile(&self, graph: &Graph, arc: ArcId) -> Option<usize> {
        if let Some(&p) = self.arc_profile.get(&arc) {
            return Some(usize::from(p));
        }
        let class = graph.segment(arc).group;
        self.class_profile
            .get((class as usize).checked_sub(1)?)
            .copied()
            .flatten()
            .map(usize::from)
    }

    /// Speed in profile units at `t`, and the time until which it holds.
    fn speed_at(
        &self,
        graph: &Graph,
        arc: ArcId,
        profile: Option<usize>,
        base: u64,
        t: f64,
    ) -> (u64, f64) {
        let mut until = f64::INFINITY;
        let mut speed = base;
        if let Some(p) = profile {
            let bands = &self.bands[p];
            let i = bands.partition_point(|b| (b.1 as f64) <= t);
            if let Some(&(start, end, factor)) = bands.get(i) {
                if (start as f64) <= t {
                    speed = ((base as f64 * factor) as u64).max(1);
                    until = end as f64;
                } else {
                    until = start as f64;
                }
            }
        }
        if let Some((i, live)) = self.snapshot(t) {
            speed = live.speed(graph, arc, self.mode, speed).max(1);
            let next = self
                .snapshots
                .get(i + 1)
                .map_or(self.horizon_ms as f64, |s| s.0 as f64);
            until = until.min(next);
        } else if !self.snapshots.is_empty() && t < self.horizon_ms as f64 {
            until = until.min(self.horizon_ms as f64);
        }
        (speed, until)
    }

    /// Extra delay of a turn entered at `t`, never letting a later arrival leave earlier.
    fn turn_delay(&self, prev: ArcId, arc: ArcId, t: u64) -> u64 {
        if !self.turn_effects {
            return 0;
        }
        let Some((i, _)) = self.snapshot(t as f64) else {
            return 0;
        };
        let delay = |live: &Live| {
            live.turn(prev, arc, self.mode)
                .and_then(Result::ok)
                .unwrap_or(0)
        };
        let mut leave = t + delay(&self.snapshots[i].1);
        for (start, live) in &self.snapshots[i + 1..] {
            leave = leave.min(start + delay(live));
        }
        leave.min(self.horizon_ms.max(t)) - t
    }

    pub(super) fn closed(&self, arc: ArcId, t_ms: u64) -> bool {
        self.closed_from.get(&arc).is_some_and(|&c| t_ms >= c)
    }

    /// Milliseconds to cover stations `start` to `end` of `arc` when entered `t0` ms after
    /// departure, or
    /// `None` if the arc or turn is closed by then.
    pub(crate) fn elapsed(
        &self,
        graph: &Graph,
        incoming: Option<ArcId>,
        arc: ArcId,
        metric: &Metric,
        (start, end): (u32, u32),
        t0: u64,
    ) -> Option<u64> {
        if self.closed(arc, t0) {
            return None;
        }
        if let Some(prev) = incoming
            && self
                .turn_closed_from
                .get(&(prev, arc))
                .is_some_and(|&c| t0 >= c)
        {
            return None;
        }
        let delay = incoming.map_or(0, |prev| self.turn_delay(prev, arc, t0));
        let mut t = (t0 + delay + metric.delay) as f64;
        let mut remaining = f64::from(start.abs_diff(end));
        let profile = self.profile(graph, arc);
        while remaining > 0. {
            let (speed, until) = self.speed_at(graph, arc, profile, metric.speed, t);
            // km/h is 1 / 3.6 mm per ms.
            let mm_per_ms = speed as f64 / SCALE as f64 / 3.6;
            let reach = remaining / mm_per_ms;
            if t + reach <= until {
                t += reach;
                break;
            }
            remaining -= (until - t) * mm_per_ms;
            t = until;
        }
        Some((t.round() as u64).max(t0) - t0)
    }
}

type Layout = (
    Vec<Vec<(u64, u64, f64)>>,
    Vec<Option<u16>>,
    HashMap<ArcId, u16>,
);

/// Convert local weekly bands into disjoint intervals in ms after departure, then assign
/// profiles to classes by `highway` and to arcs by way.
fn layout(
    graph: &Graph,
    depart: Timestamp,
    t: &Typical,
    report: &mut PredictionReport,
) -> Result<Layout> {
    let zone = t.validate()?;
    let names: Vec<&String> = t.profiles.keys().collect();
    let index = |name: &str| names.iter().position(|n| *n == name).map(|i| i as u16);
    let first = depart.to_zoned(zone.clone()).date().yesterday()?;
    let mut bands = Vec::with_capacity(names.len());
    for name in &names {
        let mut raw = Vec::new();
        for day in 0..4 {
            let date = first.checked_add(day.days())?;
            for b in &t.profiles[*name] {
                if !b
                    .days
                    .iter()
                    .any(|d| DAYS.iter().any(|(n, w)| n == d && *w == date.weekday()))
                {
                    continue;
                }
                let at = |m: i32| -> Result<i64> {
                    let local = if m == 1440 {
                        date.tomorrow()?.at(0, 0, 0, 0)
                    } else {
                        date.at((m / 60) as i8, (m % 60) as i8, 0, 0)
                    };
                    Ok(local.to_zoned(zone.clone())?.timestamp().as_millisecond()
                        - depart.as_millisecond())
                };
                let (s, e) = (at(minutes(&b.from)?)?, at(minutes(&b.to)?)?);
                let clip = |v: i64| v.clamp(0, WINDOW_MS as i64) as u64;
                if clip(e) > clip(s) {
                    raw.push((clip(s), clip(e), b.speed_factor));
                }
            }
        }
        bands.push(disjoint(&raw));
    }
    report.typical_profiles = names.len();
    let class_profile: Vec<Option<u16>> = graph
        .groups
        .iter()
        .map(|group| {
            graph
                .data
                .classes
                .get(group.representative)
                .and_then(|facts| facts.get("highway"))
                .and_then(|h| t.highways.get(h))
                .and_then(|p| index(p))
        })
        .collect();
    report.typical_classes = class_profile
        .iter()
        .zip(&graph.groups)
        .filter_map(|(profile, group)| profile.map(|_| group.count as usize))
        .sum();
    let mut arc_profile = HashMap::new();
    for w in &t.ways {
        let arcs = graph
            .match_oriented(w.way, w.from_node, w.to_node, w.direction)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("typical pattern for way {}", w.way))?;
        let p = index(&w.profile).context("unknown profile")?;
        for arc in arcs {
            arc_profile.insert(arc, p);
        }
    }
    report.typical_ways = arc_profile.len();
    Ok((bands, class_profile, arc_profile))
}

/// Split overlapping bands into disjoint intervals with the lowest factor, dropping factor 1.
fn disjoint(raw: &[(u64, u64, f64)]) -> Vec<(u64, u64, f64)> {
    let mut edges: Vec<u64> = raw.iter().flat_map(|b| [b.0, b.1]).collect();
    edges.sort_unstable();
    edges.dedup();
    let mut out: Vec<(u64, u64, f64)> = Vec::new();
    for pair in edges.windows(2) {
        let factor = raw
            .iter()
            .filter(|b| b.0 <= pair[0] && b.1 >= pair[1])
            .map(|b| b.2)
            .fold(1., f64::min);
        if factor >= 1. {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.1 == pair[0] && (last.2 - factor).abs() < f64::EPSILON => {
                last.1 = pair[1];
            }
            _ => out.push((pair[0], pair[1], factor)),
        }
    }
    out
}

/// Parse a departure instant and forecast horizon from a request.
pub fn departure(at: &str, horizon_min: Option<u32>) -> Result<(Timestamp, u64)> {
    let depart: Timestamp = at.parse().context("invalid RFC3339 depart_at")?;
    let horizon = u64::from(horizon_min.unwrap_or(60));
    if horizon > 7 * 24 * 60 {
        bail!("horizon_min exceeds one week");
    }
    Ok((depart, horizon * 60_000))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Coord, GraphBuilder, Phase, Span, TripContext, VertexId, policy::Approach, profile::Profile,
    };

    const ZONE: &str = "Europe/Bucharest";

    /// S→A→T is a fast road that slows in the weekday rush; S→B→T is slower and steady.
    /// A→B links the two. Units of 0.01° keep segments around a kilometre.
    fn network() -> Graph {
        let mut b = GraphBuilder::default();
        let mut v = |id, x: i32, y: i32| {
            b.vertex(
                id,
                Coord {
                    lat_e7: 446_000_000 + y * 100_000,
                    lon_e7: 260_000_000 + x * 100_000,
                },
                crate::ALL,
            )
            .unwrap()
        };
        let (s, a, t, bb) = (v(1, 0, 0), v(2, 1, 0), v(3, 2, 0), v(4, 1, 1));
        let mut link = |from: VertexId, to: VertexId, way: i64, kmh: u8| {
            b.segment(
                from,
                to,
                Span {
                    way,
                    first: 0,
                    last: 1,
                },
                &[],
                [[kmh, 0, 0], [0; 3]],
            )
            .unwrap();
        };
        link(s, a, 10, 60);
        link(a, t, 11, 60);
        link(s, bb, 12, 40);
        link(bb, t, 13, 40);
        link(a, bb, 14, 30);
        b.build().unwrap()
    }

    fn typical() -> Typical {
        serde_json::from_value(serde_json::json!({
            "schema": 1, "timezone": ZONE, "modes": ["car"],
            "profiles": {"rush": [
                {"days": ["mo", "tu", "we", "th", "fr"], "from": "07:00", "to": "09:00", "speed_factor": 0.4},
                {"days": ["we"], "from": "07:20", "to": "07:40", "speed_factor": 0.3}
            ]},
            "ways": [{"way": 10, "direction": "forward", "profile": "rush"},
                     {"way": 11, "direction": "forward", "profile": "rush"}]
        }))
        .unwrap()
    }

    /// Wednesday 14 January 2026: a 2-minute turn delay at A until 06:55 local, and way 13
    /// closed from 07:45 local.
    fn revision() -> Revision {
        serde_json::from_value(serde_json::json!({
            "schema": 1, "revision": 7, "parent": null, "published_at": "2026-01-14T04:00:00Z",
            "sources": ["test"],
            "observations": [
                {"id": "queue", "type": "turn_delay", "from_way": 10, "via_node": 2, "to_way": 11,
                 "delay_s": 120, "valid_until": "2026-01-14T04:55:00Z"},
                {"id": "works", "type": "closure", "way": 13, "direction": "both",
                 "valid_from": "2026-01-14T05:45:00Z"}
            ]
        }))
        .unwrap()
    }

    fn route(
        graph: &Graph,
        depart: Timestamp,
        horizon_ms: u64,
        live: Option<&Revision>,
    ) -> crate::Route {
        let p =
            Prediction::new(graph, Mode::Car, depart, horizon_ms, Some(&typical()), live).unwrap();
        graph
            .policy(&Profile::new(Mode::Car), &TripContext::default())
            .unwrap()
            .with_prediction(Arc::new(p))
            .unwrap()
            .route_vertices(VertexId(0), VertexId(2), false)
            .unwrap()
    }

    /// Turns read off the map by hand: left at A towards B, right at B towards T.
    fn turn_ms(from: Option<i64>, to: i64) -> f64 {
        match (from, to) {
            (Some(10), 14) => 6000.,
            (Some(12 | 14), 13) => 3000.,
            _ => 0.,
        }
    }

    /// An independent oracle: walk every simple path in 100 ms steps, reading the local time
    /// from the zone at every step, and wait out turn delays by sampling later arrivals.
    fn oracle(graph: &Graph, depart: Timestamp, horizon_ms: u64, live: &Revision) -> u64 {
        const DT: f64 = 100.;
        let zone = TimeZone::get(ZONE).unwrap();
        let policy = graph
            .policy(&Profile::new(Mode::Car), &TripContext::default())
            .unwrap();
        let factor = |t: f64| {
            let z = depart
                .checked_add((t as i64).milliseconds())
                .unwrap()
                .to_zoned(zone.clone());
            let m = i32::from(z.hour()) * 60 + i32::from(z.minute());
            let weekday = z.weekday() != Weekday::Saturday && z.weekday() != Weekday::Sunday;
            let mut f: f64 = 1.;
            if weekday && (420..540).contains(&m) {
                f = f.min(0.4);
            }
            if z.weekday() == Weekday::Wednesday && (440..460).contains(&m) {
                f = f.min(0.3);
            }
            f
        };
        let at = |raw: &str| {
            raw.parse::<Timestamp>().unwrap().as_millisecond() - depart.as_millisecond()
        };
        let obs = &live.observations;
        let closure_start = at(obs[1].valid_from.as_deref().unwrap()) as f64;
        let delay_end = at(obs[0].valid_until.as_deref().unwrap()) as f64;
        let horizon = horizon_ms as f64;
        let delay = |tau: f64| {
            if tau < delay_end && tau < horizon {
                120_000.
            } else {
                0.
            }
        };
        let mut best = f64::INFINITY;
        let mut stack = vec![(VertexId(0), vec![VertexId(0)], Vec::<ArcId>::new())];
        while let Some((v, seen, arcs)) = stack.pop() {
            if v == VertexId(2) {
                let mut t = 0.;
                let mut prev: Option<ArcId> = None;
                let mut ok = true;
                for &arc in &arcs {
                    let way = graph.segment(arc).span.way;
                    // Closed once its closure has started inside the horizon.
                    if way == 13 && t >= closure_start && closure_start < horizon {
                        ok = false;
                        break;
                    }
                    if prev.is_some_and(|p| graph.segment(p).span.way == 10) && way == 11 {
                        let mut leave = t + delay(t);
                        let mut tau = t;
                        while tau < t + delay(t) {
                            tau += DT / 10.;
                            leave = leave.min(tau + delay(tau));
                        }
                        t = leave;
                    }
                    let approach = prev.map_or(Approach::Start, Approach::Junction);
                    let (metric, _, _) =
                        policy.transition(approach, 0, Phase::Origin, arc).unwrap();
                    t += turn_ms(prev.map(|p| graph.segment(p).span.way), way);
                    let kmh = metric.speed as f64 / SCALE as f64;
                    let mut left = f64::from(graph.segment(arc).length_mm);
                    while left > 0. {
                        let f = if way == 10 || way == 11 {
                            factor(t)
                        } else {
                            1.
                        };
                        let step = kmh * f / 3.6 * DT;
                        if step >= left {
                            t += left / (kmh * f / 3.6);
                            left = 0.;
                        } else {
                            left -= step;
                            t += DT;
                        }
                    }
                    prev = Some(arc);
                }
                if ok {
                    best = best.min(t);
                }
                continue;
            }
            for &arc in graph.outgoing(v) {
                let next = graph.segment(arc).ends(arc.reverse()).1;
                if !seen.contains(&next) {
                    let mut seen = seen.clone();
                    seen.push(next);
                    let mut arcs = arcs.clone();
                    arcs.push(arc);
                    stack.push((next, seen, arcs));
                }
            }
        }
        best.round() as u64
    }

    #[test]
    fn departure_sweep_is_fifo_and_matches_the_oracle() {
        let graph = network();
        let live = revision();
        let horizon = 120 * 60_000;
        let start: Timestamp = "2026-01-14T04:40:00Z".parse().unwrap();
        let mut last_arrival = 0;
        let mut ways_seen = std::collections::BTreeSet::new();
        for k in 0..80 {
            let depart = start.checked_add((k * 60).seconds()).unwrap();
            let r = route(&graph, depart, horizon, Some(&live));
            let expected = oracle(&graph, depart, horizon, &live);
            // Each arc of the oracle may be off by one 100 ms step, and both round.
            assert!(
                r.duration_ms.abs_diff(expected) <= 400,
                "depart +{k} min: search {} oracle {expected}",
                r.duration_ms
            );
            let arrival = (k * 60_000) as u64 + r.duration_ms;
            assert!(arrival >= last_arrival, "FIFO broken at +{k} min");
            last_arrival = arrival;
            assert_eq!(r.weight, r.duration_ms);
            ways_seen.insert(r.trace.iter().map(|t| t.span.way).collect::<Vec<_>>());
        }
        // The sweep crosses the delay, the rush and the closure, so the route changes.
        assert!(ways_seen.len() >= 2, "{ways_seen:?}");
    }

    #[test]
    fn bands_follow_local_time_across_daylight_saving() {
        let graph = network();
        let ways = |at: &str| {
            let r = route(&graph, at.parse().unwrap(), 0, None);
            r.trace.iter().map(|t| t.span.way).collect::<Vec<_>>()
        };
        // 04:30 UTC is 06:30 local in winter (no rush) but 07:30 in summer (rush).
        assert_eq!(ways("2026-01-14T04:30:00Z"), [10, 11]);
        assert_eq!(ways("2026-07-15T04:30:00Z"), [12, 13]);
        // Saturday rush hour is free.
        assert_eq!(ways("2026-07-18T04:30:00Z"), [10, 11]);
    }

    #[test]
    fn without_patterns_or_live_data_it_equals_the_snapshot_route() {
        let graph = network();
        let depart: Timestamp = "2026-01-14T06:00:00Z".parse().unwrap();
        let p = Prediction::new(&graph, Mode::Car, depart, 3_600_000, None, None).unwrap();
        let policy = graph
            .policy(&Profile::new(Mode::Car), &TripContext::default())
            .unwrap();
        let fixed = policy
            .route_vertices(VertexId(0), VertexId(2), false)
            .unwrap();
        let timed = policy
            .with_prediction(Arc::new(p))
            .unwrap()
            .route_vertices(VertexId(0), VertexId(2), false)
            .unwrap();
        assert_eq!(timed.trace.len(), fixed.trace.len());
        assert!(timed.duration_ms.abs_diff(fixed.duration_ms) <= timed.trace.len() as u64);
    }

    #[test]
    fn overlapping_bands_take_the_lowest_factor() {
        assert_eq!(
            disjoint(&[(0, 10, 0.5), (5, 20, 0.3), (20, 30, 1.0)]),
            [(0, 5, 0.5), (5, 20, 0.3)]
        );
        let bad: Typical = serde_json::from_value(serde_json::json!({
            "schema": 1, "timezone": ZONE,
            "profiles": {"x": [{"days": ["mo"], "from": "08:00", "to": "07:00", "speed_factor": 0.5}]}
        }))
        .unwrap();
        assert!(bad.validate().is_err());
    }
}
