//! Live observations: traffic speeds, closures, turn delays and weather.
//!
//! A feed is a replayable JSON batch. A [`Store`] merges feeds into complete, numbered
//! revisions and publishes them atomically. A query pins one revision and one evaluation
//! instant, compiles it against the graph into a [`Live`] snapshot and attaches it to a
//! policy. Observations never grant access: a closure removes movements, a speed can only
//! lower the static estimate, and weather only slows travel.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, bail, ensure};
use geo::{Intersects, Line, Rect};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::profile::SCALE;
use crate::{ArcId, Graph, Mode, SegmentId, VertexId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "openapi", schema(as = ObservationKind))]
pub enum Kind {
    /// Achievable speed along an oriented span, e.g. from probe vehicles.
    Speed,
    Closure,
    /// Extra time for one movement at a junction.
    TurnDelay,
    TurnClosure,
    /// Precipitation over a bounding box.
    Weather,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "openapi", schema(as = ObservationDirection))]
pub enum Direction {
    Forward,
    Backward,
    Both,
}

/// One observation. Spans are oriented OSM ways: `from_node` → `to_node` (both junction
/// nodes of the way), or the whole way with an explicit `direction`. Turns name the ways
/// on both sides of a via node.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub id: String,
    /// Remove an earlier observation with this id. Nothing else may be set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delete: bool,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    /// Modes affected. Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<Mode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub way: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_node: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_node: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<Direction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_way: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_node: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_way: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_kmh: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delay_s: Option<f64>,
    /// West, south, east, north in degrees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f64; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precipitation_mm_h: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct Feed {
    pub schema: u32,
    pub source: String,
    pub issued_at: String,
    pub observations: Vec<Observation>,
}

fn instant(raw: Option<&String>, field: &str, id: &str) -> Result<Option<Timestamp>> {
    raw.map(|r| r.parse::<Timestamp>())
        .transpose()
        .with_context(|| format!("observation {id}: invalid RFC3339 {field}"))
}

impl Observation {
    fn validate(&self) -> Result<()> {
        let id = &self.id;
        ensure!(!id.is_empty(), "observation without an id");
        if self.delete {
            ensure!(
                self.kind.is_none() && self.way.is_none() && self.via_node.is_none(),
                "observation {id}: a delete carries only the id"
            );
            return Ok(());
        }
        let kind = self
            .kind
            .with_context(|| format!("observation {id}: missing type"))?;
        instant(self.observed_at.as_ref(), "observed_at", id)?;
        let from = instant(self.valid_from.as_ref(), "valid_from", id)?;
        let until = instant(self.valid_until.as_ref(), "valid_until", id)?;
        if let (Some(from), Some(until)) = (from, until) {
            ensure!(
                until > from,
                "observation {id}: valid_until must follow valid_from"
            );
        }
        let span = || -> Result<()> {
            ensure!(self.way.is_some(), "observation {id}: a span needs way");
            match (self.from_node, self.to_node, self.direction) {
                (Some(a), Some(b), None) => {
                    ensure!(a != b, "observation {id}: from_node equals to_node");
                }
                (None, None, Some(_)) => (),
                _ => bail!(
                    "observation {id}: give from_node and to_node, or direction for the whole way"
                ),
            }
            Ok(())
        };
        let turn = || -> Result<()> {
            ensure!(
                self.from_way.is_some() && self.via_node.is_some() && self.to_way.is_some(),
                "observation {id}: a turn needs from_way, via_node and to_way"
            );
            Ok(())
        };
        match kind {
            Kind::Speed => {
                span()?;
                let v = self
                    .speed_kmh
                    .with_context(|| format!("observation {id}: missing speed_kmh"))?;
                // Zero has no safe meaning: stopped traffic or closed road. Say which.
                ensure!(
                    v.is_finite() && v > 0. && v <= 300.,
                    "observation {id}: speed_kmh must be in (0, 300]; use a closure for a blocked road"
                );
            }
            Kind::Closure => span()?,
            Kind::TurnDelay => {
                turn()?;
                let d = self
                    .delay_s
                    .with_context(|| format!("observation {id}: missing delay_s"))?;
                ensure!(
                    d.is_finite() && (0. ..=3600.).contains(&d),
                    "observation {id}: delay_s must be in [0, 3600]"
                );
            }
            Kind::TurnClosure => turn()?,
            Kind::Weather => {
                let [w, s, e, n] = self
                    .bbox
                    .with_context(|| format!("observation {id}: missing bbox"))?;
                ensure!(
                    (-180. ..=180.).contains(&w)
                        && (-180. ..=180.).contains(&e)
                        && (-90. ..=90.).contains(&s)
                        && (-90. ..=90.).contains(&n)
                        && w < e
                        && s < n,
                    "observation {id}: bbox must be west, south, east, north"
                );
                let p = self
                    .precipitation_mm_h
                    .with_context(|| format!("observation {id}: missing precipitation_mm_h"))?;
                ensure!(
                    p.is_finite() && (0. ..=500.).contains(&p),
                    "observation {id}: precipitation_mm_h must be in [0, 500]"
                );
            }
        }
        Ok(())
    }

    fn mask(&self) -> u8 {
        if self.modes.is_empty() {
            crate::ALL
        } else {
            self.modes.iter().fold(0, |m, mode| m | mode.bit())
        }
    }

    /// Instants inside `(from, until)` where this observation starts or stops applying.
    pub(crate) fn changes(
        &self,
        from: Timestamp,
        until: Timestamp,
    ) -> impl Iterator<Item = Timestamp> {
        [&self.valid_from, &self.valid_until]
            .into_iter()
            .filter_map(|r| r.as_ref().and_then(|r| r.parse::<Timestamp>().ok()))
            .filter(move |t| *t > from && *t < until)
    }

    /// Whether the observation applies at `at`. Unbounded ends are open.
    fn active(&self, at: Timestamp) -> Activity {
        let parse = |r: &Option<String>| r.as_ref().and_then(|r| r.parse::<Timestamp>().ok());
        if parse(&self.valid_from).is_some_and(|f| at < f) {
            Activity::Pending
        } else if parse(&self.valid_until).is_some_and(|u| at >= u) {
            Activity::Expired
        } else {
            Activity::Active
        }
    }
}

enum Activity {
    Active,
    Pending,
    Expired,
}

impl Feed {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let feed: Self = serde_json::from_slice(bytes).context("invalid live feed")?;
        feed.validate()?;
        Ok(feed)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == 1,
            "unsupported live feed schema {}",
            self.schema
        );
        ensure!(!self.source.is_empty(), "live feed without a source");
        self.issued_at
            .parse::<Timestamp>()
            .context("invalid RFC3339 issued_at")?;
        let mut seen = HashSet::new();
        for o in &self.observations {
            o.validate()?;
            ensure!(seen.insert(&o.id), "duplicate observation id {}", o.id);
        }
        Ok(())
    }
}

/// A complete published revision: every observation that was live when it was written.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Revision {
    pub schema: u32,
    pub revision: u64,
    pub parent: Option<u64>,
    pub published_at: String,
    pub sources: Vec<String>,
    pub observations: Vec<Observation>,
}

/// A directory of numbered revisions with an atomically replaced `CURRENT` pointer.
/// Old revisions stay on disk, so readers holding one keep a consistent view and a
/// rollback is a pointer change.
#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct StoreStatus {
    pub current: Option<u64>,
    pub revisions: Vec<u64>,
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("path without a directory")?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

impl Store {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        Ok(Self { dir })
    }

    fn path(&self, revision: u64) -> PathBuf {
        self.dir.join(format!("rev-{revision:08}.json"))
    }

    pub fn status(&self) -> Result<StoreStatus> {
        let mut revisions = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let name = entry?.file_name();
            if let Some(n) = name
                .to_str()
                .and_then(|n| n.strip_prefix("rev-"))
                .and_then(|n| n.strip_suffix(".json"))
                .and_then(|n| n.parse().ok())
            {
                revisions.push(n);
            }
        }
        revisions.sort_unstable();
        Ok(StoreStatus {
            current: self.current()?,
            revisions,
        })
    }

    pub fn current(&self) -> Result<Option<u64>> {
        match fs::read_to_string(self.dir.join("CURRENT")) {
            Ok(raw) => Ok(Some(raw.trim().parse().context("corrupt CURRENT pointer")?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn read(&self, revision: u64) -> Result<Revision> {
        let path = self.path(revision);
        let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let rev: Revision = serde_json::from_slice(&bytes).context("corrupt revision")?;
        ensure!(
            rev.revision == revision,
            "revision file {revision} names {}",
            rev.revision
        );
        Ok(rev)
    }

    /// Read the current revision once. Later publications do not affect the result.
    pub fn pin(&self, revision: Option<u64>) -> Result<Revision> {
        let revision = match revision {
            Some(r) => r,
            None => self
                .current()?
                .context("live store has no published revision")?,
        };
        self.read(revision)
    }

    /// Merge a validated feed into the current revision and publish the result as the next
    /// revision. Observations replace earlier ones with the same id; deletes remove them;
    /// observations already expired at `issued_at` are dropped.
    pub fn publish(&self, feed: &Feed) -> Result<Revision> {
        feed.validate()?;
        let issued = feed.issued_at.parse::<Timestamp>()?;
        let status = self.status()?;
        let parent = status.current;
        let mut merged: BTreeMap<String, Observation> = BTreeMap::new();
        let mut sources = Vec::new();
        if let Some(p) = parent {
            let previous = self.read(p)?;
            sources = previous.sources;
            merged.extend(previous.observations.into_iter().map(|o| (o.id.clone(), o)));
        }
        for o in &feed.observations {
            if o.delete {
                merged.remove(&o.id);
            } else {
                merged.insert(o.id.clone(), o.clone());
            }
        }
        merged.retain(|_, o| !matches!(o.active(issued), Activity::Expired));
        if !sources.contains(&feed.source) {
            sources.push(feed.source.clone());
        }
        let revision = status.revisions.last().map_or(1, |r| r + 1);
        let rev = Revision {
            schema: 1,
            revision,
            parent,
            published_at: Timestamp::now().to_string(),
            sources,
            observations: merged.into_values().collect(),
        };
        // The revision file is complete before the pointer moves to it.
        write_atomic(&self.path(revision), &serde_json::to_vec_pretty(&rev)?)?;
        write_atomic(
            &self.dir.join("CURRENT"),
            format!("{revision}\n").as_bytes(),
        )?;
        Ok(rev)
    }

    /// Point `CURRENT` back at an existing revision.
    pub fn rollback(&self, revision: u64) -> Result<()> {
        self.read(revision)?;
        write_atomic(
            &self.dir.join("CURRENT"),
            format!("{revision}\n").as_bytes(),
        )
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Quarantined {
    pub id: String,
    pub reason: String,
}

/// What a compiled snapshot contains, for responses and alerts.
#[derive(Debug, Clone, Default, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Report {
    pub revision: u64,
    pub effective_time: String,
    pub active: usize,
    pub pending: usize,
    pub expired: usize,
    pub closed_arcs: usize,
    pub speed_arcs: usize,
    pub turn_effects: usize,
    pub wet_segments: usize,
    pub quarantined: Vec<Quarantined>,
}

#[derive(Debug, Clone, Copy, Default)]
struct ArcEffect {
    closed: u8,
    /// Achievable speed in profile units per mode, 0 for none.
    speed: [u64; 3],
}

#[derive(Debug, Clone, Copy, Default)]
struct TurnEffect {
    closed: u8,
    delay_ms: [u64; 3],
}

/// One revision compiled against one graph at one instant. Immutable and shareable.
#[derive(Debug, Default)]
pub struct Live {
    arcs: HashMap<ArcId, ArcEffect>,
    turns: HashMap<(ArcId, ArcId), TurnEffect>,
    wet: HashSet<SegmentId>,
    /// Ids of the observations that changed each arc, for maps and explanations.
    sources: HashMap<ArcId, Vec<String>>,
    report: Report,
}

/// Weather slowdown in percent of the dry speed, by mode. Placeholders until calibrated
/// against observed speeds.
const WET_PERCENT: [u64; 3] = [90, 85, 90];
const WET_UNPAVED_BIKE_PERCENT: u64 = 70;

fn unpaved(graph: &Graph, segment: SegmentId) -> bool {
    graph
        .facts(segment)
        .and_then(|f| f.get("surface"))
        .is_some_and(|s| {
            matches!(
                s,
                "unpaved"
                    | "gravel"
                    | "fine_gravel"
                    | "dirt"
                    | "earth"
                    | "ground"
                    | "grass"
                    | "mud"
                    | "sand"
                    | "compacted"
                    | "pebblestone"
                    | "woodchips"
            )
        })
}

fn covered(graph: &Graph, segment: SegmentId) -> bool {
    graph.facts(segment).is_some_and(|f| {
        f.get("tunnel").is_some_and(|v| v != "no")
            || f.get("covered").is_some_and(|v| v == "yes")
            || f.get("indoor").is_some_and(|v| v == "yes")
    })
}

impl Graph {
    /// Found by binary search, so matching a feed only costs what the affected ways cost.
    pub fn way_segments(&self, way: i64) -> impl Iterator<Item = (usize, &crate::Segment)> {
        self.way_rows(way).map(|i| (i, &self.segments()[i]))
    }

    /// Find a junction by its original OSM node ID.
    pub fn junction(&self, node: i64) -> Option<VertexId> {
        crate::rows_with(self.vertices(), self.node_order.as_ref(), node, |v| v.node)
            .find(|&i| !self.vertices()[i].retired())
            .map(|i| VertexId(i as u32))
    }

    /// Junction vertices of a way in reference order, with the arcs between them.
    fn way_chain(&self, way: i64) -> Vec<(u32, VertexId, VertexId, SegmentId)> {
        let mut chain: Vec<_> = self
            .way_segments(way)
            .map(|(i, s)| (s.span.first, s.from, s.to, SegmentId(i as u32)))
            .collect();
        chain.sort_unstable_by_key(|c| c.0);
        chain
    }

    fn match_span(&self, o: &Observation) -> Result<Vec<ArcId>, String> {
        self.match_oriented(
            o.way.unwrap_or_default(),
            o.from_node,
            o.to_node,
            o.direction,
        )
    }

    /// Arcs of an oriented way span: `from_node` → `to_node`, or the whole way in `direction`.
    pub(crate) fn match_oriented(
        &self,
        way: i64,
        from_node: Option<i64>,
        to_node: Option<i64>,
        direction: Option<Direction>,
    ) -> Result<Vec<ArcId>, String> {
        let chain = self.way_chain(way);
        if chain.is_empty() {
            return Err(format!("way {way} is not in the graph"));
        }
        if let Some(dir) = direction {
            let mut arcs = Vec::new();
            for &(_, _, _, s) in &chain {
                if dir != Direction::Backward {
                    arcs.push(s.arc(false));
                }
                if dir != Direction::Forward {
                    arcs.push(s.arc(true));
                }
            }
            return Ok(arcs);
        }
        let node = |v: VertexId| self.vertices()[v.0 as usize].node;
        // Boundary k is the start of segment k; the last boundary ends the last segment.
        let mut boundaries: Vec<i64> = chain.iter().map(|c| node(c.1)).collect();
        boundaries.push(node(chain[chain.len() - 1].2));
        let find = |n: i64| {
            let hits: Vec<usize> = (0..boundaries.len())
                .filter(|&k| boundaries[k] == n)
                .collect();
            match hits.as_slice() {
                [k] => Ok(*k),
                [] => Err(format!("node {n} is not a junction on way {way}")),
                _ => Err(format!("node {n} appears more than once on way {way}")),
            }
        };
        let (a, b) = (
            find(from_node.unwrap_or_default())?,
            find(to_node.unwrap_or_default())?,
        );
        Ok(if a < b {
            chain[a..b].iter().map(|c| c.3.arc(false)).collect()
        } else {
            chain[b..a].iter().rev().map(|c| c.3.arc(true)).collect()
        })
    }

    fn match_turn(&self, o: &Observation) -> Result<Vec<(ArcId, ArcId)>, String> {
        let via = o.via_node.unwrap_or_default();
        let (from_way, to_way) = (o.from_way.unwrap_or_default(), o.to_way.unwrap_or_default());
        let vertex = self
            .junction(via)
            .ok_or_else(|| format!("node {via} is not a graph junction"))?;
        let outgoing = self.outgoing(vertex);
        let to: Vec<ArcId> = outgoing
            .iter()
            .copied()
            .filter(|&a| self.segments()[a.segment().0 as usize].span.way == to_way)
            .collect();
        let from: Vec<ArcId> = self
            .way_segments(from_way)
            .flat_map(|(i, s)| {
                let id = SegmentId(i as u32);
                [(id.arc(false), s.to), (id.arc(true), s.from)]
            })
            .filter(|&(_, end)| end == vertex)
            .map(|(a, _)| a)
            .collect();
        if from.is_empty() || to.is_empty() {
            return Err(format!(
                "ways {from_way} and {to_way} do not meet at node {via}"
            ));
        }
        Ok(from
            .iter()
            .flat_map(|&f| to.iter().map(move |&t| (f, t)))
            .collect())
    }

    fn wet_segments(&self, bbox: [f64; 4]) -> Vec<SegmentId> {
        let rect = Rect::new((bbox[0], bbox[1]), (bbox[2], bbox[3]));
        // Only the segments near the box, so that rain in one city does not read a continent.
        let mut near = Vec::new();
        self.index().visit(self, bbox, |s| near.push(s));
        near.sort_unstable();
        near.into_iter()
            .filter(|&s| !covered(self, s))
            .filter(|&s| {
                self.shape(s).windows(2).any(|w| {
                    rect.intersects(&Line::new(
                        (w[0].lon(), w[0].lat()),
                        (w[1].lon(), w[1].lat()),
                    ))
                })
            })
            .collect()
    }
}

impl Live {
    /// Compile a revision for `graph` as of `at`. Observations that do not match the graph
    /// are quarantined and reported, never guessed.
    pub fn compile(graph: &Graph, revision: &Revision, at: Timestamp) -> Self {
        let mut live = Self {
            report: Report {
                revision: revision.revision,
                effective_time: at.to_string(),
                ..Report::default()
            },
            ..Self::default()
        };
        // Deterministic precedence for speeds on the same arc: later observation wins,
        // then the larger id.
        let mut active: Vec<&Observation> = Vec::new();
        for o in &revision.observations {
            match o.active(at) {
                Activity::Active => active.push(o),
                Activity::Pending => live.report.pending += 1,
                Activity::Expired => live.report.expired += 1,
            }
        }
        active.sort_by(|a, b| {
            let key = |o: &Observation| {
                o.observed_at
                    .as_ref()
                    .or(o.valid_from.as_ref())
                    .and_then(|t| t.parse::<Timestamp>().ok())
            };
            key(a).cmp(&key(b)).then_with(|| a.id.cmp(&b.id))
        });
        for o in active {
            let mask = o.mask();
            let quarantine = |live: &mut Self, reason: String| {
                live.report.quarantined.push(Quarantined {
                    id: o.id.clone(),
                    reason,
                });
            };
            match o.kind {
                Some(Kind::Speed | Kind::Closure) => match graph.match_span(o) {
                    Ok(arcs) => {
                        for arc in arcs {
                            let e = live.arcs.entry(arc).or_default();
                            if o.kind == Some(Kind::Closure) {
                                e.closed |= mask;
                            } else {
                                let speed = (o.speed_kmh.unwrap_or_default() * SCALE as f64) as u64;
                                for mode in [Mode::Car, Mode::Bike, Mode::Walk] {
                                    if mask & mode.bit() != 0 {
                                        e.speed[mode as usize] = speed;
                                    }
                                }
                            }
                            live.sources.entry(arc).or_default().push(o.id.clone());
                        }
                    }
                    Err(reason) => quarantine(&mut live, reason),
                },
                Some(Kind::TurnDelay | Kind::TurnClosure) => match graph.match_turn(o) {
                    Ok(pairs) => {
                        for pair in pairs {
                            let e = live.turns.entry(pair).or_default();
                            if o.kind == Some(Kind::TurnClosure) {
                                e.closed |= mask;
                            } else {
                                let ms = (o.delay_s.unwrap_or_default() * 1000.).round() as u64;
                                for mode in [Mode::Car, Mode::Bike, Mode::Walk] {
                                    if mask & mode.bit() != 0 {
                                        e.delay_ms[mode as usize] = ms;
                                    }
                                }
                            }
                        }
                    }
                    Err(reason) => quarantine(&mut live, reason),
                },
                Some(Kind::Weather) => {
                    if o.precipitation_mm_h.unwrap_or_default() > 0. {
                        live.wet
                            .extend(graph.wet_segments(o.bbox.unwrap_or_default()));
                    }
                }
                None => quarantine(&mut live, "missing type".into()),
            }
            live.report.active += 1;
        }
        live.report.closed_arcs = live.arcs.values().filter(|e| e.closed != 0).count();
        live.report.speed_arcs = live.arcs.values().filter(|e| e.speed != [0; 3]).count();
        live.report.turn_effects = live.turns.len();
        live.report.wet_segments = live.wet.len();
        live
    }

    pub fn report(&self) -> &Report {
        &self.report
    }

    /// Arcs closed for `mode`.
    pub(crate) fn closed_arcs(&self, mode: Mode) -> impl Iterator<Item = ArcId> + '_ {
        self.arcs
            .iter()
            .filter(move |(_, e)| e.closed & mode.bit() != 0)
            .map(|(a, _)| *a)
    }

    /// Turns closed for `mode`.
    /// Every arc that costs something else than without live data, for any mode, and every arc
    /// that a changed turn leads into.
    pub(crate) fn changed_arcs<'a>(&'a self, graph: &'a Graph) -> impl Iterator<Item = ArcId> + 'a {
        let wet = self.wet.iter();
        self.arcs
            .keys()
            .copied()
            .chain(self.turns.keys().map(|&(_, to)| to))
            .chain(wet.flat_map(|s| [s.arc(false), s.arc(true)]))
            .filter(|a| (a.segment().0 as usize) < graph.segments().len())
    }

    pub(crate) fn closed_turns(&self, mode: Mode) -> impl Iterator<Item = (ArcId, ArcId)> + '_ {
        self.turns
            .iter()
            .filter(move |(_, e)| e.closed & mode.bit() != 0)
            .map(|(t, _)| *t)
    }

    pub(crate) fn has_turn_effects(&self) -> bool {
        !self.turns.is_empty()
    }

    pub(crate) fn closed(&self, arc: ArcId, mode: Mode) -> bool {
        self.arcs
            .get(&arc)
            .is_some_and(|e| e.closed & mode.bit() != 0)
    }

    pub(crate) fn turn(&self, from: ArcId, to: ArcId, mode: Mode) -> Option<Result<u64, ()>> {
        let e = self.turns.get(&(from, to))?;
        Some(if e.closed & mode.bit() != 0 {
            Err(())
        } else {
            Ok(e.delay_ms[mode as usize])
        })
    }

    /// Apply speed and weather to a static speed in profile units.
    pub(crate) fn speed(&self, graph: &Graph, arc: ArcId, mode: Mode, speed: u64) -> u64 {
        if let Some(observed) = self.arcs.get(&arc).map(|e| e.speed[mode as usize])
            && observed != 0
        {
            // Probe speeds already reflect weather; never discount them twice.
            return speed.min(observed);
        }
        if self.wet.contains(&arc.segment()) {
            let percent = if mode == Mode::Bike && unpaved(graph, arc.segment()) {
                WET_UNPAVED_BIKE_PERCENT
            } else {
                WET_PERCENT[mode as usize]
            };
            return speed * percent / 100;
        }
        speed
    }

    /// Observation ids that touched an arc.
    pub fn sources(&self, arc: ArcId) -> &[String] {
        self.sources.get(&arc).map_or(&[], Vec::as_slice)
    }

    pub fn is_wet(&self, segment: SegmentId) -> bool {
        self.wet.contains(&segment)
    }

    /// Arcs with a closure or speed, for drawing. Sorted for stable output.
    pub fn affected(&self) -> Vec<(ArcId, bool, [f64; 3])> {
        let mut out: Vec<_> = self
            .arcs
            .iter()
            .map(|(&a, e)| (a, e.closed != 0, e.speed.map(|s| s as f64 / SCALE as f64)))
            .collect();
        out.sort_unstable_by_key(|e| e.0);
        out
    }
}

/// An in-process holder for the current snapshot. Readers pin an `Arc` for a whole query,
/// writers swap in a new one; a pinned snapshot is never mutated.
#[derive(Debug, Default)]
pub struct Shared {
    current: RwLock<Arc<Live>>,
}

impl Shared {
    pub fn new(live: Live) -> Self {
        Self {
            current: RwLock::new(Arc::new(live)),
        }
    }

    pub fn pin(&self) -> Arc<Live> {
        Arc::clone(&self.current.read().expect("live lock poisoned"))
    }

    /// Replace the snapshot and return the previous one.
    pub fn publish(&self, live: Live) -> Arc<Live> {
        std::mem::replace(
            &mut *self.current.write().expect("live lock poisoned"),
            Arc::new(live),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Feed, Live, Shared};
    use std::sync::Arc;

    #[test]
    fn a_pinned_snapshot_survives_publication() {
        let shared = Shared::new(Live::default());
        let pinned = shared.pin();
        let mut next = Live::default();
        next.report.revision = 2;
        let previous = shared.publish(next);
        assert!(Arc::ptr_eq(&pinned, &previous));
        assert_eq!(pinned.report().revision, 0);
        assert_eq!(shared.pin().report().revision, 2);
    }

    #[test]
    fn feeds_need_explicit_direction_semantics_and_units() {
        let feed = |o: &str| {
            Feed::parse(
                format!(r#"{{"schema":1,"source":"t","issued_at":"2026-01-01T00:00:00Z","observations":[{o}]}}"#)
                    .as_bytes(),
            )
        };
        assert!(feed(r#"{"id":"a","type":"closure","way":1,"direction":"both"}"#).is_ok());
        // A whole two-way road is never inferred from a bare way id.
        assert!(feed(r#"{"id":"a","type":"closure","way":1}"#).is_err());
        assert!(
            feed(r#"{"id":"a","type":"speed","way":1,"direction":"forward","speed_kmh":0}"#)
                .is_err()
        );
        assert!(
            feed(r#"{"id":"a","type":"turn_delay","from_way":1,"via_node":2,"to_way":3}"#).is_err()
        );
        assert!(
            feed(r#"{"id":"a","type":"closure","way":1,"direction":"both","valid_from":"2026-01-02T00:00:00Z","valid_until":"2026-01-01T00:00:00Z"}"#)
                .is_err()
        );
        assert!(feed(r#"{"id":"a","delete":true,"way":1}"#).is_err());
        assert!(
            feed(
                r#"{"id":"a","type":"closure","way":1,"direction":"both"},{"id":"a","delete":true}"#
            )
            .is_err()
        );
    }
}
