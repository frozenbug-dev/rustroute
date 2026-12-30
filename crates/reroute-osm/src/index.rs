mod cache;
mod objects;
mod postings;
use super::{
    Key, Keys, Kind, Objects, key, owned,
    spill::{Sort, SpillStats},
};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, write::DeflateEncoder};
use osmpbf::{BlobReader, Element};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
    time::SystemTime,
};
use tempfile::NamedTempFile;

/// Number of distinct parent edges per independently seekable page.
const PAGE: usize = 8192;
const MAGIC: &[u8; 8] = b"REROUT01";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Span {
    offset: u64,
    len: u64,
    crc: u32,
}
impl Span {
    fn read(&self, f: &mut File) -> Result<Vec<u8>> {
        f.seek(SeekFrom::Start(self.offset))?;
        let mut bytes = vec![0; usize::try_from(self.len)?];
        f.read_exact(&mut bytes)?;
        self.checked(bytes)
    }

    fn checked(&self, bytes: Vec<u8>) -> Result<Vec<u8>> {
        ensure!(
            crc32fast::hash(&bytes) == self.crc,
            "damaged source block at {}",
            self.offset
        );
        Ok(bytes)
    }
}
/// Keep the seek and read together on platforms without positional reads.
/// On Unix independent misses can be in flight on the same descriptor.
fn sparse_reader(file: &mut File) -> impl Fn(&Span) -> Result<Vec<u8>> + Sync {
    #[cfg(not(unix))]
    let file = std::sync::Mutex::new(file);
    move |span: &Span| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let mut bytes = vec![0; usize::try_from(span.len)?];
            file.read_exact_at(&mut bytes, span.offset)?;
            span.checked(bytes)
        }
        #[cfg(not(unix))]
        span.read(*file.lock().expect("source cursor poisoned"))
    }
}

/// A tile update makes thousands of sparse requests. Share the workers across
/// them, with a tighter cap on the larger PBF blocks than on packed parts.
fn workers(slot: &mut Option<rayon::ThreadPool>, packed: bool) -> Result<&rayon::ThreadPool> {
    if slot.is_none() {
        let limit = if packed { 8 } else { 4 };
        *slot = Some(
            rayon::ThreadPoolBuilder::new()
                .num_threads(rayon::current_num_threads().min(limit))
                .build()?,
        );
    }
    Ok(slot.as_ref().expect("initialized worker pool"))
}

#[derive(Debug, Serialize, Deserialize)]
struct Block {
    span: Span,
    ranges: [(i64, i64); 3],
}
impl Block {
    fn ranges(&self) -> impl Iterator<Item = std::ops::RangeInclusive<Key>> + '_ {
        [Kind::Node, Kind::Way, Kind::Relation]
            .into_iter()
            .filter_map(|kind| {
                let (lo, hi) = self.ranges[kind as usize];
                (lo <= hi).then_some((kind, lo)..=(kind, hi))
            })
    }

    fn intersects(&self, keys: &Keys) -> bool {
        self.ranges()
            .any(|range| keys.range(range).next().is_some())
    }

    fn select(&self, keys: &Keys, bytes: &[u8]) -> Result<Vec<(Key, super::Object)>> {
        let wanted: Vec<_> = self
            .ranges()
            .flat_map(|range| keys.range(range).copied())
            .collect();
        let blob = BlobReader::new(bytes).next().context("missing blob")??;
        let block = blob.to_primitiveblock()?;
        let mut output = Vec::new();
        for element in block.elements() {
            let k = key(&element);
            if wanted.binary_search(&k).is_ok() {
                output.push((k, owned(&element)?));
            }
        }
        Ok(output)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Page {
    span: Span,
    first: i64,
    last: i64,
}
#[derive(Debug, Serialize, Deserialize)]
struct Directory {
    source: String,
    modified: SystemTime,
    bytes: u64,
    group: i64,
    blocks: Vec<Block>,
    pages: Vec<Page>,
    profile: String,
    context: Span,
}
#[derive(Debug, Serialize)]
pub struct Report {
    pub source: String,
    pub bytes: u64,
    pub postings: u64,
    pub spill_bytes: u64,
    pub blocks: usize,
    pub context_bytes: u64,
}
#[derive(Debug)]
pub struct Index {
    dir: Directory,
    base: File,
    packed: Option<objects::Header>,
    file: File,
    pub bytes_read: u64,
    pub blocks_read: u64,
    /// Compressed bytes read from the reverse membership index, excluding its directory.
    pub posting_bytes_read: u64,
    postings: postings::Buckets,
    cache: VecDeque<(u64, osmpbf::PrimitiveBlock)>,
    decoded: Decoded,
    records: objects::Records,
    workers: Option<rayon::ThreadPool>,
}

/// Inflated object streams avoid re-reading shared geometry during dependency
/// expansion. Keep serialized records rather than allocating all the tags.
#[derive(Debug, Default)]
struct Decoded {
    entries: VecDeque<(u64, Vec<u8>)>,
    bytes: usize,
}
impl Decoded {
    fn take(&mut self, offset: u64) -> Option<Vec<u8>> {
        let i = self.entries.iter().position(|(id, _)| *id == offset)?;
        let (_, v) = self.entries.remove(i)?;
        self.bytes -= v.capacity();
        Some(v)
    }
    fn put(&mut self, offset: u64, v: Vec<u8>) {
        const LIMIT: usize = 32 << 20;
        if v.capacity() > LIMIT {
            return;
        }
        while self.bytes + v.capacity() > LIMIT || self.entries.len() >= 256 {
            if let Some((_, old)) = self.entries.pop_front() {
                self.bytes -= old.capacity();
            }
        }
        self.bytes += v.capacity();
        self.entries.push_back((offset, v));
    }
}

#[derive(Default)]
struct Counter {
    digest: Sha256,
    crc: crc32fast::Hasher,
    len: u64,
}
struct Meter<'a>(&'a mut BufReader<File>, &'a mut Counter);
impl Read for Meter<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(b)?;
        self.1.digest.update(&b[..n]);
        self.1.crc.update(&b[..n]);
        self.1.len += n as u64;
        Ok(n)
    }
}

fn pack((kind, id): Key) -> Result<i64> {
    ensure!((1..=i64::MAX / 4).contains(&id), "invalid OSM ID {id}");
    Ok(id * 4 + kind as i64)
}
fn unpack(n: i64) -> Key {
    (
        match n % 4 {
            0 => Kind::Node,
            1 => Kind::Way,
            _ => Kind::Relation,
        },
        n / 4,
    )
}
fn bucket((kind, id): Key, group: i64) -> Result<i64> {
    let code = pack((kind, id))?;
    Ok(if kind == Kind::Node {
        (id / group) * group * 4
    } else {
        code
    })
}
fn varint(mut v: u64, b: &mut Vec<u8>) {
    while v >= 128 {
        b.push(v as u8 | 128);
        v >>= 7;
    }
    b.push(v as u8);
}
fn number(b: &mut &[u8]) -> Result<u64> {
    let mut n = 0;
    for shift in (0..64).step_by(7) {
        let (&v, tail) = b.split_first().context("short posting")?;
        *b = tail;
        n |= u64::from(v & 127) << shift;
        if v < 128 {
            return Ok(n);
        }
    }
    anyhow::bail!("invalid posting")
}
fn append(out: &mut File, b: &[u8]) -> Result<Span> {
    let offset = out.stream_position()?;
    out.write_all(b)?;
    Ok(Span {
        offset,
        len: b.len() as u64,
        crc: crc32fast::hash(b),
    })
}
fn pages(
    out: &mut File,
    sort: Sort<'_, 2, true>,
    stats: &mut SpillStats,
) -> Result<(Vec<Page>, u64)> {
    let mut rows = sort.finish(stats)?;
    let mut pages = vec![];
    let mut count = 0usize;
    let mut prev = None;
    loop {
        let mut buf = Vec::new();
        let (mut a, mut b) = (0, 0);
        let mut first = None;
        let limit = count + PAGE;
        while count < limit {
            let Some(row) = rows.next() else { break };
            let [x, y] = row?;
            if prev == Some([x, y]) {
                continue;
            }
            prev = Some([x, y]);
            first.get_or_insert(x);
            varint((x - a) as u64, &mut buf);
            let d = y - b;
            varint(((d << 1) ^ (d >> 63)) as u64, &mut buf);
            a = x;
            b = y;
            count += 1;
        }
        let Some(first) = first else { break };
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&buf)?;
        pages.push(Page {
            first,
            last: a,
            span: append(out, &encoder.finish()?)?,
        });
    }
    Ok((pages, count as u64))
}
fn validate_header(header: &osmpbf::HeaderBlock) -> Result<()> {
    for feature in header.required_features() {
        ensure!(
            matches!(
                feature.as_str(),
                "OsmSchema-V0.6" | "DenseNodes" | "LocationsOnWays" | "Sort.Type_then_ID"
            ),
            "unsupported PBF feature {feature}"
        );
    }
    Ok(())
}

fn retain_object(context: &mut super::Changes, e: &Element<'_>) -> Result<()> {
    let (kind, id) = key(e);
    let map = match kind {
        Kind::Node => &mut context.nodes,
        Kind::Way => &mut context.ways,
        Kind::Relation => &mut context.relations,
    };
    map.insert(id, Some(owned(e)?));
    Ok(())
}

fn add_parents(
    e: Element<'_>,
    code: i64,
    group: i64,
    sort: &mut Sort<'_, 2, true>,
    stats: &mut SpillStats,
) -> Result<()> {
    match e {
        Element::Way(w) => {
            for n in w.refs() {
                sort.push([bucket((Kind::Node, n), group)?, code], stats)?;
            }
        }
        Element::Relation(r) => {
            for m in r.members() {
                sort.push(
                    [
                        bucket((Kind::member(&m.member_type), m.member_id), group)?,
                        code,
                    ],
                    stats,
                )?;
            }
        }
        _ => (),
    }
    Ok(())
}
impl Index {
    pub fn data_path(path: &Path) -> std::path::PathBuf {
        if path.is_dir() {
            path.join("base.objects")
        } else {
            path.to_owned()
        }
    }
    pub fn bundle(path: &Path) -> Result<Self> {
        let idx = Self::open(path, &path.join("base.idx"))?;
        ensure!(idx.packed(), "expected a packed source directory");
        Ok(idx)
    }
    /// Publish the index and object pages together after a single source pass.
    pub fn ingest(path: &Path, target: &Path, budget: usize, group: i64) -> Result<Report> {
        ensure!(!target.try_exists()?, "source directory already exists");
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let stage = tempfile::tempdir_in(parent)?;
        let mut writer =
            objects::Writer::new(File::create_new(stage.path().join("base.objects"))?)?;
        let mut report = Self::build_inner(
            path,
            &stage.path().join("base.idx"),
            None,
            (budget, group),
            super::RULES,
            super::rules,
            Some(&mut writer),
        )?;
        report.bytes += writer.finish(&report.source)?;
        File::open(stage.path())?.sync_all()?;
        std::fs::rename(stage.path(), target)?;
        File::open(parent)?.sync_all()?;
        Ok(report)
    }
    pub fn build(
        path: &Path,
        target: &Path,
        budget: usize,
        group: i64,
        profile: &str,
        retain: impl FnMut(&Element<'_>) -> bool,
    ) -> Result<Report> {
        Self::build_in(path, target, None, budget, group, profile, retain)
    }

    /// Keep publication atomic beside the target even when sort runs use a separate volume.
    pub fn build_in(
        path: &Path,
        target: &Path,
        scratch: Option<&Path>,
        budget: usize,
        group: i64,
        profile: &str,
        retain: impl FnMut(&Element<'_>) -> bool,
    ) -> Result<Report> {
        Self::build_inner(
            path,
            target,
            scratch,
            (budget, group),
            profile,
            retain,
            None,
        )
    }
    fn build_inner(
        path: &Path,
        target: &Path,
        scratch: Option<&Path>,
        (budget, group): (usize, i64),
        profile: &str,
        mut retain: impl FnMut(&Element<'_>) -> bool,
        mut writer: Option<&mut objects::Writer>,
    ) -> Result<Report> {
        ensure!(budget >= 1024 && group > 0, "invalid index options");
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut tmp = NamedTempFile::new_in(parent)?;
        let mut input = BufReader::new(File::open(path)?);
        let meta = input.get_ref().metadata()?;
        let mut meter = Counter::default();
        let mut sort = Sort::new(scratch.unwrap_or(parent), budget);
        let mut stats = SpillStats::default();
        let mut blocks = vec![];
        let mut context = super::Changes::default();
        loop {
            let offset = meter.len;
            let Some(blob) = BlobReader::new(Meter(&mut input, &mut meter)).next() else {
                ensure!(meter.len == offset, "short PBF header");
                break;
            };
            let blob = blob?;
            let span = Span {
                offset,
                len: meter.len - offset,
                crc: std::mem::take(&mut meter.crc).finalize(),
            };
            if offset == 0 {
                let header = blob.to_headerblock()?;
                validate_header(&header)?;
                if let Some(w) = writer.as_mut() {
                    w.bounds = header.bbox().map(|b| [b.left, b.bottom, b.right, b.top]);
                }
                continue;
            }
            let data = blob.to_primitiveblock()?;
            let mut ranges = [(i64::MAX, i64::MIN); 3];
            for e in data.elements() {
                let (kind, id) = key(&e);
                let code = pack((kind, id))?;
                let r = &mut ranges[kind as usize];
                r.0 = r.0.min(id);
                r.1 = r.1.max(id);
                if retain(&e) {
                    retain_object(&mut context, &e)?;
                }
                add_parents(e, code, group, &mut sort, &mut stats)?;
            }
            if let Some(w) = writer.as_mut() {
                w.push(data)?;
            }
            blocks.push(Block { span, ranges });
        }
        ensure!(
            meter.len > 0
                && meter.len == meta.len()
                && input.get_ref().metadata()?.modified()? == meta.modified()?,
            "source changed during indexing"
        );
        let out = tmp.as_file_mut();
        let (pages, postings) = pages(out, sort, &mut stats)?;
        let mut buf = vec![];
        context.save(&mut buf)?;
        let context = append(out, &buf)?;
        let dir = Directory {
            source: format!("{:x}", meter.digest.finalize()),
            bytes: meter.len,
            modified: meta.modified()?,
            blocks,
            pages,
            group,
            profile: profile.to_owned(),
            context,
        };
        let footer = append(out, &serde_json::to_vec(&dir)?)?;
        out.write_all(&footer.len.to_le_bytes())?;
        out.write_all(&footer.crc.to_le_bytes())?;
        out.write_all(MAGIC)?;
        out.sync_all()?;
        let bytes = out.metadata()?.len();
        tmp.persist_noclobber(target)?;
        File::open(parent)?.sync_all()?;
        Ok(Report {
            source: dir.source,
            bytes,
            blocks: dir.blocks.len(),
            postings,
            spill_bytes: stats.bytes,
            context_bytes: dir.context.len,
        })
    }

    pub fn open(path: &Path, target: &Path) -> Result<Self> {
        let mut base = File::open(Self::data_path(path))?;
        let mut file = File::open(target)?;
        let end = file.seek(SeekFrom::End(-20))?;
        let mut b = [0; 20];
        file.read_exact(&mut b)?;
        ensure!(&b[12..] == MAGIC, "unknown index format");
        let len = u64::from_le_bytes(b[..8].try_into()?);
        let footer = Span {
            offset: end.checked_sub(len).context("invalid directory length")?,
            len,
            crc: u32::from_le_bytes(b[8..12].try_into()?),
        };
        let mut dir: Directory = serde_json::from_slice(&footer.read(&mut file)?)?;
        let packed = objects::open(&mut base, &dir.source, &mut dir.blocks)?;
        let meta = base.metadata()?;
        ensure!(
            packed.is_some() || dir.bytes == meta.len() && dir.modified == meta.modified()?,
            "source PBF changed since indexing"
        );
        Ok(Self {
            dir,
            base,
            packed,
            file,
            bytes_read: 0,
            blocks_read: 0,
            posting_bytes_read: 0,
            postings: cache::Cache::default(),
            cache: VecDeque::new(),
            decoded: Decoded::default(),
            records: objects::Records::default(),
            workers: None,
        })
    }
    /// Whether reads use packed object pages instead of PBF blobs.
    pub fn packed(&self) -> bool {
        self.packed.is_some()
    }
    /// Original geographic bounds recorded during packing, if present.
    pub fn packed_bounds(&self) -> Option<[f64; 4]> {
        self.packed.as_ref()?.bounds
    }
    pub fn source(&self) -> &str {
        &self.dir.source
    }
    pub fn context(&mut self, profile: &str) -> Result<super::Changes> {
        ensure!(self.dir.profile == profile, "index profile mismatch");
        let b = self.dir.context.read(&mut self.file)?;
        // serde_json reads a byte at a time. Inflate the rule context in blocks.
        let decoder = flate2::read::GzDecoder::new(&b[..]);
        Ok(serde_json::from_reader(BufReader::new(decoder))?)
    }
    pub fn verify(&mut self) -> Result<()> {
        self.decoded = Decoded::default();
        self.records = objects::Records::default();
        self.cache.clear();
        self.postings = cache::Cache::default();
        if let Some(header) = &self.packed {
            for block in &self.dir.blocks {
                let bytes = block.span.read(&mut self.base)?;
                header.verify_parts(&block.span, &bytes)?;
            }
        } else {
            self.base.rewind()?;
            let mut h = Sha256::new();
            std::io::copy(&mut self.base, &mut h)?;
            ensure!(
                format!("{:x}", h.finalize()) == self.dir.source,
                "PBF checksum mismatch"
            );
        }
        for p in &self.dir.pages {
            p.span.read(&mut self.file)?;
        }
        self.dir.context.read(&mut self.file)?;
        Ok(())
    }
    /// Decode sparse requests in bounded batches. The caller can consume coordinates
    /// immediately instead of materializing a map of tagged objects for every node.
    pub(crate) fn visit_many(
        &mut self,
        keys: Keys,
        mut visit: impl FnMut(Key, super::Object) -> Result<()>,
    ) -> Result<()> {
        if !self.packed() {
            return self.visit_blocks(&keys, visit);
        }
        // Resolve every hit before loading misses. An early miss could otherwise
        // evict hits later in the same sorted request.
        let mut missing = Keys::new();
        for key in keys {
            if let Some(object) = self.records.get(key)? {
                visit(key, object)?;
            } else {
                missing.insert(key);
            }
        }
        let result = self.visit_blocks(&missing, visit);
        if result.is_err() {
            self.records = objects::Records::default();
        }
        result
    }

    fn visit_blocks(
        &mut self,
        keys: &Keys,
        mut visit: impl FnMut(Key, super::Object) -> Result<()>,
    ) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        // Preserve the decoded cache when the whole extract fits or the query is tiny.
        if self.use_cache(keys) {
            for (key, object) in self.cached_objects(keys)? {
                visit(key, object)?;
            }
            return Ok(());
        }
        let packed = self.packed();
        let pool = workers(&mut self.workers, packed)?;
        let read = sparse_reader(&mut self.base);
        let mut blocks = self
            .dir
            .blocks
            .iter()
            .filter(|block| block.intersects(keys))
            .flat_map(|block| {
                objects::Header::matching(self.packed.as_ref(), &block.span, keys)
                    .map(move |span| (block, span))
            });
        loop {
            let mut batch = Vec::new();
            for (block, span) in blocks.by_ref().take(if packed { 32 } else { 16 }) {
                let hit = packed.then(|| self.decoded.take(span.offset)).flatten();
                if hit.is_none() {
                    self.bytes_read += span.len;
                    self.blocks_read += 1;
                }
                batch.push((block, span, hit));
            }
            if batch.is_empty() {
                return Ok(());
            }
            // Read, check and inflate independent spans concurrently, then
            // visit callbacks and populate caches in original directory order.
            let results: Vec<_> = pool.install(|| {
                batch
                    .into_par_iter()
                    .map(|(block, span, hit)| -> Result<_> {
                        if packed {
                            let raw = match hit {
                                Some(raw) => raw,
                                None => objects::inflate(&read(&span)?)?,
                            };
                            let rows = objects::select_raw(&raw, Some(keys))?;
                            Ok((
                                rows,
                                (raw.capacity() <= 4 << 20).then_some((span.offset, raw)),
                            ))
                        } else {
                            Ok((block.select(keys, &read(&span)?)?, None))
                        }
                    })
                    .collect()
            });
            for result in results {
                let (rows, cache) = result?;
                if let Some((offset, raw)) = cache {
                    self.decoded.put(offset, raw);
                }
                for (key, object) in rows {
                    if packed {
                        self.records.insert(key, &object)?;
                    }
                    visit(key, object)?;
                }
            }
        }
    }

    fn use_cache(&self, keys: &Keys) -> bool {
        !self.packed() && (keys.len() < 128 || self.dir.blocks.len() <= 16)
    }

    pub fn objects(&mut self, keys: &Keys) -> Result<Objects> {
        if self.use_cache(keys) {
            return self.cached_objects(keys);
        }
        let mut out = Objects::new();
        self.visit_many(keys.clone(), |key, object| {
            ensure!(out.insert(key, object).is_none(), "duplicate OSM object");
            Ok(())
        })?;
        Ok(out)
    }

    fn cached_objects(&mut self, keys: &Keys) -> Result<Objects> {
        let mut out = Objects::new();
        if keys.is_empty() {
            return Ok(out);
        }
        for block in self
            .dir
            .blocks
            .iter()
            .filter(|block| block.intersects(keys))
        {
            // Grouped postings may have decoded these blocks while verifying candidates.
            let offset = block.span.offset;
            if let Some(i) = self.cache.iter().position(|(id, _)| *id == offset) {
                let hit = self.cache.remove(i).context("cache entry missing")?;
                self.cache.push_back(hit);
            } else {
                let bytes = block.span.read(&mut self.base)?;
                self.bytes_read += block.span.len;
                self.blocks_read += 1;
                let blob = BlobReader::new(&bytes[..])
                    .next()
                    .context("missing blob")??;
                if self.cache.len() == 16 {
                    self.cache.pop_front();
                }
                self.cache.push_back((offset, blob.to_primitiveblock()?));
            }
            let (_, data) = self.cache.back().context("empty block cache")?;
            for e in data.elements() {
                let k = key(&e);
                if keys.contains(&k) {
                    ensure!(out.insert(k, owned(&e)?).is_none(), "duplicate OSM object");
                }
            }
        }
        Ok(out)
    }
    pub fn parents(&mut self, keys: &Keys) -> Result<Keys> {
        self.matching_parents(keys, |_| true)
    }

    pub(crate) fn matching_parents(
        &mut self,
        keys: &Keys,
        include: impl Fn(Key) -> bool,
    ) -> Result<Keys> {
        let mut result = Keys::new();
        self.visit_postings(keys, |parent| {
            if include(parent) {
                result.insert(parent);
            }
        })?;
        // Only nodes share a bucket. Way and relation postings already name exact parents.
        if self.dir.group > 1 && keys.iter().any(|k| k.0 == Kind::Node) {
            let candidates = std::mem::take(&mut result);
            self.visit_many(candidates, |k, o| {
                if o.children().any(|c| keys.contains(&c)) {
                    ensure!(result.insert(k), "duplicate OSM object");
                }
                Ok(())
            })?;
        }
        Ok(result)
    }
}

#[test]
fn selected_rows_outlive_pages_without_shadowing_changes() -> Result<()> {
    use crate::{Changes, Object, Snapshot};
    let dir = tempfile::tempdir()?;
    let bundle = dir.path().join("source");
    let source =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../reroute-cli/tests/fixtures/streets.osm.pbf");
    Index::ingest(&source, &bundle, 1024, 16)?;
    let mut index = Index::bundle(&bundle)?;
    let keys = Keys::from([(Kind::Node, 1), (Kind::Way, 10), (Kind::Relation, 101)]);
    let original = index.objects(&keys)?;
    assert_eq!(original.len(), 3);
    let read = index.bytes_read;
    assert!(read > 0);
    index.decoded = Decoded::default();
    let mut changes = Changes::default();
    changes.ways.insert(10, None);
    changes.nodes.insert(
        1,
        Some(Object {
            lat: 42,
            ..Object::default()
        }),
    );
    let edited = Snapshot {
        index: &mut index,
        changes: &changes,
    }
    .objects(&keys)?;
    assert_eq!(edited[&(Kind::Node, 1)].lat, 42);
    assert!(!edited.contains_key(&(Kind::Way, 10)));
    assert_eq!(index.objects(&keys)?, original);
    assert_eq!(index.bytes_read, read);
    index.verify()?;
    assert_eq!(index.objects(&keys)?, original);
    assert!(index.bytes_read > read);
    Ok(())
}
