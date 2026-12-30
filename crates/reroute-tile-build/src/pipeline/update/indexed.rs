//! Rebuild individual tiles from source IDs and the shared PBF index.
//! The contributor list precedes merging, so it includes clipped pieces that were too
//! small to survive on their own but could join a newly introduced neighbour.

mod detail;
mod footprints;
mod indoor;
mod layers;
pub(in crate::pipeline) use detail::dependencies;
use detail::{BUILDINGS, STREETS};
use footprints::Seeds;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use reroute_osm::{Index, Keys, Snapshot};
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

fn indexed_bounds(config: &BuildConfig, index: &Index) -> Result<[f64; 4]> {
    if let Some(bounds) = config.bounds {
        return Ok(bounds);
    }
    let bounds = if index.packed() {
        index.packed_bounds()
    } else {
        reroute_tile_osm::header_bounds(&config.osm)?
    };
    bounds.context("indexed tile updates need --bounds for a PBF without header bounds")
}

pub(super) fn run<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    path: &Path,
    work: &Path,
    initial: bool,
    inputs: &str,
) -> Result<()> {
    let detailed = config.layers.streets() || config.layers.indoor();
    let renderer = &Renderer {
        dependencies: detailed.then_some(config.layers),
        ..*renderer
    };
    let mut index = Index::open(&config.osm, path)?;
    ensure!(
        !initial || !index.packed() || config.osm.is_dir(),
        "initialize tiles with an ingested directory or original PBF"
    );
    let bounds = indexed_bounds(config, &index)?;
    let settings = format!(
        "{} {} {}",
        if detailed { "detail-v1" } else { "layers-v1" },
        index.source(),
        super::settings::<P>(config, bounds, None)
    );
    let coverage = Coverage::for_build(bounds, false);
    let mut schemas = renderer.profile.layers().to_vec();
    ensure!(
        schemas.len() + 11 < usize::from(BUILDINGS),
        "too many indexed layers"
    );
    if config.layers.streets() {
        schemas.extend(crate::streets::layers());
    }
    let layers = &schemas;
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
        read_sources(renderer, config, &store, work, super::Network::All)?;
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
        sink.start_sources(config.overlay())?;
        let (tiles, _) = encode_tiles(
            renderer.profile,
            config.max_zoom,
            &coverage,
            &store,
            &encoder,
            |e, t, f| layers::encode(renderer.profile.layers(), e, t, f),
            |tile, data, ids| {
                sink.add_sources(tile, ids)?;
                sink.add(tile, data)
            },
        )?;
        check()?;
        sink.finish()?;
        info!(tiles, "initialized indexed tiles");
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
    let changed = db.commit_overlay(config.overlay())?;
    info!(
        tiles = count,
        changed,
        peak_objects = objects,
        packed = index.packed(),
        blocks = index.blocks_read,
        bytes = index.bytes_read,
        posting_bytes = index.posting_bytes_read,
        "indexed tile update"
    );
    Ok(())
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
    let before = db.overlay(work)?;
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
    let (dirty, seeds) = footprints::plan(
        renderer,
        config,
        work,
        Snapshot {
            index,
            changes: &before,
        },
        roots,
        coverage,
        db,
    )?;
    drop(before);
    let count = dirty.len();
    let mut view = Snapshot {
        index,
        changes: after,
    };
    let mut peak = 0;
    let mut entries = dirty.into_iter().peekable();
    while entries.peek().is_some() {
        // Bound decoded contributors for widely scattered edits. Every batch
        // sees the same overlay and is committed in the same SQLite transaction.
        let batch = entries
            .by_ref()
            .take(if renderer.dependencies.is_some() {
                64
            } else {
                usize::MAX
            })
            .collect();
        let dir = tempfile::tempdir_in(work)?;
        let (store, objects) =
            render_batch(renderer, config, dir.path(), &mut view, &seeds, &batch, db)?;
        peak = peak.max(objects);
        let mut missing = batch;
        encode_tiles(
            renderer.profile,
            config.max_zoom,
            coverage,
            &store,
            encoder,
            |e, t, f| layers::encode(renderer.profile.layers(), e, t, f),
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
    Ok(Some((count, peak)))
}

fn render_batch<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    work: &Path,
    view: &mut Snapshot<'_>,
    seeds: &Seeds,
    dirty: &Dirty,
    db: &Update,
) -> Result<(FeatureStore, usize)> {
    let mut cached = Vec::new();
    let mut roots = seeds.shared.clone();
    // Only the spatial street postings should seed a junction search. A
    // low-zoom basemap layer in the same batch can cover an entire city.
    let mut streets = Keys::new();
    for (&id, affected) in dirty {
        let tile = TileCoord::from_tile_id(id);
        let mut add = |layer, key| {
            if layer == STREETS {
                streets.insert(key);
            } else {
                roots.insert(key);
            }
        };
        seeds.visit(id, &mut add)?;
        if let Some(data) = db.sources(tile)?
            && layers::visit(&data, affected, add)?
        {
            cached.push(tile);
        }
    }
    if dirty.values().any(|l| l.contains(&STREETS)) {
        streets.extend(&seeds.shared);
        roots.extend(detail::neighbors(view, &streets)?);
        roots.extend(streets);
    }
    // A room outside this batch can supply a floor of a building inside it.
    seeds.indoor.extend(dirty, &mut roots);
    let store = render_tiles(renderer, config, work, view, &roots, dirty)?;
    if !cached.is_empty() {
        let mut writer = store.writer();
        for tile in cached {
            let data = db.sources(tile)?.context("missing cached tile")?;
            layers::replay(&mut writer, tile, &data, &dirty[&tile.tile_id()], &roots)?;
        }
    }
    Ok((store, roots.len()))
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
    let mut store = FeatureStore::create(&work.join("features"), config.store)?;
    if renderer.dependencies.is_some() {
        let allowed = dirty.clone();
        store = store.filter(move |key, _, _| {
            allowed
                .get(&key_tile_id(key))
                .is_some_and(|l| l.contains(&key_layer(key)))
        });
        let tiles = detail::street_tiles(dirty);
        let streets = if tiles.is_empty() {
            None
        } else {
            let budget = match config.store {
                reroute_tile_sort::Backend::Spill { budget } => budget / 2,
                reroute_tile_sort::Backend::Fjall => 1 << 30,
            };
            let mut ext = crate::streets::Extension::new(
                renderer.profile.layers().len() as u8,
                None,
                &work.join("streets"),
                budget,
            )?;
            ext.sparse();
            ext.network = super::Network::Local(tiles);
            Some(ext)
        };
        let interiors = dirty
            .values()
            .any(|l| l.contains(&BUILDINGS))
            .then(|| crate::indoor::Interiors::create(&work.join("indoor")))
            .transpose()?;
        crate::osm_source::render_detail(view, roots, &selected, &store, work, streets, interiors)?;
    } else {
        render_selected(view, roots, &selected, &store, work)?;
    }
    Ok(store)
}
