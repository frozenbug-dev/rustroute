//! Rebuild individual tiles from source IDs and the shared PBF index.
//! The contributor list precedes merging, so it includes clipped pieces that were too
//! small to survive on their own but could join a newly introduced neighbour.

mod layers;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use reroute_osm::{Index, Keys, Overlay, Reader, Snapshot};
use reroute_tile_archive::MbTilesSink;
use reroute_tile_archive::mbtiles::update::{Groups, Update};
use reroute_tile_core::{Profile, TileCoord};
use reroute_tile_mlt::{TileEncoder, TileFormat};
use reroute_tile_sort::{FeatureStore, key_layer, key_tile_id};
use tracing::info;

use super::super::{
    BuildConfig, Coverage, Renderer, Selection, archive_info, encode_tiles, fingerprint,
    read_sources,
};
use crate::osm_source::{affected, render_selected};

type Dirty = BTreeMap<u64, BTreeSet<u8>>;

pub(super) fn run<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    path: &Path,
    work: &Path,
    initial: bool,
    inputs: &str,
) -> Result<()> {
    ensure!(
        !config.layers.indoor()
            && !config.layers.streets()
            && config.water_polygons.is_none()
            && config.simplified_water_polygons.is_none()
            && config.natural_earth.is_none()
            && config.land_cover.is_none()
            && config.timezones.is_none()
            && config.importance.is_none(),
        "--index supports OSM basemaps only, omit it for extensions and external sources"
    );
    let mut index = Index::open(&config.osm, path)?;
    ensure!(
        !initial || !index.packed() || config.osm.is_dir(),
        "initialize tiles with an ingested directory or original PBF"
    );
    let bounds = config
        .bounds
        .or(if index.packed() {
            index.packed_bounds()
        } else {
            reroute_tile_osm::header_bounds(&config.osm)?
        })
        .context("indexed tile updates need --bounds for a PBF without header bounds")?;
    let settings = format!(
        "layers-v1 {} {}",
        index.source(),
        super::settings::<P>(config, bounds, None)
    );
    let coverage = Coverage::for_build(bounds, false);
    let layers = renderer.profile.layers();
    let encoder = TileEncoder::new(layers, config.format).with_shared_dict(config.mlt_shared_dict);

    let check = || -> Result<()> {
        ensure!(
            inputs == fingerprint(renderer.profile, config)?,
            "inputs changed during tile update"
        );
        Ok(())
    };
    if initial {
        let store = FeatureStore::create(&work.join("features"), config.store)?;
        read_sources(renderer, config, &store, work)?;
        let metadata = archive_info(
            renderer.profile.name(),
            layers,
            config.format,
            config.min_zoom,
            config.max_zoom,
            bounds,
            false,
            None,
        );
        let mut sink =
            MbTilesSink::create_indexed(&config.output, &metadata, &settings, &Groups::new())?;
        sink.start_sources(save(config, work)?)?;
        let (tiles, _) = encode_tiles(
            renderer.profile,
            config.max_zoom,
            &coverage,
            &store,
            &encoder,
            layers::encode,
            |tile, data, ids| {
                sink.add_sources(tile, ids)?;
                sink.add(tile, data)
            },
        )?;
        check()?;
        sink.finish()?;
        info!(tiles, "initialized indexed basemap");
        return Ok(());
    }
    let mut db = Update::open(
        &config.output,
        &settings,
        matches!(config.format, TileFormat::Mvt),
        &mut Groups::new(),
    )?;
    let Some((count, objects)) = apply(
        renderer, config, work, &mut index, &coverage, &encoder, &mut db,
    )?
    else {
        info!("unchanged overlay, no source block reads");
        return Ok(());
    };
    check()?;
    let changed = db.commit_overlay(save(config, work)?)?;
    info!(
        tiles = count,
        changed,
        objects,
        packed = index.packed(),
        blocks = index.blocks_read,
        bytes = index.bytes_read,
        "indexed tile update"
    );
    Ok(())
}

fn save(config: &BuildConfig, work: &Path) -> Result<std::fs::File> {
    use std::io::Seek;
    let mut file = tempfile::tempfile_in(work)?;
    Reader::save(config.overlay(), &mut file)?;
    file.rewind()?;
    Ok(file)
}

fn apply<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    work: &Path,
    index: &mut Index,
    coverage: &Coverage,
    encoder: &TileEncoder<'_>,
    db: &mut Update,
) -> Result<Option<(usize, usize)>> {
    let mut file = tempfile::tempfile_in(work)?;
    db.copy_overlay(&mut file)?;
    let before = Reader::from_records(file)?;
    let after = config.overlay();
    let edits = before.differences(after)?;
    if edits.is_empty() {
        return Ok(None);
    }
    let mut roots = Keys::new();
    for changes in [&before, after] {
        roots.extend(affected(
            &mut Snapshot { index, changes },
            &edits,
            renderer.profile,
        )?);
    }
    let dirty = footprints(renderer, config, work, index, &before, &roots, coverage)?;
    let mut cached = Vec::new();
    for (&id, affected) in &dirty {
        let tile = TileCoord::from_tile_id(id);
        if let Some(data) = db.sources(tile)?
            && layers::extend(&mut roots, &data, affected)?
        {
            cached.push(tile);
        }
    }
    let count = dirty.len();
    if count > 0 {
        let mut view = Snapshot {
            index,
            changes: after,
        };
        let store = render_tiles(renderer, config, work, &mut view, &roots, &dirty)?;
        if !cached.is_empty() {
            let mut writer = store.writer();
            for tile in cached {
                let data = db.sources(tile)?.context("missing cached tile")?;
                layers::replay(&mut writer, tile, &data, &dirty[&tile.tile_id()], &roots)?;
            }
        }
        let mut missing = dirty;
        encode_tiles(
            renderer.profile,
            config.max_zoom,
            coverage,
            &store,
            encoder,
            layers::encode,
            |tile, data, ids| {
                let affected = missing
                    .remove(&tile.tile_id())
                    .context("unexpected tile in indexed update")?;
                layers::replace(db, tile, &affected, data, ids)
            },
        )?;
        for (id, affected) in missing {
            layers::replace(db, TileCoord::from_tile_id(id), &affected, &[], &[])?;
        }
    }
    Ok(Some((count, roots.len())))
}

fn footprints<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    work: &Path,
    index: &mut Index,
    before: &dyn Overlay,
    roots: &Keys,
    coverage: &Coverage,
) -> Result<Dirty> {
    let tiles = Arc::new(Mutex::new(Dirty::new()));
    let output = tiles.clone();
    let store =
        FeatureStore::create(&work.join("footprints"), config.store)?.filter(move |key, _, _| {
            output
                .lock()
                .expect("tile lock")
                .entry(key_tile_id(key))
                .or_default()
                .insert(key_layer(key));
            false
        });
    for changes in [before, config.overlay()] {
        render_selected(
            &mut Snapshot { index, changes },
            roots,
            renderer,
            &store,
            work,
        )?;
    }
    drop(store);
    let mut ids = Arc::into_inner(tiles)
        .expect("all writers finished")
        .into_inner()
        .expect("tile lock");
    ids.retain(|&id, _| coverage.contains(TileCoord::from_tile_id(id)));
    Ok(ids)
}

fn render_tiles<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    work: &Path,
    view: &mut Snapshot<'_>,
    roots: &Keys,
    dirty: &Dirty,
) -> Result<FeatureStore> {
    let mut selection = Selection::new();
    for (&id, layers) in dirty {
        let tile = TileCoord::from_tile_id(id);
        for &layer in layers {
            selection
                .entry((tile.z, layer))
                .or_default()
                .insert((tile.x, tile.y));
        }
    }
    let selected = Renderer {
        selected: Some(&selection),
        ..*renderer
    };
    let store = FeatureStore::create(&work.join("features"), config.store)?;
    render_selected(view, roots, &selected, &store, work)?;
    Ok(store)
}
