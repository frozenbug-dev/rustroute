//! Spatial postings live in zero-byte layers of the contributor list. They survive
//! clipping, merging and edits that leave the encoded payload unchanged.
use super::Dirty;
use crate::{
    pipeline::{Geometry, Layers},
    streets,
};
use anyhow::Result;
use reroute_osm::{Keys, Kind, Snapshot};
use reroute_tile_core::{ElementKind, GeomKind, Profile, SourceFeature};
use reroute_tile_geom::WorldGeom;
use reroute_tile_sort::{Writer, pack_key};
use reroute_tile_streets::{CrossSection, Crossing, PartKind, Signal};
use std::collections::BTreeSet;

/// Reserved contributor layers, never handed to the encoder.
pub(super) const BUILDINGS: u8 = 253;
pub(super) const STREETS: u8 = 254;

pub(in crate::pipeline) fn dependencies(
    layers: Layers,
    f: &SourceFeature<'_>,
    geom: &dyn Geometry,
    out: &mut Writer<'_>,
) {
    let street = layers.streets()
        && match f.kind {
            ElementKind::Node => {
                Crossing::marked_node(f.tags) || Signal::read([0.; 2], f.tags).is_some()
            }
            _ => {
                (f.closed
                    && (f.is("man_made", "bridge")
                        || PartKind::pedestrian_area(f.tags).is_some()
                        || streets::parking_lot(f.tags)))
                    || (f.kind == ElementKind::Way && CrossSection::read(f.tags).is_some())
            }
        };
    let building = layers.indoor() && reroute_tile_shortbread::is_building(f);
    if !street && !building {
        return;
    }
    let kind = match f.kind {
        ElementKind::Node => GeomKind::Point,
        ElementKind::Way => GeomKind::Line,
        _ => GeomKind::Polygon,
    };
    let Some(shape) = geom.build(kind) else {
        return;
    };
    let mut record = |line: &[_]| {
        if line.is_empty() {
            return;
        }
        for t in streets::rect_tiles(streets::neighbors(line)) {
            for (enabled, layer) in [(street, STREETS), (building, BUILDINGS)] {
                if enabled {
                    out.dependency(pack_key(t.tile_id(), layer, 0), f.source_key() << 8);
                }
            }
        }
    };
    match shape {
        WorldGeom::Point(p) => record(&[p]),
        WorldGeom::Line(v) => record(&v),
        WorldGeom::Polygons(ps) => {
            for p in ps {
                if let Some(r) = p.first() {
                    record(r);
                }
            }
        }
    }
}

/// A split changes the adjacent arms and their far junctions. Bridge heights
/// and pocket offsets can propagate past that neighborhood along linked ways.
pub(super) fn neighbors(view: &mut Snapshot<'_>, roots: &Keys) -> Result<Keys> {
    // Node edits have already been expanded to their parent ways. Resolve the
    // connectivity relations first so their arms join the same initial read.
    let mut ways: Keys = roots
        .range((Kind::Way, i64::MIN)..=(Kind::Way, i64::MAX))
        .copied()
        .collect();
    let mut nodes = Keys::new();
    let relations = roots.range((Kind::Relation, i64::MIN)..).copied().collect();
    view.visit(relations, |_, obj| {
        if obj.tags.get("type").is_some_and(|t| t == "connectivity") {
            ways.extend(obj.children().filter(|k| k.0 == Kind::Way));
            nodes.extend(obj.children().filter(|k| k.0 == Kind::Node));
        }
        Ok(())
    })?;
    // A junction is shared across successive hops. Its first parent lookup
    // already found every arm, including ways rejected by the street profile.
    let mut queried = ways.clone();
    let mut expanded = BTreeSet::new();
    let mut ends = Keys::new();
    let mut roads = Keys::new();
    for hop in 0.. {
        view.visit(ways, |key, obj| {
            if let Some(section) = CrossSection::read(&obj.tags()) {
                roads.insert(key);
                if hop < 2 || section.can_link_pocket() || streets::raised(&section.structure) {
                    nodes.extend(obj.children());
                } else if section.has_pockets() {
                    // A slip lane can move this carriageway. Its other end can
                    // veto the shift, but the next carriageway cannot inherit it.
                    ends.extend(obj.children());
                }
            }
            Ok(())
        })?;
        nodes.retain(|k| expanded.insert(k.1));
        if nodes.is_empty() {
            break;
        }
        ways = view.parent_ways(&nodes, &queried)?;
        nodes.clear();
        if ways.is_empty() {
            break;
        }
        queried.extend(&ways);
    }
    // Collect the remaining junction arms once, after all linked pockets
    // and bridges. Recursing here could follow an entire motorway network.
    ends.retain(|k| !expanded.contains(&k.1));
    if !ends.is_empty() {
        let arms = view.parent_ways(&ends, &queried)?;
        view.visit(arms, |key, obj| {
            if CrossSection::read(&obj.tags()).is_some() {
                roads.insert(key);
            }
            Ok(())
        })?;
    }
    Ok(roads)
}

pub(super) fn expand(profile: &impl Profile, dirty: &mut Dirty) {
    for layers in dirty.values_mut() {
        if layers.contains(&STREETS) {
            let first = profile.layers().len() as u8;
            layers.extend(first..first + streets::layers().len() as u8);
        }
        if layers.contains(&BUILDINGS)
            || profile
                .layers()
                .iter()
                .enumerate()
                .any(|(i, l)| l.name.starts_with("indoor_") && layers.contains(&(i as u8)))
        {
            layers.insert(BUILDINGS);
            for (i, l) in profile.layers().iter().enumerate() {
                if l.name.starts_with("indoor_") {
                    layers.insert(i as u8);
                }
            }
        }
    }
}

pub(super) fn street_tiles(dirty: &Dirty) -> BTreeSet<u64> {
    dirty
        .iter()
        .filter_map(|(&id, l)| l.contains(&STREETS).then_some(id))
        .collect()
}

pub(super) fn indoor(profile: &impl Profile, data: &[u8], roots: &mut Keys) -> Result<()> {
    let mut selected = BTreeSet::from([BUILDINGS]);
    for (i, l) in profile.layers().iter().enumerate() {
        if l.name.starts_with("indoor_") {
            selected.insert(i as u8);
        }
    }
    super::layers::extend(roots, data, &selected)?;
    Ok(())
}

#[test]
fn street_neighbors_follow_connectivity_and_continue_over_bridges() -> Result<()> {
    use reroute_osm::{Changes, Index, Object};
    use std::path::Path;

    let dir = tempfile::tempdir()?;
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../reroute-cli/tests/fixtures/streets.osm.pbf");
    let path = dir.path().join("streets.idx");
    Index::build(&source, &path, 1 << 20, 16, "test", |_| false)?;
    let mut index = Index::open(&source, &path)?;
    let mut changes = Changes::default();
    let node = Keys::from([(Kind::Node, 60)]);
    let lookup = |index: &mut Index, changes: &Changes, roots: &Keys| {
        neighbors(&mut Snapshot { index, changes }, roots)
    };
    assert!(lookup(&mut index, &changes, &node)?.is_empty());
    assert_eq!(index.blocks_read, 0);
    // Way 60 is both a direct root and a relation member. The disconnected
    // arm 15 and the via node on way 30 must also seed the traversal.
    changes.relations.insert(
        999,
        Some(Object {
            tags: [("type".into(), "connectivity".into())].into(),
            members: vec![
                ("from".into(), "way".into(), 60),
                ("via".into(), "node".into(), 31),
                ("to".into(), "way".into(), 15),
            ],
            ..Object::default()
        }),
    );
    let roots = Keys::from([(Kind::Way, 60), (Kind::Relation, 999)]);
    let mut expected: Keys = [15, 30, 60, 61, 62, 64].map(|id| (Kind::Way, id)).into();
    assert_eq!(lookup(&mut index, &changes, &roots)?, expected);
    // Way 62 normally ends the second hop. Raising it links the far arm.
    changes.ways.insert(
        62,
        Some(Object {
            refs: vec![62, 63],
            tags: [
                ("highway".into(), "residential".into()),
                ("bridge".into(), "yes".into()),
            ]
            .into(),
            ..Object::default()
        }),
    );
    expected.insert((Kind::Way, 63));
    assert_eq!(lookup(&mut index, &changes, &roots)?, expected);
    Ok(())
}

#[test]
fn motorway_widening_stops_at_the_far_junction_but_marked_pockets_propagate() -> Result<()> {
    use reroute_osm::{Changes, Index, Object};
    use std::path::Path;

    let dir = tempfile::tempdir()?;
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../reroute-cli/tests/fixtures/streets.osm.pbf");
    let path = dir.path().join("streets.idx");
    Index::build(&source, &path, 1 << 20, 16, "test", |_| false)?;
    let mut index = Index::open(&source, &path)?;
    let mut changes = Changes::default();
    for id in 1000..1010 {
        changes.ways.insert(
            id,
            Some(Object {
                refs: vec![id, id + 1],
                tags: [
                    ("highway".into(), "motorway".into()),
                    ("lanes".into(), "3".into()),
                    ("oneway".into(), "yes".into()),
                ]
                .into(),
                ..Object::default()
            }),
        );
    }
    let ways = |end| (1000..end).map(|id| (Kind::Way, id)).collect::<Keys>();
    let mut lookup = |changes: &Changes| {
        neighbors(
            &mut Snapshot {
                index: &mut index,
                changes,
            },
            &ways(1001),
        )
    };
    assert_eq!(lookup(&changes)?, ways(1004));
    // Continue through every marked section, then read the unmarked
    // carriageway at its end and the arm on the far side of that way.
    for id in 1000..1007 {
        let way = changes.ways.get_mut(&id).unwrap().as_mut().unwrap();
        way.tags
            .insert("turn:lanes".into(), "through|through|right".into());
    }
    assert_eq!(lookup(&changes)?, ways(1009));
    Ok(())
}
