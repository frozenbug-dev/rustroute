//! Use the compressed PBF with either indexed lookups or sequential scans.
//! Only affected references go through either external sort.
use super::{
    BuildOptions, Fingerprinted, Import, Sort, SpillStats, join, members, restriction, segments,
};
use crate::Changes;
use anyhow::{Result, ensure};
use osmpbf::{Element, RelMemberType};
use reroute_osm::pbf::scan;
use reroute_route_core::{Graph, GraphBuilder, access::Tags};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufReader, Seek},
    path::Path,
};

#[derive(Default)]
struct Blocks {
    roads: HashSet<usize>,
    nodes: HashSet<usize>,
}

// Include both the old and new sides of a split, deleted road or moved via node.
fn affected(
    file: &mut File,
    base: &str,
    prior: &Changes,
    batch: &Changes,
    blocks: &mut Blocks,
) -> Result<HashSet<i64>> {
    let mut dirty: HashSet<_> = batch.nodes.keys().copied().collect();
    for id in batch.ways.keys() {
        for obj in [prior.ways.get(id), batch.ways.get(id)]
            .into_iter()
            .flatten()
            .flatten()
        {
            dirty.extend(&obj.refs);
        }
    }
    for id in batch.relations.keys() {
        for obj in [prior.relations.get(id), batch.relations.get(id)]
            .into_iter()
            .flatten()
            .flatten()
        {
            dirty.extend(obj.members().filter_map(|(role, ty, id)| {
                (role == Some("via") && ty == RelMemberType::Node).then_some(id)
            }));
        }
    }
    let mut hash = Sha256::new();
    let input = BufReader::new(file);
    scan(
        Fingerprinted {
            input,
            hash: &mut hash,
        },
        |_| false,
        |i, block| {
            for group in block.groups() {
                if group.nodes().next().is_some() || group.dense_nodes().next().is_some() {
                    blocks.nodes.insert(i);
                }
                if group.ways().next().is_some() || group.relations().next().is_some() {
                    blocks.roads.insert(i);
                }
                for element in group
                    .ways()
                    .map(Element::Way)
                    .chain(group.relations().map(Element::Relation))
                {
                    match element {
                        Element::Way(w)
                            if batch.ways.contains_key(&w.id())
                                && !prior.ways.contains_key(&w.id()) =>
                        {
                            dirty.extend(w.refs());
                        }
                        Element::Relation(r)
                            if batch.relations.contains_key(&r.id())
                                && !prior.relations.contains_key(&r.id()) =>
                        {
                            dirty.extend(members(&r).filter_map(|(role, ty, id)| {
                                (role == Some("via") && ty == RelMemberType::Node).then_some(id)
                            }));
                        }
                        _ => (),
                    }
                }
            }
            Ok(())
        },
    )?;
    ensure!(
        format!("{:x}", hash.finalize()) == base,
        "source PBF does not match the published graph"
    );
    Ok(dirty)
}

pub(super) struct Patch {
    blocks: Blocks,
    pub(super) previous_rules: Option<restriction::Edited>,
    pub(super) dirty: HashSet<i64>,
    pub(super) recut: HashSet<i64>,
    pub(super) needed: HashSet<i64>,
}

impl Patch {
    pub(super) fn way(
        &mut self,
        import: &mut Import<'_>,
        id: i64,
        refs: impl Iterator<Item = i64> + Clone,
        tags: Tags<'_>,
    ) -> Result<()> {
        if tags.get("highway").is_none() && !tags.ferry() {
            return Ok(());
        }
        if self.recut.contains(&id) || refs.clone().any(|n| self.dirty.contains(&n)) {
            self.recut.insert(id);
            self.needed.extend(refs.clone());
            import.way(id, refs, tags)?;
        } else if tags.conditional() {
            import.builder.diagnostics.conditional_objects += 1;
        }
        Ok(())
    }

    fn roads(&mut self, file: &mut File, changes: &Changes, import: &mut Import<'_>) -> Result<()> {
        file.rewind()?;
        let roads = std::mem::take(&mut self.blocks.roads);
        scan(
            BufReader::new(file),
            |i| !roads.contains(&i),
            |_, block| {
                for element in block.elements() {
                    match element {
                        Element::Way(w) if !changes.ways.contains_key(&w.id()) => {
                            let pairs: Vec<_> = w.tags().collect();
                            self.way(import, w.id(), w.refs(), Tags(&pairs))?;
                        }
                        Element::Relation(r) if !changes.relations.contains_key(&r.id()) => {
                            let pairs: Vec<_> = r.tags().collect();
                            import.relation(r.id(), members(&r), Tags(&pairs));
                        }
                        _ => (),
                    }
                }
                Ok(())
            },
        )?;
        for (&id, w) in &changes.ways {
            if let Some(w) = w {
                self.way(import, id, w.refs.iter().copied(), Tags(&w.tags()))?;
            }
        }
        for (&id, r) in &changes.relations {
            if let Some(r) = r {
                import.relation(id, r.members(), Tags(&r.tags()));
            }
        }
        Ok(())
    }

    fn nodes(&self, file: &mut File, changes: &Changes, import: &mut Import<'_>) -> Result<()> {
        file.rewind()?;
        scan(
            BufReader::new(file),
            |i| !self.blocks.nodes.contains(&i),
            |_, block| {
                for element in block.elements() {
                    let (id, lat, lon, tags) = match element {
                        Element::Node(n) => (
                            n.id(),
                            n.decimicro_lat(),
                            n.decimicro_lon(),
                            n.tags().collect::<Vec<_>>(),
                        ),
                        Element::DenseNode(n) => (
                            n.id(),
                            n.decimicro_lat(),
                            n.decimicro_lon(),
                            n.tags().collect(),
                        ),
                        _ => continue,
                    };
                    if !changes.nodes.contains_key(&id) {
                        import.node(id, lat, lon, Tags(&tags), self.needed.contains(&id))?;
                    }
                }
                Ok(())
            },
        )?;
        for (&id, node) in &changes.nodes {
            if let Some(n) = node {
                import.node(id, n.lat, n.lon, Tags(&n.tags()), self.needed.contains(&id))?;
            }
        }
        Ok(())
    }
}

/// Apply a contiguous change batch to a verified graph and compact the source journal.
pub fn update(
    path: &Path,
    base: &str,
    previous: Graph,
    changes: &mut Changes,
    batch: Changes,
    options: &BuildOptions<'_>,
) -> Result<Graph> {
    update_with_index(path, None, base, previous, changes, batch, options)
}

pub(super) enum History<'a> {
    Local(&'a mut Changes),
    Shared(&'a reroute_osm::Reader, &'a reroute_osm::Reader),
}
impl History<'_> {
    pub(super) fn prior(&self) -> &dyn reroute_osm::Overlay {
        match self {
            Self::Local(c) => *c,
            Self::Shared(before, _) => *before,
        }
    }
    pub(super) fn apply(&mut self, batch: Changes) -> &dyn reroute_osm::Overlay {
        match self {
            Self::Local(c) => {
                c.merge(batch);
                *c
            }
            Self::Shared(_, after) => *after,
        }
    }
    fn fingerprint(&self, base: &str) -> Result<[u8; 32]> {
        match self {
            Self::Local(c) => c.fingerprint(base),
            Self::Shared(_, after) => after.fingerprint(base),
        }
    }
    fn verify(&self, base: &str, expected: &str) -> Result<()> {
        use reroute_osm::Overlay;
        match self {
            Self::Local(c) => c.verify(base, expected),
            Self::Shared(before, _) => {
                if expected == base && before.records()?.next().transpose()?.is_none() {
                    return Ok(());
                }
                let hash = sha2::digest::Output::<Sha256>::from(before.fingerprint(base)?);
                ensure!(
                    format!("{hash:x}") == expected,
                    "source revision does not match the previous graph"
                );
                Ok(())
            }
        }
    }
}

/// An index is optional so that existing installations can keep using the scan.
pub fn update_with_index(
    path: &Path,
    index: Option<&Path>,
    base: &str,
    previous: Graph,
    changes: &mut Changes,
    batch: Changes,
    options: &BuildOptions<'_>,
) -> Result<Graph> {
    update_history(
        path,
        index,
        base,
        previous,
        History::Local(changes),
        (batch, HashSet::new()),
        options,
    )
}

/// Both readers must come from the same verified replication publication.
pub fn update_shared(
    path: &Path,
    index: &Path,
    base: &str,
    previous: Graph,
    readers: &(reroute_osm::Reader, reroute_osm::Reader),
    batch: Changes,
    options: &BuildOptions<'_>,
) -> Result<Graph> {
    update_history(
        path,
        Some(index),
        base,
        previous,
        History::Shared(&readers.0, &readers.1),
        (batch, HashSet::new()),
        options,
    )
}

/// Derive road dependencies from the exact batch already checked by the source store.
/// Node payloads come from the pinned reader, so even a mass move needs only node IDs.
pub fn update_shared_file(
    path: &Path,
    index: &Path,
    base: &str,
    previous: Graph,
    readers: &(reroute_osm::Reader, reroute_osm::Reader),
    file: File,
    options: &BuildOptions<'_>,
) -> Result<Graph> {
    update_shared_files(path, index, base, previous, readers, [file], options)
}

/// Recut once between the two pinned source snapshots. Files must be the exact
/// ordered batch checked by the store. Only the initial and final references of
/// a repeatedly edited object can affect the two published graphs.
pub fn update_shared_files(
    path: &Path,
    index: &Path,
    base: &str,
    previous: Graph,
    readers: &(reroute_osm::Reader, reroute_osm::Reader),
    files: impl IntoIterator<Item = File>,
    options: &BuildOptions<'_>,
) -> Result<Graph> {
    use reroute_osm::Kind;
    let mut dirty = HashSet::new();
    let mut batch = Changes::default();
    Changes::stream_files(files, |((kind, id), mut object), _| {
        match kind {
            Kind::Node => {
                dirty.insert(id);
            }
            Kind::Way => {
                if (!dirty.is_empty() || !batch.relations.is_empty())
                    && let Some(o) = &mut object
                {
                    o.tags.clear();
                }
                batch.ways.insert(id, object);
            }
            Kind::Relation => {
                if let Some(o) = &mut object {
                    o.tags.clear();
                    o.members
                        .retain(|(role, kind, _)| role == "via" && kind == "node");
                    o.members.shrink_to_fit();
                }
                batch.relations.insert(id, object);
            }
        }
        Ok(())
    })?;
    update_history(
        path,
        Some(index),
        base,
        previous,
        History::Shared(&readers.0, &readers.1),
        (batch, dirty),
        options,
    )
}

fn update_history(
    path: &Path,
    index: Option<&Path>,
    base: &str,
    mut previous: Graph,
    mut changes: History<'_>,
    (batch, dirty): (Changes, HashSet<i64>),
    options: &BuildOptions<'_>,
) -> Result<Graph> {
    ensure!(
        matches!(previous.format_version(), 4..=8) && options.sort_bytes >= 128,
        "updates require RR v4 through v8 and a valid sort budget"
    );
    changes.verify(base, &previous.source_sha256())?;
    let mut patch = Patch {
        dirty,
        blocks: Blocks::default(),
        previous_rules: None,
        recut: batch.ways.keys().copied().collect(),
        needed: HashSet::new(),
    };
    let dir = tempfile::tempdir_in(options.temp_dir)?;
    let sort = options.sort_bytes / 2;
    let mut import = Import {
        ferries: HashMap::new(),
        nodes: Sort::new(dir.path(), sort),
        builder: GraphBuilder::new_in(dir.path())?,
        restrictions: vec![],
        stats: SpillStats::default(),
    };
    if let Some(index) = index {
        let mut idx = reroute_osm::Index::open(path, index)?;
        ensure!(
            idx.source() == base,
            "source index does not match the published graph"
        );
        if patch.indexed(&mut idx, &mut changes, batch, &mut import, &mut previous)? {
            if options.strict {
                ensure!(
                    *previous.diagnostics() == reroute_route_core::Diagnostics::default(),
                    "incomplete update under strict import"
                );
            }
            previous.set_source_fingerprint(changes.fingerprint(base)?);
            return Ok(previous);
        }
    } else {
        let History::Local(ref mut changes) = changes else {
            anyhow::bail!("shared updates require an index")
        };
        let mut file = File::open(path)?;
        patch.dirty = affected(&mut file, base, changes, &batch, &mut patch.blocks)?;
        changes.merge(batch);
        patch.roads(&mut file, changes, &mut import)?;
        patch.nodes(&mut file, changes, &mut import)?;
    }
    let Import {
        nodes,
        mut builder,
        restrictions,
        ferries,
        mut stats,
    } = import;
    builder.source_sha256 = changes.fingerprint(base)?;
    let mut anchors: HashSet<_> = restrictions.iter().filter_map(|r| r.via_node).collect();
    // The local join cannot see roads outside the patch. Their shared endpoints must
    // remain vertices even when just one affected way passes through them.
    anchors.extend(
        patch
            .needed
            .iter()
            .copied()
            .filter(|n| !patch.dirty.contains(n) && previous.junction(*n).is_some()),
    );
    let mut ways = Sort::new(dir.path(), sort);
    join(nodes, &mut ways, &mut builder, &anchors, &mut stats)?;
    ensure!(
        builder.diagnostics.missing_refs == 0,
        "missing node in a changed road, resync the extract"
    );
    builder.diagnostics.missing_refs = previous.diagnostics().missing_refs;
    segments(ways, &ferries, &mut builder, &mut stats)?;
    tracing::info!(
        ways = patch.recut.len(),
        nodes = patch.needed.len(),
        spill_bytes = stats.bytes,
        "recut affected roads"
    );
    let graph = builder.splice_resolved(&previous, &patch.recut, &patch.dirty, |graph| {
        if let Some(edited) = patch.previous_rules {
            edited.resolve(&previous, graph, &restrictions, &patch.recut)
        } else {
            restriction::resolve_spatial(graph, &restrictions)
        }
    })?;
    if options.strict {
        ensure!(
            *graph.diagnostics() == reroute_route_core::Diagnostics::default(),
            "incomplete update under strict import"
        );
    }
    graph.optimize_update(previous, &patch.recut)
}
