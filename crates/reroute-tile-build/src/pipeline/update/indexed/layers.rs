//! Both MLT and MVT tiles concatenate independent layer messages. Record their lengths
//! alongside the pre-merge inputs so an edit can copy untouched layers without decoding them.

use anyhow::{Context, Result, ensure};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use reroute_osm::{Key, Keys, Kind};
use reroute_tile_archive::mbtiles::update::Update;
use reroute_tile_core::{RenderedFeature, TileCoord, decode_feature};
use reroute_tile_mlt::TileEncoder;
use reroute_tile_sort::{Tile, Writer, key_layer, key_tile_id};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};

/// Keep the ID-only representation for ordinary layers. Dense layers scatter thousands
/// of way and node lookups across a PBF ordered by object ID.
const DENSE: usize = 4096;
/// Bound the decompression buffer even for a corrupt archive.
const MAX_RAW: usize = 16 << 20;
/// The first delta is an absolute ID. Kind 3 is reserved and rejected by older readers.
const CACHED: u8 = 3;
/// Two u64 sort fields followed by the u32 feature length, all little endian.
const HEADER: usize = 20;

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
    schemas: &[reroute_tile_core::LayerSchema],
    encoder: &TileEncoder<'_>,
    tile: &Tile<'_>,
    mut features: &[RenderedFeature],
) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut data = Vec::new();
    let mut sources = Vec::new();
    let mut entries = tile.entries().peekable();
    let mut ids = Vec::new();
    let mut inputs = Vec::new();
    let mut offset = 0;
    while let Some(&(key, _, _)) = entries.peek() {
        let layer = key_layer(key);
        ids.clear();
        // Keep pre-merge inputs even if this layer is empty in the final tile.
        let mut size = 0;
        while let Some((_, source, bytes)) = entries.next_if(|&(key, _, _)| key_layer(key) == layer)
        {
            ids.push(source >> 8);
            size += HEADER + bytes.len();
        }
        let count = ids.len();
        inputs.clear();
        if usize::from(layer) >= schemas.len() && layer < super::BUILDINGS {
            // Derived street keys are sort positions. The spatial list owns their inputs.
        } else if layer < super::BUILDINGS
            && !schemas[usize::from(layer)].name.starts_with("indoor_")
            && count >= DENSE
            && size <= MAX_RAW
        {
            inputs.push(CACHED);
            let mut gzip = GzEncoder::new(&mut inputs, Compression::fast());
            for (key, source, bytes) in tile.entries().skip(offset).take(count) {
                gzip.write_all(&key.to_le_bytes())?;
                gzip.write_all(&source.to_le_bytes())?;
                gzip.write_all(&(bytes.len() as u32).to_le_bytes())?;
                gzip.write_all(bytes)?;
            }
            gzip.finish()?;
        } else {
            ids.sort_unstable();
            ids.dedup();
            let mut last = 0;
            for &id in &ids {
                put(id - last, &mut inputs);
                last = id;
            }
        }
        offset += count;
        let count = features.partition_point(|f| f.layer.0 <= layer);
        let start = data.len();
        if count > 0 {
            data.extend(encoder.encode(&features[..count])?);
        }
        features = &features[count..];
        sources.push(layer);
        put((data.len() - start) as u64, &mut sources);
        put(inputs.len() as u64, &mut sources);
        sources.extend_from_slice(&inputs);
    }
    Ok((data, sources))
}

struct Segment<'a> {
    record: &'a [u8],
    inputs: &'a [u8],
    bytes: usize,
}

fn segments(mut data: &[u8]) -> Result<BTreeMap<u8, Segment<'_>>> {
    let mut layers = BTreeMap::new();
    while let Some((&layer, rest)) = data.split_first() {
        let start = data;
        data = rest;
        let bytes = usize::try_from(take(&mut data)?)?;
        let n = usize::try_from(take(&mut data)?)?;
        let (inputs, rest) = data
            .split_at_checked(n)
            .context("truncated contributor list")?;
        data = rest;
        let record = &start[..start.len() - rest.len()];
        ensure!(
            layers
                .insert(
                    layer,
                    Segment {
                        record,
                        inputs,
                        bytes
                    }
                )
                .is_none(),
            "duplicate layer in source list"
        );
    }
    Ok(layers)
}

pub(super) fn object(id: u64) -> Result<Key> {
    let kind = match id & 3 {
        0 => Kind::Node,
        1 => Kind::Way,
        2 => Kind::Relation,
        _ => anyhow::bail!("unexpected source kind"),
    };
    Ok((kind, (id >> 2) as i64))
}

pub(super) fn visit(
    data: &[u8],
    affected: &BTreeSet<u8>,
    mut add: impl FnMut(u8, Key),
) -> Result<bool> {
    let mut cached = false;
    for (layer, segment) in segments(data)? {
        if !affected.contains(&layer) {
            continue;
        }
        let mut ids = segment.inputs;
        if ids.first() == Some(&CACHED) {
            cached = true;
            continue;
        }
        let mut id = 0u64;
        while !ids.is_empty() {
            id = id
                .checked_add(take(&mut ids)?)
                .context("invalid source delta")?;
            add(layer, object(id)?);
        }
    }
    Ok(cached)
}

// Wait until every sparse layer has contributed its roots. A way needed there will
// also emit its pieces in dense layers, so replaying those pieces would duplicate it.
pub(super) fn replay(
    writer: &mut Writer<'_>,
    tile: TileCoord,
    data: &[u8],
    affected: &BTreeSet<u8>,
    roots: &Keys,
) -> Result<()> {
    for (layer, segment) in segments(data)? {
        let Some(compressed) = segment.inputs.strip_prefix(&[CACHED]) else {
            continue;
        };
        if !affected.contains(&layer) {
            continue;
        }
        let mut raw = Vec::new();
        GzDecoder::new(compressed)
            .take(MAX_RAW as u64 + 1)
            .read_to_end(&mut raw)?;
        ensure!(
            !raw.is_empty() && raw.len() <= MAX_RAW,
            "invalid cached layer size"
        );
        let mut rest = raw.as_slice();
        while !rest.is_empty() {
            let (header, bytes) = rest
                .split_at_checked(HEADER)
                .context("truncated cached record")?;
            let key = u64::from_le_bytes(header[..8].try_into()?);
            let source = u64::from_le_bytes(header[8..16].try_into()?);
            let size = u32::from_le_bytes(header[16..].try_into()?) as usize;
            let (bytes, tail) = bytes
                .split_at_checked(size)
                .context("truncated cached feature")?;
            rest = tail;
            ensure!(
                key_tile_id(key) == tile.tile_id() && key_layer(key) == layer,
                "wrong cached layer"
            );
            if !roots.contains(&object(source >> 8)?) {
                let feature = decode_feature(bytes)?;
                ensure!(
                    feature.tile == tile && feature.layer.0 == layer,
                    "misplaced cached feature"
                );
                writer.add(key, source, &feature);
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use reroute_tile_core::{LayerId, TileGeom};
    use reroute_tile_mlt::TileFormat;
    use reroute_tile_sort::{Backend, FeatureStore, pack_key};

    #[test]
    fn replay_excludes_edits_and_objects_needed_by_sparse_layers() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let backend = Backend::Spill { budget: 1 << 20 };
        let input = FeatureStore::create(&dir.path().join("input"), backend)?;
        let tile = TileCoord::new(8, 10, 20);
        let mut writer = input.writer();
        // One way contributes to both layers. Keep the emission byte in the sort order.
        for (layer, count) in [(0, 1), (1, DENSE)] {
            for id in 1..=count as u64 {
                let key = pack_key(tile.tile_id(), layer, 3);
                let source = (id << 10) | (1 << 8) | 7;
                writer.add(
                    key,
                    source,
                    &RenderedFeature {
                        tile,
                        layer: LayerId(layer),
                        geom: TileGeom::Points(vec![[id as i32, 0]]),
                        attrs: vec![].into(),
                    },
                );
            }
        }
        drop(writer);
        let batch = input.parts()?.next().unwrap()?.load()?;
        let encoder = TileEncoder::new(&[], TileFormat::Mvt);
        let (_, mut data) = encode(
            reroute_tile_core::Profile::layers(&reroute_tile_shortbread::Shortbread::default()),
            &encoder,
            &batch.tiles().next().unwrap(),
            &[],
        )?;
        let mut roots = Keys::from([(Kind::Way, 2)]);
        let dirty = BTreeSet::from([0, 1]);
        assert!(visit(&data, &dirty, |_, key| {
            roots.insert(key);
        })?);
        assert_eq!(roots, Keys::from([(Kind::Way, 1), (Kind::Way, 2)]));
        let output = FeatureStore::create(&dir.path().join("output"), backend)?;
        replay(&mut output.writer(), tile, &data, &dirty, &roots)?;
        assert_eq!(output.len(), DENSE as u64 - 2);
        let batch = output.parts()?.next().unwrap()?.load()?;
        for (i, (key, source, bytes)) in batch.tiles().next().unwrap().entries().enumerate() {
            assert_eq!(key, pack_key(tile.tile_id(), 1, 3));
            assert_eq!(source, ((i as u64 + 3) << 10) | (1 << 8) | 7);
            assert_eq!(decode_feature(bytes)?.tile, tile);
        }
        *data.last_mut().unwrap() ^= 1;
        let bad = FeatureStore::create(&dir.path().join("bad"), backend)?;
        assert!(replay(&mut bad.writer(), tile, &data, &dirty, &roots).is_err());
        Ok(())
    }
}
