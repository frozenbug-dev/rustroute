//! A directed routing graph with shared shapes and turn-aware snapshot search.
pub mod access;
mod arrange;
mod cells;
mod class_usage;
mod condition;
mod connectivity;
pub mod export;
pub mod guidance;
mod incremental;
pub mod lanes;
pub mod live;
mod matrix;
mod partition;
mod policy;
mod policy_groups;
pub mod predict;
mod profile;
mod reconstruct;
mod search;
pub mod section;
mod spatial;
mod spatial_index;
mod speed_limits;
mod storage;
mod table;
mod tags;
#[cfg(test)]
mod tests;
pub mod trip;
mod turns;
mod update;

use access::{Facts, FactsRef};
use anyhow::{Context, Result, ensure};
use bytemuck::{Pod, Zeroable};
pub use condition::{Purpose, TripContext};
pub use matrix::{Cell, CellStatus, Matrix, State, Transition};
pub use policy::{
    Cancel, Coverage, Explanation, Phase, Policy, Rejection, RouteError, SearchMemory,
};
pub use profile::{Profile, Push, Turn};
use rayon::prelude::*;
pub use search::{Cost, Route, Traversal};
use serde::{Deserialize, Serialize};
pub use spatial::Snap;
pub use speed_limits::SpeedLimit;
use std::path::{Path, PathBuf};
use table::Table;
use tags::TagStore;
pub use turns::{Restriction, TurnCondition};

/// Fixed-point WGS84 degrees at OSM resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Pod, Zeroable)]
#[repr(C)]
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
    pub fn distance_mm(self, other: Self) -> u64 {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Pod, Zeroable)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[repr(transparent)]
pub struct VertexId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Pod, Zeroable)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[repr(transparent)]
pub struct SegmentId(pub u32);
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Pod, Zeroable)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[repr(transparent)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Pod, Zeroable)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[repr(C)]
pub struct Span {
    pub way: i64,
    pub first: u32,
    pub last: u32,
}

#[derive(Debug, Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub struct Vertex {
    pub node: i64,
    pub coord: Coord,
    // The cell of the finest level in `cells.rs`.
    cell: u32,
    /// Modes that may pass, in the low three bits, then the traffic lights and stop signs of
    /// `access::LIGHT` and `access::STOP`.
    pub pass: u8,
    // Number of the tags deciding who may pass a barrier, in `GraphBuilder::barriers`. Zero for
    // the vast majority, which have none.
    barrier: [u8; 3],
}

impl Vertex {
    /// The high bit of the pass mask is reserved for retired slots since RR v7.
    pub fn retired(&self) -> bool {
        self.pass & 128 != 0
    }

    fn barrier(&self) -> u32 {
        let [a, b, c] = self.barrier;
        u32::from_le_bytes([a, b, c, 0])
    }
}

#[derive(Debug, Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub struct Segment {
    pub span: Span,
    pub from: VertexId,
    pub to: VertexId,
    pub length_mm: u32,
    class: u32,
    // Zero for unclassified speed rows. The original class still drives guidance.
    group: u32,
    offset: u32,
    // Two bits for whether each arc can start a restriction, then the 7-bit headings on
    // leaving `from` along the segment and `to` against it, packed so that turns cost no
    // memory and the segment stays at 48 bytes.
    turning: u16,
    pub speeds: Speeds,
}

impl Segment {
    /// A slot retired by an update since RR v6. Real spans contain at least two references.
    pub fn retired(&self) -> bool {
        self.span.last == 0
    }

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

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    summaries: Option<incremental::Summaries>,
    changed_vertices: Vec<VertexId>,
    // Ordinary builds use RR v4. A patched graph may append vertices outside cell order.
    format: Option<u32>,
    limits: Limits,
    // Where the tables grow. On the heap without one.
    dir: Option<PathBuf>,
    classes: TagStore,
    // Assigned in advance when reusing the previous graph's class counts.
    prepared_groups: Option<Vec<policy_groups::Group>>,
    // Speeds by class, needed only while segments are added.
    potentials: Vec<Speeds>,
    // Tags of nodes whose access depends on the trip, by node ID.
    nodes: std::collections::BTreeMap<i64, u32>,
    connectivity: std::collections::BTreeMap<i64, Vec<connectivity::Movement>>,
    barriers: TagStore,
    vertices: Table<Vertex>,
    segments: Table<Segment>,
    points: Table<Coord>,
    pub source_sha256: [u8; 32],
    pub diagnostics: Diagnostics,
}

impl GraphBuilder {
    /// Keep the growing tables in files in `dir`, so that a graph can be built that is larger
    /// than the memory of the machine.
    pub fn new_in(dir: &Path) -> Result<Self> {
        let at = Some(dir);
        Ok(Self {
            dir: Some(dir.to_owned()),
            classes: TagStore::new_in(at)?,
            vertices: Table::new_in(at)?,
            segments: Table::new_in(at)?,
            points: Table::new_in(at)?,
            ..Self::default()
        })
    }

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

    /// Remember the tags of a node whose access can depend on the trip.
    pub fn contextual_node(&mut self, node: i64, facts: &Facts) -> Result<()> {
        let set = match self.barriers.find(facts) {
            Some(set) => set,
            None => self.barriers.add(facts)?,
        };
        ensure!(
            set < 1 << 24,
            "capacity exceeded: the barrier table holds at most 16777215 entries"
        );
        self.nodes.insert(node, set);
        Ok(())
    }

    /// Class zero is reserved for unclassified, manually constructed segments.
    pub fn add_class(&mut self, facts: &Facts) -> Result<u32> {
        let speeds = access::Tags(&access::pairs(facts.view()))
            .potential()
            .context("unroutable road class")?;
        capacity("road class", self.classes.len(), self.limits.classes)?;
        self.potentials.push(speeds);
        self.classes.add(facts)
    }

    /// The class added earlier for exactly these tags.
    pub fn find_class(&self, facts: &Facts) -> Option<u32> {
        self.classes.find(facts)
    }

    pub fn classified_segment(
        &mut self,
        from: VertexId,
        to: VertexId,
        span: Span,
        interior: &[Coord],
        class: u32,
    ) -> Result<SegmentId> {
        let speeds = *self
            .potentials
            .get(class.checked_sub(1).context("missing road class")? as usize)
            .context("invalid road class")?;
        self.add_segment(from, to, span, interior, speeds, class)
    }

    pub fn vertex(&mut self, node: i64, coord: Coord, pass: u8) -> Result<VertexId> {
        ensure!(coord.valid() && pass < 1 << 7, "invalid node {node}");
        capacity("vertex", self.vertices.len(), self.limits.vertices)?;
        let id = VertexId(self.vertices.len() as u32);
        self.vertices.push(Vertex {
            node,
            coord,
            cell: 0,
            pass,
            barrier: [0; 3],
        })?;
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
        self.add_segment(from, to, span, interior, speeds, 0)
    }

    fn add_segment(
        &mut self,
        from: VertexId,
        to: VertexId,
        span: Span,
        interior: &[Coord],
        speeds: Speeds,
        class: u32,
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
        self.points.push(a)?;
        self.points.extend(interior)?;
        self.points.push(b)?;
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
            class,
            group: 0,
            offset,
            turning: 0,
            speeds,
        })?;
        Ok(id)
    }

    pub fn build(mut self) -> Result<Graph> {
        let points = &self.points;
        self.segments.make_mut().par_iter_mut().for_each(|s| {
            let start = s.offset as usize;
            s.set_headings(&points[start..=start + (s.span.last - s.span.first) as usize]);
        });
        self.finish_build(None, &[])
    }

    fn finish_build(mut self, previous: Option<&Graph>, changed: &[usize]) -> Result<Graph> {
        self.classes.finish();
        self.barriers.finish();
        self.potentials = Vec::new();
        self.set_barriers(previous, changed)?;
        let groups = self.prepared_groups.take().unwrap_or_else(|| {
            policy_groups::group(&self.classes, self.segments.make_mut(), previous)
        });
        let (offsets, arcs, edits) = if let Some(old) = previous
            && let Some(tables) = self.updated_adjacency(old, changed)?
        {
            if !tables.2.is_empty() {
                self.format = Some(storage::INCREMENTAL);
            }
            tables
        } else {
            let (offsets, arcs) = self.adjacency()?;
            (offsets, arcs, reconstruct::Edits::default())
        };
        // Dense adjacency can be necessary even when the complete recut
        // list still fits and all speed and geometry deltas are known.
        let local = previous.filter(|_| changed.len() <= reconstruct::MAX_RECUT_ROWS);
        let bounds = local
            .and_then(|old| search::Bounds::updated(old, &self, changed))
            .unwrap_or_else(|| {
                if previous.is_some() {
                    tracing::info!("recomputing speed ceilings and rounding bounds");
                }
                search::Bounds::build(&self.segments, &self.classes)
            });
        let mut barrier_use = vec![BarrierUse::default(); self.barriers.len()];
        for (&node, &set) in &self.nodes {
            let used = &mut barrier_use[set as usize - 1];
            // Nodes come in ascending order.
            if used.nodes == 0 {
                used.first_node = node;
            }
            used.nodes += 1;
        }
        let mut graph = Graph {
            barrier_use: barrier_use.into(),
            node_order: reconstruct::order(
                &self.vertices,
                |v| v.node,
                previous.map(|g| (g.vertices().len(), g.node_order.as_ref())),
                self.dir.as_deref(),
            )?,
            way_order: reconstruct::order(
                &self.segments,
                |s| s.span.way,
                previous.map(|g| (g.segments().len(), g.way_order.as_ref())),
                self.dir.as_deref(),
            )?,
            defaults: Default::default(),
            groups,
            bounds,
            data: self,
            offsets,
            arcs,
            edits,
            turns: turns::Turns::default(),
            rules: vec![],
            spatial: std::sync::OnceLock::new(),
            by_place: false,
            components: Default::default(),
            repeated_lights: Table::default(),
            cells: None,
        };
        graph.repeated_lights =
            if let Some(old) = local.filter(|g| g.by_place && g.index().ids.is_none()) {
                graph.patch_index(old, changed)?;
                graph.updated_lights(old, changed)
            } else {
                graph.find_repeated_lights()
            }
            .into();
        Ok(graph)
    }

    /// The arcs leaving each vertex: where its row starts, and all rows after each other. Always
    /// on the heap, because rows are filled in random order: in a file the kernel would write
    /// the same pages to disk again and again.
    fn adjacency(&self) -> Result<(Table<u32>, Table<ArcId>)> {
        let mut starts = vec![0_u32; self.vertices.len() + 1];
        let offsets = &mut starts;
        for s in self.segments.iter() {
            for rev in [false, true] {
                if s.enabled(rev) {
                    offsets[s.ends(rev).0.0 as usize] += 1;
                }
            }
        }
        let total: u64 = offsets.iter().map(|&n| u64::from(n)).sum();
        ensure!(
            total <= self.limits.arcs,
            "capacity exceeded: the arc table holds at most {} entries",
            self.limits.arcs
        );
        let mut end = 0;
        for offset in offsets.iter_mut() {
            end += *offset;
            *offset = end;
        }
        let mut rows = vec![ArcId(0); end as usize];
        let arcs = &mut rows;
        // Fill each row from its end, which leaves its start behind.
        for (i, s) in self.segments.iter().enumerate().rev() {
            for rev in [true, false] {
                if s.enabled(rev) {
                    let pos = &mut offsets[s.ends(rev).0.0 as usize];
                    *pos -= 1;
                    arcs[*pos as usize] = SegmentId(i as u32).arc(rev);
                }
            }
        }
        Ok((starts.into(), rows.into()))
    }
}

/// Positions of `rows` in the order of their OSM ID, or `None` when they are in it already.
fn order_unless_sorted<T: Pod + Sync>(
    rows: &[T],
    id: impl Fn(&T) -> i64 + Sync,
) -> Option<Table<u32>> {
    if rows.is_sorted_by_key(&id) {
        return None;
    }
    // Sorted next to their IDs, because looking those up in the rows of a planet again and again
    // would wait for the disk.
    let mut order: Vec<(i64, u32)> = rows
        .par_iter()
        .enumerate()
        .map(|(i, row)| (id(row), i as u32))
        .collect();
    order.par_sort_unstable();
    Some(order.into_iter().map(|(_, i)| i).collect::<Vec<_>>().into())
}

/// Positions of the rows with this OSM ID, by binary search.
fn rows_with<'a, T: Pod>(
    rows: &'a [T],
    order: Option<&'a Table<u32>>,
    wanted: i64,
    id: impl Fn(&T) -> i64 + Copy + 'a,
) -> impl Iterator<Item = usize> + 'a {
    rows_starting_at(rows, order, wanted, id).take_while(move |&i| id(&rows[i]) == wanted)
}

/// The sorted suffix also lets an update find the next example of a road
/// class when the way formerly used as its example is removed.
fn rows_starting_at<'a, T: Pod>(
    rows: &'a [T],
    order: Option<&'a Table<u32>>,
    wanted: i64,
    id: impl Fn(&T) -> i64 + 'a,
) -> impl Iterator<Item = usize> + 'a {
    let row = move |k: usize| order.map_or(k, |o| o[k] as usize);
    let (mut low, mut high) = (0, rows.len());
    while low < high {
        let middle = low.midpoint(high);
        if id(&rows[row(middle)]) < wanted {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    (low..rows.len()).map(row)
}

/// The nodes sharing one set of barrier tags, for coverage reports.
#[derive(Debug, Clone, Copy, Default, Pod, Zeroable)]
#[repr(C)]
struct BarrierUse {
    nodes: u64,
    first_node: i64,
}

#[derive(Debug)]
pub struct Graph {
    // Vertices by node ID and segments by way ID, to find what live data names. `None` when
    // the tables are in that order themselves.
    node_order: Option<Table<u32>>,
    way_order: Option<Table<u32>>,
    groups: Vec<policy_groups::Group>,
    defaults: [std::sync::OnceLock<Vec<policy::Class>>; 3],
    bounds: [search::Bounds; 3],
    data: GraphBuilder,
    offsets: Table<u32>,
    arcs: Table<ArcId>,
    edits: reconstruct::Edits,
    turns: turns::Turns,
    rules: Vec<Restriction>,
    spatial: std::sync::OnceLock<spatial_index::Index>,
    // Whether segments are numbered by place, so that the spatial index needs no list of them.
    by_place: bool,
    components: [std::sync::OnceLock<Table<u32>>; 3],
    // How often each set of barrier tags is used.
    barrier_use: Table<BarrierUse>,
    // Sorted arcs ending at a light of the same junction as the light before it, which costs
    // a car no second wait.
    repeated_lights: Table<ArcId>,
    // The ways through whole cells. `None` for a graph that was not numbered by them.
    cells: Option<cells::Cells>,
}

impl Graph {
    pub fn format_version(&self) -> u32 {
        self.data.format.unwrap_or(storage::VERSION)
    }

    /// Whether it was read from RR v1, which only holds fixed speeds.
    fn legacy(&self) -> bool {
        self.data.format == Some(1)
    }

    pub fn facts(&self, id: SegmentId) -> Option<FactsRef<'_>> {
        self.data
            .classes
            .get(self.segments().get(id.0 as usize)?.class)
    }

    /// Positions of a way's segments.
    fn way_rows(&self, way: i64) -> impl Iterator<Item = usize> {
        rows_with(self.segments(), self.way_order.as_ref(), way, |s| {
            s.span.way
        })
        .filter(|&i| !self.segments()[i].retired())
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
                used: self.arc_count() as u64,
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
    /// Slots indexed by `VertexId`, including retired junctions.
    pub fn vertices(&self) -> &[Vertex] {
        &self.data.vertices
    }
    /// Current junctions paired with their stable slot numbers.
    pub fn active_vertices(&self) -> impl Iterator<Item = (usize, &Vertex)> {
        self.vertices()
            .iter()
            .enumerate()
            .filter(|(_, v)| !v.retired())
    }
    /// Slots indexed by `SegmentId`, including retired slots in updated graphs.
    /// Use `active_segments` to iterate over roads without losing their IDs.
    pub fn segments(&self) -> &[Segment] {
        &self.data.segments
    }
    pub fn active_segments(&self) -> impl Iterator<Item = (usize, &Segment)> {
        self.segments()
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.retired())
    }
    pub fn arc_count(&self) -> usize {
        self.arcs.len().wrapping_add_signed(self.edits.delta)
    }
    pub fn restrictions(&self) -> &[Restriction] {
        &self.rules
    }
    pub fn outgoing(&self, v: VertexId) -> &[ArcId] {
        let i = v.0 as usize;
        if let Some(row) = self.edits.get(i) {
            return row;
        }
        &self.arcs[self.offsets[i] as usize..self.offsets[i + 1] as usize]
    }
    pub fn shape(&self, id: SegmentId) -> &[Coord] {
        let s = &self.data.segments[id.0 as usize];
        if s.retired() {
            return &[];
        }
        let start = s.offset as usize;
        &self.data.points[start..=start + (s.span.last - s.span.first) as usize]
    }
    fn segment(&self, arc: ArcId) -> &Segment {
        &self.data.segments[arc.segment().0 as usize]
    }
    pub fn set_restrictions(&mut self, rules: Vec<Restriction>) -> Result<()> {
        ensure!(
            !self.legacy() || rules.iter().all(|r| r.condition.is_none()),
            RouteError::RebuildRequired
        );
        turns::check(self, &rules)?;
        self.turns = turns::Turns::compile(&rules)?;
        let segments = self.data.segments.make_mut();
        for (list, active) in [(&self.rules, false), (&rules, true)] {
            for rule in list {
                let arc = rule.arcs[0];
                let segment = &mut segments[arc.segment().0 as usize];
                if segment.starts_restriction(arc.reverse()) != active {
                    segment.set_restriction_start(arc.reverse(), active);
                }
            }
        }
        self.rules = rules;
        // Priced with the old ones.
        self.cells = None;
        Ok(())
    }
    pub fn set_diagnostics(&mut self, diagnostics: Diagnostics) {
        self.data.diagnostics = diagnostics;
    }
}
