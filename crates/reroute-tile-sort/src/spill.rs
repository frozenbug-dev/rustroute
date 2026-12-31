//! Backend with a plain external merge sort: features collect in a shared in-memory chunk; a full
//! chunk is sorted and written to disk as a run; reading merges the runs and the last chunk.
//!
//! Each feature is written once and read once, with no journal and no compaction.
//!
//! The merge is cut into parts, ranges of groups (tiles) that together cover all keys, so that
//! many threads can merge at once. A sparse index of every run, kept in memory, says where to
//! cut and where a part starts in each run. A single thread merging all runs held back the
//! encoder on large inputs.
//!
//! Memory stays at about twice the budget: one chunk filling and at most one being sorted and
//! written. Writers wait while both are full. The budget counts the 24-byte record of each
//! feature as well as its bytes, and chunks are allocated at full size once and reused, so they
//! never grow by doubling. Before this, a Europe build with a 3 GiB budget peaked at 16 GiB of
//! heap: chunks were larger than the budget and, with fast readers, several were being written
//! at once.
//!
//! Each sparse index interval is a separately compressed Zstandard block with decoded length
//! and CRC32. Cuts still use raw sizes, so compressible areas do not inflate merge memory.
//! Each block starts a fresh sequence of key deltas, signed source deltas and lengths
//! (all varints), each followed by the record's payload. Blocks can be read independently.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use rayon::prelude::*;

use crate::{Batch, Error};

/// Memory a writer buffers (records and bytes) before handing them to the shared chunk, at most.
/// Smaller budgets get smaller writers: 1/32 of the budget, at least [`MIN_WRITER_BYTES`].
const WRITER_BYTES: usize = 4 << 20;
const MIN_WRITER_BYTES: usize = 256 << 10;
/// Write buffer size of run files.
const IO_BUFFER: usize = 1 << 20;
/// Split each sorted run at this many uncompressed bytes so the merge can
/// release its prefix while later parts are still being encoded.
const SEGMENT_BYTES: usize = 16 << 20;
/// Bytes of a run between two entries of its index. A part reads up to this much too much at
/// each end of each run.
const INDEX_STEP: u64 = 32 << 10;
/// The least a part reads, in total and from each run on average: small parts keep the threads
/// busy to the end, but with many runs they would be mostly seeks and bytes of their neighbours.
const PART_BYTES: usize = 1 << 20;
const PART_BYTES_PER_RUN: usize = 64 << 10;
/// Use in-memory record sizes for the merge budget, independent of compression ratio.
const RECORD_HEADER: usize = size_of::<Rec>();
/// File listing the runs of a checkpointed store.
const MANIFEST: &str = "manifest";
/// First line of the manifest; bump when the run format changes.
const MANIFEST_VERSION: &str = "rustile-spill 4";

/// One record in a chunk: its sort key and where its bytes are.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rec {
    pub(crate) key: u64,
    pub(crate) source: u64,
    offset: u32,
    len: u32,
}

impl Rec {
    /// The record's bytes in the `data` of its chunk.
    pub(crate) fn bytes<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        &data[self.offset as usize..][..self.len as usize]
    }

    fn order(&self) -> (u64, u64) {
        (self.key, self.source)
    }
}

/// Records and their encoded features. Offsets are `u32`, so chunks stay below 4 GiB.
#[derive(Debug, Default)]
pub(crate) struct Chunk {
    pub(crate) data: Vec<u8>,
    pub(crate) recs: Vec<Rec>,
}

impl Chunk {
    /// A chunk that holds `budget` bytes without growing, however they split between records and
    /// feature bytes. Pages are only resident once written, so the unused half costs nothing.
    fn with_capacity(budget: usize, writer_bytes: usize) -> Self {
        let budget = budget + 2 * writer_bytes;
        Self {
            data: Vec::with_capacity(budget),
            recs: Vec::with_capacity(budget / size_of::<Rec>()),
        }
    }

    /// Memory the chunk uses: feature bytes plus records.
    fn used(&self) -> usize {
        self.data.len() + self.recs.len() * size_of::<Rec>()
    }

    fn clear(&mut self) {
        self.data.clear();
        self.recs.clear();
    }

    pub(crate) fn push(&mut self, key: u64, source: u64, data: &[u8]) {
        self.recs.push(Rec {
            key,
            source,
            offset: u32::try_from(self.data.len()).expect("chunk below 4 GiB"),
            len: u32::try_from(data.len()).expect("feature below 4 GiB"),
        });
        self.data.extend_from_slice(data);
    }

    fn append(&mut self, other: &Chunk) {
        let base = u32::try_from(self.data.len()).expect("chunk below 4 GiB");
        self.data.extend_from_slice(&other.data);
        self.recs.extend(other.recs.iter().map(|r| Rec {
            offset: r.offset + base,
            ..*r
        }));
    }

    fn sort(&mut self) {
        self.recs.par_sort_unstable_by_key(Rec::order);
    }

    /// The index the sorted chunk has as a run.
    fn index(&self) -> Vec<IndexEntry> {
        let mut index = Vec::new();
        let mut offset = 0;
        for r in &self.recs {
            if index
                .last()
                .is_none_or(|last: &IndexEntry| offset >= last.offset + INDEX_STEP)
            {
                index.push(IndexEntry { key: r.key, offset });
            }
            offset += RECORD_HEADER as u64 + u64::from(r.len);
        }
        index
    }
}

/// The key and byte offset of a record in a run, one about every [`INDEX_STEP`] bytes from the
/// first record on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IndexEntry {
    key: u64,
    offset: u64,
}

fn put_varint(mut x: u64, out: &mut Vec<u8>) {
    while x >= 128 {
        out.push(x as u8 | 128);
        x >>= 7;
    }
    out.push(x as u8);
}

fn varint(bytes: &[u8], at: &mut usize) -> io::Result<u64> {
    let mut x = 0;
    for shift in (0..64).step_by(7) {
        let b = *bytes.get(*at).ok_or_else(corrupt)?;
        *at += 1;
        if shift == 63 && b > 1 {
            return Err(corrupt());
        }
        x |= u64::from(b & 127) << shift;
        if b < 128 {
            return Ok(x);
        }
    }
    Err(corrupt())
}

fn corrupt() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "corrupt tile sort block")
}

/// Keep complete records together, including a single feature larger than the target.
fn write_blocks(
    records: &[Rec],
    data: &[u8],
    mut out: impl Write,
) -> io::Result<(Vec<IndexEntry>, u64)> {
    let mut index = Vec::new();
    let mut offset = 0;
    let mut raw = Vec::new();
    let mut encoded = Vec::new();
    let mut compressor = zstd::bulk::Compressor::new(1)?;
    let mut records = records.iter().peekable();
    while let Some(first) = records.peek() {
        index.push(IndexEntry {
            key: first.key,
            offset,
        });
        raw.clear();
        let (mut key, mut source) = (0, 0);
        let mut used = 0;
        for r in records.by_ref() {
            put_varint(r.key - key, &mut raw);
            let d = r.source.wrapping_sub(source) as i64;
            put_varint(((d << 1) ^ (d >> 63)) as u64, &mut raw);
            put_varint(u64::from(r.len), &mut raw);
            key = r.key;
            source = r.source;
            raw.extend_from_slice(r.bytes(data));
            used += RECORD_HEADER + r.len as usize;
            if used >= INDEX_STEP as usize {
                break;
            }
        }
        let len = u32::try_from(raw.len()).map_err(io::Error::other)?;
        encoded.resize(zstd::zstd_safe::compress_bound(raw.len()), 0);
        let size = compressor.compress_to_buffer(&raw, encoded.as_mut_slice())?;
        out.write_all(&len.to_le_bytes())?;
        out.write_all(&crc32fast::hash(&raw).to_le_bytes())?;
        out.write_all(&encoded[..size])?;
        offset += 8 + size as u64;
    }
    Ok((index, offset))
}

fn decode_block(bytes: &[u8], data: &mut Vec<u8>) -> io::Result<()> {
    let (header, block) = bytes.split_first_chunk::<8>().ok_or_else(corrupt)?;
    let len = u32::from_le_bytes(header[..4].try_into().expect("4 bytes")) as usize;
    let crc = u32::from_le_bytes(header[4..].try_into().expect("4 bytes"));
    let start = data.len();
    if len < 3
        || len > u32::MAX as usize - start
        || zstd::zstd_safe::get_frame_content_size(block).map_err(|_| corrupt())?
            != Some(len as u64)
    {
        return Err(corrupt());
    }
    data.resize(start + len, 0);
    let output = &mut data[start..];
    if zstd::bulk::decompress_to_buffer(block, output).map_err(|_| corrupt())? != len
        || crc32fast::hash(output) != crc
    {
        return Err(corrupt());
    }
    Ok(())
}

/// One file of a sorted run. A key, even a single tile, may span several files.
#[derive(Debug)]
struct Segment {
    last_key: u64,
    discard: bool,
    path: PathBuf,
    index: Vec<IndexEntry>,
    /// File size.
    len: u64,
}

impl Drop for Segment {
    fn drop(&mut self) {
        if self.discard {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Segment {
    fn path(dir: &Path, run: usize, file: usize) -> PathBuf {
        dir.join(format!("run-{run:05}-{file:05}.bin"))
    }

    /// Where the index is kept once checkpointed.
    fn index_path(&self) -> PathBuf {
        self.path.with_extension("index")
    }

    fn write_index(&self) -> io::Result<u32> {
        let bytes: Vec<u8> = self
            .index
            .iter()
            .flat_map(|e| [e.key.to_be_bytes(), e.offset.to_be_bytes()])
            .flatten()
            .collect();
        let mut file = File::create(self.index_path())?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(crc32fast::hash(&bytes))
    }

    fn read_index(&mut self, crc: u32) -> io::Result<()> {
        let bytes = std::fs::read(self.index_path())?;
        if bytes.is_empty() || !bytes.len().is_multiple_of(16) || crc32fast::hash(&bytes) != crc {
            return Err(corrupt());
        }
        let (words, _) = bytes.as_chunks::<8>();
        let (entries, _) = words.as_chunks::<2>();
        self.index = entries
            .iter()
            .map(|&[key, offset]| IndexEntry {
                key: u64::from_be_bytes(key),
                offset: u64::from_be_bytes(offset),
            })
            .collect();
        Ok(())
    }

    /// Appends the records with `keys` to `chunk`.
    fn read(&self, keys: &KeyRange, chunk: &mut Chunk, buffer: &mut Vec<u8>) -> io::Result<()> {
        // Equal keys can start before the entry that has them, so start at a smaller one.
        let first = self.index.partition_point(|e| e.key < keys.from);
        let lo = first.saturating_sub(1);
        let hi = self.index.partition_point(|e| keys.before_end(e.key));
        if lo >= hi {
            return Ok(());
        }
        let start = self.index[lo].offset;
        let end = self.index.get(hi).map_or(self.len, |e| e.offset);
        if end <= start || end > self.len {
            return Err(io::Error::other("invalid run interval"));
        }
        let size = (end - start) as usize;
        // Open per range so hundreds of runs do not consume a descriptor each.
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(start))?;
        buffer.resize(size, 0);
        file.read_exact(buffer)?;
        let mut rest = buffer.as_slice();
        for i in lo..hi {
            let next = self.index.get(i + 1).map_or(self.len, |e| e.offset);
            let len = next
                .checked_sub(self.index[i].offset)
                .ok_or_else(|| io::Error::other("bad block offset"))?;
            let (block, tail) = rest
                .split_at_checked(len as usize)
                .ok_or_else(|| io::Error::other("bad block length"))?;
            let start = chunk.data.len();
            decode_block(block, &mut chunk.data)?;
            if !chunk.read_records(start, keys)? {
                break;
            }
            rest = tail;
        }
        Ok(())
    }
}

impl Chunk {
    /// Returns false once this range ends, even in the middle of a block.
    fn read_records(&mut self, mut at: usize, keys: &KeyRange) -> io::Result<bool> {
        let mut key = 0_u64;
        let mut source = 0_u64;
        while at < self.data.len() {
            key = key
                .checked_add(varint(&self.data, &mut at)?)
                .ok_or_else(corrupt)?;
            if !keys.before_end(key) {
                return Ok(false);
            }
            let d = varint(&self.data, &mut at)?;
            source = source.wrapping_add((d >> 1) ^ (0u64.wrapping_sub(d & 1)));
            let len = u32::try_from(varint(&self.data, &mut at)?).map_err(|_| corrupt())?;
            let offset = at as u32;
            at = at.checked_add(len as usize).ok_or_else(corrupt)?;
            if at > self.data.len() {
                return Err(corrupt());
            }
            if key >= keys.from {
                self.recs.push(Rec {
                    key,
                    source,
                    offset,
                    len,
                });
            }
        }
        Ok(true)
    }
}

/// Keys from `from` up to but not including `to`; without `to`, all from `from` on.
#[derive(Debug, Clone, Copy)]
struct KeyRange {
    from: u64,
    to: Option<u64>,
}

impl KeyRange {
    /// Whether `key` is before the end of the range.
    fn before_end(&self, key: u64) -> bool {
        self.to.is_none_or(|to| key < to)
    }
}

/// Writes a finished run to disk and drops it from the page cache: it is read once, much
/// later, and meanwhile its pages would push out memory-mapped data the build reads at random.
/// On the planet, runs written at 100 MB/s evicted the packed node file during pass 2: 3,700
/// major page faults a second and every thread reclaiming pages.
fn drop_from_cache(file: &File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // Dirty pages are not dropped: write them first.
        file.sync_data()?;
        // SAFETY: a valid open descriptor; the call only advises the kernel.
        let rc = unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;
    Ok(())
}

/// The shared chunk and whether another one is being written.
#[derive(Default)]
struct Pending {
    chunk: Chunk,
    spilling: bool,
    /// The last written chunk, emptied, for reuse.
    spare: Option<Chunk>,
}

pub(crate) struct SpillStore {
    dir: PathBuf,
    budget: usize,
    /// What each writer buffers before handing it over.
    writer_bytes: usize,
    pending: Mutex<Pending>,
    /// Signalled when a spill ends.
    spilled: Condvar,
    /// Sorts full chunks while the reading threads, which may be waiting for that sort, keep
    /// their own pool.
    sorter: rayon::ThreadPool,
    runs: Mutex<Vec<Vec<Segment>>>,
    count: AtomicU64,
    disk: AtomicU64,
    /// First failed run write.
    error: Mutex<Option<io::Error>>,
    /// Checkpointed: the directory outlives the store, for a later [`SpillStore::open`].
    keep: AtomicBool,
}

impl SpillStore {
    /// `budget` is the size of the in-memory chunk in bytes, records included (capped below
    /// 4 GiB).
    pub(crate) fn create(dir: &Path, budget: usize) -> Result<Self, Error> {
        std::fs::create_dir_all(dir)?;
        let sorter = rayon::ThreadPoolBuilder::new()
            .thread_name(|i| format!("spill-sort-{i}"))
            .build()
            .map_err(io::Error::other)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            budget: budget.min(u32::MAX as usize - WRITER_BYTES * 4),
            writer_bytes: (budget / 32).clamp(MIN_WRITER_BYTES, WRITER_BYTES),
            pending: Mutex::new(Pending::default()),
            spilled: Condvar::new(),
            sorter,
            runs: Mutex::new(Vec::new()),
            count: AtomicU64::new(0),
            disk: AtomicU64::new(0),
            error: Mutex::new(None),
            keep: AtomicBool::new(false),
        })
    }

    /// Writes everything to disk, syncs it and records the runs and `meta` in a manifest; the
    /// directory is then kept when the store is dropped. Call after all writers are dropped.
    pub(crate) fn checkpoint(&self, meta: &str) -> Result<(), Error> {
        let mut last = self.take_last();
        if !last.recs.is_empty() {
            self.spill(&mut last)?;
        }
        if let Some(e) = self.error.lock().expect("lock poisoned").take() {
            return Err(e.into());
        }
        let mut manifest = format!("count {}\n", self.len());
        for run in self.runs.lock().expect("lock poisoned").iter() {
            manifest.push_str("run\n");
            for file in run {
                File::open(&file.path)?.sync_all()?;
                let crc = file.write_index()?;
                let _ = writeln!(manifest, "file {} {} {crc}", file.len, file.last_key);
            }
        }
        manifest += "meta\n";
        manifest += meta;
        let tmp = self.dir.join(format!("{MANIFEST}.tmp"));
        let mut file = File::create(&tmp)?;
        // A bad boundary or index can skip a whole block without ever reading its CRC.
        writeln!(
            file,
            "{MANIFEST_VERSION}\n{}",
            crc32fast::hash(manifest.as_bytes())
        )?;
        file.write_all(manifest.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, self.dir.join(MANIFEST))?;
        self.keep.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Reopens a store checkpointed in `dir`, with its `meta`; `None` when there is no complete
    /// checkpoint (no manifest, another version, or files of the wrong size).
    pub(crate) fn open(dir: &Path, budget: usize) -> Result<Option<(Self, String)>, Error> {
        let manifest = match std::fs::read_to_string(dir.join(MANIFEST)) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let Some((version, rest)) = manifest.split_once('\n') else {
            return Ok(None);
        };
        let Some((crc, body)) = rest.split_once('\n') else {
            return Ok(None);
        };
        if version != MANIFEST_VERSION || crc.parse() != Ok(crc32fast::hash(body.as_bytes())) {
            return Ok(None);
        }
        let Some((head, meta)) = body.split_once("\nmeta\n") else {
            return Ok(None);
        };
        let mut lines = head.lines();
        let Some(count) = lines
            .next()
            .and_then(|l| l.strip_prefix("count "))
            .and_then(|n| n.parse().ok())
        else {
            return Ok(None);
        };
        let mut runs: Vec<Vec<Segment>> = Vec::new();
        let mut disk = 0;
        for line in lines {
            if line == "run" {
                runs.push(Vec::new());
                continue;
            }
            let mut fields = line.split(' ');
            let (Some("file"), Some(len), Some(last), Some(index_crc), None) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                return Ok(None);
            };
            let (Ok(len), Ok(last_key), Ok(index_crc)) =
                (len.parse(), last.parse(), index_crc.parse())
            else {
                return Ok(None);
            };
            let number = runs.len();
            let Some(run) = runs.last_mut() else {
                return Ok(None);
            };
            let mut file = Segment {
                path: Segment::path(dir, number - 1, run.len()),
                index: Vec::new(),
                len,
                last_key,
                discard: false,
            };
            if !std::fs::metadata(&file.path).is_ok_and(|m| m.len() == len)
                || file.read_index(index_crc).is_err()
            {
                return Ok(None);
            }
            disk += len;
            run.push(file);
        }
        let store = Self::create(dir, budget)?;
        store.keep.store(true, Ordering::Relaxed);
        store.count.store(count, Ordering::Relaxed);
        store.disk.store(disk, Ordering::Relaxed);
        *store.runs.lock().expect("lock poisoned") = runs;
        Ok(Some((store, meta.to_owned())))
    }

    /// Deletes the store's directory, checkpointed or not.
    pub(crate) fn remove(self) {
        self.keep.store(false, Ordering::Relaxed);
    }

    pub(crate) fn writer(&self) -> SpillWriter<'_> {
        SpillWriter {
            store: self,
            chunk: Chunk::default(),
        }
    }

    pub(crate) fn len(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    pub(crate) fn disk_space(&self) -> u64 {
        self.disk.load(Ordering::Relaxed)
    }

    /// Moves a writer's records into the shared chunk; spills the chunk when it is full. Waits
    /// while the shared chunk is full and another one is still being written.
    fn take(&self, chunk: &Chunk) {
        if chunk.recs.is_empty() {
            return;
        }
        self.count
            .fetch_add(chunk.recs.len() as u64, Ordering::Relaxed);
        let full = {
            let mut pending = self.pending.lock().expect("lock poisoned");
            while pending.spilling && pending.chunk.used() + chunk.used() > self.budget {
                pending = self.spilled.wait(pending).expect("lock poisoned");
            }
            pending.chunk.append(chunk);
            if pending.chunk.used() >= self.budget && !pending.spilling {
                pending.spilling = true;
                let fresh = pending
                    .spare
                    .take()
                    .unwrap_or_else(|| Chunk::with_capacity(self.budget, self.writer_bytes));
                Some(std::mem::replace(&mut pending.chunk, fresh))
            } else {
                None
            }
        };
        if let Some(mut full) = full {
            if let Err(e) = self.spill(&mut full) {
                self.error.lock().expect("lock poisoned").get_or_insert(e);
            }
            full.clear();
            let mut pending = self.pending.lock().expect("lock poisoned");
            pending.spilling = false;
            pending.spare = Some(full);
            drop(pending);
            self.spilled.notify_all();
        }
    }

    /// The shared chunk, once writing is done; also frees the spare, which nothing needs any more
    /// (on Europe it held about 3.5 GiB through the whole encode).
    fn take_last(&self) -> Chunk {
        let mut pending = self.pending.lock().expect("lock poisoned");
        pending.spare = None;
        std::mem::take(&mut pending.chunk)
    }

    fn spill(&self, chunk: &mut Chunk) -> io::Result<()> {
        // The sort runs on `sorter`, started from a thread of its own: a reading thread that
        // waited for another pool would meanwhile run queued reading jobs, and one of them could
        // wait in `take` for this very spill to end.
        std::thread::scope(|s| {
            s.spawn(|| {
                self.sorter.install(|| {
                    chunk.sort();
                    self.write_run(chunk)
                })
            })
            .join()
            .expect("sorting a chunk panicked")
        })
    }

    fn write_run(&self, chunk: &Chunk) -> io::Result<()> {
        // One spill runs at a time, so the number is not taken before the run is added below.
        let number = self.runs.lock().expect("lock poisoned").len();
        let limit = (self.budget / 16).clamp(256 << 10, SEGMENT_BYTES);
        let mut segments = Vec::new();
        let mut rest = chunk.recs.as_slice();
        while !rest.is_empty() {
            let mut used = 0;
            let mut count = 0;
            for rec in rest {
                used += RECORD_HEADER + rec.len as usize;
                count += 1;
                if used >= limit {
                    break;
                }
            }
            let (records, tail) = rest.split_at(count);
            rest = tail;
            segments.push(records);
        }
        // Each worker compresses straight to its own file. Indexed collection
        // preserves key order regardless of when the writes complete.
        let run = segments
            .into_par_iter()
            .enumerate()
            .map(|(i, records)| {
                let path = Segment::path(&self.dir, number, i);
                let mut out = BufWriter::with_capacity(IO_BUFFER.min(limit), File::create(&path)?);
                let (index, len) = write_blocks(records, &chunk.data, &mut out)?;
                let file = out.into_inner().map_err(io::IntoInnerError::into_error)?;
                drop_from_cache(&file)?;
                self.disk.fetch_add(len, Ordering::Relaxed);
                Ok(Segment {
                    path,
                    index,
                    len,
                    last_key: records[records.len() - 1].key,
                    discard: false,
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        self.runs.lock().expect("lock poisoned").push(run);
        Ok(())
    }

    /// All records, cut into parts of whole groups of equal `key >> shift`, in key order.
    pub(crate) fn parts(&self, shift: u32) -> Result<SpillParts, Error> {
        let runs = self.runs.lock().expect("lock poisoned").len();
        self.parts_of(shift, PART_BYTES.max(runs * PART_BYTES_PER_RUN))
    }

    /// [`SpillStore::parts`] of about `part_bytes` each; a group larger than that is a part of
    /// its own.
    fn parts_of(&self, shift: u32, part_bytes: usize) -> Result<SpillParts, Error> {
        if let Some(e) = self.error.lock().expect("lock poisoned").take() {
            return Err(e.into());
        }
        let mut last = self.take_last();
        last.sort();
        let runs = std::mem::take(&mut *self.runs.lock().expect("lock poisoned"));
        // Every index entry stands for about the same number of bytes.
        let mut groups: Vec<u64> = runs
            .iter()
            .flatten()
            .flat_map(|file| &file.index)
            .chain(&last.index())
            .map(|e| e.key >> shift)
            .collect();
        groups.par_sort_unstable();
        let mut cuts: Vec<u64> = groups
            .chunks((part_bytes as u64 / INDEX_STEP).max(1) as usize)
            .map(|c| c[0])
            .collect();
        cuts.dedup();
        let discard = !self.keep.load(Ordering::Relaxed);
        let runs = runs
            .into_iter()
            .map(|run| {
                run.into_iter()
                    .map(|mut file| {
                        file.discard = discard;
                        Arc::new(file)
                    })
                    .collect()
            })
            .collect();
        Ok(SpillParts {
            runs,
            shift,
            last: Arc::new(last),
            cuts: cuts.into_iter(),
            part_bytes,
        })
    }
}

impl Drop for SpillStore {
    fn drop(&mut self) {
        if !self.keep.load(Ordering::Relaxed) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

pub(crate) struct SpillWriter<'a> {
    store: &'a SpillStore,
    chunk: Chunk,
}

impl SpillWriter<'_> {
    pub(crate) fn add(&mut self, key: u64, source: u64, data: &[u8]) {
        self.chunk.push(key, source, data);
        // Count the record even when it carries no payload.
        if self.chunk.used() >= self.store.writer_bytes {
            self.flush();
        }
    }

    fn flush(&mut self) {
        self.store.take(&self.chunk);
        self.chunk.clear();
    }
}

impl Drop for SpillWriter<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Parts of a store in key order; see [`SpillStore::parts`].
pub(crate) struct SpillParts {
    runs: Vec<VecDeque<Arc<Segment>>>,
    shift: u32,
    last: Arc<Chunk>,
    /// The first group of each part left.
    cuts: std::vec::IntoIter<u64>,
    part_bytes: usize,
}

impl SpillParts {
    pub(crate) fn part_bytes(&self) -> usize {
        self.part_bytes
    }
}

impl Iterator for SpillParts {
    type Item = SpillPart;

    fn next(&mut self) -> Option<SpillPart> {
        let from = self.cuts.next()? << self.shift;
        let to = self
            .cuts
            .as_slice()
            .first()
            .map(|group| group << self.shift);
        let keys = KeyRange { from, to };
        let mut files = Vec::new();
        for run in &mut self.runs {
            // Parts can finish out of order. Lend each one exactly the files it reads.
            // A file disappears only after the last such reader releases its Arc.
            for file in run.iter().take_while(|f| keys.before_end(f.index[0].key)) {
                files.push(Arc::clone(file));
            }
            while run.front().is_some_and(|f| keys.before_end(f.last_key)) {
                run.pop_front();
            }
        }
        Some(SpillPart {
            files,
            keys,
            shift: self.shift,
            last: Arc::clone(&self.last),
        })
    }
}

/// A range of groups, not read yet.
pub(crate) struct SpillPart {
    files: Vec<Arc<Segment>>,
    shift: u32,
    last: Arc<Chunk>,
    keys: KeyRange,
}

impl SpillPart {
    /// Reads and merges the part's records.
    pub(crate) fn load(&self) -> Result<Batch, Error> {
        let mut chunk = Chunk::default();
        let last = &self.last;
        let from = last.recs.partition_point(|r| r.key < self.keys.from);
        for r in &last.recs[from..] {
            if !self.keys.before_end(r.key) {
                break;
            }
            chunk.push(r.key, r.source, r.bytes(&last.data));
        }
        let mut buffer = Vec::new();
        for file in &self.files {
            file.read(&self.keys, &mut chunk, &mut buffer)?;
        }
        // The stable sort finds the sorted stretches, one per run, and merges them.
        chunk.recs.sort_by_key(Rec::order);
        Ok(Batch::new(chunk, self.shift))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_blocks_round_trip_and_detect_damage() {
        let mut chunk = Chunk::default();
        chunk.push(1, 2, &vec![7; 200_000]);
        chunk.push(1, 3, &[1; 130]);
        let mut bytes = Vec::new();
        let (index, len) = write_blocks(&chunk.recs, &chunk.data, &mut bytes).unwrap();
        assert_eq!(index.len(), 2);
        assert_eq!(len, bytes.len() as u64);
        assert!(len < 10_000);
        let end = index[1].offset as usize;
        let mut raw = Vec::new();
        decode_block(&bytes[..end], &mut raw).unwrap();
        let mut decoded = Chunk {
            data: raw,
            recs: Vec::new(),
        };
        assert!(
            decoded
                .read_records(0, &KeyRange { from: 0, to: None })
                .unwrap()
        );
        assert_eq!(decoded.recs[0].bytes(&decoded.data), &chunk.data[..200_000]);
        bytes[4] ^= 1;
        assert!(decode_block(&bytes[..end], &mut Vec::new()).is_err());
        assert!(decode_block(&bytes[..5], &mut Vec::new()).is_err());
    }

    #[test]
    fn deltas_cover_every_source_and_reject_bad_lengths() {
        let mut original = Chunk::default();
        for (i, source) in [u64::MAX, 0, 1 << 63, 1].into_iter().enumerate() {
            original.push(if i == 3 { u64::MAX } else { i as u64 }, source, &[]);
        }
        let mut bytes = Vec::new();
        write_blocks(&original.recs, &original.data, &mut bytes).unwrap();
        let mut decoded = Chunk::default();
        decode_block(&bytes, &mut decoded.data).unwrap();
        let all = KeyRange { from: 0, to: None };
        decoded.read_records(0, &all).unwrap();
        assert!(
            original
                .recs
                .iter()
                .map(Rec::order)
                .eq(decoded.recs.iter().map(Rec::order))
        );
        for data in [vec![0, 0, 1], vec![255; 10], vec![0, 128]] {
            decoded.data = data;
            assert!(decoded.read_records(0, &all).is_err());
        }
    }

    #[test]
    fn last_reader_releases_segments_even_out_of_order() {
        let dir = std::env::temp_dir().join(format!("reroute-release-{}", std::process::id()));
        let store = SpillStore::create(&dir, 1 << 20).unwrap();
        let mut chunk = Chunk::default();
        let payload = vec![42; 65536];
        for i in 0..12 {
            chunk.push(i, 0, &payload);
        }
        store.spill(&mut chunk).unwrap();
        let files = store.runs.lock().unwrap()[0]
            .iter()
            .map(|f| f.path.clone())
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 3);
        let mut parts = store.parts_of(0, 1).unwrap();
        let delayed = parts.next().unwrap();
        for part in parts.by_ref().take(7) {
            assert_eq!(part.load().unwrap().tiles().count(), 1);
        }
        assert!(
            files[0].exists(),
            "an earlier worker still needs this segment"
        );
        assert!(!files[1].exists(), "readers no longer need this segment");
        assert!(files[2].exists(), "iterator still needs this segment");
        assert_eq!(delayed.load().unwrap().tiles().count(), 1);
        drop(delayed);
        assert!(!files[0].exists());
        for part in parts {
            assert_eq!(part.load().unwrap().tiles().count(), 1);
        }
        assert!(!files[2].exists());
    }

    /// Parts of every size, down to one per index entry, give back every record in order, with
    /// whole groups, whether the records are in runs, in memory or in groups larger than a part.
    #[test]
    fn parts_cover_every_record_once() {
        let dir = std::env::temp_dir().join(format!("rustile-parts-{}", std::process::id()));
        let shift = 4;
        // Group 40 alone is far larger than a part. Records are 100 to 163 bytes.
        let key = |i: u64| {
            if i.is_multiple_of(4) {
                (40 << shift) | (i % 3)
            } else {
                i * 7919 % 5000
            }
        };
        let expected: Vec<(u64, u64)> = {
            let mut all: Vec<_> = (0..20_000).map(|i| (key(i), i)).collect();
            all.sort_unstable();
            all
        };
        // Budgets for several runs of several index entries, and for no run at all.
        for (budget, part_bytes) in [
            (300 << 10, 1),
            (300 << 10, 200 << 10),
            (300 << 10, usize::MAX),
            (1 << 30, 1),
        ] {
            let store = SpillStore::create(&dir, budget).unwrap();
            let mut writer = store.writer();
            for i in 0..20_000 {
                writer.add(key(i), i, &vec![i as u8; 100 + (i % 64) as usize]);
            }
            drop(writer);
            let runs = store.runs.lock().unwrap().len();
            assert_eq!(runs > 2, budget < 1 << 20, "{runs} runs");
            let mut got = Vec::new();
            let mut parts = 0;
            let mut last_group = None;
            for part in store.parts_of(shift, part_bytes).unwrap() {
                parts += 1;
                let batch = part.load().unwrap();
                for tile in batch.tiles() {
                    assert!(last_group < Some(tile.tile_id), "whole groups, in order");
                    last_group = Some(tile.tile_id);
                    for (key, source, data) in tile.entries() {
                        assert_eq!(key >> shift, tile.tile_id);
                        assert_eq!(data, vec![source as u8; 100 + (source % 64) as usize]);
                        got.push((key, source));
                    }
                }
            }
            assert_eq!(parts > 1, part_bytes < 1 << 20, "{parts} parts");
            assert_eq!(got, expected);
        }
    }
}
