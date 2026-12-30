//! Map edited objects to their old and new tiles while measuring the dirty
//! layers. The archive supplies the other contributors when a batch is read.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use reroute_osm::{Key, Keys, Snapshot};
use reroute_tile_archive::mbtiles::update::Update;
use reroute_tile_core::{Profile, TileCoord};
use reroute_tile_sort::{FeatureStore, key_layer, key_tile_id};

use super::indoor::Groups;
use super::{BUILDINGS, BuildConfig, Coverage, Dirty, Renderer, STREETS, detail, layers};
use crate::osm_source::render_selected;

/// Limit the temporary (packed tile/layer key, source) list to 16 MiB.
/// A single long feature can contribute many pieces at multiple zooms.
const MAX_PAIRS: usize = 1 << 20;

#[derive(Default)]
pub(super) struct Seeds {
    pairs: Vec<(u64, u64)>,
    pub(super) shared: Keys,
    pub(super) indoor: Groups,
}

impl Seeds {
    pub(super) fn visit(&self, tile: u64, mut add: impl FnMut(u8, Key)) -> Result<()> {
        let start = self
            .pairs
            .partition_point(|(key, _)| key_tile_id(*key) < tile);
        for &(key, source) in &self.pairs[start..] {
            if key_tile_id(key) != tile {
                break;
            }
            add(key_layer(key), layers::object(source)?);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Footprints {
    dirty: Dirty,
    pairs: Vec<(u64, u64)>,
}

impl Footprints {
    fn finish(mut self, roots: Keys, detailed: bool) -> (Dirty, Seeds) {
        let mut seeds = Seeds::default();
        if !detailed || self.pairs.len() == MAX_PAIRS {
            // Plain basemaps have only one batch. Also use the complete edit
            // set if we reached the limit and the list may be incomplete.
            seeds.shared = roots;
        } else {
            self.pairs.sort_unstable();
            self.pairs.dedup();
            seeds.pairs = self.pairs;
        }
        (self.dirty, seeds)
    }
}

/// Only the edits can introduce new contributors. For unchanged neighbors
/// we only need the footprint of the dependency that led us to them.
#[derive(Clone, Copy)]
enum Pass {
    Edits,
    Streets,
    Indoor,
}

fn measure<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    work: &Path,
    previous: &mut Snapshot<'_>,
    roots: &Keys,
    coverage: &Coverage,
    pass: Pass,
) -> Result<Footprints> {
    let footprints = Arc::new(Mutex::new(Footprints::default()));
    let output = footprints.clone();
    let indoor = detail::indoor_layers(renderer.profile);
    let detailed = renderer.dependencies.is_some();
    let store = FeatureStore::create(&work.join("footprints"), config.store)?.filter(
        move |key, source, _| {
            let layer = key_layer(key);
            match pass {
                Pass::Streets if layer != STREETS => return false,
                Pass::Indoor if !indoor.contains(&layer) => return false,
                _ => {}
            }
            let mut out = output.lock().expect("tile lock");
            out.dirty.entry(key_tile_id(key)).or_default().insert(layer);
            if detailed && matches!(pass, Pass::Edits) && out.pairs.len() < MAX_PAIRS {
                // Both snapshots matter. A moved or deleted feature must
                // suppress its old piece when we replay a dense layer.
                out.pairs.push((key, source >> 8));
            }
            false
        },
    );
    for changes in [previous.changes, config.overlay()] {
        render_selected(
            &mut Snapshot {
                index: previous.index,
                changes,
            },
            roots,
            renderer,
            &store,
            work,
        )?;
    }
    drop(store);
    let mut result = Arc::into_inner(footprints)
        .expect("all writers finished")
        .into_inner()
        .expect("tile lock");
    result
        .dirty
        .retain(|&id, _| coverage.contains(TileCoord::from_tile_id(id)));
    Ok(result)
}

pub(super) fn plan<P: Profile>(
    renderer: &Renderer<'_, P>,
    config: &BuildConfig,
    work: &Path,
    mut previous: Snapshot<'_>,
    roots: Keys,
    coverage: &Coverage,
    db: &Update,
) -> Result<(Dirty, Seeds)> {
    let mut edits = measure(
        renderer,
        config,
        work,
        &mut previous,
        &roots,
        coverage,
        Pass::Edits,
    )?;
    if renderer.dependencies.is_none() {
        return Ok(edits.finish(roots, false));
    }
    let extra = |previous: &mut Snapshot<'_>, keys: &Keys, pass| -> Result<Dirty> {
        let dir = tempfile::tempdir_in(work)?;
        Ok(measure(renderer, config, dir.path(), previous, keys, coverage, pass)?.dirty)
    };
    if config.layers.streets() {
        let mut roads = detail::neighbors(&mut previous, &roots)?;
        roads.extend(detail::neighbors(
            &mut Snapshot {
                index: previous.index,
                changes: config.overlay(),
            },
            &roots,
        )?);
        for id in extra(&mut previous, &roads, Pass::Streets)?.into_keys() {
            edits.dirty.entry(id).or_default().insert(STREETS);
        }
    }
    let (mut dirty, mut seeds) = edits.finish(roots, true);
    detail::expand(renderer.profile, &mut dirty);
    if config.layers.indoor() {
        // A changed floor can modify a building on another tile. Conversely,
        // moving an outline can change which building wins for a whole room.
        let indoor = detail::indoor_layers(renderer.profile);
        let mut owners = std::collections::BTreeMap::new();
        for &(key, source) in &seeds.pairs {
            if indoor.contains(&key_layer(key)) {
                seeds
                    .indoor
                    .record(&mut owners, key_tile_id(key), layers::object(source)?);
            }
        }
        let mut visited = BTreeSet::new();
        for hop in 0..=2 {
            let mut context = Keys::new();
            for (&id, layers) in &dirty {
                if layers.contains(&BUILDINGS)
                    && visited.insert(id)
                    && let Some(data) = db.sources(TileCoord::from_tile_id(id))?
                {
                    layers::visit(&data, &indoor, |_, key| {
                        if seeds.indoor.record(&mut owners, id, key) {
                            context.insert(key);
                        }
                    })?;
                }
            }
            // Keep the remaining floors together, but stop growing the region.
            if context.is_empty() || hop == 2 {
                break;
            }
            for id in extra(&mut previous, &context, Pass::Indoor)?.into_keys() {
                dirty.entry(id).or_default().extend(&indoor);
            }
        }
        if !seeds.shared.is_empty() {
            // Missing edit pairs could link any two indoor tiles.
            seeds.shared.extend(owners.into_keys());
        }
    }
    Ok((dirty, seeds))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reroute_osm::Kind;
    use reroute_tile_sort::pack_key;

    #[test]
    fn only_local_edits_seed_each_batch_and_street_inputs_keep_their_layer() -> Result<()> {
        let first = (pack_key(12, 1, 0), 4);
        let last = (pack_key(90, STREETS, 0), 9);
        let edits = Footprints {
            pairs: vec![last, first, last],
            ..Footprints::default()
        };
        let roots = Keys::from([(Kind::Node, 1), (Kind::Way, 2)]);
        let (_, seeds) = edits.finish(roots, true);
        assert!(seeds.shared.is_empty());
        let mut seen = Vec::new();
        for tile in [89, 90, 91] {
            seeds.visit(tile, |layer, key| seen.push((layer, key)))?;
        }
        assert_eq!(seen, [(STREETS, (Kind::Way, 2))]);
        Ok(())
    }

    #[test]
    fn saturated_footprints_keep_all_edits() {
        let edits = Footprints {
            pairs: vec![(0, 0); MAX_PAIRS],
            ..Footprints::default()
        };
        let roots = Keys::from([(Kind::Way, 1), (Kind::Relation, 2)]);
        let (_, seeds) = edits.finish(roots.clone(), true);
        assert_eq!(seeds.pairs.capacity(), 0);
        assert_eq!(seeds.shared, roots);
    }
}
