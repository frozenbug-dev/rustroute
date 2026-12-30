//! Join nodes to way occurrences, then restore way order. Both sorts can spill.
mod indexed;
mod update;
use super::{
    restriction::{self, Raw},
    spill::{Sort, SpillStats},
};
use anyhow::{Context, Result, ensure};
use osmpbf::{Element, RelMemberType};
use reroute_route_core::{
    ALL, Coord, Graph, GraphBuilder, Span, VertexId,
    access::{Facts, Tags},
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::time::Instant;
pub use update::{
    update, update_shared, update_shared_file, update_shared_files, update_with_index,
};

#[derive(Debug)]
pub struct BuildOptions<'a> {
    /// Budget for sorting buffers. Graph arrays, PBF decoding and relation records are additional.
    pub sort_bytes: usize,
    pub temp_dir: &'a Path,
    pub strict: bool,
}

// Node row [id, NODE, packed coordinates, pass mask and controls]. Reference rows sort
// immediately after it as [node, way, index, class ID + forced split flag].
const NODE: i64 = i64::MIN;
const SPLIT: i64 = 1 << 48;
const SHAPE: i64 = -1;
/// Stands for the class of a ferry, which depends on the length of the way and so is only known
/// once its nodes are. Real classes start at one.
const FERRY: u32 = 0;

fn pack(lat: i32, lon: i32) -> i64 {
    (i64::from(lat) << 32) | i64::from(lon as u32)
}
fn unpack(value: i64) -> Coord {
    Coord {
        lat_e7: (value >> 32) as i32,
        lon_e7: value as i32,
    }
}

/// A ferry way, until its length is known.
struct Ferry {
    facts: Facts,
    duration: Option<String>,
}

impl Ferry {
    /// Its class at this length. `None` for a line too long for one segment, which no road
    /// needs either.
    fn class(&self, way: i64, points: &[Point], builder: &mut GraphBuilder) -> Result<Option<u32>> {
        let lengths = points
            .windows(2)
            .map(|p| p[0].coord.distance_mm(p[1].coord));
        let length_mm = lengths.sum();
        if length_mm >= u64::from(u32::MAX) {
            tracing::warn!(way, "left out a ferry of over 4,000 km");
            return Ok(None);
        }
        let duration = self.duration.as_deref().map(|d| ("duration", d));
        let tags: Vec<_> = duration.into_iter().collect();
        let known = self.facts.view().iter();
        let facts: Facts = known
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .chain(Tags(&tags).crossing(length_mm))
            .collect();
        Ok(Some(match builder.find_class(&facts) {
            Some(class) => class,
            None => builder.add_class(&facts)?,
        }))
    }
}

struct Import<'a> {
    ferries: HashMap<i64, Ferry>,
    nodes: Sort<'a, 4>,
    builder: GraphBuilder,
    restrictions: Vec<Raw>,
    stats: SpillStats,
}

impl Import<'_> {
    fn node(&mut self, id: i64, lat: i32, lon: i32, tags: Tags<'_>, needed: bool) -> Result<()> {
        let pass = if tags.0.is_empty() {
            ALL
        } else {
            if tags.conditional() {
                self.builder.diagnostics.conditional_objects += 1;
            }
            if tags.contextual() {
                self.builder.contextual_node(id, &tags.facts())?;
            }
            // A control keeps its node as a vertex, since it is no longer a plain `ALL`.
            tags.pass() | tags.controls()
        };
        if !needed {
            return Ok(());
        }
        self.nodes
            .push([id, NODE, pack(lat, lon), i64::from(pass)], &mut self.stats)
    }

    fn way(&mut self, id: i64, refs: impl Iterator<Item = i64>, tags: Tags<'_>) -> Result<()> {
        if tags.get("highway").is_none() && !tags.ferry() {
            return Ok(());
        }
        if tags.conditional() {
            self.builder.diagnostics.conditional_objects += 1;
        }
        let facts = tags.facts();
        let class = match self.builder.find_class(&facts) {
            _ if tags.ferry() => {
                if tags.potential().is_none() {
                    return Ok(());
                }
                let duration = tags.get("duration").map(str::to_owned);
                self.ferries.insert(id, Ferry { facts, duration });
                FERRY
            }
            Some(class) => class,
            None if tags.potential().is_some() => self.builder.add_class(&facts)?,
            None => return Ok(()),
        };
        ensure!(id != NODE, "unsupported way ID");
        let attrs = i64::from(class);
        let refs = refs.collect::<Vec<_>>();
        let count = refs.len();
        if count < 2 {
            return Ok(());
        }
        let ring = refs[0] == refs[count - 1];
        for (i, &node) in refs.iter().enumerate() {
            let split = i == 0 || i == count - 1 || (ring && i == count / 2);
            let flags = if split { attrs | SPLIT } else { attrs };
            self.nodes
                .push([node, id, i as i64, flags], &mut self.stats)?;
        }
        Ok(())
    }

    fn read_bundle(&mut self, path: &Path) -> Result<()> {
        use reroute_osm::Kind::{Node, Relation, Way};
        let mut index = reroute_osm::Index::bundle(path)?;
        index.scan_objects(
            &[Node, Way, Relation],
            |_, page| Ok(page),
            |page| {
                for ((kind, id), o) in page {
                    let tags = o.tags();
                    match kind {
                        Node => self.node(id, o.lat, o.lon, Tags(&tags), true)?,
                        Way => self.way(id, o.refs.iter().copied(), Tags(&tags))?,
                        Relation => self.relation(id, o.members(), Tags(&tags)),
                    }
                }
                Ok(())
            },
        )?;
        for (i, b) in self.builder.source_sha256.iter_mut().enumerate() {
            *b = u8::from_str_radix(&index.source()[2 * i..2 * i + 2], 16)?;
        }
        Ok(())
    }
    fn read(&mut self, path: &Path) -> Result<()> {
        if path.is_dir() {
            return self.read_bundle(path);
        }
        let file = BufReader::new(
            File::open(path).with_context(|| format!("opening {}", path.display()))?,
        );
        let mut hash = Sha256::new();

        reroute_osm::pbf::ordered(
            Fingerprinted {
                input: file,
                hash: &mut hash,
            },
            |block| {
                let mut tags = Vec::new();
                for element in block.elements() {
                    tags.clear();
                    match element {
                        Element::Node(n) => {
                            tags.extend(n.tags());
                            self.node(
                                n.id(),
                                n.decimicro_lat(),
                                n.decimicro_lon(),
                                Tags(&tags),
                                true,
                            )?;
                        }
                        Element::DenseNode(n) => {
                            tags.extend(n.tags());
                            self.node(
                                n.id(),
                                n.decimicro_lat(),
                                n.decimicro_lon(),
                                Tags(&tags),
                                true,
                            )?;
                        }
                        Element::Way(w) => {
                            tags.extend(w.tags());
                            self.way(w.id(), w.refs(), Tags(&tags))?;
                        }
                        Element::Relation(r) => {
                            tags.extend(r.tags());
                            self.relation(r.id(), members(&r), Tags(&tags));
                        }
                    }
                }
                Ok(())
            },
        )?;
        self.builder.source_sha256 = hash.finalize().into();
        Ok(())
    }

    fn relation<'a>(
        &mut self,
        id: i64,
        members: impl Iterator<Item = (Option<&'a str>, RelMemberType, i64)>,
        tags: Tags<'_>,
    ) {
        if tags.get("type") == Some("connectivity") {
            if let Some(value) = tags.get("connectivity") {
                connectivity(members, value, &mut self.builder);
            }
        } else {
            restriction::collect(
                id,
                members,
                tags,
                &mut self.restrictions,
                &mut self.builder.diagnostics,
            );
        }
    }
}

fn members<'a>(
    r: &'a osmpbf::Relation<'a>,
) -> impl Iterator<Item = (Option<&'a str>, RelMemberType, i64)> {
    r.members()
        .map(|m| (m.role().ok(), m.member_type, m.member_id))
}

fn connectivity<'a>(
    members: impl Iterator<Item = (Option<&'a str>, RelMemberType, i64)>,
    value: &str,
    builder: &mut GraphBuilder,
) {
    use osmpbf::RelMemberType::{Node, Way};
    let (mut from, mut via, mut to) = (None, None, None);
    for (role, ty, member) in members {
        let slot = match (role, ty) {
            (Some("from"), Way) => &mut from,
            (Some("via"), Node) => &mut via,
            (Some("to"), Way) => &mut to,
            (Some("from" | "via" | "to"), _) => return,
            _ => continue,
        };
        if slot.replace(member).is_some() {
            return;
        }
    }
    if let (Some(a), Some(v), Some(b)) = (from, via, to) {
        builder.add_connectivity(v, a, b, value);
    }
}

struct Fingerprinted<'a, R> {
    input: R,
    hash: &'a mut Sha256,
}
impl<R: Read> Read for Fingerprinted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.input.read(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
}

/// A missing reference leaves a gap in the indices. Never connect across it.
fn join(
    nodes: Sort<'_, 4>,
    ways: &mut Sort<'_, 6>,
    builder: &mut GraphBuilder,
    anchors: &HashSet<i64>,
    stats: &mut SpillStats,
) -> Result<()> {
    let mut rows = nodes.finish(stats)?.peekable();
    let mut current = None;
    let mut vertex = SHAPE;
    while let Some(row) = rows.next() {
        let [id, key, value, flags] = row?;
        if key == NODE {
            ensure!(
                current.is_none_or(|(prev, _, _)| prev != id),
                "duplicate node {id}"
            );
            current = Some((id, value, flags as u8));
            vertex = SHAPE;
            continue;
        }
        let Some((_, coord, pass)) = current.filter(|&(n, _, _)| n == id) else {
            builder.diagnostics.missing_refs += 1;
            continue;
        };
        let repeated = matches!(rows.peek(), Some(Ok(r)) if r[0] == id);
        if vertex == SHAPE
            && (repeated || pass != ALL || flags & SPLIT != 0 || anchors.contains(&id))
        {
            vertex = i64::from(builder.vertex(id, unpack(coord), pass)?.0);
        }
        ways.push([key, value, id, coord, vertex, flags & !SPLIT], stats)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Point {
    index: u32,
    node: i64,
    coord: Coord,
    vertex: Option<VertexId>,
}

fn fragment(
    builder: &mut GraphBuilder,
    way: i64,
    points: &[Point],
    class: u32,
    shape: &mut Vec<Coord>,
) -> Result<()> {
    if points.len() < 2 {
        return Ok(());
    }
    let mut first = points[0];
    let mut from = match first.vertex {
        Some(id) => id,
        None => builder.vertex(first.node, first.coord, ALL)?,
    };
    shape.clear();
    for (i, &p) in points.iter().enumerate().skip(1) {
        let to = match p.vertex {
            Some(id) => id,
            None if i + 1 == points.len() => builder.vertex(p.node, p.coord, ALL)?,
            None => {
                shape.push(p.coord);
                continue;
            }
        };
        let span = Span {
            way,
            first: first.index,
            last: p.index,
        };
        builder.classified_segment(from, to, span, shape, class)?;
        first = p;
        from = to;
        shape.clear();
    }
    Ok(())
}

fn segments(
    ways: Sort<'_, 6>,
    ferries: &HashMap<i64, Ferry>,
    builder: &mut GraphBuilder,
    stats: &mut SpillStats,
) -> Result<()> {
    let mut points = Vec::<Point>::new();
    let mut shape = Vec::new();
    let mut way = NODE;
    let mut class = 0;
    let mut cut = |builder: &mut GraphBuilder, way, points: &[Point], class| -> Result<()> {
        let class = match ferries.get(&way) {
            Some(_) if points.len() < 2 => None,
            Some(ferry) if class == FERRY => ferry.class(way, points, builder)?,
            _ => Some(class),
        };
        class.map_or(Ok(()), |class| {
            fragment(builder, way, points, class, &mut shape)
        })
    };
    for row in ways.finish(stats)? {
        let [id, idx, node, coord, vertex, attrs] = row?;
        let index = u32::try_from(idx)?;
        if let Some(last) = points.last() {
            ensure!(id != way || last.index < index, "duplicate way {way}");
            if way != id || index - last.index != 1 {
                cut(builder, way, &points, class)?;
                points.clear();
            }
        }
        way = id;
        class = u32::try_from(attrs)?;
        points.push(Point {
            index,
            node,
            coord: unpack(coord),
            vertex: (vertex != SHAPE).then_some(VertexId(vertex as u32)),
        });
    }
    cut(builder, way, &points, class)
}

pub fn build(path: &Path, options: &BuildOptions<'_>) -> Result<Graph> {
    ensure!(
        options.sort_bytes >= 128,
        "sort budget must be at least 128 bytes"
    );
    let start = Instant::now();
    let dir = tempfile::Builder::new()
        .prefix("rustroute-")
        .tempdir_in(options.temp_dir)?;
    let sort = options.sort_bytes / 2;
    let mut import = Import {
        ferries: HashMap::new(),
        nodes: Sort::new(dir.path(), sort),
        builder: GraphBuilder::new_in(dir.path())?,
        restrictions: vec![],
        stats: SpillStats::default(),
    };
    import.read(path)?;
    let Import {
        ferries,
        nodes,
        mut builder,
        restrictions,
        mut stats,
    } = import;
    tracing::info!(elapsed = ?start.elapsed(), runs = stats.runs, "read input");
    let anchors = restrictions.iter().filter_map(|r| r.via_node).collect();
    let mut ways = Sort::new(dir.path(), sort);
    join(nodes, &mut ways, &mut builder, &anchors, &mut stats)?;
    tracing::info!(elapsed = ?start.elapsed(), runs = stats.runs, "resolved nodes");
    segments(ways, &ferries, &mut builder, &mut stats)?;
    tracing::info!(elapsed = ?start.elapsed(), "cut ways into segments");
    let mut graph = builder.build()?;
    ensure!(
        !graph.segments().is_empty(),
        "no routable segments in input"
    );
    let (rules, diagnostics) = restriction::resolve(&graph, &restrictions);
    graph.set_diagnostics(diagnostics);
    graph.set_restrictions(rules)?;
    tracing::info!(elapsed = ?start.elapsed(), "connected segments");
    let graph = graph.optimize()?;
    let d = graph.diagnostics();
    tracing::info!(
        elapsed = ?start.elapsed(), runs = stats.runs,
        spill_bytes = stats.bytes, diagnostics = ?d, "built graph"
    );
    if options.strict {
        ensure!(
            *d == reroute_route_core::Diagnostics::default(),
            "incomplete input under strict import: {d:?}"
        );
    }
    Ok(graph)
}
