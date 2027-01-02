//! Keep source geometry until the buildings pass, resolve complexes in spatial batches and
//! replay clipped pieces with one assignment per source and level. The batches have no semantic
//! meaning. A corridor spanning cells forces those cells into the same batch.

mod resolve;
mod spatial;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, ensure};
use reroute_tile_core::{
    ColId, FeatureCollector, GeomKind, LayerId, Profile, RenderedFeature, SourceFeature, Value,
    WorldPoint, decode_feature, encode_feature,
};
use reroute_tile_geom::{Polygon, Ring, WorldGeom};
use reroute_tile_shortbread::{
    INDOOR_ZOOM, INTERIOR_LAYERS, indoor_areas, indoor_id, indoor_lines, indoor_points,
};
use reroute_tile_sort::{FeatureStore, Writer};
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::pipeline::{Geometry, Renderer};
use spatial::{Bounds, Groups};

#[derive(Debug, Default)]
pub(crate) struct Pieces {
    data: Vec<u8>,
    levels: Vec<f64>,
    kind: Option<Box<str>>,
    place: bool,
    polygon: bool,
}

impl Pieces {
    pub(crate) fn add(&mut self, key: u64, source: u64, feature: &RenderedFeature) {
        self.data.extend(key.to_le_bytes());
        self.data.extend(source.to_le_bytes());
        let pos = self.data.len();
        self.data.extend([0; 4]);
        encode_feature(feature, &mut self.data);
        let len = u32::try_from(self.data.len() - pos - 4).expect("a piece is below 4 GiB");
        self.data[pos..pos + 4].copy_from_slice(&len.to_le_bytes());
    }

    pub(crate) fn observe(&mut self, layer: LayerId, attrs: &[(ColId, Value)], column: ColId) {
        let get = |id| attrs.iter().find(|(col, _)| *col == id).map(|(_, v)| v);
        if let Some(Value::F64(level)) = get(column) {
            self.levels.push(*level);
        }
        if layer == indoor_points::ID {
            let text = |id| match get(id) {
                Some(Value::Str(v)) => Some(v.as_ref()),
                _ => None,
            };
            self.place = !matches!(
                text(indoor_points::KIND),
                None | Some("door" | "entrance" | "elevator")
            ) && !matches!(
                text(indoor_points::SUBKIND),
                Some(
                    "clock"
                        | "bench"
                        | "waste_basket"
                        | "parking"
                        | "parking_space"
                        | "vending_machine"
                )
            );
        } else if self.kind.is_none()
            && (layer == indoor_areas::ID || layer == indoor_lines::ID)
            && let Some(Value::Str(v)) = get(if layer == indoor_areas::ID {
                indoor_areas::KIND
            } else {
                indoor_lines::KIND
            })
        {
            self.kind = Some(v.clone());
            self.polygon = layer == indoor_areas::ID;
        }
    }
}

/// One original element. Multiple labels, tile fragments or repeated levels never multiply it.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Item {
    source: u64,
    names: [Option<String>; 5],
    levels: Vec<f64>,
    kind: String,
    explicit: bool,
    below: bool,
    indoor: bool,
    destination: Option<String>,
    drawn_bytes: usize,
    point: Option<WorldPoint>,
    line: Ring,
    nodes: Vec<i64>,
    polygons: Vec<Polygon>,
}

impl Item {
    fn new(f: &SourceFeature<'_>) -> Self {
        Self {
            source: f.source_key(),
            names: ["name", "name:en", "name:de", "name:fi", "name:sv"]
                .map(|k| f.tag(k).map(str::to_owned)),
            explicit: f.has("level") || f.has("repeat_on"),
            below: f.is("location", "underground")
                || f.is_truthy("tunnel")
                || f.tag("layer").is_some_and(|s| s.starts_with('-')),
            indoor: f.has("indoor") || f.is("highway", "corridor"),
            ..Self::default()
        }
    }
    fn points(&self) -> impl Iterator<Item = &WorldPoint> {
        self.point
            .iter()
            .chain(&self.line)
            .chain(self.polygons.iter().flatten().flatten())
    }
    fn bounds(&self) -> Bounds {
        Bounds::of(self.points())
    }
}

#[derive(Debug)]
struct Record {
    bounds: Bounds,
    source: u64,
    offset: u64,
    metadata: u32,
    pieces: u32,
}

#[derive(Debug)]
struct Spool {
    file: BufWriter<File>,
    offset: u64,
    records: Vec<Record>,
    error: Option<anyhow::Error>,
}

#[derive(Debug)]
pub(crate) struct Interiors {
    path: PathBuf,
    spool: Mutex<Spool>,
}

impl Interiors {
    pub(crate) fn create(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("interiors.bin");
        let file = BufWriter::with_capacity(1 << 20, File::create(&path)?);
        Ok(Self {
            path,
            spool: Mutex::new(Spool {
                file,
                offset: 0,
                records: Vec::new(),
                error: None,
            }),
        })
    }

    pub(crate) fn holds(layer: LayerId) -> Option<ColId> {
        INTERIOR_LAYERS
            .iter()
            .find(|l| l.layer == layer)
            .map(|l| l.level)
    }

    fn write(&self, item: &Item, pieces: &[u8]) {
        if item.points().next().is_none() {
            return;
        }
        let bounds = item.bounds();
        let data = serde_json::to_vec(item);
        let mut s = self.spool.lock().expect("indoor spool");
        let save = || -> Result<()> {
            let data = data?;
            let record = Record {
                source: item.source,
                bounds,
                offset: s.offset,
                metadata: data.len().try_into()?,
                pieces: pieces.len().try_into()?,
            };
            s.offset = s
                .offset
                .checked_add((data.len() + pieces.len()) as u64)
                .context("indoor offset overflow")?;
            s.file.write_all(&data)?;
            s.file.write_all(pieces)?;
            s.records.push(record);
            Ok(())
        };
        if let Err(e) = save() {
            s.error.get_or_insert(e);
        }
    }

    pub(crate) fn add(
        &self,
        f: &SourceFeature<'_>,
        refs: &[i64],
        built: [Option<WorldGeom>; 3],
        mut pieces: Pieces,
    ) {
        let mut item = Item::new(f);
        pieces.levels.sort_unstable_by(f64::total_cmp);
        pieces.levels.dedup();
        item.levels = pieces.levels;
        item.drawn_bytes = pieces.data.len();
        if pieces.place && !f.has("building") {
            item.destination = f
                .tag("name")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_lowercase);
        }
        item.kind = pieces.kind.unwrap_or_default().into_string();
        let [point, line, area] = built;
        match (
            item.kind.as_str(),
            area.filter(|_| pieces.polygon),
            line,
            point,
        ) {
            ("", _, _, Some(WorldGeom::Point(p))) => item.point = Some(p),
            (_, Some(WorldGeom::Polygons(p)), _, _) if !p.is_empty() => item.polygons = p,
            (_, _, Some(WorldGeom::Line(l)), _) => {
                item.line = l;
                if item.kind == "corridor" {
                    item.nodes = refs.to_vec();
                }
            }
            (_, _, _, Some(WorldGeom::Point(p))) => item.point = Some(p),
            _ => return,
        }
        self.write(&item, &pieces.data);
    }

    pub(crate) fn index(self) -> Result<Index> {
        let groups = {
            let mut s = self.spool.lock().expect("indoor spool");
            if let Some(e) = s.error.take() {
                return Err(e);
            }
            s.records.sort_unstable_by_key(|r| r.source);
            Groups::new(&s.records)
        };
        Ok(Index {
            groups,
            interiors: self,
        })
    }
}

#[derive(Debug)]
pub(crate) struct Index {
    groups: Groups,
    interiors: Interiors,
}

impl Index {
    pub(crate) fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }
    pub(crate) fn near(&self, ring: &[WorldPoint]) -> bool {
        self.groups.near(Bounds::of(ring.iter()))
    }
    pub(crate) fn building(&self, f: &SourceFeature<'_>, polygons: Vec<Polygon>) {
        if f.has("building:part") && !f.is("building:part", "no") || f.is("indoor", "no") {
            return;
        }
        let item = Item {
            kind: "building".into(),
            polygons,
            ..Item::new(f)
        };
        self.interiors.write(&item, &[]);
    }

    pub(crate) fn release<P: Profile>(
        self,
        renderer: &Renderer<'_, P>,
        store: &FeatureStore,
    ) -> Result<()> {
        let path = self.interiors.path;
        let mut spool = self.interiors.spool.into_inner().expect("indoor spool");
        if let Some(e) = spool.error {
            return Err(e);
        }
        spool
            .file
            .flush()
            .with_context(|| format!("writing {}", path.display()))?;
        spool.records[self.groups.len()..].sort_unstable_by_key(|r| r.source);
        let batches = self.groups.partition(&spool.records);
        let mut file = File::open(&path)?;
        let mut out = store.writer();
        let mut counts = [0usize; 3];
        let mut audit = resolve::Audit::open()?;
        let mut metadata = Vec::new();
        for batch in batches.values() {
            let mut ordered = batch.clone();
            ordered.sort_unstable_by_key(|&i| (spool.records[i].source, i >= self.groups.len()));
            let mut items = Vec::with_capacity(batch.len());
            let mut pieces = Vec::with_capacity(batch.len());
            for i in ordered {
                let r = &spool.records[i];
                file.seek(SeekFrom::Start(r.offset))?;
                metadata.resize(r.metadata as usize, 0);
                let mut bytes = vec![0; r.pieces as usize];
                let context = || format!("reading {} at {}", path.display(), r.offset);
                file.read_exact(&mut metadata).with_context(context)?;
                items.push(serde_json::from_slice(&metadata).with_context(context)?);
                file.read_exact(&mut bytes).with_context(context)?;
                pieces.push(bytes);
            }
            let result = resolve::resolve(&mut items, &mut audit)?;
            for complex in &result.complexes {
                let mut collector = FeatureCollector::new(INDOOR_ZOOM);
                complex.metadata().emit(&mut collector);
                renderer.render(&mut collector, complex.source, complex, &mut out, None);
            }
            counts[2] += result.complexes.len();
            for ((item, bytes), owners) in items.iter().zip(&pieces).zip(result.owners) {
                if item.kind != "building" {
                    counts[0] += 1;
                    counts[1] += usize::from(!owners.is_empty());
                    replay(bytes, &owners, &mut out)?;
                }
            }
        }
        audit.finish()?;
        info!(
            elements = counts[0],
            assigned = counts[1],
            complexes = counts[2],
            scratch_bytes = spool.offset,
            largest_batch = batches.values().map(Vec::len).max(),
            "resolved interiors"
        );
        drop((file, spool.file));
        std::fs::remove_file(path)?;
        Ok(())
    }
}

fn replay(mut pieces: &[u8], owners: &BTreeMap<u64, u64>, out: &mut Writer<'_>) -> Result<()> {
    while !pieces.is_empty() {
        ensure!(pieces.len() >= 20, "short indoor record header");
        let key = u64::from_le_bytes(pieces[..8].try_into()?);
        let source = u64::from_le_bytes(pieces[8..16].try_into()?);
        let len = u32::from_le_bytes(pieces[16..20].try_into()?) as usize;
        let (body, next) = pieces[20..]
            .split_at_checked(len)
            .context("short indoor record")?;
        pieces = next;
        let mut feature = decode_feature(body)?;
        let layer = INTERIOR_LAYERS
            .iter()
            .find(|l| l.layer == feature.layer)
            .context("invalid indoor layer")?;
        if let Some((_, Value::F64(level))) = feature.attrs.iter().find(|(c, _)| *c == layer.level)
            && let Some(&id) = owners.get(&level.to_bits())
        {
            let link = (layer.complex_id, Value::from(indoor_id(id)));
            feature.attrs = feature.attrs.iter().cloned().chain([link]).collect();
        }
        out.add(key, source, &feature);
    }
    Ok(())
}
