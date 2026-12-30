//! Rebuild individual tiles from source IDs and the shared PBF index.
//! The contributor list precedes merging, so it includes clipped pieces that were too
//! small to survive on their own but could join a newly introduced neighbour.

mod detail;
mod layers;
pub(in crate::pipeline) use detail::dependencies;
use detail::{BUILDINGS, STREETS};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use reroute_osm::{Index, Keys, Overlay, Snapshot};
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
    let dirty = affected_layers(
        renderer,
        config,
        work,
        Snapshot {
            index,
            changes: &before,
        },
        &mut roots,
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
        let mut keys = roots.clone();
        let store = render_batch(
            renderer,
            config,
            dir.path(),
            &mut view,
            &mut keys,
            &batch,
            db,
        )?;
        peak = peak.max(keys.len());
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
    roots: &mut Keys,
    dirty: &Dirty,
    db: &Update,
) -> Result<FeatureStore> {
    let mut cached = Vec::new();
    for (&id, affected) in dirty {
        let tile = TileCoord::from_tile_id(id);
        if let Some(data) = db.sources(tile)?
            && layers::extend(roots, &data, affected)?
        {
            cached.push(tile);
        }
    }
    if config.layers.streets() && dirty.values().any(|l| l.contains(&STREETS)) {
        roots.extend(detail::neighbors(view, roots)?);
    }
    let store = render_tiles(renderer, config, work, view, roots, dirty)?;
    if !cached.is_empty() {
        let mut writer = store.writer();
        for tile in cached {
            let data = db.sources(tile)?.context("missing cached tile")?;
            layers::replay(&mut writer, tile, &data, &dirty[&tile.tile_id()], roots)?;
        }
    }
    Ok(store)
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

fn affected_layers<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    work: &Path,
    previous: Snapshot<'_>,
    roots: &mut Keys,
    coverage: &Coverage,
    db: &Update,
) -> Result<Dirty> {
    let Snapshot {
        index,
        changes: before,
    } = previous;
    let mut dirty = footprints(renderer, config, work, index, before, roots, coverage)?;
    if renderer.dependencies.is_none() {
        return Ok(dirty);
    }
    let after = config.overlay();
    if config.layers.streets() {
        let mut roads = Keys::new();
        for changes in [before, after] {
            roads.extend(detail::neighbors(&mut Snapshot { index, changes }, roots)?);
        }
        let dir = tempfile::tempdir_in(work)?;
        for (id, layers) in footprints(
            renderer,
            config,
            dir.path(),
            index,
            before,
            &roads,
            coverage,
        )? {
            if layers.contains(&STREETS) {
                dirty.entry(id).or_default().insert(STREETS);
            }
        }
        roots.extend(roads);
    }
    detail::expand(renderer.profile, &mut dirty);
    if config.layers.indoor() {
        // A changed floor can modify a building on another tile. Conversely,
        // moving an outline can change which building wins for a whole room.
        let mut visited = Keys::new();
        for _ in 0..2 {
            let mut context = Keys::new();
            for (&id, layers) in &dirty {
                if layers.contains(&BUILDINGS)
                    && let Some(data) = db.sources(TileCoord::from_tile_id(id))?
                {
                    detail::indoor(renderer.profile, &data, &mut context)?;
                }
            }
            context.retain(|k| !visited.contains(k));
            if context.is_empty() {
                break;
            }
            visited.extend(&context);
            let dir = tempfile::tempdir_in(work)?;
            let mut extra = footprints(
                renderer,
                config,
                dir.path(),
                index,
                before,
                &context,
                coverage,
            )?;
            detail::expand(renderer.profile, &mut extra);
            for (id, layers) in extra {
                if layers.contains(&BUILDINGS) {
                    dirty.entry(id).or_default().insert(BUILDINGS);
                }
            }
            detail::expand(renderer.profile, &mut dirty);
            roots.extend(context);
        }
        // Keep the remaining floor contributors together even when the
        // building spans a batch boundary.
        for (&id, layers) in &dirty {
            if layers.contains(&BUILDINGS)
                && let Some(data) = db.sources(TileCoord::from_tile_id(id))?
            {
                detail::indoor(renderer.profile, &data, roots)?;
            }
        }
    }
    Ok(dirty)
}
