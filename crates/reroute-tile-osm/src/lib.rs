//! OSM PBF reading, node store and multipolygon assembly.
//!
//! Reading is done in two passes over the file, each decoding blocks in parallel:
//! 1. [`read_nodes_and_relations`]: every node's location goes into a [`NodeStore`]; tagged nodes are handed
//!    to the caller.
//! 2. [`read_ways`]: ways are handed to the caller, which resolves geometry via the store.

use std::ops::RangeInclusive;
use std::path::Path;

pub use members::{MemberBuf, MemberWays, MemberWaysWriter};
pub use multipolygon::{MemberWay, assemble_multipolygon};
pub use nodes::{NodeStore, NodeStoreKind, project_e7};
pub use osmpbf::Error;
use osmpbf::{Element, PrimitiveBlock};
pub use packed::Delta;

use reroute_tile_core::Progress;

use nodes::{Dense, NodeChunk, merge_bounds};
use packed::PackedWriter;

mod group;
mod members;
mod multipolygon;
mod nodes;
mod packed;

#[cfg(test)]
mod tests;

/// A tagged OSM element as read from the file.
#[derive(Debug)]
pub struct OsmElement<'a> {
    pub id: i64,
    pub tags: &'a [(&'a str, &'a str)],
    pub geometry: OsmGeometry<'a>,
}

#[derive(Debug)]
pub enum OsmGeometry<'a> {
    /// Longitude and latitude in degrees.
    Node { lon: f64, lat: f64 },
    /// Node ids of the way, in order.
    Way { refs: &'a [i64] },
}

/// `[min_lon, min_lat, max_lon, max_lat]` from the file header, when the file declares a bbox.
///
/// # Errors
/// When the file cannot be read or its header block cannot be decoded.
pub use reroute_osm::pbf::header_bounds;
/// Whether the file says that it is sorted by type and id, as [`NodeStoreKind::Packed`] needs it.
///
/// # Errors
/// When the file cannot be read or its header block cannot be decoded.
pub use reroute_osm::pbf::is_sorted;

/// Decodes the data blocks of `path` that start in `range` in parallel and collects what `f`
/// returns for each block and its offset. `progress` reaches the offset of each block read, out
/// of the bytes to read.
fn par_blocks<R: Send>(
    path: &Path,
    range: RangeInclusive<u64>,
    progress: &Progress,
    f: impl Fn(u64, &PrimitiveBlock) -> R + Sync,
) -> Result<Vec<R>, Error> {
    let start = *range.start();
    let end = std::fs::metadata(path)?.len().min(*range.end());
    progress.set_total(end.saturating_sub(start));
    let reader = std::io::BufReader::new(DropBehind::new(std::fs::File::open(path)?));
    let result = reroute_osm::pbf::parallel(
        reader,
        range,
        |offset| {
            progress.reach(offset - start);
        },
        f,
    );
    let (_, total) = progress.get();
    progress.reach(total);
    result
}

/// Reads a file in order, dropping what it has read from the page cache as it goes. Each pass
/// reads its part of the PBF once; those pages would otherwise fill the cache as the youngest,
/// and the kernel would evict the memory-mapped node store, which pass 2 reads at random, before
/// them. On the planet with a 60 GB cap that meant minutes of every thread
/// reclaiming pages at the start of the ways.
struct DropBehind {
    file: std::fs::File,
    pos: u64,
    /// Everything before this offset has been dropped.
    dropped: u64,
}

impl DropBehind {
    /// Bytes read between drops.
    const STEP: u64 = 64 << 20;

    fn new(file: std::fs::File) -> Self {
        Self {
            file,
            pos: 0,
            dropped: 0,
        }
    }
}

impl std::io::Read for DropBehind {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf)?;
        self.pos += n as u64;
        if self.pos >= self.dropped + Self::STEP {
            #[cfg(target_os = "linux")]
            {
                use std::os::fd::AsRawFd;
                // SAFETY: a valid open descriptor; the call only advises the kernel. The pages
                // are clean (read only), so they are dropped at once.
                unsafe {
                    libc::posix_fadvise(
                        self.file.as_raw_fd(),
                        self.dropped as libc::off_t,
                        (self.pos - self.dropped) as libc::off_t,
                        libc::POSIX_FADV_DONTNEED,
                    );
                }
            }
            self.dropped = self.pos;
        }
        Ok(n)
    }
}

impl std::io::Seek for DropBehind {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.pos = self.file.seek(to)?;
        self.dropped = self.dropped.min(self.pos);
        Ok(self.pos)
    }
}

/// A relation kept in pass 1, with owned tags and members.
#[derive(Debug, Clone)]
pub struct OsmRelation {
    pub id: i64,
    pub tags: Vec<(Box<str>, Box<str>)>,
    pub members: Vec<Member>,
}

impl OsmRelation {
    #[must_use]
    pub fn tag(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(k, _)| &**k == key)
            .map(|(_, v)| &**v)
    }
}

/// A relation member.
#[derive(Debug, Clone)]
pub struct Member {
    pub kind: MemberKind,
    pub id: i64,
    pub role: Box<str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    Node,
    Way,
    Relation,
}

/// Output of pass 1.
#[derive(Debug)]
pub struct Pass1<R> {
    pub nodes: NodeStore,
    pub ways: WayBlocks,
    /// What `finish` returned for each block.
    pub results: Vec<R>,
    /// Relations `keep_relation` accepted, sorted by id.
    pub relations: Vec<OsmRelation>,
}

/// Where the ways are in the file: the offsets of the first and the last block that has any, if
/// one does. Two thirds of a planet file are blocks of nodes, which a pass over the ways need not
/// decode again.
#[derive(Debug, Clone)]
pub struct WayBlocks(Option<RangeInclusive<u64>>);

/// Pass 1: stores all node locations, calls `f` for every tagged node, and keeps the relations
/// `keep_relation` accepts.
///
/// Blocks are decoded in parallel. Each block gets fresh state from `init`, which `f` updates and
/// `finish` turns into the block's result.
pub fn read_nodes_and_relations<S, R: Send>(
    path: &Path,
    progress: &Progress,
    store: &NodeStoreKind,
    init: impl Fn() -> S + Sync,
    f: impl Fn(&OsmElement<'_>, &mut S) + Sync,
    finish: impl Fn(S) -> R + Sync,
    keep_relation: impl Fn(&[(&str, &str)]) -> bool + Sync,
) -> Result<Pass1<R>, Error> {
    let sink = NodeSink::create(store)?;
    let blocks = par_blocks(path, 0..=u64::MAX, progress, |offset, block| {
        let mut state = init();
        let mut has_ways = false;
        let mut nodes = NodeChunk::default();
        let mut count = 0usize;
        let mut bounds: Option<[i32; 4]> = None;
        let mut bad_id = None;
        let mut relations = Vec::new();
        block.for_each_element(|element| {
            let (id, lon, lat, tags): (i64, i32, i32, Vec<(&str, &str)>) = match element {
                Element::DenseNode(n) => (
                    n.id(),
                    n.decimicro_lon(),
                    n.decimicro_lat(),
                    n.tags().collect(),
                ),
                Element::Node(n) => (
                    n.id(),
                    n.decimicro_lon(),
                    n.decimicro_lat(),
                    n.tags().collect(),
                ),
                Element::Relation(r) => {
                    let tags: Vec<(&str, &str)> = r.tags().collect();
                    if keep_relation(&tags) {
                        relations.push(owned_relation(&r, &tags));
                    }
                    return;
                }
                Element::Way(_) => {
                    has_ways = true;
                    return;
                }
            };
            count += 1;
            bounds = merge_bounds(bounds, Some([lon, lat, lon, lat]));
            if let Err(id) = sink.add(&mut nodes, id, [lon, lat]) {
                bad_id.get_or_insert(id);
            }
            if !tags.is_empty() {
                let element = OsmElement {
                    id,
                    tags: &tags,
                    geometry: OsmGeometry::Node {
                        lon: f64::from(lon) * 1e-7,
                        lat: f64::from(lat) * 1e-7,
                    },
                };
                f(&element, &mut state);
            }
        });
        let (chunk, write_error) = match sink.end_block(nodes) {
            Ok(chunk) => (chunk, None),
            Err(e) => (NodeChunk::default(), Some(e)),
        };
        let block_nodes = BlockNodes {
            chunk,
            write_error,
            count,
            bounds,
            bad_id,
            ways_at: has_ways.then_some(offset),
        };
        (block_nodes, relations, finish(state))
    })?;

    let mut chunks = Vec::with_capacity(blocks.len());
    let mut count = 0;
    let mut bounds = None;
    let with_ways = blocks.iter().filter_map(|(nodes, ..)| nodes.ways_at);
    let ways = with_ways.clone().min().zip(with_ways.max());
    let mut relations = Vec::new();
    let mut results = Vec::with_capacity(blocks.len());
    for (block_nodes, block_relations, result) in blocks {
        if let Some(e) = block_nodes.write_error {
            return Err(e.into());
        }
        if let Some(id) = block_nodes.bad_id {
            return Err(std::io::Error::other(format!(
                "node id {id} does not fit the dense node store"
            ))
            .into());
        }
        count += block_nodes.count;
        bounds = merge_bounds(bounds, block_nodes.bounds);
        chunks.push(block_nodes.chunk);
        relations.extend(block_relations);
        results.push(result);
    }
    relations.sort_unstable_by_key(|r| r.id);
    Ok(Pass1 {
        nodes: sink.finish(chunks, count, bounds)?,
        ways: WayBlocks(ways.map(|(first, last)| first..=last)),
        results,
        relations,
    })
}

fn owned_relation(r: &osmpbf::Relation<'_>, tags: &[(&str, &str)]) -> OsmRelation {
    let members = r
        .members()
        .map(|m| Member {
            kind: match m.member_type {
                osmpbf::RelMemberType::Node => MemberKind::Node,
                osmpbf::RelMemberType::Way => MemberKind::Way,
                osmpbf::RelMemberType::Relation => MemberKind::Relation,
            },
            id: m.member_id,
            role: m.role().unwrap_or_default().into(),
        })
        .collect();
    OsmRelation {
        id: r.id(),
        tags: tags.iter().map(|&(k, v)| (k.into(), v.into())).collect(),
        members,
    }
}

/// Where pass 1 puts node locations, per [`NodeStoreKind`].
enum NodeSink {
    Sorted,
    Dense(Dense),
    Packed(PackedWriter),
}

impl NodeSink {
    fn create(kind: &NodeStoreKind) -> Result<Self, Error> {
        Ok(match kind {
            NodeStoreKind::Sorted => Self::Sorted,
            NodeStoreKind::Dense(dir) => Self::Dense(Dense::create(dir)?),
            NodeStoreKind::Packed(dir) => Self::Packed(PackedWriter::create(dir)?),
        })
    }

    /// Stores a node now (dense) or keeps it in the block's `chunk`. Fails with the id when the
    /// dense store cannot hold it.
    fn add(&self, chunk: &mut NodeChunk, id: i64, coords: [i32; 2]) -> Result<(), i64> {
        if let Self::Dense(dense) = self {
            return dense.set(id, coords);
        }
        chunk.ids.push(id);
        chunk.coords.push(coords);
        Ok(())
    }

    /// Ends a block: the packed store encodes its nodes; only the sorted store keeps the chunk.
    fn end_block(&self, chunk: NodeChunk) -> std::io::Result<NodeChunk> {
        if let Self::Packed(packed) = self {
            packed.append(&chunk.ids, &chunk.coords)?;
            return Ok(NodeChunk::default());
        }
        Ok(chunk)
    }

    fn finish(
        self,
        chunks: Vec<NodeChunk>,
        count: usize,
        bounds: Option<[i32; 4]>,
    ) -> Result<NodeStore, Error> {
        Ok(match self {
            Self::Sorted => NodeStore::sorted(chunks, bounds),
            Self::Dense(dense) => NodeStore::dense(dense, count, bounds),
            Self::Packed(packed) => NodeStore::packed(packed.finish()?, bounds),
        })
    }
}

/// Nodes of one block: kept for a sorted store, only counted for a dense or packed one.
struct BlockNodes {
    chunk: NodeChunk,
    /// Appending the block to the packed store failed.
    write_error: Option<std::io::Error>,
    count: usize,
    bounds: Option<[i32; 4]>,
    /// First id the dense store could not hold.
    bad_id: Option<i64>,
    /// The block's offset in the file, when it has ways.
    ways_at: Option<u64>,
}

/// Ways whose nodes are announced together: as many as a block has in most files. Blocks of planet
/// files have 60,000, and when every thread asks for the nodes of so many at once, a small page
/// cache loses some before they are looked up.
const ANNOUNCED_WAYS: usize = 8_000;

/// Pass 2: calls `f` for every way, tagged or not (untagged ways may be relation members).
///
/// `blocks` is from pass 1 over the same file. If `f` looks up nearly all nodes of the tagged
/// ways, `lookups` names their store, which can then read them ahead when it is on disk. That
/// costs more than it saves when `f` needs only a few of them.
/// Per-block state works as in [`read_nodes_and_relations`].
pub fn read_ways<S, R: Send>(
    path: &Path,
    blocks: &WayBlocks,
    lookups: Option<&NodeStore>,
    progress: &Progress,
    init: impl Fn() -> S + Sync,
    f: impl Fn(&OsmElement<'_>, &mut S) + Sync,
    finish: impl Fn(S) -> R + Sync,
) -> Result<Vec<R>, Error> {
    let Some(range) = blocks.0.clone() else {
        return Ok(Vec::new());
    };
    par_blocks(path, range, progress, |_, block| {
        let ways = || block.groups().flat_map(|group| group.ways());
        let mut ahead = ways();
        let mut state = init();
        let mut refs: Vec<i64> = Vec::new();
        for (i, way) in ways().enumerate() {
            if i % ANNOUNCED_WAYS == 0
                && let Some(nodes) = lookups
            {
                let next = ahead.by_ref().take(ANNOUNCED_WAYS);
                let tagged = next.filter(|way| way.tags().next().is_some());
                nodes.request(tagged.flat_map(|way| way.refs()));
            }
            let tags: Vec<(&str, &str)> = way.tags().collect();
            refs.clear();
            refs.extend(way.refs());
            let element = OsmElement {
                id: way.id(),
                tags: &tags,
                geometry: OsmGeometry::Way { refs: &refs },
            };
            f(&element, &mut state);
        }
        finish(state)
    })
}
