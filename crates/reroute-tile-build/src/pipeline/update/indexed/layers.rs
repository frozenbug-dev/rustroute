//! Both MLT and MVT tiles concatenate independent layer messages. Record their lengths
//! alongside the source IDs so an edit can copy untouched layers without decoding them.

use anyhow::{Context, Result, ensure};
use reroute_osm::{Keys, Kind};
use reroute_tile_archive::mbtiles::update::Update;
use reroute_tile_core::{RenderedFeature, TileCoord};
use reroute_tile_mlt::TileEncoder;
use reroute_tile_sort::{Tile, key_layer};
use std::collections::{BTreeMap, BTreeSet};

fn put(mut n: u64, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn take(data: &mut &[u8]) -> Result<u64> {
    let mut n = 0;
    for shift in (0..56).step_by(7) {
        let (&byte, rest) = data.split_first().context("truncated source list")?;
        *data = rest;
        n |= u64::from(byte & 127) << shift;
        if byte & 128 == 0 {
            return Ok(n);
        }
    }
    anyhow::bail!("oversized source delta")
}

pub(super) fn encode(
    encoder: &TileEncoder<'_>,
    tile: &Tile<'_>,
    mut features: &[RenderedFeature],
) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut data = Vec::new();
    let mut sources = Vec::new();
    let mut entries = tile.entries().peekable();
    let mut ids = Vec::new();
    let mut deltas = Vec::new();
    while let Some(&(key, _, _)) = entries.peek() {
        let layer = key_layer(key);
        ids.clear();
        // Keep pre-merge inputs even if this layer is empty in the final tile.
        while let Some((_, source, _)) = entries.next_if(|&(key, _, _)| key_layer(key) == layer) {
            ids.push(source >> 8);
        }
        ids.sort_unstable();
        ids.dedup();
        let mut last = 0;
        deltas.clear();
        for &id in &ids {
            put(id - last, &mut deltas);
            last = id;
        }
        let count = features.partition_point(|f| f.layer.0 <= layer);
        let start = data.len();
        if count > 0 {
            data.extend(encoder.encode(&features[..count])?);
        }
        features = &features[count..];
        sources.push(layer);
        put((data.len() - start) as u64, &mut sources);
        put(deltas.len() as u64, &mut sources);
        sources.extend_from_slice(&deltas);
    }
    Ok((data, sources))
}

struct Segment<'a> {
    record: &'a [u8],
    ids: &'a [u8],
    bytes: usize,
}

fn segments(mut data: &[u8]) -> Result<BTreeMap<u8, Segment<'_>>> {
    let mut layers = BTreeMap::new();
    while let Some((&layer, rest)) = data.split_first() {
        let start = data;
        data = rest;
        let bytes = usize::try_from(take(&mut data)?)?;
        let n = usize::try_from(take(&mut data)?)?;
        let (ids, rest) = data
            .split_at_checked(n)
            .context("truncated contributor list")?;
        data = rest;
        let record = &start[..start.len() - rest.len()];
        ensure!(
            layers
                .insert(layer, Segment { record, ids, bytes })
                .is_none(),
            "duplicate layer in source list"
        );
    }
    Ok(layers)
}

pub(super) fn extend(roots: &mut Keys, data: &[u8], affected: &BTreeSet<u8>) -> Result<()> {
    for (layer, segment) in segments(data)? {
        if !affected.contains(&layer) {
            continue;
        }
        let mut ids = segment.ids;
        let mut id = 0u64;
        while !ids.is_empty() {
            id = id
                .checked_add(take(&mut ids)?)
                .context("invalid source delta")?;
            let kind = match id & 3 {
                0 => Kind::Node,
                1 => Kind::Way,
                2 => Kind::Relation,
                _ => anyhow::bail!("unexpected source kind"),
            };
            roots.insert((kind, (id >> 2) as i64));
        }
    }
    Ok(())
}

type Layers<'a> = BTreeMap<u8, (&'a [u8], &'a [u8])>;

fn split<'a>(mut data: &'a [u8], sources: &'a [u8]) -> Result<Layers<'a>> {
    let mut out = BTreeMap::new();
    for (layer, segment) in segments(sources)? {
        let (bytes, rest) = data
            .split_at_checked(segment.bytes)
            .context("truncated layer")?;
        out.insert(layer, (bytes, segment.record));
        data = rest;
    }
    ensure!(data.is_empty(), "tile has unindexed bytes");
    Ok(out)
}

pub(super) fn replace(
    db: &mut Update,
    tile: TileCoord,
    affected: &BTreeSet<u8>,
    data: &[u8],
    sources: &[u8],
) -> Result<()> {
    let old = db.payload(tile)?;
    let ids = db.sources(tile)?.unwrap_or_default();
    let mut layers = split(&old, &ids)?;
    layers.retain(|layer, _| !affected.contains(layer));
    layers.extend(split(data, sources)?);
    let mut bytes = Vec::new();
    let mut updated = Vec::new();
    for (layer, record) in layers.into_values() {
        bytes.extend_from_slice(layer);
        updated.extend_from_slice(record);
    }
    db.replace(tile, Some(&bytes), &updated)
}
