//! Join nodes to way occurrences, then restore way order. Both sorts can spill.
use super::{
    restriction::{self, Raw},
    spill::{Sort, SpillStats},
};
use anyhow::{Context, Result, ensure};
use osmpbf::{BlobDecode, BlobReader, Element, Way};
use rustroute_core::{
    ALL, Coord, Graph, GraphBuilder, Span, VertexId,
    access::{Facts, Tags},
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::time::Instant;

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

fn pack(lat: i32, lon: i32) -> i64 {
    (i64::from(lat) << 32) | i64::from(lon as u32)
}
fn unpack(value: i64) -> Coord {
    Coord {
        lat_e7: (value >> 32) as i32,
        lon_e7: value as i32,
    }
}

struct Import<'a> {
    nodes: Sort<'a, 4>,
    builder: GraphBuilder,
    classes: HashMap<Facts, u32>,
    restrictions: Vec<Raw>,
    stats: SpillStats,
}

impl Import<'_> {
    fn node(&mut self, id: i64, lat: i32, lon: i32, tags: Tags<'_>) -> Result<()> {
        let pass = if tags.0.is_empty() {
            ALL
        } else {
            if tags.conditional() {
                self.builder.diagnostics.conditional_objects += 1;
            }
            if tags.contextual() {
                self.builder.contextual_node(id, tags.facts());
            }
            // A control keeps its node as a vertex, since it is no longer a plain `ALL`.
            tags.pass() | tags.controls()
        };
        self.nodes
            .push([id, NODE, pack(lat, lon), i64::from(pass)], &mut self.stats)
    }

    fn way(&mut self, w: &Way<'_>, tags: Tags<'_>) -> Result<()> {
        if tags.get("highway").is_none() {
            return Ok(());
        }
        if tags.conditional() {
            self.builder.diagnostics.conditional_objects += 1;
        }
        let facts = tags.facts();
        let class = if let Some(&class) = self.classes.get(&facts) {
            class
        } else {
            let (class, facts) = if tags.potential().is_some() {
                let id = self.builder.add_class(facts)?;
                (id, self.builder.class_facts(id).expect("new class").clone())
            } else {
                (0, facts)
            };
            self.classes.insert(facts, class);
            class
        };
        if class == 0 {
            return Ok(());
        }
        ensure!(w.id() != NODE, "unsupported way ID");
        let attrs = i64::from(class);
        let refs = w.refs().collect::<Vec<_>>();
        let count = refs.len();
        if count < 2 {
            return Ok(());
        }
        let ring = refs[0] == refs[count - 1];
        for (i, &node) in refs.iter().enumerate() {
            let split = i == 0 || i == count - 1 || (ring && i == count / 2);
            let flags = if split { attrs | SPLIT } else { attrs };
            self.nodes
                .push([node, w.id(), i as i64, flags], &mut self.stats)?;
        }
        Ok(())
    }

    fn read(&mut self, path: &Path) -> Result<()> {
        let file = BufReader::new(
            File::open(path).with_context(|| format!("opening {}", path.display()))?,
        );
        let mut hash = Sha256::new();

        let mut blobs = BlobReader::new(Fingerprinted {
            input: file,
            hash: &mut hash,
        });
        let first = blobs.next().context("missing PBF header")??;
        let header = first.to_headerblock()?;
        for feature in header.required_features() {
            ensure!(
                matches!(
                    feature.as_str(),
                    "OsmSchema-V0.6" | "DenseNodes" | "LocationsOnWays" | "Sort.Type_then_ID"
                ),
                "unsupported PBF feature {feature}"
            );
        }
        for blob in blobs {
            let blob = blob?;
            let BlobDecode::OsmData(block) = blob.decode()? else {
                anyhow::bail!("expected OSMData block")
            };
            let mut tags = Vec::new();
            for element in block.elements() {
                tags.clear();
                match element {
                    Element::Node(n) => {
                        tags.extend(n.tags());
                        self.node(n.id(), n.decimicro_lat(), n.decimicro_lon(), Tags(&tags))?;
                    }
                    Element::DenseNode(n) => {
                        tags.extend(n.tags());
                        self.node(n.id(), n.decimicro_lat(), n.decimicro_lon(), Tags(&tags))?;
                    }
                    Element::Way(w) => {
                        tags.extend(w.tags());
                        self.way(&w, Tags(&tags))?;
                    }
                    Element::Relation(r) => {
                        tags.extend(r.tags());
                        restriction::collect(
                            &r,
                            Tags(&tags),
                            &mut self.restrictions,
                            &mut self.builder.diagnostics,
                        );
                    }
                }
            }
        }
        self.builder.source_sha256 = hash.finalize().into();
        Ok(())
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

fn segments(ways: Sort<'_, 6>, builder: &mut GraphBuilder, stats: &mut SpillStats) -> Result<()> {
    let mut points = Vec::<Point>::new();
    let mut shape = Vec::new();
    let mut way = NODE;
    let mut class = 0;
    for row in ways.finish(stats)? {
        let [id, idx, node, coord, vertex, attrs] = row?;
        let index = u32::try_from(idx)?;
        if let Some(last) = points.last() {
            ensure!(id != way || last.index < index, "duplicate way {way}");
            if way != id || index - last.index != 1 {
                fragment(builder, way, &points, class, &mut shape)?;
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
    fragment(builder, way, &points, class, &mut shape)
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
        nodes: Sort::new(dir.path(), sort),
        builder: GraphBuilder::default(),
        classes: HashMap::new(),
        restrictions: vec![],
        stats: SpillStats::default(),
    };
    import.read(path)?;
    drop(import.classes);
    let Import {
        nodes,
        mut builder,
        classes: _,
        restrictions,
        mut stats,
    } = import;
    tracing::info!(elapsed = ?start.elapsed(), runs = stats.runs, "read input");
    let anchors = restrictions.iter().filter_map(|r| r.via_node).collect();
    let mut ways = Sort::new(dir.path(), sort);
    join(nodes, &mut ways, &mut builder, &anchors, &mut stats)?;
    tracing::info!(elapsed = ?start.elapsed(), runs = stats.runs, "resolved nodes");
    segments(ways, &mut builder, &mut stats)?;
    let mut graph = builder.build()?;
    ensure!(
        !graph.segments().is_empty(),
        "no routable segments in input"
    );
    restriction::resolve(&mut graph, &restrictions)?;
    let d = graph.diagnostics();
    tracing::info!(
        elapsed = ?start.elapsed(), runs = stats.runs,
        spill_bytes = stats.bytes, diagnostics = ?d, "built graph"
    );
    if options.strict {
        ensure!(
            *d == rustroute_core::Diagnostics::default(),
            "incomplete input under strict import: {d:?}"
        );
    }
    Ok(graph)
}
