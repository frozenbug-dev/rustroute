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
    let mut ways = Keys::new();
    let mut nodes = Keys::new();
    for (key, obj) in view.objects(roots)? {
        match key.0 {
            Kind::Relation if obj.tags().contains(&("type", "connectivity")) => {
                ways.extend(obj.children().filter(|k| k.0 == Kind::Way));
                nodes.extend(obj.children().filter(|k| k.0 == Kind::Node));
            }
            Kind::Way if CrossSection::read(&obj.tags()).is_some() => {
                ways.insert(key);
            }
            _ => {}
        }
    }
    let mut seen = Keys::new();
    for hop in 0.. {
        let batch = std::mem::take(&mut ways);
        for (key, obj) in view.objects(&batch)? {
            let Some(section) = CrossSection::read(&obj.tags()) else {
                continue;
            };
            seen.insert(key);
            if hop < 2 || section.has_pockets() || streets::raised(&section.structure) {
                nodes.extend(obj.children());
            }
        }
        if nodes.is_empty() {
            break;
        }
        ways.extend(
            view.parents(&nodes)?
                .into_iter()
                .filter(|k| k.0 == Kind::Way && !seen.contains(k)),
        );
        nodes.clear();
        if ways.is_empty() {
            break;
        }
    }
    Ok(seen)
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

pub(super) fn street_tiles(dirty: &Dirty) -> std::collections::BTreeSet<u64> {
    dirty
        .iter()
        .filter_map(|(&id, l)| l.contains(&STREETS).then_some(id))
        .collect()
}

pub(super) fn indoor(profile: &impl Profile, data: &[u8], roots: &mut Keys) -> Result<()> {
    let mut selected = std::collections::BTreeSet::from([BUILDINGS]);
    for (i, l) in profile.layers().iter().enumerate() {
        if l.name.starts_with("indoor_") {
            selected.insert(i as u8);
        }
    }
    super::layers::extend(roots, data, &selected)?;
    Ok(())
}
