//! Indexed replay uses the same geometry and profile callbacks as the streaming reader.
//! A relation's member ways supply geometry. A way's parent relations supply tags only.

use std::path::Path;

use anyhow::Result;
use reroute_osm::{Keys, Kind, Snapshot};
use reroute_tile_core::Profile;
use reroute_tile_osm::{
    MemberBuf, MemberKind, MemberWaysWriter, NodeStore, OsmElement, OsmGeometry, OsmRelation,
    replacement_relation,
};
use reroute_tile_sort::FeatureStore;

use super::{
    Extension, Interiors, MemberIndex, NodeBlock, Renderer, is_area_relation, process_node,
    process_relation, process_way,
};

fn of_kind(keys: &Keys, kind: Kind) -> Keys {
    keys.range((kind, i64::MIN)..=(kind, i64::MAX))
        .copied()
        .collect()
}

/// Only ways read node positions, and only area relations assemble geometry from ways.
/// An edited relation may also change the tags inherited by old and new member ways.
pub(crate) fn affected(
    view: &mut Snapshot<'_>,
    edits: &Keys,
    profile: &impl Profile,
) -> Result<Keys> {
    let mut roots = edits.clone();
    let nodes = of_kind(edits, Kind::Node);
    if !nodes.is_empty() {
        roots.extend(of_kind(&view.parents(&nodes)?, Kind::Way));
    }
    let ways = of_kind(&roots, Kind::Way);
    if !ways.is_empty() {
        roots.extend(view.parents(&ways)?);
    }
    let relations = of_kind(edits, Kind::Relation);
    if !relations.is_empty() {
        for obj in view.objects(&relations)?.values() {
            if profile.keep_relation(&obj.tags()) {
                roots.extend(obj.children().filter(|k| k.0 == Kind::Way));
            }
        }
    }
    Ok(roots)
}

fn relations(
    view: &mut Snapshot<'_>,
    roots: &Keys,
    profile: &impl Profile,
    streets: bool,
) -> Result<Vec<OsmRelation>> {
    let mut ids = of_kind(roots, Kind::Relation);
    let ways = of_kind(roots, Kind::Way);
    if !ways.is_empty() {
        ids.extend(view.parents(&ways)?);
    }
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(view
        .objects(&ids)?
        .into_iter()
        .filter(|(_, obj)| super::keep_relation(profile, streets)(&obj.tags()))
        .map(|((_, id), obj)| replacement_relation(id, &obj))
        .collect())
}

pub(crate) fn render_selected<P: Profile>(
    view: &mut Snapshot<'_>,
    roots: &Keys,
    renderer: &Renderer<'_, P>,
    store: &FeatureStore,
    work: &Path,
) -> Result<()> {
    // Keep only one batch of decoded roots and their children alive. Dependencies may
    // span batches, but only roots emit features, so each piece reaches the sort once.
    const BATCH: usize = 65_536;
    if roots.len() <= BATCH {
        return render_batch(view, roots, renderer, store, work);
    }
    let mut keys = roots.iter().copied();
    loop {
        let batch: Keys = keys.by_ref().take(BATCH).collect();
        if batch.is_empty() {
            return Ok(());
        }
        render_batch(view, &batch, renderer, store, work)?;
    }
}

fn render_batch<P: Profile>(
    view: &mut Snapshot<'_>,
    roots: &Keys,
    renderer: &Renderer<'_, P>,
    store: &FeatureStore,
    work: &Path,
) -> Result<()> {
    render_detail(view, roots, renderer, store, work, None, None)
}

pub(crate) fn render_detail<P: Profile>(
    view: &mut Snapshot<'_>,
    roots: &Keys,
    renderer: &Renderer<'_, P>,
    store: &FeatureStore,
    work: &Path,
    streets: Option<Extension>,
    interiors: Option<Interiors>,
) -> Result<()> {
    let ext = streets.as_ref();
    let holding = renderer.holding(interiors.as_ref());
    let mut relations = relations(view, roots, renderer.profile, ext.is_some())?;
    let connectivity = ext.map(|_| super::take_connectivity(&mut relations));
    let mut block = NodeBlock::default();
    let areas: Vec<_> = relations
        .iter()
        .filter(|r| roots.contains(&(Kind::Relation, r.id)) && is_area_relation(r))
        .collect();
    let mut ways = of_kind(roots, Kind::Way);
    for area in &areas {
        ways.extend(
            area.members
                .iter()
                .filter(|m| m.kind == MemberKind::Way)
                .map(|m| (Kind::Way, m.id)),
        );
    }
    let objects = view.objects(&ways)?;
    let mut ids = of_kind(roots, Kind::Node);
    ids.extend(objects.values().flat_map(reroute_osm::Object::children));
    let mut writer = store.writer();
    let mut coords = Vec::with_capacity(ids.len());
    view.visit(ids, |key, node| {
        coords.push((key.1, [node.lon, node.lat]));
        if let Some(ext) = ext
            && !node.tags.is_empty()
        {
            ext.node(
                &OsmElement::node(key.1, &node.tags(), node.lon, node.lat),
                &mut block,
                &mut writer,
            );
        }
        if roots.contains(&key) && !node.tags.is_empty() {
            process_node(
                &holding,
                &OsmElement::node(key.1, &node.tags(), node.lon, node.lat),
                &mut writer,
            );
        }
        Ok(())
    })?;
    let nodes = NodeStore::from_nodes(coords);
    let index = MemberIndex::new(&relations);
    let members = MemberWaysWriter::create(work)?;
    let mut buf = MemberBuf::default();
    if let Some(ext) = ext {
        ext.nodes_read(vec![block]);
    }
    let mut streets_block = Extension::block(ext);
    for (&key, way) in &objects {
        if roots.contains(&key) {
            let element = OsmElement {
                id: key.1,
                tags: &way.tags(),
                geometry: OsmGeometry::Way { refs: &way.refs },
            };
            if let Some(ext) = ext {
                ext.way(&element, &nodes, &mut streets_block, &mut writer);
            }
            process_way(
                &holding,
                &element,
                &nodes,
                &index,
                &relations,
                &mut writer,
                &mut buf,
            );
        } else if !way.refs.is_empty() {
            buf.push(key.1, &way.refs);
        }
    }
    members.append(&buf)?;
    let members = members.finish()?;
    for area in &areas {
        process_relation(&holding, area, &members, &nodes, &mut writer, ext);
    }
    drop(writer);
    if let Some(interiors) = interiors {
        let index = interiors.index()?;
        let buildings = local_buildings(&index, roots, &objects, &nodes, &areas, &members);
        index.release(&buildings, renderer, store)?;
    }
    let across = streets_block.finish();
    if let Some(ext) = streets {
        ext.finish(
            vec![across],
            store,
            &connectivity.expect("street connectivity"),
        )?;
    }
    Ok(())
}

fn local_buildings(
    index: &super::Index,
    roots: &Keys,
    objects: &reroute_osm::Objects,
    nodes: &NodeStore,
    areas: &[&OsmRelation],
    members: &super::MemberWays,
) -> Vec<super::Building> {
    let mut buildings = Vec::new();
    if !index.is_empty() {
        for (&key, way) in objects {
            if roots.contains(&key) {
                buildings.extend(super::way_building(
                    &OsmElement {
                        id: key.1,
                        tags: &way.tags(),
                        geometry: OsmGeometry::Way { refs: &way.refs },
                    },
                    nodes,
                    index,
                ));
            }
        }
        buildings.extend(super::relation_buildings(index, nodes, areas, members));
    }

    buildings
}
