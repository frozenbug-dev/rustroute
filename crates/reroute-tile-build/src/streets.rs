//! Optional z15 geometry derived from the same OSM passes as Shortbread.
//! Direct features use OSM keys. Each tile owns its derived network features,
//! ordered by sorted way id and node id regardless of PBF worker scheduling.

use crate::pipeline::{BUFFER, Coverage};
use anyhow::{Context, Result};
use rayon::prelude::*;
use reroute_tile_core::{
    ColId, ColumnDef, ColumnType, EXTENT, LayerId, LayerSchema, RenderedFeature, TileCoord,
    TileGeom, Value, WorldPoint, lon_lat_to_world,
};
use reroute_tile_geom::{
    Polygon, RenderOptions, Ring, TileMask, WORLD_METERS, WorldGeom, render, render_tile, unfold,
};
use reroute_tile_osm::{Delta, NodeStore, OsmElement, OsmGeometry, project_e7};
use reroute_tile_sort::{FeatureStore, SortWriter, Sorter, Tile as Group, Writer, pack_key};
use reroute_tile_streets::{
    BridgeHeights, BridgeNode, Connectivity, CrossSection, Crossing, Decoder, Encoder, MarkingKind,
    PartKind, PocketArm, PocketShifts, Road, RoadSegment, Signal, Structure, StructureKind,
    add_slip_lanes, render_network_with_connectivity,
};
use std::{
    collections::BTreeMap,
    f64::consts::PI,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
use tracing::info;

pub(crate) const ZOOM: u8 = 15;
/// Twice the usual grid: about 0.1 m per unit at z15. `MapLibre` keeps every tile at 8192
/// units internally, so a finer grid would not show.
const STREET_EXTENT: u32 = 2 * EXTENT;
const SCALE: f64 = STREET_EXTENT as f64 / EXTENT as f64;
const COLUMNS: &[ColumnDef] = &[
    ColumnDef::new("kind", ColumnType::Str),
    ColumnDef::new("layer", ColumnType::I32),
    ColumnDef::new("structure", ColumnType::Str),
    ColumnDef::new("structure_type", ColumnType::Str),
    ColumnDef::new("surface", ColumnType::Str),
    ColumnDef::new("profile", ColumnType::Str),
    ColumnDef::new("height", ColumnType::F64),
    ColumnDef::new("turn", ColumnType::Str),
    ColumnDef::new("bearing", ColumnType::F64),
];

#[derive(Clone, Copy)]
enum Layer {
    Walking,
    Deck,
    Surface,
    Junction,
    Part,
    Marking,
    Edge,
    Arrow,
    Signal,
    Profile,
    Portal,
}

pub(crate) fn layers() -> [LayerSchema; 11] {
    [
        "pedestrian_areas",
        "bridge_areas",
        "street_surfaces",
        "intersections",
        "street_parts",
        "lane_markings",
        "structure_edges",
        "lane_arrows",
        "signals",
        "bridge_profiles",
        "tunnel_portals",
    ]
    .map(|name| LayerSchema {
        min_zoom: ZOOM,
        extent: STREET_EXTENT,
        name,
        columns: if name == "tunnel_portals" {
            const PORTAL: &[ColumnDef] = &[
                ColumnDef::new("portal", ColumnType::Str),
                ColumnDef::new("station", ColumnType::I32),
                ColumnDef::new("count", ColumnType::I32),
                ColumnDef::new("run", ColumnType::F64),
                ColumnDef::new("depth", ColumnType::F64),
                ColumnDef::new("strips", ColumnType::Str),
                ColumnDef::new("layer", ColumnType::I32),
            ];
            PORTAL
        } else if name == "bridge_profiles" {
            const PROFILE: &[ColumnDef] = &[
                ColumnDef::new("layer", ColumnType::I32),
                ColumnDef::new("height", ColumnType::F64),
                ColumnDef::new("depth", ColumnType::F64),
                ColumnDef::new("width", ColumnType::F64),
                ColumnDef::new("bearing", ColumnType::F64),
                ColumnDef::new("profile", ColumnType::Str),
                ColumnDef::new("station", ColumnType::I32),
                ColumnDef::new("path", ColumnType::Bool),
                // A separately mapped sidewalk, which the viewer lays beside its road.
                ColumnDef::new("sidewalk", ColumnType::Bool),
            ];
            PROFILE
        } else if name == "lane_arrows" {
            COLUMNS
        } else {
            &COLUMNS[..7]
        },
    })
}

pub(crate) struct Extension {
    first_layer: u8,
    coverage: Option<Coverage>,
    shared: SharedNodes,
    pass_one: OnceLock<PassOne>,
    /// Road ways from pass 2, by id.
    ways: Sorter,
    /// Segments by end node.
    junctions: Sorter,
    /// Segments, signals and crossings by derived tile.
    tiles: Sorter,
}

struct Tiles<'a, 'b> {
    out: &'a mut Writer<'b>,
    first: u8,
    owner: Option<TileCoord>,
    paint_masks: BTreeMap<i8, TileMask>,
    key: u64,
    elevation: Option<(ColId, Value)>,
}

impl Tiles<'_, '_> {
    fn add(&mut self, layer: Layer, structure: &Structure, kind: &str, geometry: &WorldGeom) {
        let mut attrs = vec![
            (ColId(0), Value::from(kind)),
            (ColId(1), Value::from(i32::from(structure.layer))),
        ];
        if let Some(tag) = structure.kind.tag() {
            attrs.push((ColId(2), tag.into()));
        }
        if let Some(subtype) = structure.subtype.as_deref() {
            attrs.push((ColId(3), subtype.into()));
        }
        // Only areas carry a surface; markings, edges and points are paint or objects.
        if let (
            Layer::Walking | Layer::Deck | Layer::Surface | Layer::Junction | Layer::Part,
            Some(surface),
        ) = (layer, structure.surface.as_deref())
        {
            attrs.push((ColId(4), surface.into()));
        }
        self.emit(layer, structure.layer, attrs, geometry);
    }

    fn emit(&mut self, layer: Layer, level: i8, attrs: Vec<(ColId, Value)>, geometry: &WorldGeom) {
        let opts = RenderOptions {
            extent: STREET_EXTENT,
            buffer: BUFFER * SCALE,
            // Adjacent street polygons share edges exactly (a junction's sidewalk is its
            // outline minus its carriageway). Simplifying each one on its own moves the
            // two sides of a shared edge apart, leaving slivers at high zooms.
            tolerance: 0.,
            min_size: 0.,
        };
        let mut attrs = attrs;
        if !matches!(layer, Layer::Profile)
            && let Some(attr) = &self.elevation
        {
            attrs.push(attr.clone());
            attrs.sort_by_key(|a| a.0.0);
        }
        let surface = matches!(layer, Layer::Surface)
            || (matches!(layer, Layer::Junction)
                && matches!(attrs.first(), Some((_, Value::Str(kind))) if kind.as_ref() == "carriageway"));
        let attrs = Arc::from(attrs);
        let owner = self.owner;
        let mut emit = |tile: TileCoord, mut geom: TileGeom| {
            if let Some(mask) = self.paint_masks.get_mut(&level) {
                if surface {
                    mask.add(&geom);
                } else if let (Layer::Marking, TileGeom::Polygons(paint)) = (layer, &mut geom) {
                    mask.clip(paint);
                    if paint.is_empty() {
                        return;
                    }
                }
            }
            if let TileGeom::Polygons(polygons) = &mut geom {
                unfold(polygons);
            }
            let layer = LayerId(self.first + layer as u8);
            self.out.add(
                pack_key(tile.tile_id(), layer.0, i32::from(level)),
                self.key,
                &RenderedFeature {
                    tile,
                    geom,
                    layer,
                    attrs: Arc::clone(&attrs),
                },
            );
        };
        if let Some(tile) = owner {
            render_tile(geometry, tile, &opts, |geom| emit(tile, geom));
        } else {
            render(geometry, ZOOM, &opts, emit);
        }
        self.key += 1;
    }

    fn markings(&mut self, s: &Structure, lines: Vec<(MarkingKind, Ring)>) {
        for (kind, line) in lines {
            let tag = match kind {
                MarkingKind::Stop => "stop",
                MarkingKind::Bus => "bus",
                MarkingKind::Cycle => "cycle",
                MarkingKind::CycleCrossing => "cycle_crossing",
                MarkingKind::ParkingSpace => "parking_space",
                MarkingKind::Parking => "parking",
                MarkingKind::Center => "center",
                MarkingKind::Edge => "edge",
                MarkingKind::Lane => "lane",
                MarkingKind::Step => "step",
            };
            self.add(Layer::Marking, s, tag, &WorldGeom::Line(line));
        }
    }

    fn portal(&mut self, portal: reroute_tile_streets::Portal) {
        let strips = portal
            .strips
            .iter()
            .map(|(strip, mark)| {
                let edge = match mark {
                    None => "",
                    Some(MarkingKind::Lane) => "dash",
                    Some(_) => "solid",
                };
                format!("{},{},{edge}", part(strip.kind), strip.width)
            })
            .collect::<Vec<_>>()
            .join("|");
        let id = Value::from(portal.node.to_string());
        let count = portal.points.len() as i32;
        for (i, p) in portal.points.into_iter().enumerate() {
            self.emit(
                Layer::Portal,
                portal.layer,
                vec![
                    (ColId(0), id.clone()),
                    (ColId(1), (i as i32).into()),
                    (ColId(2), count.into()),
                    (ColId(3), portal.run.into()),
                    (ColId(4), portal.depth.into()),
                    (ColId(5), strips.as_str().into()),
                    (ColId(6), i32::from(portal.layer).into()),
                ],
                &WorldGeom::Point(p),
            );
        }
    }

    fn profile(
        &mut self,
        segment: &RoadSegment<'_>,
        heights: &BridgeHeights,
        trims: [f64; 2],
        profile: &Value,
    ) {
        let level = segment.section.structure.layer;
        let sidewalk = segment.nodes[0] < 0
            && segment
                .section
                .parts
                .first()
                .is_some_and(|p| p.kind == PartKind::Sidewalk);
        for (i, p) in heights.samples(segment, trims).into_iter().enumerate() {
            self.emit(
                Layer::Profile,
                level,
                vec![
                    (ColId(0), i32::from(level).into()),
                    (ColId(1), p.height.into()),
                    (ColId(2), p.depth.into()),
                    (ColId(3), p.width.into()),
                    (ColId(4), p.bearing.into()),
                    (ColId(5), profile.clone()),
                    (ColId(6), (i as i32).into()),
                    (ColId(7), (segment.nodes[0] < 0).into()),
                    (ColId(8), sidewalk.into()),
                ],
                &WorldGeom::Point(p.point),
            );
        }
    }

    /// A walking path: one continuous pedestrian deck, with any cycle strip drawn
    /// on top. Walking paths draw no lane markings, only stair treads.
    fn walking(
        &mut self,
        segment: &RoadSegment<'_>,
        surface: Vec<Polygon>,
        parts: Vec<Vec<Polygon>>,
        markings: Vec<(MarkingKind, Ring)>,
    ) {
        let s = &segment.section.structure;
        let strips = &segment.section.parts;
        self.add(
            Layer::Walking,
            s,
            part(strips[0].kind),
            &WorldGeom::Polygons(surface),
        );
        for (strip, polygons) in strips.iter().zip(parts).skip(1) {
            self.add(
                Layer::Part,
                s,
                part(strip.kind),
                &WorldGeom::Polygons(polygons),
            );
        }
        let treads = markings.into_iter().filter(|m| m.0 == MarkingKind::Step);
        self.markings(s, treads.collect());
    }

    fn network(
        &mut self,
        segments: &[RoadSegment<'_>],
        crossings: &[Crossing],
        heights: &BridgeHeights,
        sources: &[u64],
        connectivity: &Connectivity,
    ) {
        let network = render_network_with_connectivity(
            segments,
            crossings,
            connectivity,
            |i| (sources[i] >> SEGMENT_BITS) as i64,
            self.owner.map(view),
        );
        for portal in reroute_tile_streets::tunnel_portals(segments, &network) {
            self.portal(portal);
        }
        // Only collect road geometry on levels that need zebra paint.
        for c in &network.crossings {
            self.paint_masks.entry(c.structure.layer).or_default();
        }
        for (node, j) in network.junctions {
            self.elevation = heights.height(node).map(|z| (ColId(6), z.into()));
            let s = &j.structure;
            for edge in j.edges {
                self.add(Layer::Edge, s, "edge", &WorldGeom::Line(edge));
            }
            self.markings(s, j.markings);
            for (k, p) in j.strips {
                self.add(Layer::Part, s, part(k), &WorldGeom::Polygons(p));
            }
            self.add(
                Layer::Junction,
                s,
                "sidewalk",
                &WorldGeom::Polygons(j.sidewalk),
            );
            self.add(
                Layer::Junction,
                s,
                "carriageway",
                &WorldGeom::Polygons(j.carriageway),
            );
        }
        for ((segment, street), source) in segments.iter().zip(network.roads).zip(sources) {
            let Some(street) = street else {
                continue;
            };
            self.elevation = None;
            if segment.section.structure.raised() {
                let profile = Value::from(source.to_string());
                self.elevation = Some((ColId(5), profile.clone()));
                self.profile(segment, heights, street.trims, &profile);
            }
            let s = &segment.section.structure;
            if s.edged() {
                for edge in street.edges {
                    self.add(Layer::Edge, s, "edge", &WorldGeom::Line(edge));
                }
            }
            if segment.section.walking_path() {
                self.walking(segment, street.surface, street.parts, street.markings);
                continue;
            }
            self.add(
                Layer::Surface,
                s,
                "road",
                &WorldGeom::Polygons(street.surface),
            );
            for (strip, p) in segment.section.parts.iter().zip(street.parts) {
                self.add(Layer::Part, s, part(strip.kind), &WorldGeom::Polygons(p));
            }
            self.markings(s, street.markings);
            for a in street.arrows {
                let mut attrs = vec![
                    (ColId(1), i32::from(s.layer).into()),
                    (ColId(7), a.turn.as_str().into()),
                    (ColId(8), a.bearing.into()),
                ];
                if let Some(tag) = s.kind.tag() {
                    attrs.push((ColId(2), tag.into()));
                }
                self.emit(Layer::Arrow, s.layer, attrs, &WorldGeom::Point(a.point));
            }
        }
        self.elevation = None;
        for c in network.crossings {
            if !c.polygons.is_empty() {
                self.add(
                    Layer::Marking,
                    &c.structure,
                    "crossing",
                    &WorldGeom::Polygons(c.polygons),
                );
            }
        }
    }
}

fn part(kind: PartKind) -> &'static str {
    match kind {
        PartKind::Driving(_) => "driving",
        PartKind::Footway => "footway",
        PartKind::Steps => "steps",
        PartKind::Pedestrian => "pedestrian",
        PartKind::Path => "path",
        PartKind::Sidewalk => "sidewalk",
        PartKind::Parking(_) => "parking",
        PartKind::CycleLane(_) => "cycle_lane",
        PartKind::CycleTrack(_) => "cycle_track",
        PartKind::Bus(_) => "bus",
        PartKind::Shoulder => "shoulder",
        PartKind::Turn => "turn",
    }
}

/// A parking lot at street level: `amenity=parking` without a building, roof deck or
/// underground garage, which belong to other layers or are not visible from above.
fn parking_lot(tags: &[(&str, &str)]) -> bool {
    let get = |key: &str| tags.iter().find(|(k, _)| *k == key).map(|p| p.1);
    get("amenity") == Some("parking")
        && get("building").is_none_or(|v| v == "no")
        && !matches!(
            get("parking"),
            Some("underground" | "multi-storey" | "rooftop" | "garage_boxes" | "carports")
        )
        && !matches!(get("location"), Some("underground" | "rooftop"))
        && get("indoor").is_none_or(|v| v == "no")
}

/// Node ids per chunk of [`SharedNodes`] (as a power of two). Chunks are allocated when a node
/// id in their range first shows up, so extracts only pay for the id ranges their roads use.
/// With 2^26 ids per chunk, Romania touched nearly every chunk and paid 3.2 GB like Europe.
const CHUNK_IDS: u32 = 16;
/// Node ids from here on (and negative ones) are counted in a map instead: OSM ids are below
/// 2^34 for years to come.
const MAX_NODE_ID: u64 = 1 << 36;

/// Node ids used more than once by road ways that are not paths: the junctions where ways are
/// split and that straightening keeps. Two bits per node id, set from many threads while the
/// ways are read, so the result does not depend on their order. Covering all of today's OSM
/// ids (about 13 billion) takes some 3.2 GB.
struct SharedNodes {
    chunks: Box<[OnceLock<Box<[AtomicU64]>>]>,
    /// Use counts of ids outside the chunks, capped at 2.
    others: Mutex<BTreeMap<i64, u8>>,
}

impl SharedNodes {
    fn new() -> Self {
        Self {
            chunks: (0..MAX_NODE_ID >> CHUNK_IDS)
                .map(|_| OnceLock::new())
                .collect(),
            others: Mutex::new(BTreeMap::new()),
        }
    }

    /// Memory the bitmaps take, in bytes.
    fn bytes(&self) -> usize {
        let chunk = 2 * (1 << (CHUNK_IDS - 6)) * size_of::<u64>();
        self.chunks.iter().filter(|c| c.get().is_some()).count() * chunk
    }

    /// The chunk of `id`, the word in each half, and the bit.
    fn locate(id: i64) -> Option<(usize, usize, u64)> {
        let id = u64::try_from(id).ok().filter(|&id| id < MAX_NODE_ID)?;
        let local = id & ((1 << CHUNK_IDS) - 1);
        Some((
            (id >> CHUNK_IDS) as usize,
            (local >> 6) as usize,
            1 << (local & 63),
        ))
    }

    fn add(&self, id: i64) {
        const WORDS: usize = 1 << (CHUNK_IDS - 6);
        let Some((chunk, word, bit)) = Self::locate(id) else {
            let mut others = self.others.lock().expect("lock poisoned");
            let n = others.entry(id).or_insert(0);
            *n = (*n + 1).min(2);
            return;
        };
        // The first half marks ids seen once, the second ids seen again.
        let words =
            self.chunks[chunk].get_or_init(|| (0..2 * WORDS).map(|_| AtomicU64::new(0)).collect());
        if words[word].fetch_or(bit, Ordering::Relaxed) & bit != 0 {
            words[WORDS + word].fetch_or(bit, Ordering::Relaxed);
        }
    }

    fn contains(&self, id: i64) -> bool {
        const WORDS: usize = 1 << (CHUNK_IDS - 6);
        match Self::locate(id) {
            Some((chunk, word, bit)) => self.chunks[chunk]
                .get()
                .is_some_and(|words| words[WORDS + word].load(Ordering::Relaxed) & bit != 0),
            None => self.others.lock().expect("lock poisoned").get(&id) == Some(&2),
        }
    }
}

/// What pass 1 found: nodes that straightening keeps, and the inputs of signals and crossings.
#[derive(Default)]
struct PassOne {
    signals: Vec<(i64, Signal)>,
    crossings: Vec<(i64, WorldPoint)>,
    /// Signal and crossing node ids, sorted.
    anchors: Vec<i64>,
}

impl PassOne {
    fn crossing(&self, id: i64) -> Option<WorldPoint> {
        self.crossings
            .binary_search_by_key(&id, |c| c.0)
            .ok()
            .map(|i| self.crossings[i].1)
    }
}

/// Nodes kept from pass 1, per worker: traffic controls and painted crossings.
#[derive(Default)]
pub(crate) struct NodeBlock {
    signals: Vec<(i64, Signal)>,
    crossings: Vec<(i64, WorldPoint)>,
}

/// A path leaving a crossing node: `(node, not a mapped crossing, way, position in the way,
/// direction)`. Crossings are painted from their nodes on the road; the paths only give the
/// direction the stripes run across it. Mapped crossings (`footway=crossing`) sort first.
type Across = (i64, bool, i64, usize, [f64; 2]);

/// Per-worker state of pass 2.
pub(crate) struct Block<'a> {
    ways: Option<SortWriter<'a>>,
    across: Vec<Across>,
    buf: Vec<u8>,
}

impl Block<'_> {
    /// Hands the buffered ways to the sorter and returns the crossing directions.
    pub(crate) fn finish(self) -> Vec<Across> {
        self.across
    }
}

struct Way {
    id: i64,
    refs: Vec<i64>,
    coords: Vec<[i32; 2]>,
    section: CrossSection,
    path: bool,
    restricted: bool,
}

// Segments appear in both endpoint sorts and in every neighbouring tile.
// Keep the PBF's original E7 coordinates until a worker needs world space.
fn encode_coords(e: &mut Encoder<'_>, coords: &[[i32; 2]]) {
    let (mut lon, mut lat) = (Delta::default(), Delta::default());
    e.u32(u32::try_from(coords.len()).expect("below 2^32 points"));
    for &[x, y] in coords {
        lon.write(i64::from(x), e.0);
        lat.write(i64::from(y), e.0);
    }
}

fn decode_coords(d: &mut Decoder<'_>) -> impl Iterator<Item = [i32; 2]> {
    let (mut lon, mut lat) = (Delta::default(), Delta::default());
    (0..d.u32()).map(move |_| [lon.read(&mut d.0) as i32, lat.read(&mut d.0) as i32])
}

impl Way {
    fn encode(&self, buf: &mut Vec<u8>) {
        buf.clear();
        let mut e = Encoder(buf);
        e.i64(self.id);
        e.u8(u8::from(self.path) | u8::from(self.restricted) << 1);
        e.u32(u32::try_from(self.refs.len()).expect("below 2^32 nodes"));
        let mut ids = Delta::default();
        for &id in &self.refs {
            ids.write(id, e.0);
        }
        encode_coords(&mut e, &self.coords);
        self.section.encode(&mut e);
    }

    fn decode(data: &[u8]) -> Self {
        let mut d = Decoder(data);
        let id = d.i64();
        let flags = d.u8();
        let mut ids = Delta::default();
        let refs = (0..d.u32()).map(|_| ids.read(&mut d.0)).collect();
        let coords = decode_coords(&mut d).collect();
        Self {
            id,
            path: flags & 1 != 0,
            restricted: flags & 2 != 0,
            refs,
            coords,
            section: CrossSection::decode(&mut d),
        }
    }

    /// Roads that crossings are painted on.
    fn shared_at(&self, i: usize, shared: impl Fn(i64) -> bool) -> bool {
        if self.path {
            self.section.structure.raised() && shared(-self.refs[i])
        } else {
            shared(self.refs[i])
        }
    }

    fn carries_crossings(&self) -> bool {
        !self.path && self.section.parts.iter().any(|p| p.kind.travel())
    }
}

/// Where a segment's neighborhood ends: z15 tiles `lo..=hi` in x and y.
type Rect = ([u32; 2], [u32; 2]);

/// The sorted records of a derived tile carry their kind in the top bits of the source, so a
/// tile's roads come first (by way id and segment), then signals and crossings (by node id).
const SIGNAL: u64 = 1 << 62;
const CROSSING: u64 = 2 << 62;
/// Segments of a way are numbered in 12 bits: ways have at most 2,000 nodes.
const SEGMENT_BITS: u32 = 12;

fn tile_key(tile: TileCoord) -> u64 {
    (u64::from(tile.x) << ZOOM | u64::from(tile.y)) << 32
}

fn segment_source(way: i64, seg: usize) -> u64 {
    assert!(seg < 1 << SEGMENT_BITS, "way {way} has too many segments");
    (way as u64) << SEGMENT_BITS | seg as u64
}

/// A segment as sorted: end nodes, line and the way's cross-section.
fn encode_segment(nodes: [i64; 2], coords: &[[i32; 2]], section: &CrossSection, buf: &mut Vec<u8>) {
    let mut e = Encoder(buf);
    let mut ids = Delta::default();
    ids.write(nodes[0], e.0);
    ids.write(nodes[1], e.0);
    encode_coords(&mut e, coords);
    section.encode(&mut e);
}

fn decode_segment(data: &[u8]) -> ([i64; 2], Ring, CrossSection) {
    let mut d = Decoder(data);
    let mut ids = Delta::default();
    let nodes = [ids.read(&mut d.0), ids.read(&mut d.0)];
    let line = decode_coords(&mut d).map(project_e7).collect();
    (nodes, line, CrossSection::decode(&mut d))
}

impl Extension {
    /// `dir` holds the street stage's sorts; each gets `budget` bytes of memory.
    pub(crate) fn new(
        first_layer: u8,
        coverage: Option<Coverage>,
        dir: &Path,
        budget: usize,
    ) -> Result<Self> {
        let sorter = |name: &str, shift| {
            let path = dir.join(name);
            Sorter::create(&path, budget, shift)
                .with_context(|| format!("creating {}", path.display()))
        };
        Ok(Self {
            first_layer,
            coverage,
            shared: SharedNodes::new(),
            pass_one: OnceLock::new(),
            ways: sorter("ways", 0)?,
            junctions: sorter("junctions", 0)?,
            tiles: sorter("tiles", 32)?,
        })
    }

    fn direct<'a, 'b>(&self, out: &'a mut Writer<'b>, key: u64) -> Tiles<'a, 'b> {
        Tiles {
            out,
            first: self.first_layer,
            elevation: None,
            owner: None,
            paint_masks: BTreeMap::new(),
            key,
        }
    }

    fn pass_one(&self) -> &PassOne {
        self.pass_one.get().expect("pass 1 finished")
    }

    pub(crate) fn node(&self, n: &OsmElement<'_>, nodes: &mut NodeBlock, out: &mut Writer<'_>) {
        let OsmGeometry::Node { lon, lat } = n.geometry else {
            return;
        };
        if Crossing::marked_node(n.tags) {
            nodes.crossings.push((n.id, lon_lat_to_world(lon, lat)));
        }
        if let Some(signal) = Signal::read(lon_lat_to_world(lon, lat), n.tags) {
            self.direct(out, n.id as u64).add(
                Layer::Signal,
                &signal.structure,
                "traffic_signals",
                &WorldGeom::Point(signal.point),
            );
            nodes.signals.push((n.id, signal));
        }
    }

    /// Keeps the signal and crossing nodes of pass 1 for the ways of pass 2.
    pub(crate) fn nodes_read(&self, blocks: Vec<NodeBlock>) {
        let mut pass = PassOne::default();
        for block in blocks {
            pass.signals.extend(block.signals);
            pass.crossings.extend(block.crossings);
        }
        pass.signals.sort_by_key(|s| s.0);
        pass.crossings.sort_unstable_by_key(|c| c.0);
        pass.anchors = pass
            .signals
            .iter()
            .map(|s| s.0)
            .chain(pass.crossings.iter().map(|c| c.0))
            .collect();
        pass.anchors.sort_unstable();
        pass.anchors.dedup();
        assert!(self.pass_one.set(pass).is_ok(), "pass 1 read once");
    }

    /// The pass 2 state of one worker; without the extension it only buffers nothing.
    pub(crate) fn block(ext: Option<&Self>) -> Block<'_> {
        Block {
            ways: ext.map(|e| e.ways.writer()),
            across: Vec::new(),
            buf: Vec::new(),
        }
    }

    pub(crate) fn area(
        &self,
        id: i64,
        tags: &[(&str, &str)],
        polygons: impl FnOnce() -> Vec<Polygon>,
        out: &mut Writer<'_>,
    ) -> bool {
        let mut structure = Structure::read(tags);
        let (layer, kind) = if tags.contains(&("man_made", "bridge")) {
            structure.kind = StructureKind::Bridge;
            (Layer::Deck, "deck")
        } else if let Some(kind) = PartKind::pedestrian_area(tags) {
            (Layer::Walking, part(kind))
        } else if parking_lot(tags) {
            (Layer::Surface, "parking")
        } else {
            return false;
        };
        let relation =
            tags.contains(&("type", "multipolygon")) || tags.contains(&("type", "boundary"));
        let mut areas = polygons();
        if matches!(layer, Layer::Surface) {
            areas = areas
                .into_iter()
                .flat_map(reroute_tile_streets::round_parking_lot)
                .collect();
        }
        self.direct(out, (id as u64) << 1 | u64::from(relation))
            .add(layer, &structure, kind, &WorldGeom::Polygons(areas));
        true
    }

    pub(crate) fn way(
        &self,
        w: &OsmElement<'_>,
        nodes: &NodeStore,
        block: &mut Block<'_>,
        out: &mut Writer<'_>,
    ) {
        let OsmGeometry::Way { refs } = w.geometry else {
            return;
        };
        if refs.len() < 2 || w.tags.is_empty() {
            return;
        }
        let points = || {
            refs.iter()
                .map(|id| nodes.get(*id))
                .collect::<Option<Ring>>()
        };
        if refs.len() >= 4
            && refs.first() == refs.last()
            && self.area(
                w.id,
                w.tags,
                || points().map_or_else(Vec::new, |ring| vec![vec![ring]]),
                out,
            )
        {
            return;
        }
        let Some(section) = CrossSection::read(w.tags) else {
            return;
        };
        let Some(coords) = refs
            .iter()
            .map(|&id| nodes.get_e7(id))
            .collect::<Option<Vec<_>>>()
        else {
            return;
        };
        let path = section.is_path();
        // Preserve the walking approaches outside the carriageway. The clip
        // removes asphalt overlap and the crossing node paints the stripes.
        if path {
            let pass = self.pass_one();
            let other = !w.tags.contains(&("footway", "crossing"));
            let mut projected = None;
            for (i, &id) in refs.iter().enumerate() {
                if pass.crossing(id).is_none() {
                    continue;
                }
                let line = projected.get_or_insert_with(|| {
                    coords.iter().copied().map(project_e7).collect::<Ring>()
                });
                let legs = [leg(line, (0..i).rev(), i), leg(line, i + 1..line.len(), i)];
                for (k, leg) in legs.into_iter().enumerate() {
                    if let Some(leg) = leg {
                        block.across.push((id, other, w.id, 2 * i + k, leg));
                    }
                }
            }
        }
        if !path || section.structure.raised() {
            for &id in refs {
                self.shared.add(if path { -id } else { id });
            }
        }
        let way = Way {
            id: w.id,
            refs: refs.to_vec(),
            coords,
            section,
            path,
            restricted: w
                .tags
                .iter()
                .any(|&(k, v)| k == "access" && matches!(v, "no" | "private")),
        };
        way.encode(&mut block.buf);
        if let Some(ways) = &mut block.ways {
            ways.add(w.id as u64, 0, &block.buf);
        }
    }
}

/// The z15 tiles whose derivation needs `line`: those it touches, widened beyond the
/// four-pixel output buffer so offsets, crosswalks and sidewalk cuts use the same context on
/// either side of a tile.
fn neighbors(line: &[WorldPoint]) -> Rect {
    const N: u32 = 1 << ZOOM;
    const MARGIN: f64 = 0.125;
    let mut lo = [N; 2];
    let mut hi = [0; 2];
    for p in line {
        for i in 0..2 {
            let v = p[i] * f64::from(N);
            lo[i] = lo[i].min(((v - MARGIN) as u32).min(N - 1));
            hi[i] = hi[i].max(((v + MARGIN) as u32).min(N - 1));
        }
    }
    (lo, hi)
}

/// What a tile can show, including its buffer, in world coordinates.
fn view(tile: TileCoord) -> [f64; 4] {
    let n = f64::from(1_u32 << tile.z);
    let buffer = BUFFER / f64::from(EXTENT);
    [
        (f64::from(tile.x) - buffer) / n,
        (f64::from(tile.y) - buffer) / n,
        (f64::from(tile.x + 1) + buffer) / n,
        (f64::from(tile.y + 1) + buffer) / n,
    ]
}

fn rect_tiles((lo, hi): Rect) -> impl Iterator<Item = TileCoord> {
    (lo[0]..=hi[0]).flat_map(move |x| (lo[1]..=hi[1]).map(move |y| TileCoord::new(ZOOM, x, y)))
}

fn rect_contains((lo, hi): Rect, tile: TileCoord) -> bool {
    (lo[0]..=hi[0]).contains(&tile.x) && (lo[1]..=hi[1]).contains(&tile.y)
}

/// Mapped nodes on a straight street scatter by decimetres, and every lane, curb and
/// marking is offset from them, so the noise shows as wobbly edges at high zooms. Drop
/// interior nodes within this distance of the line between their neighbours.
const STRAIGHTEN_M: f64 = 0.25;

/// Douglas–Peucker on each stretch between nodes that must stay: way ends, nodes shared
/// with another road (junctions) and nodes carrying signals or crossings (`anchors`, sorted).
fn straighten(w: &mut Way, shared: impl Fn(i64) -> bool, anchors: &[i64]) -> Ring {
    let mut line = w.coords.iter().copied().map(project_e7).collect::<Ring>();
    let n = w.refs.len();
    if n < 3 {
        return line;
    }
    let mut keep = (0..n)
        .map(|i| {
            i == 0
                || i == n - 1
                || w.shared_at(i, &shared)
                || anchors.binary_search(&w.refs[i]).is_ok()
        })
        .collect::<Vec<_>>();
    // World units per metre at this latitude (Web Mercator scale factor).
    let scale = WORLD_METERS / ((1.0 - 2.0 * line[0][1]) * PI).cosh();
    let tolerance = STRAIGHTEN_M / scale;
    let fixed = (0..n).filter(|&i| keep[i]).collect::<Vec<_>>();
    for pair in fixed.windows(2) {
        douglas_peucker(&line, pair[0], pair[1], tolerance, &mut keep);
    }
    if keep.iter().all(|&k| k) {
        return line;
    }
    let mut write = 0;
    for (read, kept) in keep.into_iter().enumerate() {
        if kept {
            w.refs[write] = w.refs[read];
            w.coords[write] = w.coords[read];
            line[write] = line[read];
            write += 1;
        }
    }
    w.refs.truncate(write);
    w.coords.truncate(write);
    line.truncate(write);
    line
}

fn douglas_peucker(
    line: &[WorldPoint],
    first: usize,
    last: usize,
    tolerance: f64,
    keep: &mut [bool],
) {
    let [ax, ay] = line[first];
    let [bx, by] = line[last];
    let (dx, dy) = (bx - ax, by - ay);
    let len = dx.hypot(dy);
    let mut far = (0., first);
    for (i, &[px, py]) in line.iter().enumerate().take(last).skip(first + 1) {
        let d = if len == 0. {
            (px - ax).hypot(py - ay)
        } else {
            ((px - ax) * dy - (py - ay) * dx).abs() / len
        };
        if d > far.0 {
            far = (d, i);
        }
    }
    if far.0 > tolerance {
        keep[far.1] = true;
        douglas_peucker(line, first, far.1, tolerance, keep);
        douglas_peucker(line, far.1, last, tolerance, keep);
    }
}

/// Direction from point `i` of a line to the first of `others` at least a metre away.
fn leg(line: &[WorldPoint], others: impl Iterator<Item = usize>, i: usize) -> Option<[f64; 2]> {
    let [x, y] = line[i];
    let metre = ((1.0 - 2.0 * y) * PI).cosh() / WORLD_METERS;
    let mut best = None;
    for j in others {
        let (dx, dy) = (line[j][0] - x, line[j][1] - y);
        let len = dx.hypot(dy);
        if len > 0. {
            best = Some([dx / len, dy / len]);
        }
        if len >= metre {
            break;
        }
    }
    best
}

/// The way people walk over a crossing node, from the paths that meet there: straight on
/// along two of them, or along a single one. None where they turn at the node, as on a
/// traffic island, because neither side then shows the line across the road.
fn walking_direction(legs: &[Across]) -> Option<[f64; 2]> {
    let straight = |legs: &[Across]| {
        let mut best: Option<(f64, [f64; 2])> = None;
        for (i, a) in legs.iter().enumerate() {
            for b in &legs[i + 1..] {
                let (u, v) = (a.4, b.4);
                let cos = u[0] * v[0] + u[1] * v[1];
                if cos < -0.7 && best.is_none_or(|b| cos < b.0) {
                    best = Some((cos, [u[0] - v[0], u[1] - v[1]]));
                }
            }
        }
        best.map(|(_, [x, y])| [x / x.hypot(y), y / x.hypot(y)])
    };
    let mapped = &legs[..legs.partition_point(|l| !l.1)];
    straight(mapped)
        .or_else(|| straight(legs))
        .or(match (mapped, legs) {
            ([one], _) | ([], [one]) => Some(one.4),
            _ => None,
        })
}

/// Paint a crossing at `line[i]`. Stripes run along the paths
/// through the node when there are any (`across`), otherwise straight across the road. The
/// line reaches past the whole cross-section and is cut to the carriageway when the tile is
/// derived.
fn node_crossing(
    section: &CrossSection,
    line: &[WorldPoint],
    i: usize,
    id: i64,
    point: WorldPoint,
    across: Option<[f64; 2]>,
) -> Option<Crossing> {
    let direction = across.or_else(|| {
        let [x, y] = tangent(line, i)?;
        Some([-y, x])
    })?;
    let width = section.parts.iter().map(|p| p.width).sum::<f64>();
    let scale = WORLD_METERS / ((1.0 - 2.0 * point[1]) * PI).cosh();
    let reach = (width + 3.) / scale;
    let [dx, dy] = direction;
    Some(Crossing {
        way_id: id,
        structure: section.structure.clone(),
        line: vec![
            [point[0] - reach * dx, point[1] - reach * dy],
            [point[0] + reach * dx, point[1] + reach * dy],
        ],
        at: Some(line[i]),
        mapped: across.is_some(),
    })
}

/// Unit direction of a line at one of its points, from its neighbours.
fn tangent(line: &[WorldPoint], i: usize) -> Option<[f64; 2]> {
    let a = line[i.saturating_sub(1)];
    let b = line[(i + 1).min(line.len() - 1)];
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = dx.hypot(dy);
    if len > 0. {
        Some([dx / len, dy / len])
    } else {
        None
    }
}

/// Splits a road at its shared nodes into `(end nodes, first and last index)` segments.
fn split(w: &Way, shared: impl Fn(i64) -> bool) -> Vec<([i64; 2], [usize; 2])> {
    let mut segments = Vec::new();
    let mut start = 0;
    for end in 1..w.refs.len() {
        if end + 1 != w.refs.len() && !w.shared_at(end, &shared) {
            continue;
        }
        // Paths keep their own endpoints and never create motor junctions.
        let nodes = if w.path {
            [-w.refs[start], -w.refs[end]]
        } else {
            [w.refs[start], w.refs[end]]
        };
        segments.push((nodes, [start, end]));
        start = end;
    }
    segments
}

/// Runs `f` on every group of `sorter` from all threads, each with its own `init` state.
fn par_groups<T>(
    sorter: &Sorter,
    init: impl Fn() -> T + Sync + Send,
    f: impl Fn(&mut T, Group<'_>) + Sync + Send,
) -> Result<()> {
    // Take ranges in key order as workers become available. Collecting all
    // parts would pin the spill files for distant ranges during this stage.
    sorter
        .parts()?
        .par_bridge()
        .try_for_each_init(init, |state, part| {
            for group in part?.load()?.tiles() {
                f(state, group);
            }
            Ok::<_, reroute_tile_sort::Error>(())
        })
        .context("reading sorted street data")
}

/// A crossing found on a road: `(node, way, position in the way, crossing)`.
type Candidate = (i64, i64, usize, Crossing);

/// Stage 1: straightens and splits each way, and files every segment under the tiles of its
/// neighborhood and under both its end nodes. Returns the crossings found on roads.
fn segment_ways(
    ways: &Sorter,
    tiles: &Sorter,
    junctions: &Sorter,
    shared: &SharedNodes,
    pass: &PassOne,
    across: &[Across],
    covered: &(impl Fn(TileCoord) -> bool + Sync),
) -> Result<Vec<Candidate>> {
    let candidates = Mutex::new(Vec::new());
    // Ground paths need only mark contacts with the raised path graph.
    let path_nodes = shared
        .others
        .lock()
        .expect("lock poisoned")
        .range(..0)
        .map(|(&id, _)| id)
        .collect::<Vec<_>>();
    par_groups(
        ways,
        || (tiles.writer(), junctions.writer(), Vec::new(), Vec::new()),
        |(tile_out, junction_out, buf, entry), group| {
            for data in group.features() {
                let mut way = Way::decode(data);
                if way.path && !way.section.structure.raised() {
                    for &id in &way.refs {
                        if path_nodes.binary_search(&-id).is_ok() {
                            junction_out.add((-id) as u64, segment_source(way.id, 0), &[0]);
                        }
                    }
                }
                let line = straighten(&mut way, |id| shared.contains(id), &pass.anchors);
                if way.carries_crossings() {
                    let mut found = Vec::new();
                    for (i, &id) in way.refs.iter().enumerate() {
                        let Some(point) = pass.crossing(id) else {
                            continue;
                        };
                        let first = across.partition_point(|a| a.0 < id);
                        let count = across[first..].partition_point(|a| a.0 == id);
                        let dir = walking_direction(&across[first..first + count]);
                        if let Some(c) = node_crossing(&way.section, &line, i, id, point, dir) {
                            found.push((id, way.id, i, c));
                        }
                    }
                    if !found.is_empty() {
                        candidates.lock().expect("lock poisoned").extend(found);
                    }
                }
                for (seg, (nodes, [start, end])) in split(&way, |id| shared.contains(id))
                    .into_iter()
                    .enumerate()
                {
                    let line = &line[start..=end];
                    let source = segment_source(way.id, seg);
                    buf.clear();
                    encode_segment(nodes, &way.coords[start..=end], &way.section, buf);
                    let rect = neighbors(line);
                    for tile in rect_tiles(rect).filter(|&t| covered(t)) {
                        tile_out.add(tile_key(tile), source, buf);
                    }
                    entry.clear();
                    for v in [rect.0[0], rect.0[1], rect.1[0], rect.1[1]] {
                        entry.extend_from_slice(&v.to_le_bytes());
                    }
                    // Skip geometry decoding at junctions without a bridge or a turn pocket.
                    entry.push(
                        u8::from(way.section.structure.raised())
                            | u8::from(way.section.has_pockets()) << 1
                            | u8::from(way.restricted) << 2,
                    );
                    entry.extend_from_slice(buf);
                    // A lone ground arm cannot carry a shift or trim into
                    // another road. Raised ends still feed the bridge graph.
                    for node in nodes.into_iter().filter(|&n| {
                        way.section.structure.raised() || (n >= 0 && shared.contains(n))
                    }) {
                        junction_out.add(node as u64, source, entry);
                    }
                }
            }
        },
    )?;
    Ok(candidates.into_inner().expect("lock poisoned"))
}

/// Files signals and the crossings at their nodes under the tiles that need them. The first
/// road way by id that holds a crossing node paints it.
fn file_nodes(tiles: &Sorter, pass: &PassOne, mut candidates: Vec<Candidate>) -> usize {
    candidates.sort_unstable_by_key(|&(node, way, i, _)| (node, way, i));
    candidates.dedup_by_key(|c| c.0);
    let mut out = tiles.writer();
    let mut buf = Vec::new();
    for (id, signal) in &pass.signals {
        buf.clear();
        signal.encode(&mut Encoder(&mut buf));
        for tile in rect_tiles(neighbors(&[signal.point])) {
            out.add(tile_key(tile), SIGNAL | *id as u64, &buf);
        }
    }
    for (id, _, _, crossing) in &candidates {
        buf.clear();
        crossing.encode(&mut Encoder(&mut buf));
        for tile in rect_tiles(neighbors(&crossing.line)) {
            out.add(tile_key(tile), CROSSING | *id as u64, &buf);
        }
    }
    candidates.len()
}

/// Metres to add to the line offset of a way, by id.
type Shifts = BTreeMap<i64, f64>;

/// Stage 2: a long segment's far junction can be outside a tile's neighborhood. Adds every arm
/// at a segment's ends to the segment's tiles, so trims never depend on the tile. Also finds
/// the ways to move sideways so that their through lanes line up beside a turn pocket.
fn file_arms(
    junctions: &Sorter,
    tiles: &Sorter,
    covered: &(impl Fn(TileCoord) -> bool + Sync),
) -> Result<(BridgeHeights, Shifts)> {
    let graph = Mutex::new(BTreeMap::new());
    let shifts = Mutex::new(PocketShifts::default());
    par_groups(
        junctions,
        || tiles.writer(),
        |out, group| {
            let id = group.tile_id as i64;
            let mut bridge = BridgeNode::default();
            let mut has_bridge = false;
            let mut ground = false;
            let mut pockets = false;
            let arms = group
                .entries()
                .filter_map(|(_, source, data)| {
                    if data.len() == 1 {
                        ground = true;
                        return None;
                    }
                    let v = |i: usize| {
                        u32::from_le_bytes(data[4 * i..4 * i + 4].try_into().expect("4 bytes"))
                    };
                    let segment = &data[17..];
                    pockets |= data[16] & 2 != 0;
                    if data[16] & 1 != 0 {
                        let ([a, b], line, section) = decode_segment(segment);
                        bridge.connect(if a == id { b } else { a }, &line, &section);
                        has_bridge = true;
                    } else {
                        ground = true;
                    }
                    Some((
                        source,
                        ([v(0), v(1)], [v(2), v(3)]),
                        segment,
                        data[16] & 4 != 0,
                    ))
                })
                .collect::<Vec<_>>();
            if has_bridge {
                graph
                    .lock()
                    .expect("lock poisoned")
                    .insert(id, (bridge, ground));
            }
            if id < 0 {
                return;
            }
            if pockets {
                let roads = arms
                    .iter()
                    .map(|&(source, _, data, _)| {
                        let (nodes, line, section) = decode_segment(data);
                        let way = (source >> SEGMENT_BITS) as i64;
                        (way, line, section, usize::from(nodes[1] == id))
                    })
                    .collect::<Vec<_>>();
                let mut pocket_arms = roads
                    .iter()
                    .map(|(way, line, section, end)| (*way, line.as_slice(), section, *end))
                    .collect::<Vec<PocketArm<'_>>>();
                if arms.len() == 3
                    && let Some(side) = arms.iter().position(|a| a.3)
                    && arms.iter().filter(|a| a.3).count() == 1
                    && roads[(side + 1) % 3]
                        .2
                        .continues_turn_pocket(&roads[(side + 2) % 3].2)
                {
                    pocket_arms.remove(side);
                }
                shifts.lock().expect("lock poisoned").observe(&pocket_arms);
            }
            for &(a, rect, ..) in &arms {
                for &(b, other, segment, _) in &arms {
                    if a == b {
                        continue;
                    }
                    for tile in rect_tiles(rect).filter(|&t| !rect_contains(other, t) && covered(t))
                    {
                        out.add(tile_key(tile), b, segment);
                    }
                }
            }
        },
    )?;
    Ok((
        BridgeHeights::solve(&graph.into_inner().expect("lock poisoned")),
        shifts.into_inner().expect("lock poisoned").resolve(),
    ))
}

/// Stage 3: derives each tile's network from its segments, signals and crossings. Returns the
/// number of tiles with roads.
fn derive_tiles(
    tiles: &Sorter,
    store: &FeatureStore,
    first_layer: u8,
    heights: &BridgeHeights,
    shifts: &Shifts,
    connectivity: &Connectivity,
) -> Result<u64> {
    let count = AtomicU64::new(0);
    par_groups(
        tiles,
        || store.writer(),
        |out, group| {
            let id = group.tile_id;
            let tile = TileCoord::new(ZOOM, (id >> ZOOM) as u32, (id & ((1 << ZOOM) - 1)) as u32);
            let mut roads = Vec::new();
            let mut signals = Vec::new();
            let mut crossings = Vec::new();
            let mut last = None;
            for (_, source, data) in group.entries() {
                if source >= CROSSING {
                    crossings.push(Crossing::decode(&mut Decoder(data)));
                } else if source >= SIGNAL {
                    signals.push(Signal::decode(&mut Decoder(data)));
                } else if last != Some(source) {
                    last = Some(source);
                    let (nodes, line, mut section) = decode_segment(data);
                    if let Some(&shift) = shifts.get(&((source >> SEGMENT_BITS) as i64)) {
                        section.shift(shift);
                    }
                    roads.push(Road {
                        source,
                        nodes,
                        line,
                        section,
                    });
                }
            }
            if roads.is_empty() {
                return;
            }
            count.fetch_add(1, Ordering::Relaxed);
            // Resolve the grade before junctions, crossings and portals use it.
            for i in 0..roads.len() {
                let road = &roads[i];
                let nearby = roads.iter().map(|r| (r.line.as_slice(), &r.section));
                if road.section.is_level_underpass(&road.line, nearby) {
                    roads[i].section.structure.kind = StructureKind::Covered;
                }
            }
            add_slip_lanes(&mut roads);
            let sources = roads.iter().map(|r| r.source).collect::<Vec<_>>();
            let segments = roads
                .iter()
                .map(|road| RoadSegment {
                    nodes: road.nodes,
                    line: &road.line,
                    section: &road.section,
                    signals: &signals,
                    crossings: &[],
                })
                .collect::<Vec<_>>();
            // Reserve the high bit for derived paths sharing a layer with OSM areas.
            Tiles {
                out,
                first: first_layer,
                elevation: None,
                owner: Some(tile),
                paint_masks: BTreeMap::new(),
                key: 1 << 63,
            }
            .network(&segments, &crossings, heights, &sources, connectivity);
        },
    )?;
    Ok(count.into_inner())
}

impl Extension {
    /// Derives the street networks once all OSM passes are done and the node store is freed.
    /// Each stage streams one sort into the next, so memory stays at the sort budgets, the
    /// shared-node bitmaps and the signal and crossing nodes.
    pub(crate) fn finish(
        self,
        blocks: Vec<Vec<Across>>,
        store: &FeatureStore,
        connectivity: &Connectivity,
    ) -> Result<()> {
        let Self {
            first_layer,
            coverage,
            shared,
            pass_one,
            ways,
            junctions,
            tiles,
        } = self;
        let pass = pass_one.into_inner().unwrap_or_default();
        let covered = |tile: TileCoord| coverage.as_ref().is_none_or(|c| c.contains(tile));

        let mut across = blocks.into_iter().flatten().collect::<Vec<_>>();
        across.sort_unstable_by_key(|&(node, other, way, i, _)| (node, other, way, i));

        let t = Instant::now();
        let candidates =
            segment_ways(&ways, &tiles, &junctions, &shared, &pass, &across, &covered)?;
        info!(
            ways = ways.len(),
            shared_nodes_mib = shared.bytes() >> 20,
            segment_tiles = tiles.len(),
            segment_ends = junctions.len(),
            elapsed = ?t.elapsed(),
            "streets: segments"
        );
        drop((ways, shared, across));
        let crossings = file_nodes(&tiles, &pass, candidates);
        drop(pass);

        let t = Instant::now();
        let (heights, shifts) = file_arms(&junctions, &tiles, &covered)?;
        info!(
            segment_tiles = tiles.len(),
            crossings,
            pockets = shifts.len(),
            elapsed = ?t.elapsed(),
            "streets: junction arms"
        );
        drop(junctions);

        let t = Instant::now();
        let count = derive_tiles(&tiles, store, first_layer, &heights, &shifts, connectivity)?;
        info!(tiles = count, elapsed = ?t.elapsed(), "streets: tiles");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e7(point: WorldPoint) -> [i32; 2] {
        let (lon, lat) = TileCoord::world_to_lon_lat(point);
        [(lon * 1e7).round() as i32, (lat * 1e7).round() as i32]
    }

    #[test]
    fn crossing_paths_show_the_way_people_walk() {
        let leg = |other, way, dir| (1, other, way, 0, dir);
        let (east, west, north) = ([1., 0.], [-1., 0.], [0., 1.]);
        // Straight on along two pieces, and on along the only one there is.
        let through = walking_direction(&[leg(false, 1, east), leg(false, 2, west)]);
        assert_eq!(through, Some(east));
        assert_eq!(walking_direction(&[leg(true, 1, north)]), Some(north));
        // A mapped crossing counts before the sidewalks that meet it.
        assert_eq!(
            walking_direction(&[
                leg(false, 1, north),
                leg(true, 2, east),
                leg(true, 3, [0.6, 0.8])
            ]),
            Some(north)
        );
        // A bend, as on a traffic island, says nothing about the road.
        assert_eq!(
            walking_direction(&[leg(false, 1, north), leg(false, 2, east)]),
            None
        );
        assert_eq!(walking_direction(&[]), None);
    }

    /// The shared-node test of a build over `ways`.
    fn shared_in(ways: &[Way]) -> SharedNodes {
        let shared = SharedNodes::new();
        for w in ways.iter().filter(|w| !w.path) {
            for &id in &w.refs {
                shared.add(id);
            }
        }
        shared
    }

    #[test]
    fn shared_nodes_count_ids_in_and_out_of_the_bitmaps() {
        let shared = SharedNodes::new();
        for id in [7, 7, 9, -3, -3, 1 << 40, 5 << 36, 5 << 36] {
            shared.add(id);
        }
        assert!(shared.contains(7) && shared.contains(-3) && shared.contains(5 << 36));
        assert!(!shared.contains(9) && !shared.contains(1 << 40) && !shared.contains(8));
        assert_eq!(shared.bytes(), 2 * (1 << (CHUNK_IDS - 6)) * 8);
    }

    #[test]
    fn ways_and_segments_survive_encoding() {
        let way = Way {
            id: 12,
            refs: vec![i64::MAX, i64::MIN, 3],
            coords: vec![
                [-1_800_000_000, 900_000_000],
                [1_800_000_000, -900_000_000],
                [74_211_372, 437_379_413],
            ],
            section: CrossSection::read(&[("highway", "primary"), ("lanes", "4")]).unwrap(),
            path: false,
            restricted: true,
        };
        let mut buf = Vec::new();
        way.encode(&mut buf);
        let back = Way::decode(&buf);
        assert!(back.restricted);
        assert_eq!(
            (back.id, &back.refs, &back.coords, back.path),
            (12, &way.refs, &way.coords, false)
        );
        assert_eq!(format!("{:?}", back.section), format!("{:?}", way.section));
        buf.clear();
        encode_segment([i64::MIN, i64::MAX], &way.coords, &way.section, &mut buf);
        let (nodes, line, section) = decode_segment(&buf);
        assert_eq!(nodes, [i64::MIN, i64::MAX]);
        assert_eq!(
            line,
            way.coords.into_iter().map(project_e7).collect::<Ring>()
        );
        assert_eq!(format!("{section:?}"), format!("{:?}", way.section));
    }

    #[test]
    fn adjacent_street_nodes_use_small_deltas() {
        let coords: Vec<_> = (0..100)
            .map(|i| [74_211_372 + i * 565, 437_379_413 - i * 403])
            .collect();
        let mut bytes = Vec::new();
        encode_coords(&mut Encoder(&mut bytes), &coords);
        assert!(bytes.len() <= 4 * coords.len() + 16);
        assert_eq!(
            decode_coords(&mut Decoder(&bytes)).collect::<Vec<_>>(),
            coords
        );
    }

    #[test]
    fn junction_sort_keeps_shared_and_raised_ends() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("reroute-junctions-{}", std::process::id()));
        let ext = Extension::new(0, None, &dir, 1 << 20)?;
        let mut writer = ext.ways.writer();
        for (id, refs, bridge) in [(1, [1, 2], "no"), (2, [2, 3], "yes")] {
            let way = Way {
                id,
                refs: refs.to_vec(),
                coords: refs.map(|n| [n as i32 * 1_000, 0]).to_vec(),
                section: CrossSection::read(&[("highway", "primary"), ("bridge", bridge)]).unwrap(),
                path: false,
                restricted: false,
            };
            for node in refs {
                ext.shared.add(node);
            }
            let mut buf = Vec::new();
            way.encode(&mut buf);
            writer.add(id as u64, 0, &buf);
        }
        drop(writer);
        segment_ways(
            &ext.ways,
            &ext.tiles,
            &ext.junctions,
            &ext.shared,
            &PassOne::default(),
            &[],
            &|_| true,
        )?;
        let mut groups = Vec::new();
        for part in ext.junctions.parts()? {
            for group in part?.load()?.tiles() {
                groups.push((group.tile_id, group.features().len()));
            }
        }
        // Node 1 is a lone ground end. Node 3 still constrains the bridge.
        assert_eq!(groups, [(2, 2), (3, 1)]);
        drop(ext);
        std::fs::remove_dir(&dir)?;
        Ok(())
    }

    #[test]
    fn shared_road_nodes_split_both_ways_but_footways_do_not() {
        let way = |id, refs: Vec<i64>, path| Way {
            id,
            coords: refs.iter().map(|n| [*n as i32, 0]).collect(),
            refs,
            section: CrossSection::read(&[(
                "highway",
                if path { "footway" } else { "residential" },
            )])
            .unwrap(),
            path,
            restricted: false,
        };
        let ways = [
            way(1, vec![1, 2, 3, 4], false),
            way(2, vec![5, 2, 6], false),
            way(3, vec![2, 3], true),
        ];
        let shared = shared_in(&ways);
        let split = |w: &Way| split(w, |id| shared.contains(id));
        assert_eq!(split(&ways[0]), [([1, 2], [0, 1]), ([2, 4], [1, 3])]);
        assert_eq!(split(&ways[1]), [([5, 2], [0, 1]), ([2, 6], [1, 2])]);
        let path = split(&ways[2]);
        assert_eq!(path.len(), 1);
        assert!(path[0].0.iter().all(|&id| id < 0));
    }

    #[test]
    fn raised_paths_split_at_stair_landings_without_splitting_motor_roads() {
        let mut path = Way {
            id: 1,
            refs: vec![10, 11, 12],
            coords: vec![[0, 0], [1_000, 0], [2_000, 0]],
            section: CrossSection::read(&[("highway", "footway"), ("bridge", "yes")]).unwrap(),
            path: true,
            restricted: false,
        };
        let shared = |id| id == -11;
        straighten(&mut path, shared, &[]);
        assert_eq!(
            split(&path, shared),
            [([-10, -11], [0, 1]), ([-11, -12], [1, 2])]
        );
        path.path = false;
        assert_eq!(split(&path, shared), [([10, 12], [0, 2])]);
    }

    #[test]
    fn only_street_level_parking_lots_are_surfaces() {
        assert!(parking_lot(&[("amenity", "parking")]));
        assert!(parking_lot(&[
            ("amenity", "parking"),
            ("parking", "surface")
        ]));
        assert!(parking_lot(&[("amenity", "parking"), ("building", "no")]));
        assert!(!parking_lot(&[
            ("amenity", "parking"),
            ("parking", "underground")
        ]));
        assert!(!parking_lot(&[
            ("amenity", "parking"),
            ("parking", "multi-storey")
        ]));
        assert!(!parking_lot(&[("amenity", "parking"), ("building", "yes")]));
        assert!(!parking_lot(&[("amenity", "parking_space")]));
    }

    #[test]
    fn straightening_drops_scatter_but_keeps_junctions_and_bends() {
        // About 0.1 m of scatter per metre-scale unit at the equator: 1 m = 1 / WORLD_METERS.
        let m = 1. / WORLD_METERS;
        let way = |id, refs: Vec<i64>, line: Ring| Way {
            id,
            refs,
            coords: line.into_iter().map(e7).collect(),
            section: CrossSection::read(&[("highway", "residential")]).unwrap(),
            path: false,
            restricted: false,
        };
        let mut ways = vec![
            way(
                1,
                vec![1, 2, 3, 4, 5, 6],
                [
                    [0., 0.],
                    [10., 0.1],
                    [20., -0.1],
                    [30., 0.],
                    [40., 0.1],
                    [40., 20.],
                ]
                .map(|[x, y]| [0.5 + x * m, 0.5 + y * m])
                .to_vec(),
            ),
            way(
                2,
                vec![3, 7],
                vec![[0.5 + 20. * m, 0.5], [0.5 + 20. * m, 0.5 + 10. * m]],
            ),
        ];
        let shared = shared_in(&ways);
        for w in &mut ways {
            straighten(w, |id| shared.contains(id), &[]);
        }
        // Node 3 joins way 2 and node 5 is the bend; 2 and 4 are scatter.
        assert_eq!(ways[0].refs, [1, 3, 5, 6]);
        assert_eq!(ways[0].coords.len(), 4);
        assert_eq!(ways[1].refs, [3, 7]);
    }

    #[test]
    fn crossing_nodes_follow_their_way_or_cross_the_road_square() {
        let m = 1. / WORLD_METERS;
        let at = |x: f64, y: f64| [0.5 + x * m, 0.5 + y * m];
        let line = [at(0., 0.), at(10., 0.), at(20., 0.), at(30., 0.)];
        let section = CrossSection::read(&[("highway", "residential")]).unwrap();
        // A diagonal crossing way through node 2; node 3 has none.
        let across = tangent(&[at(5., -5.), at(10., 0.), at(15., 5.)], 1);
        let crossings = [
            node_crossing(&section, &line, 1, 2, at(10., 0.), across).unwrap(),
            node_crossing(&section, &line, 2, 3, at(20., 0.), None).unwrap(),
        ];
        let direction = |c: &Crossing| {
            let [a, b] = [c.line[0], c.line[1]];
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            [dx / dx.hypot(dy), dy / dx.hypot(dy)]
        };
        let [dx, dy] = direction(&crossings[0]);
        assert!((dx - dy).abs() < 1e-9 && dx > 0., "diagonal: {dx} {dy}");
        let [dx, dy] = direction(&crossings[1]);
        assert!(
            dx.abs() < 1e-9 && (dy.abs() - 1.).abs() < 1e-9,
            "square: {dx} {dy}"
        );
        assert_eq!(crossings[1].at, Some(at(20., 0.)));
    }

    #[test]
    fn junction_on_a_tile_corner_reaches_each_neighbor_once() {
        let mut tiles = rect_tiles(neighbors(&[[0.5, 0.5], [0.5, 0.5]])).collect::<Vec<_>>();
        assert_eq!(tiles.len(), 4);
        tiles.dedup();
        assert_eq!(tiles.len(), 4);
    }

    #[test]
    fn areas_that_rounding_folds_over_are_rebuilt() -> Result<()> {
        // A square with a hairline at one corner, whose two sides swapped places.
        let ring = [
            [0, 0],
            [100, 0],
            [100, 100],
            [101, 129],
            [103, 155],
            [100, 100],
            [0, 100],
        ];
        let dir = std::env::temp_dir().join(format!("reroute-street-fold-{}", std::process::id()));
        let budget = 1 << 20;
        let ext = Extension::new(0, None, &dir, budget)?;
        let store = FeatureStore::create(
            &dir.join("features"),
            reroute_tile_sort::Backend::Spill { budget },
        )?;
        let world = |v: i32| 0.5 + f64::from(v + 1000) / f64::from(STREET_EXTENT << ZOOM);
        ext.direct(&mut store.writer(), 0).add(
            Layer::Part,
            &Structure::default(),
            "driving",
            &WorldGeom::Polygons(vec![vec![ring.map(|p| p.map(world)).to_vec()]]),
        );
        let mut corners = Vec::new();
        for part in store.parts()? {
            for group in part?.load()?.tiles() {
                for data in group.features() {
                    let feature = reroute_tile_core::decode_feature(data)?;
                    let TileGeom::Polygons(polygons) = feature.geom else {
                        panic!("expected an area")
                    };
                    corners.extend(polygons.iter().flatten().map(Vec::len));
                }
            }
        }
        corners.sort_unstable();
        assert_eq!(corners, [3, 4], "the hairline is a part of its own");
        drop(store);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn short_merge_and_split_match_across_a_tile_boundary() -> Result<()> {
        // A 13 m five-lane way straddles the equator's central tile column boundary.
        // Each tile derives its own joins. Check both joins in the shared buffer
        // as well as the road between them, after clipping and rounding.
        let dir =
            std::env::temp_dir().join(format!("rustile-street-border-{}", std::process::id()));
        let budget = 1 << 20;
        let ext = Extension::new(0, None, &dir, budget)?;
        let store = FeatureStore::create(
            &dir.join("features"),
            reroute_tile_sort::Backend::Spill { budget },
        )?;
        let point = |[x, y]: [f64; 2]| {
            [
                0.5 + x / WORLD_METERS,
                0.5 + 0.5 / f64::from(1u32 << ZOOM) - y / WORLD_METERS,
            ]
        };
        let a = [-6.5, 0.];
        let b = [6.5, 0.];
        let mut writer = ext.ways.writer();
        for (id, refs, points, lanes) in [
            (10, [1, 2], [a, b], "5"),
            (11, [3, 1], [[-65., 17.], a], "3"),
            (12, [4, 1], [[-65., -10.], a], "2"),
            (13, [2, 5], [b, [65., 10.]], "2"),
            (14, [2, 6], [b, [65., -17.]], "3"),
        ] {
            let way = Way {
                id,
                refs: refs.to_vec(),
                coords: points.map(point).map(e7).to_vec(),
                path: false,
                restricted: false,
                section: CrossSection::read(&[
                    ("highway", "residential"),
                    ("oneway", "yes"),
                    ("lanes", lanes),
                ])
                .unwrap(),
            };
            for node in refs {
                ext.shared.add(node);
            }
            let mut buf = Vec::new();
            way.encode(&mut buf);
            writer.add(id as u64, 0, &buf);
        }
        drop(writer);
        let mut c = Connectivity::default();
        c.insert(2, 10, 13, "1:1|2:2");
        c.insert(2, 10, 14, "3:1|4:2|5:3");
        ext.finish(vec![], &store, &c)?;
        let mut seen = Vec::new();
        for part in store.parts()? {
            for group in part?.load()?.tiles() {
                let mut cuts = [vec![], vec![], vec![]];
                for data in group.features() {
                    let feature = reroute_tile_core::decode_feature(data)?;
                    if feature.layer != LayerId(Layer::Marking as u8) {
                        continue;
                    }
                    let TileGeom::Lines(lines) = feature.geom else {
                        panic!("expected lane lines")
                    };
                    let edge = if feature.tile.x == 1 << (ZOOM - 1) {
                        0
                    } else {
                        STREET_EXTENT as i32
                    };
                    for line in lines {
                        for pair in line.windows(2) {
                            let [[x, y], [u, v]] = [pair[0], pair[1]];
                            for (cut, dx) in cuts.iter_mut().zip([-67, 0, 67]) {
                                if (x.min(u)..x.max(u)).contains(&(edge + dx)) {
                                    assert_eq!(y, v);
                                    cut.push(y - STREET_EXTENT as i32 / 2);
                                }
                            }
                        }
                    }
                }
                for mut cut in cuts {
                    cut.sort_unstable();
                    // Three metres per lane at the equator is 20.1 tile units.
                    assert_eq!(cut, [-30, -10, 10, 30]);
                }
                seen.push(group.tile_id);
            }
        }
        drop(store);
        std::fs::remove_dir_all(dir)?;
        seen.sort_unstable();
        let mut expected = [16383, 16384].map(|x| TileCoord::new(ZOOM, x, 16384).tile_id());
        expected.sort_unstable();
        assert_eq!(seen, expected);
        Ok(())
    }
}
