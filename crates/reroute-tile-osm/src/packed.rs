//! The packed node store: node locations bit-packed in groups of 64 ids, in a memory-mapped
//! file written once during pass 1.
//!
//! Each decoded PBF block becomes one *segment*: the block's nodes, sorted by id, split into
//! groups of 64 consecutive ids (see `group.rs`), one after another in the file. The sizes of the
//! groups stay in memory, a byte for each, so a lookup knows where its group is and reads nothing
//! else from the file.
//!
//! Lookups come in runs: the nodes of a way mostly have neighbouring ids, and so do the next
//! way's. So each thread keeps the groups it decoded last, and on planet ways only one lookup in
//! 11 to 21 decodes a group.
//!
//! Measured on a sample of the planet's blocks: 4.6 bytes per node in the file and 0.02 in
//! memory, which for its 11 billion nodes makes 51 GB and 0.3 GB. The sorted store takes 16 bytes
//! per node, and the dense store an 8-byte slot per possible id (about 110 GB of sparse file,
//! nearly all touched).
//!
//! The file is written sequentially, so the OS can page it out and in when it does not fit in
//! memory; it does not count against the heap. Reading it back page by page, each thread waiting
//! for one page at a time, is what made pass 2 slow on the planet, so that pass announces the
//! nodes of thousands of ways at once ([`Packed::request`]). Once such a request finds a part of
//! the file missing from memory, lookups read it instead of using the mapping
//! ([`Packed::decode`]).

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use memmap2::Mmap;

use crate::group::{self, GROUP, PADDING, UNIT};

/// Groups between two places a [`Segment`] remembers: a lookup adds up at most 15 sizes.
const STRIDE: usize = 16;
/// Groups each thread keeps decoded, half a megabyte of them. On planet ways 512 and 16,384 are
/// as fast.
const RECENT: usize = 1024;
/// Groups looked at to tell whether all that a request needs is in memory already. When one in a
/// hundred is not, they miss that half the time, and the lookups wait for some 25 pages.
const SAMPLE: usize = 64;
/// Pages are requested in multiples of this many bytes.
const PAGE: usize = 4096;

/// Where the groups of one PBF block are in the file.
#[derive(Debug)]
struct Segment {
    /// The number (id / 64) of its first group.
    first: i64,
    /// Where that starts, in bytes.
    offset: u64,
    /// The groups it has, counted from the first. `None` when `sizes` has an entry for every
    /// group up to the last one.
    present: Option<Box<[u32]>>,
    /// The size of each group in [`UNIT`]s, 0 for one without nodes.
    sizes: Box<[u8]>,
    /// Where every [`STRIDE`]th group starts, in [`UNIT`]s from the segment's start.
    starts: Box<[u32]>,
}

impl Segment {
    /// Encodes the first nodes of `nodes` (sorted by id, unique) into `out`; returns how many it
    /// took. A segment ends early when the numbers of its groups no longer fit a `u32`.
    fn encode(nodes: &[(i64, [i32; 2])], out: &mut Vec<u8>) -> (Self, usize) {
        let number = |id: i64| id.div_euclid(GROUP);
        let first = number(nodes[0].0);
        let offset = out.len() as u64;
        let (mut present, mut sizes) = (Vec::new(), Vec::new());
        let mut taken = 0;
        for group in nodes.chunk_by(|a, b| number(a.0) == number(b.0)) {
            let Ok(place) = u32::try_from(number(group[0].0) - first) else {
                break;
            };
            let start = out.len();
            group::encode(group, out);
            present.push(place);
            sizes.push(u8::try_from((out.len() - start) / UNIT).expect("group below 1 KiB"));
            taken += group.len();
        }
        // An entry for every group takes 1.25 bytes each. Naming the ones present takes four
        // more, which pays where most are missing, as in an extract.
        let range = present[present.len() - 1] as usize + 1;
        let present = if range <= 4 * present.len() {
            let mut all = vec![0; range];
            for (&place, &size) in present.iter().zip(&sizes) {
                all[place as usize] = size;
            }
            sizes = all;
            None
        } else {
            Some(present.into())
        };
        let mut start = 0u32;
        let starts = sizes.chunks(STRIDE).map(|sizes| {
            let units = sizes.iter().map(|&s| u32::from(s)).sum();
            let next = start.checked_add(units).expect("segment below 16 GiB");
            std::mem::replace(&mut start, next)
        });
        let segment = Self {
            first,
            offset,
            present,
            starts: starts.collect(),
            sizes: sizes.into(),
        };
        (segment, taken)
    }

    /// Where group `number` is in the file, if the segment has it.
    fn find(&self, number: i64) -> Option<Range<usize>> {
        let place = u32::try_from(number - self.first).ok()?;
        let i = match &self.present {
            Some(present) => present.binary_search(&place).ok()?,
            None => place as usize,
        };
        let size = usize::from(*self.sizes.get(i)?);
        if size == 0 {
            return None;
        }
        let before = &self.sizes[i - i % STRIDE..i];
        let before: usize = before.iter().map(|&s| usize::from(s)).sum();
        let start = self.offset as usize + (self.starts[i / STRIDE] as usize + before) * UNIT;
        Some(start..start + size * UNIT)
    }
}

/// Numbers the stores of this process.
static STORES: AtomicU64 = AtomicU64::new(0);

/// Collects segments from many threads into `nodes.bin`.
#[derive(Debug)]
pub(crate) struct PackedWriter {
    path: PathBuf,
    inner: Mutex<WriterInner>,
}

#[derive(Debug)]
struct WriterInner {
    file: BufWriter<File>,
    len: u64,
    /// With the first and last id of each.
    segments: Vec<([i64; 2], Segment)>,
    count: usize,
}

impl PackedWriter {
    pub(crate) fn create(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("nodes.bin");
        // Readable too: `finish` maps the same handle.
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        Ok(Self {
            path,
            inner: Mutex::new(WriterInner {
                file: BufWriter::with_capacity(1 << 20, file),
                len: 0,
                segments: Vec::new(),
                count: 0,
            }),
        })
    }

    /// Encodes and appends one block's nodes (`[lon, lat]` in 1e-7 degrees), in any order. Of
    /// repeated ids, the first is kept.
    pub(crate) fn append(&self, ids: &[i64], coords: &[[i32; 2]]) -> io::Result<()> {
        let mut nodes: Vec<(i64, [i32; 2])> =
            ids.iter().copied().zip(coords.iter().copied()).collect();
        if !nodes.is_sorted_by(|a, b| a.0 < b.0) {
            // Stable, so that the first of repeated ids stays first.
            nodes.sort_by_key(|n| n.0);
            nodes.dedup_by_key(|n| n.0);
        }
        let mut bytes = Vec::new();
        let mut segments = Vec::new();
        let mut rest = &nodes[..];
        while !rest.is_empty() {
            let (segment, n) = Segment::encode(rest, &mut bytes);
            segments.push(([rest[0].0, rest[n - 1].0], segment));
            rest = &rest[n..];
        }
        if segments.is_empty() {
            return Ok(());
        }
        let mut inner = self.inner.lock().expect("lock poisoned");
        inner.file.write_all(&bytes)?;
        let base = inner.len;
        inner.len += bytes.len() as u64;
        inner.count += nodes.len();
        for (_, segment) in &mut segments {
            segment.offset += base;
        }
        inner.segments.extend(segments);
        Ok(())
    }

    /// Finishes writing and maps the file. Fails when two blocks' id ranges overlap: the packed
    /// store needs a file sorted by id, as planet files and Geofabrik extracts are.
    pub(crate) fn finish(self) -> io::Result<Packed> {
        let mut inner = self.inner.into_inner().expect("lock poisoned");
        let mut segments = std::mem::take(&mut inner.segments);
        segments.sort_unstable_by_key(|s| s.0);
        if let Some(w) = segments.windows(2).find(|w| w[0].0[1] >= w[1].0[0]) {
            return Err(io::Error::other(format!(
                "nodes are not sorted by id (blocks overlap around node {}); use `--nodes sorted`",
                w[1].0[0]
            )));
        }
        inner.file.write_all(&[0; PADDING])?;
        let file = inner
            .file
            .into_inner()
            .map_err(io::IntoInnerError::into_error)?;
        // SAFETY: the file is ours (a temporary file we just wrote) and nobody modifies it
        // while it is mapped.
        let map = unsafe { Mmap::map(&file)? };
        // A group that is read takes its page from the disk and none of those after it.
        #[cfg(target_os = "linux")]
        // SAFETY: a valid open descriptor; the call only advises the kernel.
        unsafe {
            use std::os::fd::AsRawFd;
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM);
        }
        Ok(Packed {
            path: self.path,
            file,
            map,
            paged_out: AtomicBool::new(false),
            serial: STORES.fetch_add(1, Ordering::Relaxed),
            firsts: segments.iter().map(|s| s.1.first).collect(),
            segments: segments.into_iter().map(|s| s.1).collect(),
            count: inner.count,
        })
    }
}

/// Zigzag deltas of one sequence of node IDs or one coordinate axis. Each way
/// starts at zero, so it remains readable independently after an external sort.
#[derive(Debug, Default)]
pub struct Delta(i64);

impl Delta {
    /// Append the next absolute value. Wrapping differences preserve even the
    /// full signed ID range when a way mixes negative and positive IDs.
    pub fn write(&mut self, value: i64, data: &mut Vec<u8>) {
        push_varint(data, value.wrapping_sub(self.0));
        self.0 = value;
    }

    /// Consume one value from a build's own scratch data.
    ///
    /// # Panics
    /// Panics on truncated input. Only read data produced by [`Delta::write`].
    pub fn read(&mut self, data: &mut &[u8]) -> i64 {
        let mut pos = 0;
        self.0 = self.0.wrapping_add(read_varint(data, &mut pos));
        *data = &data[pos..];
        self.0
    }
}

fn push_varint(out: &mut Vec<u8>, delta: i64) {
    let mut v = ((delta << 1) ^ (delta >> 63)) as u64;
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Reads a zigzag varint at `*pos`. The input is our own encoding, so it is well formed.
fn read_varint(bytes: &[u8], pos: &mut usize) -> i64 {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let b = bytes[*pos];
        *pos += 1;
        v |= u64::from(b & 0x7f) << shift;
        if b < 0x80 {
            break;
        }
        shift += 7;
    }
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

/// A group as lookups use it.
#[derive(Clone)]
struct Decoded {
    number: i64,
    /// Which ids have a node.
    bitmap: u64,
    /// `[lon, lat]` in 1e-7 degrees of each, in id order.
    locations: [[i32; 2]; GROUP as usize],
}

/// The groups a thread decoded last, each in the slot its number falls into.
struct Recent {
    /// Which store they belong to.
    store: u64,
    groups: Vec<Decoded>,
}

impl Recent {
    /// No group has this number: a group's is an id divided by 64.
    const EMPTY: i64 = i64::MIN;

    /// The slot of group `number`, which may hold another one.
    fn slot(&mut self, store: u64, number: i64) -> &mut Decoded {
        if self.store != store {
            self.store = store;
            let empty = Decoded {
                number: Self::EMPTY,
                bitmap: 0,
                locations: [[0; 2]; GROUP as usize],
            };
            self.groups = vec![empty; RECENT];
        }
        &mut self.groups[number.rem_euclid(RECENT as i64) as usize]
    }
}

thread_local! {
    static LAST: RefCell<Recent> = const {
        RefCell::new(Recent { store: u64::MAX, groups: Vec::new() })
    };
}

/// The packed store, read-only. Deletes its file when dropped.
#[derive(Debug)]
pub(crate) struct Packed {
    path: PathBuf,
    file: File,
    map: Mmap,
    /// Whether a request has found a part of the file that was not in memory.
    paged_out: AtomicBool,
    /// Tells this store's groups from another's in [`LAST`].
    serial: u64,
    segments: Vec<Segment>,
    /// The first group of each segment, for the binary search.
    firsts: Vec<i64>,
    count: usize,
}

impl Packed {
    /// Nodes stored (repeated ids counted once per block).
    pub(crate) fn len(&self) -> usize {
        self.count
    }

    /// `[lon, lat]` of node `id` in 1e-7 degrees.
    pub(crate) fn get(&self, id: i64) -> Option<[i32; 2]> {
        let (number, place) = (id.div_euclid(GROUP), id.rem_euclid(GROUP));
        LAST.with_borrow_mut(|last| {
            let group = last.slot(self.serial, number);
            if group.number != number {
                self.decode(number, group);
            }
            let before = (group.bitmap & ((1 << place) - 1)).count_ones() as usize;
            (group.bitmap >> place & 1 == 1).then(|| group.locations[before])
        })
    }

    /// Decodes group `number`, through the mapping as long as all of the file is in memory.
    ///
    /// After that it reads the group. A system call for each makes pass 2 a fifth slower than the
    /// mapping at its best, but a mapping that is only partly in memory is worse, whatever the
    /// kernel is told about it. In passes 2 and 3 of Europe, whose file takes 17 GiB:
    /// - By default the kernel reads megabytes around each missing page and evicts pages in use
    ///   for them. With 24 GiB of memory the passes took 390 s instead of 142 s, for 1.3 TiB of
    ///   reads.
    /// - With `MADV_RANDOM` it reads single pages, but no longer notices which ones are in use and
    ///   evicts them before all others. With 40 GiB, where the file fits, the passes took 226 s
    ///   instead of 126 s when another program had just written a large file.
    fn decode(&self, number: i64, group: &mut Decoded) {
        group.number = number;
        group.bitmap = 0;
        for part in self.parts(number) {
            let nodes = group.bitmap.count_ones() as usize;
            let locations = &mut group.locations[nodes..];
            let range = part.start..part.end + PADDING;
            #[cfg(unix)]
            if self.paged_out.load(Ordering::Relaxed) {
                use std::os::unix::fs::FileExt;
                let mut bytes = [0; group::LONGEST + PADDING];
                let bytes = &mut bytes[..range.len()];
                self.file
                    .read_exact_at(bytes, range.start as u64)
                    .expect("the node file is readable");
                group.bitmap |= group::decode(bytes, locations);
                continue;
            }
            group.bitmap |= group::decode(&self.map[range], locations);
        }
    }

    /// Where the nodes of group `number` are in the file. Blocks end at any id, so neighbouring
    /// segments can have a part of the group each, in id order.
    fn parts(&self, number: i64) -> impl Iterator<Item = Range<usize>> {
        let next = self.firsts.partition_point(|&f| f < number);
        self.segments[next.saturating_sub(1)..]
            .iter()
            .take_while(move |s| s.first <= number)
            .filter_map(move |s| s.find(number))
    }

    /// Has the pages with the nodes `ids` read, all at once and without waiting for them.
    ///
    /// A lookup whose page is not in memory stops its thread for a read from disk. The nodes of
    /// 8,000 planet ways are on 1,500 to 3,300 pages; asked for together, the disk reads them
    /// side by side while the first of these ways are being drawn.
    ///
    /// Asking takes a call for every page or two, in vain while the file fits in memory. So this
    /// first looks at a few of the groups, and stops if they are all there. If not, it also turns
    /// the lookups away from the mapping: see [`Packed::decode`].
    #[cfg(unix)]
    pub(crate) fn request(&self, ids: impl Iterator<Item = i64>) {
        let mut groups = Vec::new();
        for id in ids {
            let number = id.div_euclid(GROUP);
            if groups.last() != Some(&number) {
                groups.push(number);
            }
        }
        let step = groups.len().div_ceil(SAMPLE).max(1);
        let mut some = groups.iter().step_by(step).flat_map(|&g| self.parts(g));
        if some.all(|part| self.is_in_memory(part.start / PAGE)) {
            return;
        }
        self.paged_out.store(true, Ordering::Relaxed);
        for pages in self.pages(groups) {
            let (start, end) = (pages.start * PAGE, pages.end * PAGE);
            let len = end.min(self.map.len()) - start;
            // Only advice: without it, the lookups read the pages themselves.
            let _ = self.map.advise_range(memmap2::Advice::WillNeed, start, len);
        }
    }

    #[cfg(not(unix))]
    pub(crate) fn request(&self, _: impl Iterator<Item = i64>) {}

    /// Whether a page of the file is in memory. Where pages are larger than [`PAGE`], the answer
    /// can be no for one that is.
    #[cfg(unix)]
    fn is_in_memory(&self, page: usize) -> bool {
        let mut state = 0u8;
        // SAFETY: the page is in the mapping, and for one page the call writes one byte.
        let result = unsafe {
            let start = self.map.as_ptr().add(page * PAGE).cast_mut();
            libc::mincore(start.cast(), 1, (&raw mut state).cast())
        };
        result == 0 && state & 1 == 1
    }

    /// The pages with the groups of these numbers, neighbouring ones together.
    #[cfg(unix)]
    fn pages(&self, mut groups: Vec<i64>) -> Vec<Range<usize>> {
        groups.sort_unstable();
        groups.dedup();
        let mut pages: Vec<Range<usize>> = Vec::new();
        for part in groups.iter().flat_map(|&number| self.parts(number)) {
            let next = part.start / PAGE..(part.end + PADDING).div_ceil(PAGE);
            match pages.last_mut() {
                // The next block can be anywhere in the file, also before this one.
                Some(last) if (last.start..=last.end).contains(&next.start) => {
                    last.end = last.end.max(next.end);
                }
                _ => pages.push(next),
            }
        }
        pages
    }
}

impl Drop for Packed {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rustile-packed-{name}-{}", std::process::id()))
    }

    #[test]
    fn varints_roundtrip() {
        let values = [
            0,
            1,
            -1,
            63,
            -64,
            64,
            1 << 20,
            -(1 << 31),
            (1 << 32) - 1,
            i64::from(i32::MIN) * 2,
        ];
        let mut bytes = Vec::new();
        for &v in &values {
            push_varint(&mut bytes, v);
        }
        let mut pos = 0;
        for &v in &values {
            assert_eq!(read_varint(&bytes, &mut pos), v);
        }
        assert_eq!(pos, bytes.len());
    }

    #[test]
    fn stores_and_finds_nodes() {
        let dir = temp_dir("roundtrip");
        let writer = PackedWriter::create(&dir).unwrap();
        // Two blocks, given out of order; ids sparse, dense, negative, and far apart (more
        // than 2^32 groups, which splits a segment); coordinates at the extremes.
        let a: Vec<i64> = (-200..-130).chain([-1, 0, 63, 64, 1000]).collect();
        let b: Vec<i64> = [5_000, 5_001, 5_063, 5_064, 1 << 40, (1 << 40) + 3, i64::MAX].to_vec();
        let coord = |id: i64| match id.rem_euclid(5) {
            0 => [-1_800_000_000, -900_000_000],
            1 => [1_800_000_000, 900_000_000],
            _ => [(id % 1_000_003) as i32 * 7, -(id % 999_983) as i32],
        };
        let coords = |ids: &[i64]| ids.iter().map(|&i| coord(i)).collect::<Vec<_>>();
        writer.append(&b, &coords(&b)).unwrap();
        writer.append(&[], &[]).unwrap();
        writer.append(&a, &coords(&a)).unwrap();
        let store = writer.finish().unwrap();
        assert_eq!(store.len(), a.len() + b.len());
        for &id in a.iter().chain(&b) {
            assert_eq!(store.get(id), Some(coord(id)), "node {id}");
        }
        for id in [
            -201,
            -129,
            -2,
            1,
            62,
            65,
            999,
            1001,
            4_999,
            5_002,
            5_065,
            1 << 39,
            i64::MIN,
            i64::MAX - 1,
        ] {
            assert_eq!(store.get(id), None, "node {id}");
        }
        drop(store);
        assert!(!dir.join("nodes.bin").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Drops a store and removes its directory.
    fn remove(store: Packed) {
        let dir = store.path.parent().unwrap().to_owned();
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Numbers below a limit, the same in every run.
    fn random() -> impl FnMut(u64) -> u64 {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        move |below| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) % below
        }
    }

    /// Nodes in runs of ids with few or many gaps, far apart or not, written in blocks that end
    /// anywhere, also within a group, and arrive in any order.
    fn random_store(name: &str, seed: u64) -> (HashMap<i64, [i32; 2]>, Packed) {
        let mut next = random();
        for _ in 0..seed {
            next(1);
        }
        let mut nodes = Vec::new();
        let mut id = -100_000;
        for _ in 0..300 {
            let gap = 1 + next(3) * next(40);
            let mut at = [next(1 << 32) as i32, next(1 << 32) as i32];
            for _ in 0..next(400) {
                nodes.push((id, at));
                id += 1 + next(gap) as i64;
                // One step in ten leads anywhere.
                let reach = if next(10) == 0 { 1 << 32 } else { 2_000 };
                at = at.map(|v| v.wrapping_add((next(reach) as i32).wrapping_sub(1_000)));
            }
            let jump = next(24);
            id += next(1 << jump) as i64;
        }
        let mut blocks = Vec::new();
        let mut rest = &nodes[..];
        while !rest.is_empty() {
            let size = if next(4) == 0 { 10 } else { 900 };
            let (block, after) = rest.split_at(rest.len().min(1 + next(size) as usize));
            blocks.insert(next(blocks.len() as u64 + 1) as usize, block);
            rest = after;
        }
        let dir = temp_dir(name);
        let writer = PackedWriter::create(&dir).unwrap();
        for block in blocks {
            let (ids, coords): (Vec<_>, Vec<_>) = block.iter().copied().unzip();
            writer.append(&ids, &coords).unwrap();
        }
        (nodes.into_iter().collect(), writer.finish().unwrap())
    }

    #[test]
    fn finds_every_node_of_blocks_that_end_anywhere() {
        let (nodes, mut store) = random_store("anywhere", 0);
        assert_eq!(store.len(), nodes.len());
        let whole = |s: &&Segment| s.present.is_none();
        let listed = store.segments.iter().filter(whole).count();
        assert!(listed > 0 && listed < store.segments.len());
        let shared = store.segments.windows(2).filter(|w| {
            let last = w[0]
                .present
                .as_ref()
                .map_or(w[0].sizes.len() - 1, |present| {
                    present[present.len() - 1] as usize
                });
            w[0].first + last as i64 == w[1].first
        });
        assert!(shared.count() > 10);
        // Through the mapping, and read from the file as when it is not all in memory.
        for paged_out in [false, true] {
            store.paged_out = AtomicBool::new(paged_out);
            // As another store, so that no group decoded before is found.
            store.serial = STORES.fetch_add(1, Ordering::Relaxed);
            for id in nodes.keys() {
                for id in [id - 1, *id, id + 1, id + GROUP] {
                    assert_eq!(store.get(id), nodes.get(&id).copied(), "node {id}");
                }
            }
        }
        remove(store);
    }

    #[test]
    fn stores_used_by_turns_keep_apart() {
        let (nodes, store) = random_store("one", 0);
        let (others, other) = random_store("other", 1);
        for id in nodes.keys().chain(others.keys()).step_by(97) {
            assert_eq!(store.get(*id), nodes.get(id).copied(), "node {id}");
            assert_eq!(other.get(*id), others.get(id).copied(), "node {id}");
        }
        remove(store);
        remove(other);
    }

    #[test]
    fn requests_take_the_pages_of_their_nodes_and_no_others() {
        let (nodes, store) = random_store("pages", 0);
        let mut next = random();
        for some in [1, 20, 400] {
            let groups = nodes.keys().filter(|_| next(some) == 0);
            let groups: Vec<i64> = groups.map(|id| id.div_euclid(GROUP)).collect();
            let parts = groups.iter().flat_map(|&number| store.parts(number));
            let needed: HashSet<usize> = parts
                .flat_map(|part| part.start / PAGE..(part.end + PADDING).div_ceil(PAGE))
                .collect();
            let requested: HashSet<usize> = store.pages(groups).into_iter().flatten().collect();
            assert_eq!(requested, needed);
        }
        assert_eq!(store.pages(vec![i64::MIN, i64::MAX]), []);
        remove(store);
    }

    #[test]
    fn neighbouring_pages_are_requested_together() {
        let dir = temp_dir("together");
        let writer = PackedWriter::create(&dir).unwrap();
        // The last node comes first in the file, on a page it shares with the first ids.
        writer.append(&[200_000], &[[0, 0]]).unwrap();
        let ids: Vec<i64> = (0..100_000).collect();
        let coords: Vec<_> = ids.iter().map(|&i| [i as i32 * 1_234, 0]).collect();
        writer.append(&ids, &coords).unwrap();
        let store = writer.finish().unwrap();
        let end = store.map.len().div_ceil(PAGE);
        assert!(end > 10);
        let pages = |ids: &[i64]| store.pages(ids.iter().map(|id| id / GROUP).collect());
        assert_eq!(pages(&[&[200_000], &ids[..]].concat()), vec![0..end]);
        assert_eq!(pages(&[0, 99_999]), [0..1, end - 1..end]);
        assert_eq!(pages(&[99_999, 200_000]), [end - 1..end, 0..1]);
        remove(store);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn tells_pages_in_memory_from_others() {
        use std::io::Seek;
        let dir = temp_dir("memory");
        let writer = PackedWriter::create(&dir).unwrap();
        // A hole, which no one has read, and as much written just now: 64 KiB each, a multiple of
        // every page size.
        let mut inner = writer.inner.lock().unwrap();
        inner.file.seek(io::SeekFrom::Start(1 << 16)).unwrap();
        inner.file.write_all(&vec![1; 1 << 16]).unwrap();
        drop(inner);
        let store = writer.finish().unwrap();
        assert!(!store.is_in_memory(0));
        assert!(store.is_in_memory((1 << 16) / PAGE));
        remove(store);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn requested_pages_are_read_before_their_lookups() {
        use std::os::fd::AsRawFd;
        use std::time::{Duration, Instant};
        let (nodes, store) = random_store("read", 0);
        let pages = 0..store.map.len().div_ceil(PAGE);
        // Nothing to ask for while all is in memory, and nothing wrong with asking.
        store.request(nodes.keys().copied());
        let file = File::open(&store.path).unwrap();
        file.sync_all().unwrap();
        // SAFETY: a valid open descriptor; the call only advises the kernel.
        unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        // A file system in memory, as `/tmp` is on some machines, keeps its pages.
        if !pages.clone().any(|page| store.is_in_memory(page)) {
            store.request(nodes.keys().copied());
            // The lookups below read the file.
            assert!(store.paged_out.load(Ordering::Relaxed));
            let start = Instant::now();
            while !pages.clone().all(|page| store.is_in_memory(page)) {
                assert!(
                    start.elapsed() < Duration::from_secs(20),
                    "pages are missing"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        for (id, at) in nodes {
            assert_eq!(store.get(id), Some(at), "node {id}");
        }
        remove(store);
    }

    #[test]
    fn sorts_a_block_and_keeps_the_first_of_repeated_ids() {
        let dir = temp_dir("unsorted");
        let writer = PackedWriter::create(&dir).unwrap();
        writer
            .append(&[7, 3, 7, 5], &[[1, 1], [3, 3], [2, 2], [5, 5]])
            .unwrap();
        let store = writer.finish().unwrap();
        assert_eq!(store.len(), 3);
        assert_eq!(store.get(7), Some([1, 1]));
        assert_eq!(store.get(3), Some([3, 3]));
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_overlapping_blocks() {
        let dir = temp_dir("overlap");
        let writer = PackedWriter::create(&dir).unwrap();
        writer.append(&[1, 5], &[[0, 0]; 2]).unwrap();
        writer.append(&[3, 9], &[[0, 0]; 2]).unwrap();
        let err = writer.finish().unwrap_err();
        assert!(err.to_string().contains("--nodes sorted"), "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
