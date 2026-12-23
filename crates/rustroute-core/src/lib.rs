//! A directed routing graph with shared shapes and turn-aware snapshot search.
pub mod access;
mod condition;
pub mod export;
pub mod guidance;
pub mod lanes;
pub mod live;
mod matrix;
mod policy;
mod policy_groups;
pub mod predict;
mod profile;
mod search;
pub mod section;
mod spatial;
mod spatial_index;
mod speed_limits;
mod storage;
#[cfg(test)]
mod tests;
pub mod trip;
mod turns;

use access::Facts;
use anyhow::{Context, Result, ensure};
pub use condition::{Purpose, TripContext};
pub use matrix::{Cell, CellStatus, Matrix, State, Transition};
pub use policy::{Cancel, Coverage, Explanation, Phase, Policy, Rejection, RouteError};
pub use profile::{Profile, Push, Turn};
use rayon::prelude::*;
pub use search::{Cost, Route, Traversal};
use serde::{Deserialize, Serialize};
pub use spatial::Snap;
pub use speed_limits::SpeedLimit;
pub use turns::{Restriction, TurnCondition};

/// Fixed-point WGS84 degrees at OSM resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Coord {
    pub lat_e7: i32,
    pub lon_e7: i32,
}

impl Coord {
    pub fn from_degrees(lat: f64, lon: f64) -> Self {
        Self {
            lat_e7: (lat * 1e7).round() as i32,
            lon_e7: (lon * 1e7).round() as i32,
        }
    }
    pub fn lat(self) -> f64 {
        f64::from(self.lat_e7) / 1e7
    }
    pub fn lon(self) -> f64 {
        f64::from(self.lon_e7) / 1e7
    }
    pub fn position(self) -> [f64; 2] {
        [self.lon(), self.lat()]
    }
    fn valid(self) -> bool {
        self.lat_e7.unsigned_abs() <= 900_000_000 && self.lon_e7.unsigned_abs() <= 1_800_000_000
    }
    pub(crate) fn distance_mm(self, other: Self) -> u64 {
        let a = self.lat().to_radians();
        let b = other.lat().to_radians();
        let h = ((b - a) * 0.5).sin().powi(2)
            + a.cos()
                * b.cos()
                * ((other.lon() - self.lon()).to_radians() * 0.5)
                    .sin()
                    .powi(2);
        (12_742_017_600.0 * h.sqrt().min(1.).asin()).round() as u64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum Mode {
    Car,
    Bike,
    Walk,
}
pub const ALL: u8 = 0b111;
impl Mode {
    pub const fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// Speeds in whole km/h for car, bike and walk, in forward then reverse order.
/// A zero entry excludes that mode and direction. From RR v2 on these are
/// potential speeds used to build adjacency. Always route through a policy.
pub type Speeds = [[u8; 3]; 2];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct VertexId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SegmentId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ArcId(pub u32);

impl SegmentId {
    pub fn arc(self, reverse: bool) -> ArcId {
        ArcId(self.0 * 2 + u32::from(reverse))
    }
}
impl ArcId {
    pub fn segment(self) -> SegmentId {
        SegmentId(self.0 / 2)
    }
    pub fn reverse(self) -> bool {
        self.0 & 1 != 0
    }
}

/// Inclusive indices in the original way's node list, before splitting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Span {
    pub way: i64,
    pub first: u32,
    pub last: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct Vertex {
    pub node: i64,
    pub coord: Coord,
    /// Modes that may pass, in the low three bits, then the traffic lights and stop signs of
    /// `access::LIGHT` and `access::STOP`.
    pub pass: u8,
}

#[derive(Debug)]
pub struct Segment {
    pub span: Span,
    pub from: VertexId,
    pub to: VertexId,
    pub length_mm: u32,
    pub speeds: Speeds,
    class: u32,
    // Derived on open, in the padding of the 48-byte segment. Zero for
    // unclassified speed rows. The original class still drives guidance.
    group: u32,
    // Two bits for whether each arc can start a restriction, then the 7-bit headings on
    // leaving `from` along the segment and `to` against it. Derived on open and packed, so
    // that turns cost no memory and the segment stays at 48 bytes.
    turning: u16,
    offset: u32,
}

impl Segment {
    pub fn ends(&self, reverse: bool) -> (VertexId, VertexId) {
        if reverse {
            (self.to, self.from)
        } else {
            (self.from, self.to)
        }
    }
    fn starts_restriction(&self, reverse: bool) -> bool {
        self.turning & (1 << u8::from(reverse)) != 0
    }
    fn set_restriction_start(&mut self, reverse: bool, on: bool) {
        let bit = 1 << u8::from(reverse);
        self.turning = self.turning & !bit | if on { bit } else { 0 };
    }
    /// Heading on leaving the arc's tail, clockwise in 1/128 turns.
    fn heading(&self, reverse: bool) -> i32 {
        i32::from(self.turning >> if reverse { 9 } else { 2 } & 127)
    }
    fn set_headings(&mut self, shape: &[Coord]) {
        let from = heading(shape.iter());
        let to = heading(shape.iter().rev());
        self.turning = self.turning & 3 | from << 2 | to << 9;
    }
    fn enabled(&self, reverse: bool) -> bool {
        self.speeds[usize::from(reverse)] != [0; 3]
    }
}

/// Clockwise heading of a line at its start, in 1/128 turns (2.8 degrees).
fn heading<'a>(mut line: impl Iterator<Item = &'a Coord>) -> u16 {
    let Some((a, b)) = line
        .next()
        .and_then(|a| line.find(|&p| p != a).map(|b| (a, b)))
    else {
        return 0;
    };
    let x = ((b.lon() - a.lon() + 180.).rem_euclid(360.) - 180.) * a.lat().to_radians().cos();
    let turns = x.atan2(b.lat() - a.lat()) / std::f64::consts::TAU;
    (turns * 128.).round().rem_euclid(128.) as u16
}

/// Signed angle in 1/128 turns between arriving on `prev` and leaving on `arc`: positive to
/// the right, -64 for turning straight back.
fn turn_angle(prev: &Segment, arrived: bool, next: &Segment, leaves: bool) -> i32 {
    // Arriving is the opposite of leaving the same end again.
    let arriving = prev.heading(!arrived) + 64;
    (next.heading(leaves) - arriving + 64).rem_euclid(128) - 64
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Diagnostics {
    pub missing_refs: u64,
    pub conditional_objects: u64,
    pub unresolved_restrictions: u64,
    pub unsupported_restrictions: u64,
}

/// Table capacities of the graph format. Tests lower them to exercise overflow handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub vertices: u64,
    pub segments: u64,
    pub shape_points: u64,
    pub classes: u64,
    pub arcs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            vertices: u64::from(u32::MAX),
            segments: 1 << 31,
            shape_points: u64::from(u32::MAX),
            classes: u64::from(u32::MAX),
            arcs: u64::from(u32::MAX),
        }
    }
}

/// How full one table is, for capacity planning.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Capacity {
    pub table: &'static str,
    pub used: u64,
    pub limit: u64,
}

fn capacity(table: &'static str, used: usize, limit: u64) -> Result<()> {
    ensure!(
        (used as u64) < limit,
        "capacity exceeded: the {table} table holds at most {limit} entries"
    );
    Ok(())
}

#[derive(Debug, Default)]
pub struct GraphBuilder {
    legacy: bool,
    // Read from RR v2, whose vertices carry no traffic lights or stop signs.
    uncontrolled: bool,
    limits: Limits,
    tags: access::TagPool,
    classes: Vec<(Facts, Speeds)>,
    nodes: std::collections::BTreeMap<i64, Facts>,
    vertices: Vec<Vertex>,
    segments: Vec<Segment>,
    points: Vec<Coord>,
    pub source_sha256: [u8; 32],
    pub diagnostics: Diagnostics,
}

impl GraphBuilder {
    /// Lower the table capacities, to test overflow handling on small inputs.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        let defaults = Limits::default();
        self.limits = Limits {
            vertices: limits.vertices.min(defaults.vertices),
            segments: limits.segments.min(defaults.segments),
            shape_points: limits.shape_points.min(defaults.shape_points),
            classes: limits.classes.min(defaults.classes),
            arcs: limits.arcs.min(defaults.arcs),
        };
        self
    }

    pub fn contextual_node(&mut self, node: i64, facts: Facts) {
        self.nodes.insert(node, facts);
    }

    /// Class zero is reserved for unclassified, manually constructed segments.
    pub fn add_class(&mut self, mut facts: Facts) -> Result<u32> {
        let speeds = access::Tags(&access::pairs(&facts))
            .potential()
            .context("unroutable road class")?;
        capacity("road class", self.classes.len(), self.limits.classes)?;
        let id = u32::try_from(self.classes.len() + 1)?;
        self.tags.share(&mut facts);
        self.classes.push((facts, speeds));
        Ok(id)
    }

    /// The importer can reuse the graph's shared tags in its class lookup table.
    pub fn class_facts(&self, class: u32) -> Option<&Facts> {
        Some(&self.classes.get(class.checked_sub(1)? as usize)?.0)
    }

    pub fn classified_segment(
        &mut self,
        from: VertexId,
        to: VertexId,
        span: Span,
        interior: &[Coord],
        class: u32,
    ) -> Result<SegmentId> {
        let speeds = self
            .classes
            .get(class.checked_sub(1).context("missing road class")? as usize)
            .context("invalid road class")?
            .1;
        let id = self.segment(from, to, span, interior, speeds)?;
        self.segments[id.0 as usize].class = class;
        Ok(id)
    }

    pub fn vertex(&mut self, node: i64, coord: Coord, pass: u8) -> Result<VertexId> {
        ensure!(coord.valid() && pass < 1 << 7, "invalid node {node}");
        capacity("vertex", self.vertices.len(), self.limits.vertices)?;
        let id = VertexId(self.vertices.len() as u32);
        self.vertices.push(Vertex { node, coord, pass });
        Ok(id)
    }

    /// The interior shape excludes both endpoint coordinates.
    pub fn segment(
        &mut self,
        from: VertexId,
        to: VertexId,
        span: Span,
        interior: &[Coord],
        speeds: Speeds,
    ) -> Result<SegmentId> {
        capacity("segment", self.segments.len(), self.limits.segments)?;
        let id = SegmentId(self.segments.len() as u32);
        let offset = self.points.len() as u32;
        ensure!(
            span.last > span.first && (span.last - span.first) as usize == interior.len() + 1,
            "invalid span on way {}",
            span.way
        );
        ensure!(
            interior.iter().all(|c| c.valid()) && speeds != [[0; 3]; 2],
            "invalid shape or modes"
        );
        let a = self
            .vertices
            .get(from.0 as usize)
            .context("invalid segment tail")?
            .coord;
        let b = self
            .vertices
            .get(to.0 as usize)
            .context("invalid segment head")?
            .coord;
        capacity(
            "shape point",
            self.points.len() + interior.len() + 1,
            self.limits.shape_points,
        )?;
        self.points.push(a);
        self.points.extend_from_slice(interior);
        self.points.push(b);
        let length = self.points[offset as usize..]
            .windows(2)
            .map(|p| p[0].distance_mm(p[1]))
            .sum::<u64>();
        let length_mm = u32::try_from(length).context("segment length exceeds u32 millimetres")?;
        self.segments.push(Segment {
            span,
            from,
            to,
            length_mm,
            speeds,
            class: 0,
            group: 0,
            turning: 0,
            offset,
        });
        Ok(id)
    }

    pub fn build(mut self) -> Result<Graph> {
        self.tags = access::TagPool::default();
        let points = &self.points;
        self.segments.par_iter_mut().for_each(|s| {
            let start = s.offset as usize;
            s.set_headings(&points[start..=start + (s.span.last - s.span.first) as usize]);
        });
        let mut offsets = vec![0u32; self.vertices.len() + 1];
        let mut last_way = i64::MIN;
        let mut sorted_ways = true;
        for s in &self.segments {
            sorted_ways &= s.span.way >= last_way;
            last_way = s.span.way;
            for rev in [false, true] {
                if s.enabled(rev) {
                    let tail = s.ends(rev).0;
                    offsets[tail.0 as usize + 1] += 1;
                }
            }
        }
        let total: u64 = offsets.iter().map(|&n| u64::from(n)).sum();
        ensure!(
            total <= self.limits.arcs,
            "capacity exceeded: the arc table holds at most {} entries",
            self.limits.arcs
        );
        for i in 1..offsets.len() {
            offsets[i] += offsets[i - 1];
        }
        let mut arcs = vec![ArcId(0); offsets[self.vertices.len()] as usize];
        // Backfill each row, converting the exclusive ends into start offsets.
        for (i, s) in self.segments.iter().enumerate().rev() {
            for rev in [true, false] {
                if s.enabled(rev) {
                    let pos = &mut offsets[s.ends(rev).0.0 as usize + 1];
                    *pos -= 1;
                    arcs[*pos as usize] = SegmentId(i as u32).arc(rev);
                }
            }
        }
        offsets.remove(0);
        offsets.push(arcs.len() as u32);
        // OSM joins emit junctions by node ID before appending any extra
        // endpoints. Manually built graphs may use any order.
        let sorted_nodes = self
            .vertices
            .windows(2)
            .position(|p| p[0].node > p[1].node)
            .map_or(self.vertices.len(), |i| i + 1);
        let mut graph = Graph {
            sorted_nodes,
            sorted_ways,
            defaults: Default::default(),
            groups: policy_groups::group(&self.classes, &mut self.segments),
            bounds: search::Bounds::build(&self.segments, &self.classes),
            data: self,
            offsets,
            arcs,
            turns: turns::Turns::default(),
            rules: vec![],
            spatial: std::sync::OnceLock::new(),
            components: Default::default(),
            repeated_lights: vec![],
        };
        graph.repeated_lights = graph.find_repeated_lights();
        Ok(graph)
    }
}

#[derive(Debug)]
pub struct Graph {
    sorted_nodes: usize,
    sorted_ways: bool,
    groups: Vec<policy_groups::Group>,
    defaults: [std::sync::OnceLock<Vec<policy::Class>>; 3],
    bounds: [search::Bounds; 3],
    data: GraphBuilder,
    offsets: Vec<u32>,
    arcs: Vec<ArcId>,
    turns: turns::Turns,
    rules: Vec<Restriction>,
    spatial: std::sync::OnceLock<spatial_index::Index>,
    components: [std::sync::OnceLock<Vec<u32>>; 3],
    // Sorted arcs ending at a light of the same junction as the light before it, which costs
    // a car no second wait. Derived on open.
    repeated_lights: Vec<ArcId>,
}

impl Graph {
    pub fn format_version(&self) -> u32 {
        if self.data.legacy {
            1
        } else if self.data.uncontrolled {
            2
        } else {
            storage::VERSION
        }
    }

    pub fn facts(&self, id: SegmentId) -> Option<&Facts> {
        let class = self.segments().get(id.0 as usize)?.class;
        self.data.class_facts(class)
    }

    /// Use of each fixed-width table, to plan larger builds.
    pub fn capacity(&self) -> Vec<Capacity> {
        let limits = Limits::default();
        let longest = self
            .data
            .segments
            .iter()
            .map(|s| s.length_mm)
            .max()
            .unwrap_or(0);
        vec![
            Capacity {
                table: "vertex",
                used: self.data.vertices.len() as u64,
                limit: limits.vertices,
            },
            Capacity {
                table: "segment",
                used: self.data.segments.len() as u64,
                limit: limits.segments,
            },
            Capacity {
                table: "arc",
                used: self.arcs.len() as u64,
                limit: limits.arcs,
            },
            Capacity {
                table: "shape point",
                used: self.data.points.len() as u64,
                limit: limits.shape_points,
            },
            Capacity {
                table: "road class",
                used: self.data.classes.len() as u64,
                limit: limits.classes,
            },
            Capacity {
                table: "segment length (mm)",
                used: u64::from(longest),
                limit: u64::from(u32::MAX),
            },
        ]
    }

    pub fn source_sha256(&self) -> String {
        use std::fmt::Write;
        let mut hex = String::with_capacity(64);
        for b in self.data.source_sha256 {
            write!(hex, "{b:02x}").unwrap();
        }
        hex
    }
    pub fn diagnostics(&self) -> &Diagnostics {
        &self.data.diagnostics
    }
    pub fn vertices(&self) -> &[Vertex] {
        &self.data.vertices
    }
    pub fn segments(&self) -> &[Segment] {
        &self.data.segments
    }
    pub fn arc_count(&self) -> usize {
        self.arcs.len()
    }
    pub fn restrictions(&self) -> &[Restriction] {
        &self.rules
    }
    pub fn outgoing(&self, v: VertexId) -> &[ArcId] {
        let i = v.0 as usize;
        &self.arcs[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }
    pub fn shape(&self, id: SegmentId) -> &[Coord] {
        let s = &self.data.segments[id.0 as usize];
        let start = s.offset as usize;
        &self.data.points[start..=start + (s.span.last - s.span.first) as usize]
    }
    fn segment(&self, arc: ArcId) -> &Segment {
        &self.data.segments[arc.segment().0 as usize]
    }
    pub fn set_restrictions(&mut self, rules: Vec<Restriction>) -> Result<()> {
        ensure!(
            !self.data.legacy || rules.iter().all(|r| r.condition.is_none()),
            RouteError::RebuildRequired
        );
        self.turns = turns::Turns::compile(self, &rules)?;
        for (list, active) in [(&self.rules, false), (&rules, true)] {
            for rule in list {
                let arc = rule.arcs[0];
                self.data.segments[arc.segment().0 as usize]
                    .set_restriction_start(arc.reverse(), active);
            }
        }
        self.rules = rules;
        Ok(())
    }
    pub fn set_diagnostics(&mut self, diagnostics: Diagnostics) {
        self.data.diagnostics = diagnostics;
    }
}
