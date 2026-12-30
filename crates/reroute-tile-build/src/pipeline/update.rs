//! Keep a multiset fingerprint per short Hilbert interval. The first pass of a refresh
//! discards records immediately. Only changed intervals reach the external sorter.

mod indexed;
pub(super) use indexed::dependencies;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};
use reroute_tile_archive::mbtiles::update::{Groups, Update};
use reroute_tile_archive::{ArchiveFormat, MbTilesSink};
use reroute_tile_core::{Profile, TileCoord};
use reroute_tile_mlt::{TileEncoder, TileFormat};
use reroute_tile_sort::{FeatureStore, key_tile_id};
use tracing::info;
use twox_hash::XxHash3_128;

use super::{
    BuildConfig, Coverage, Renderer, archive_info, attribution, encode_tiles, fingerprint,
    read_sources, streets, validate, work_dir,
};

/// Grouping amortizes each 16-byte digest over up to 64 neighboring tiles.
const WIDTH: u64 = 64;
pub(crate) type Shards = [Mutex<HashMap<u32, u128>>; 256];

/// Hash the complete network input before deriving expensive lane geometry.
pub(crate) enum Network {
    All,
    Local(std::collections::BTreeSet<u64>),
    Scan(Arc<Shards>, bool),
    Changed(Arc<Groups>),
}

impl Network {
    pub(crate) fn wants(&self, tile: TileCoord, digest: impl FnOnce() -> u128) -> bool {
        let key = reroute_tile_sort::pack_key(tile.tile_id(), 255, 0);
        match self {
            Self::All => true,
            Self::Local(ids) => ids.contains(&tile.tile_id()),
            Self::Scan(shards, initial) => {
                collect(shards, key, 1 << 63, &digest().to_le_bytes());
                *initial
            }
            Self::Changed(groups) => groups.contains_key(&group(key)),
        }
    }
}

fn group(key: u64) -> u32 {
    (key_tile_id(key) / WIDTH) as u32
}

fn collect(shards: &Shards, key: u64, source: u64, bytes: &[u8]) {
    let id = group(key);
    let mut record = [0; 24];
    record[..8].copy_from_slice(&key.to_le_bytes());
    record[8..].copy_from_slice(&XxHash3_128::oneshot_with_seed(source, bytes).to_le_bytes());
    let hash = XxHash3_128::oneshot(&record);
    let mut shard = shards[id as usize % shards.len()]
        .lock()
        .expect("group lock");
    let sum = shard.entry(id).or_default();
    // Addition preserves multiplicities and ignores the arrival order of parallel writers.
    *sum = sum.wrapping_add(hash);
}

fn drain(shards: &Shards) -> Groups {
    let mut groups = Groups::new();
    for shard in shards {
        let map = std::mem::take(&mut *shard.lock().expect("group lock"));
        groups.extend(map.into_iter().map(|(id, hash)| (id, Some(hash))));
    }
    groups
}

pub(crate) fn update<P: Profile>(profile: &P, config: &BuildConfig) -> Result<()> {
    validate(config)?;
    ensure!(
        ArchiveFormat::of(&config.output)? == ArchiveFormat::MbTiles,
        "tile update requires .mbtiles"
    );
    let initial = !config.output.try_exists()?;
    let inputs = fingerprint(profile, config)?;
    let work = scratch(config)?;
    let renderer = Renderer {
        profile,
        min_zoom: config.min_zoom,
        max_zoom: config.max_zoom,
        interiors: None,
        selected: None,
        dependencies: None,
    };
    if let Some(index) = &config.index {
        let external = config.water_polygons.is_some()
            || config.simplified_water_polygons.is_some()
            || config.natural_earth.is_some()
            || config.land_cover.is_some()
            || config.timezones.is_some()
            || config.importance.is_some();
        let detailed = config.layers.streets() || config.layers.indoor();
        ensure!(detailed || !external, "--index requires OSM-only sources");
        if detailed && (external || (!initial && !Update::has_sources(&config.output)?)) {
            let base = reroute_osm::Index::open(&config.osm, index)?;
            ensure!(
                !base.packed()
                    || config.osm.is_dir()
                        && (index == &config.osm.join("base.idx")
                            || base.source() == reroute_osm::Index::bundle(&config.osm)?.source()),
                "detailed updates need the ingested directory or original PBF"
            );
        } else {
            return indexed::run(&renderer, config, index, work.path(), initial, &inputs);
        }
    }
    update_groups(&renderer, config, &work, initial, &inputs)
}

fn update_groups<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    work: &tempfile::TempDir,
    initial: bool,
    inputs: &str,
) -> Result<()> {
    let profile = renderer.profile;
    let proof = config
        .reader
        .as_ref()
        .and_then(|reader| reader.proof(inputs, &settings::<P>(config, [0.; 4], None)));
    if !initial
        && let Some(token) = &proof
        && Update::matches_revision(&config.output, token)?
    {
        info!("unchanged detailed source revision");
        return Ok(());
    }
    let scan = tempfile::tempdir_in(work.path())?;
    let (store, mut groups, bounds) = scan_groups(renderer, config, scan.path(), initial)?;
    let attribution = attribution(config)?;
    let settings = settings::<P>(config, bounds, attribution.as_deref());
    let coverage = Coverage::for_build(bounds, config.whole_world());
    let mut layers = profile.layers().to_vec();
    if config.layers.streets() {
        layers.extend(streets::layers());
    }
    let encoder = TileEncoder::new(&layers, config.format).with_shared_dict(config.mlt_shared_dict);
    let unchanged_inputs = || -> Result<()> {
        ensure!(
            inputs == fingerprint(profile, config)?,
            "inputs changed during tile update"
        );
        Ok(())
    };
    if initial {
        let advertised = if config.layers.standalone() {
            &layers[reroute_tile_shortbread::BASE_LAYERS..]
        } else {
            &layers
        };
        let info = archive_info(
            profile.name(),
            advertised,
            config.format,
            config.min_zoom,
            config.max_zoom,
            bounds,
            config.whole_world(),
            attribution.as_deref(),
        );
        let mut sink = MbTilesSink::create_indexed(&config.output, &info, &settings, &groups)?;
        let (tiles, _) = encode_tiles(
            profile,
            config.max_zoom,
            &coverage,
            &store,
            &encoder,
            super::whole_tile,
            |tile, data, _| sink.add(tile, data),
        )?;
        unchanged_inputs()?;
        if let Some(token) = &proof {
            sink.set_revision(token)?;
        }
        sink.finish()?;
        info!(
            tiles,
            groups = groups.len(),
            "initialized tile update index"
        );
        return Ok(());
    }
    drop(store);
    scan.close()?;
    let mut db = Update::open(
        &config.output,
        &settings,
        matches!(config.format, TileFormat::Mvt),
        &mut groups,
    )?;
    info!(groups = groups.len(), "changed tile groups");
    if groups.is_empty() {
        unchanged_inputs()?;
        if proof.is_some() {
            db.set_revision(proof.as_deref())?;
            db.finish(&groups)?;
        }
        return Ok(());
    }
    let groups = Arc::new(groups);
    let encoded = refresh(
        renderer,
        config,
        &encoder,
        &coverage,
        work.path(),
        &mut db,
        &groups,
    )?;
    unchanged_inputs()?;
    db.set_revision(proof.as_deref())?;
    let changed = db.finish(&groups)?;
    info!(encoded, changed, "committed tile update");
    Ok(())
}

fn refresh<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    encoder: &TileEncoder<'_>,
    coverage: &Coverage,
    work: &std::path::Path,
    db: &mut Update,
    groups: &Arc<Groups>,
) -> Result<usize> {
    let dirty = groups.clone();
    let store = FeatureStore::create(&work.join("features"), config.store)?
        .filter(move |key, _, _| dirty.contains_key(&group(key)));
    if groups.values().any(Option::is_some) {
        // Share one coordinate set across layers. Fall back to the streaming
        // writer filter for large edits to bound the expanded coordinate set.
        let mut selection = super::Selection::new();
        let selected = if groups.len() <= 4096 {
            for (&id, hash) in groups.iter() {
                if hash.is_none() {
                    continue;
                }
                let start = u64::from(id) * WIDTH;
                for i in start..start + WIDTH {
                    let tile = TileCoord::from_tile_id(i);
                    selection
                        .entry((tile.z, u8::MAX))
                        .or_default()
                        .insert((tile.x, tile.y));
                }
            }
            Some(&selection)
        } else {
            None
        };
        let local = Renderer {
            selected,
            ..*renderer
        };
        read_sources(
            &local,
            config,
            &store,
            work,
            Network::Changed(groups.clone()),
        )?;
    }
    let mut ids = groups
        .keys()
        .flat_map(|&id| {
            let start = u64::from(id) * WIDTH;
            start..start + WIDTH
        })
        .peekable();
    // Missing coordinates in the new stream include tiles whose last feature disappeared.
    let (encoded, _) = encode_tiles(
        renderer.profile,
        config.max_zoom,
        coverage,
        &store,
        encoder,
        super::whole_tile,
        |tile, data, _| {
            let id = tile.tile_id();
            while let Some(old) = ids.next_if(|&old| old < id) {
                db.set(TileCoord::from_tile_id(old), None)?;
            }
            ensure!(ids.next() == Some(id), "unexpected tile in update");
            db.set(tile, Some(data))
        },
    )?;
    for old in ids {
        db.set(TileCoord::from_tile_id(old), None)?;
    }
    Ok(encoded)
}

fn scan_groups<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    dir: &std::path::Path,
    initial: bool,
) -> Result<(FeatureStore, Groups, [f64; 4])> {
    let shards: Arc<Shards> = Arc::new(std::array::from_fn(|_| Mutex::default()));
    let hashes = shards.clone();
    let first = renderer.profile.layers().len();
    let streets = config.layers.streets();
    let store = FeatureStore::create(&dir.join("features"), config.store)?.filter(
        move |key, source, data| {
            // Derived records are already covered by the network input digest.
            if !streets
                || source < 1 << 63
                || usize::from(reroute_tile_sort::key_layer(key)) < first
            {
                collect(&hashes, key, source, data);
            }
            initial
        },
    );
    let bounds = read_sources(
        renderer,
        config,
        &store,
        dir,
        Network::Scan(shards.clone(), initial),
    )?;
    let groups = drain(&shards);
    Ok((store, groups, bounds))
}

fn settings<P: Profile>(
    config: &BuildConfig,
    bounds: [f64; 4],
    attribution: Option<&str>,
) -> String {
    // Bump the index version when merge rules, layer schemas or encoder behavior change.
    format!(
        "v2 {} {} {:?} {} {:?} {} {} {bounds:?} {} {attribution:?}",
        env!("CARGO_PKG_VERSION"),
        std::any::type_name::<P>(),
        config.format,
        config.mlt_shared_dict,
        config.layers,
        config.min_zoom,
        config.max_zoom,
        config.whole_world()
    )
}

fn scratch(config: &BuildConfig) -> Result<tempfile::TempDir> {
    let parent = work_dir(config);
    let dir = parent
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    Ok(tempfile::tempdir_in(dir)?)
}
