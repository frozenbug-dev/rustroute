//! Compact, reclaimable lookup for shadowed base IDs during full tile initialization.
use memmap2::Mmap;
use reroute_osm::{Kind, Object};
use std::io::{self, BufWriter, Write};

#[derive(Debug, Default)]
pub(super) struct Replacements(Option<Mmap>);

impl Replacements {
    fn collect(
        source: super::Source<'_>,
        kind: Kind,
        mut emit: impl FnMut(i64, &Object),
    ) -> io::Result<Self> {
        let mut writer = None;
        for row in source.changes.records().map_err(io::Error::other)? {
            let ((ty, id), object) = row.map_err(io::Error::other)?;
            if ty > kind {
                break;
            }
            if ty != kind {
                continue;
            }
            if writer.is_none() {
                writer = Some(BufWriter::new(tempfile::tempfile_in(source.work)?));
            }
            let out = writer.as_mut().expect("opened above");
            out.write_all(&id.to_le_bytes())?;
            if kind == Kind::Node {
                let [lon, lat] = object.as_ref().map_or([i32::MIN, 0], |o| [o.lon, o.lat]);
                out.write_all(&lon.to_le_bytes())?;
                out.write_all(&lat.to_le_bytes())?;
            }
            if let Some(o) = object {
                emit(id, &o);
            }
        }
        let Some(mut out) = writer else {
            return Ok(Self::default());
        };
        out.flush()?;
        // SAFETY: this private anonymous file has its only writer here, dropped after mapping.
        Ok(Self(Some(unsafe { Mmap::map(out.get_ref())? })))
    }
    // Flush member geometry and renderer buffers as often as for ordinary PBF blocks.
    pub(super) fn blocks<S, R>(
        source: super::Source<'_>,
        kind: Kind,
        init: impl Fn() -> S,
        finish: impl Fn(S) -> R,
        mut emit: impl FnMut(i64, &Object, &mut S),
    ) -> io::Result<(Self, Vec<R>)> {
        let mut results = Vec::new();
        let mut state = None;
        let mut count = 0;
        let ids = Self::collect(source, kind, |id, o| {
            emit(id, o, state.get_or_insert_with(&init));
            count += 1;
            if count == 8000 {
                results.push(finish(state.take().expect("initialized above")));
                count = 0;
            }
        })?;
        if let Some(state) = state {
            results.push(finish(state));
        }
        Ok((ids, results))
    }
    fn find<const N: usize>(&self, id: i64) -> Option<&[u8; N]> {
        let rows = self.0.as_ref()?.as_chunks::<N>().0;
        let key = |row: &[u8; N]| i64::from_le_bytes(row[..8].try_into().unwrap());
        if id < key(rows.first()?) || id > key(rows.last()?) {
            return None;
        }
        Some(&rows[rows.binary_search_by_key(&id, key).ok()?])
    }
    pub(super) fn contains(&self, id: i64) -> bool {
        self.find::<8>(id).is_some()
    }
    pub(super) fn contains_node(&self, id: i64) -> bool {
        self.find::<16>(id).is_some()
    }
    pub(super) fn coords(&self, id: i64) -> Option<[i32; 2]> {
        let row = self.find::<16>(id)?;
        let lon = i32::from_le_bytes(row[8..12].try_into().unwrap());
        // The tombstone marker lies outside the E7 longitude range.
        (lon != i32::MIN).then(|| [lon, i32::from_le_bytes(row[12..].try_into().unwrap())])
    }
}

pub(super) fn relations(
    source: super::Source<'_>,
    keep: impl Fn(&[(&str, &str)]) -> bool,
) -> io::Result<(Replacements, Vec<super::OsmRelation>)> {
    let mut additions = Vec::new();
    let ids = Replacements::collect(source, Kind::Relation, |id, o| {
        if keep(&o.tags()) {
            additions.push(super::replacement_relation(id, o));
        }
    })?;
    Ok((ids, additions))
}

pub(super) struct Nodes<R> {
    pub ids: Replacements,
    pub extra: Vec<R>,
    pub added: usize,
    pub extent: Option<[i32; 4]>,
}

pub(super) fn nodes<S, R>(
    source: super::Source<'_>,
    init: impl Fn() -> S,
    finish: impl Fn(S) -> R,
    f: impl Fn(&super::OsmElement<'_>, &mut S),
) -> io::Result<Nodes<R>> {
    let mut added = 0;
    let mut extent = None;
    let (ids, extra) = Replacements::blocks(source, Kind::Node, init, finish, |id, o, state| {
        added += 1;
        extent = super::merge_bounds(extent, Some([o.lon, o.lat, o.lon, o.lat]));
        if !o.tags.is_empty() {
            f(&super::OsmElement::node(id, &o.tags(), o.lon, o.lat), state);
        }
    })?;
    Ok(Nodes {
        ids,
        extra,
        added,
        extent,
    })
}
