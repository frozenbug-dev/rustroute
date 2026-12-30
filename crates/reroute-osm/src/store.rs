//! An atomic source cursor. Runs of equal age merge like carries in a binary counter.
//! Readers pin immutable files under a shared lock and stream them after release.
use crate::{Changes, Index, Key, Kind, Object};
mod batch;
mod pages;
pub use pages::Page;
mod reader;
use anyhow::{Context, Result, ensure};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
pub use reader::{Overlay, Reader};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufReader, Seek, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Run {
    level: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bucket: Option<i64>,
    #[serde(default)]
    records: bool,
    #[serde(default)]
    indexed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directory: Option<String>,
    checksum: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Revision {
    pub sequence: u64,
    pub digest: Option<String>,
    runs: Vec<Run>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Store {
    version: u32,
    pub source: String,
    pub base: String,
    pub current: Revision,
    pub previous: Option<Revision>,
    #[serde(default)]
    pub consumers: BTreeMap<String, u64>,
}

fn lock(dir: &Path, exclusive: bool) -> Result<File> {
    let f = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("source.lock"))?;
    if exclusive {
        f.try_lock().context("source store busy")?;
    } else {
        f.lock_shared()?;
    }
    Ok(f)
}
fn digest(file: &mut File) -> Result<String> {
    let mut hash = Sha256::new();
    io::copy(file, &mut hash)?;
    file.rewind()?;
    Ok(format!("{:x}", hash.finalize()))
}
fn run_path(dir: &Path, checksum: &str) -> Result<PathBuf> {
    ensure!(
        checksum.len() == 64 && checksum.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid run name"
    );
    Ok(dir.join(format!("run-{checksum}.gz")))
}
/// Enforce peak usage during merging, before any old revision can be released.
struct BudgetWriter<'a> {
    file: &'a mut File,
    remaining: u64,
}
impl Write for BudgetWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::Error::other("source run budget exceeded"));
        }
        let n = self.file.write(bytes)?;
        self.remaining -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
fn stage(dir: &Path) -> Result<NamedTempFile> {
    Ok(tempfile::Builder::new()
        .prefix(".reroute-pending-")
        .tempfile_in(dir)?)
}
pub type Record = (Key, Option<Object>);
type Rows<'a> = Box<dyn Iterator<Item = Result<Record>> + 'a>;
type Records = Rows<'static>;

fn entries(changes: Changes) -> Records {
    let rows = [
        (Kind::Node, changes.nodes),
        (Kind::Way, changes.ways),
        (Kind::Relation, changes.relations),
    ];
    Box::new(
        rows.into_iter()
            .flat_map(|(kind, map)| map.into_iter().map(move |(id, o)| Ok(((kind, id), o)))),
    )
}

// Inputs are oldest first. Hold one head per run and consume every matching
// key together, including tombstones. An older value must never reappear.
fn merged(mut streams: Vec<Rows<'_>>) -> Result<Rows<'_>> {
    use std::{cmp::Reverse, collections::BinaryHeap};
    let mut heads = streams
        .iter_mut()
        .map(|stream| stream.next().transpose())
        .collect::<Result<Vec<_>>>()?;
    // A global batch may span hundreds of independent partition runs.
    // Equal keys leave the heap in publication order, newest value last.
    let mut keys: BinaryHeap<_> = heads
        .iter()
        .enumerate()
        .filter_map(|(i, h)| h.as_ref().map(|r| Reverse((r.0, i))))
        .collect();
    Ok(Box::new(std::iter::from_fn(move || {
        let key = keys.peek()?.0.0;
        let mut latest = None;
        while let Some(Reverse((_, i))) = keys.peek().copied().filter(|r| r.0.0 == key) {
            keys.pop();
            latest = heads[i].take();
            match streams[i].next().transpose() {
                Ok(Some(row)) => {
                    keys.push(Reverse((row.0, i)));
                    heads[i] = Some(row);
                }
                Ok(None) => {}
                Err(e) => return Some(Err(e)),
            }
        }
        latest.map(Ok)
    })))
}

fn decode(file: impl io::Read + 'static, records: bool) -> Result<Records> {
    if !records {
        return Ok(entries(Changes::from_saved(file)?));
    }
    let input = BufReader::new(MultiGzDecoder::new(BufReader::new(file)));
    Ok(Box::new(
        serde_json::Deserializer::from_reader(input)
            .into_iter::<Record>()
            .map(|r| r.map_err(Into::into)),
    ))
}

fn directory_path(dir: &Path, checksum: &str) -> Result<PathBuf> {
    run_path(dir, checksum)?;
    Ok(dir.join(format!("reroute-pages-{checksum}.gz")))
}

fn install(tmp: NamedTempFile, path: &Path, checksum: &str) -> Result<()> {
    tmp.as_file().sync_all()?;
    if path.try_exists()? {
        ensure!(
            digest(&mut File::open(path)?)? == checksum,
            "damaged source file"
        );
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}

fn write_directory(dir: &Path, checksum: &str, pages: &[Page], remaining: u64) -> Result<String> {
    let mut index = stage(dir)?;
    let mut gzip = GzEncoder::new(
        BudgetWriter {
            file: index.as_file_mut(),
            remaining,
        },
        Compression::fast(),
    );
    serde_json::to_writer(&mut gzip, &(checksum, pages))?;
    gzip.finish()?;
    index.as_file_mut().rewind()?;
    let sum = digest(index.as_file_mut())?;
    install(index, &directory_path(dir, &sum)?, &sum)?;
    Ok(sum)
}

impl Run {
    // Existing indexed members already have the desired layout. Upgrade only
    // their directory, without staging another copy of a potentially large run.
    fn attach_directory(&mut self, dir: &Path, remaining: u64) -> Result<()> {
        use io::Read;
        let mut file = File::open(run_path(dir, &self.checksum)?)?;
        let mut pages = pages::directory(&mut file)?;
        let mut hash = Sha256::new();
        let mut bytes = Vec::new();
        if pages.is_empty() {
            ensure!(digest(&mut file)? == self.checksum, "damaged source run");
            return Ok(());
        }
        for page in &mut pages {
            bytes.resize(usize::try_from(page.bytes)?, 0);
            file.read_exact(&mut bytes)?;
            hash.update(&bytes);
            page.set_hash(&bytes);
        }
        ensure!(
            format!("{:x}", hash.finalize()) == self.checksum,
            "damaged source run"
        );
        self.directory = Some(write_directory(dir, &self.checksum, &pages, remaining)?);
        Ok(())
    }
    fn open(&self, dir: &Path) -> Result<Records> {
        reader::open(self, dir)
    }
    fn write(dir: &Path, inputs: Vec<Rows<'_>>, level: u32, remaining: u64) -> Result<Self> {
        let mut tmp = stage(dir)?;
        let mut out = BudgetWriter {
            file: tmp.as_file_mut(),
            remaining,
        };
        let mut hash = Sha256::new();
        let mut directory = Vec::new();
        pages::encode(merged(inputs)?, |page, bytes| {
            out.write_all(bytes)?;
            hash.update(bytes);
            directory.push(page);
            Ok(())
        })?;
        let directory = if directory.is_empty() {
            let bytes = GzEncoder::new(Vec::new(), Compression::fast()).finish()?;
            out.write_all(&bytes)?;
            hash.update(bytes);
            None
        } else {
            Some(write_directory(
                dir,
                &format!("{:x}", hash.clone().finalize()),
                &directory,
                out.remaining,
            )?)
        };
        let checksum = format!("{:x}", hash.finalize());
        install(tmp, &run_path(dir, &checksum)?, &checksum)?;
        Ok(Self {
            level,
            bucket: None,
            checksum,
            records: true,
            indexed: true,
            directory,
        })
    }
}
impl Revision {
    fn inputs(&self, dir: &Path) -> Result<Vec<Records>> {
        self.runs.iter().map(|run| run.open(dir)).collect()
    }
    fn load(&self, dir: &Path) -> Result<Changes> {
        let mut changes = Changes::default();
        for row in merged(self.inputs(dir)?)? {
            let ((kind, id), o) = row?;
            let map = match kind {
                Kind::Node => &mut changes.nodes,
                Kind::Way => &mut changes.ways,
                Kind::Relation => &mut changes.relations,
            };
            map.insert(id, o);
        }
        Ok(changes)
    }
}
impl Store {
    pub fn init(dir: &Path, index: &Index, source: String, sequence: u64) -> Result<Self> {
        ensure!(!source.is_empty(), "empty source");
        fs::create_dir_all(dir)?;
        let _lock = lock(dir, true)?;
        ensure!(
            !dir.join("source.json").try_exists()?,
            "source already initialized"
        );
        let store = Self {
            version: 1,
            base: index.source().into(),
            source,
            current: Revision {
                sequence,
                digest: None,
                runs: vec![],
            },
            previous: None,
            consumers: BTreeMap::new(),
        };
        store.publish(dir)?;
        Ok(store)
    }
    fn read(dir: &Path) -> Result<Self> {
        let store: Self = serde_json::from_reader(File::open(dir.join("source.json"))?)?;
        ensure!(matches!(store.version, 1 | 2), "unsupported source store");
        Ok(store)
    }
    fn publish(&self, dir: &Path) -> Result<()> {
        let mut tmp = stage(dir)?;
        serde_json::to_writer(&mut tmp, self)?;
        tmp.as_file().sync_all()?;
        let directory = File::open(dir)?;
        directory.sync_all()?;
        tmp.persist(dir.join("source.json"))?;
        directory.sync_all()?;
        Ok(())
    }
    /// A named consumer acknowledges durable output. Retain the previous revision
    /// and pause the writer if the next publication would strand a consumer.
    pub fn checkpoint(dir: &Path, name: String, sequence: Option<u64>) -> Result<Self> {
        let _lock = lock(dir, true)?;
        let mut store = Self::read(dir)?;
        ensure!(!name.trim().is_empty(), "empty consumer name");
        if let Some(sequence) = sequence {
            store.revision(sequence)?;
            store.consumers.insert(name, sequence);
        } else {
            ensure!(store.consumers.remove(&name).is_some(), "unknown consumer");
        }
        store.publish(dir)?;
        Ok(store)
    }
    pub fn status(dir: &Path) -> Result<Self> {
        let _lock = lock(dir, false)?;
        Self::read(dir)
    }
    /// Materialize all changes. Use [`Self::reader`] for bounded reads.
    pub fn snapshot(dir: &Path, index: &Index, sequence: u64) -> Result<Changes> {
        let _lock = lock(dir, false)?;
        let store = Self::read(dir)?;
        ensure!(store.base == index.source(), "wrong source index");
        store.revision(sequence)?.load(dir)
    }
    fn revision(&self, sequence: u64) -> Result<&Revision> {
        std::iter::once(&self.current)
            .chain(&self.previous)
            .find(|r| r.sequence == sequence)
            .context("source revision no longer retained")
    }
    /// Materialize the previous overlay. Use [`Self::readers`] to stream both revisions.
    pub fn before(
        dir: &Path,
        base: &str,
        source: &str,
        sequence: u64,
        checksum: &str,
    ) -> Result<Changes> {
        let _lock = lock(dir, false)?;
        let store = Self::read(dir)?;
        ensure!(
            store.base == base && store.source == source,
            "source identity mismatch"
        );
        ensure!(
            store.current.sequence == sequence && store.current.digest.as_deref() == Some(checksum),
            "apply this exact batch to the source store first"
        );
        store
            .previous
            .context("missing previous source revision")?
            .load(dir)
    }
    /// Materialize an edit and its prior overlay. See [`Self::edit_readers`] for large histories.
    pub fn edit(dir: &Path, index: &Index, path: &Path) -> Result<(Changes, Changes)> {
        let store = Self::status(dir)?;
        let mut file = File::open(path)?;
        let before = Self::before(
            dir,
            index.source(),
            &store.source,
            store.current.sequence,
            &digest(&mut file)?,
        )?;
        Ok((before, Changes::from_file(file)?))
    }
    pub fn apply(dir: &Path, source: &str, sequence: u64, path: &Path) -> Result<Self> {
        Self::apply_limited(dir, source, sequence, path, u64::MAX)
    }
    /// Limit the combined logical bytes of retained and staged compressed runs.
    pub fn apply_limited(
        dir: &Path,
        source: &str,
        sequence: u64,
        path: &Path,
        max_bytes: u64,
    ) -> Result<Self> {
        Self::apply_batch(dir, source, sequence, &[path], max_bytes)
    }

    /// Identify an ordered set of immutable OSC files and rewind them for parsing.
    /// Keep single-file revisions compatible with existing stores. Fixed-width
    /// hashes commit to the boundaries between independently encoded documents.
    pub fn batch_digest(files: &mut [File]) -> Result<String> {
        ensure!(!files.is_empty(), "empty replication batch");
        if let [file] = files {
            file.rewind()?;
            return digest(file);
        }
        let mut batch = Sha256::new();
        batch.update(b"reroute-osm-batch-v1\0");
        for file in files {
            let mut hash = Sha256::new();
            file.rewind()?;
            io::copy(file, &mut hash)?;
            file.rewind()?;
            batch.update(hash.finalize());
        }
        Ok(format!("{:x}", batch.finalize()))
    }

    /// Publish one revision from consecutive OSC files in chronological order.
    /// Each file represents one sequence up to and including `sequence`. The caller
    /// checks the provider's numbering. Only the two endpoints are retained.
    pub fn apply_batch(
        dir: &Path,
        source: &str,
        sequence: u64,
        paths: &[impl AsRef<Path>],
        max_bytes: u64,
    ) -> Result<Self> {
        let _lock = lock(dir, true)?;
        let mut store = Self::read(dir)?;
        ensure!(store.source == source, "wrong replication source");
        let retained = store.collect(dir)?;
        let mut files = paths
            .iter()
            .map(File::open)
            .collect::<io::Result<Vec<_>>>()?;
        let checksum = Self::batch_digest(&mut files)?;
        if sequence == store.current.sequence {
            ensure!(
                store.current.digest.as_ref() == Some(&checksum),
                "conflicting replication batch"
            );
            return Ok(store);
        }
        ensure!(
            store.current.sequence.checked_add(files.len() as u64) == Some(sequence),
            "noncontiguous replication sequence"
        );
        for (name, checkpoint) in &store.consumers {
            ensure!(
                *checkpoint == store.current.sequence,
                "consumer {name} is still at {checkpoint}"
            );
        }
        let runs = batch::apply(
            dir,
            files,
            &store.current.runs,
            max_bytes.saturating_sub(retained),
        )?;
        store.version = 2;
        store.previous = Some(store.current);
        store.current = Revision {
            sequence,
            digest: Some(checksum),
            runs,
        };
        store.publish(dir)?;
        store.collect(dir)?;
        Ok(store)
    }
    /// Collapse the current overlay without advancing its sequence or displacing
    /// the previous revision. Both revisions remain readable until publication.
    pub fn compact(dir: &Path, max_bytes: u64) -> Result<Self> {
        Self::compact_partition(dir, max_bytes, None)
    }

    /// Checkpoint one ID range as an immutable overlay underneath future carries.
    /// No packed base objects, previous snapshots or unrelated partitions are rewritten.
    pub fn compact_partition(dir: &Path, max_bytes: u64, bucket: Option<i64>) -> Result<Self> {
        let _lock = lock(dir, true)?;
        let mut store = Self::read(dir)?;
        let retained = store.collect(dir)?;
        store.current.runs = batch::compact(
            dir,
            &store.current.runs,
            max_bytes.saturating_sub(retained),
            bucket,
        )?;
        store.version = 2;
        store.publish(dir)?;
        store.collect(dir)?;
        Ok(store)
    }
    fn collect(&self, dir: &Path) -> Result<u64> {
        let mut keep = BTreeSet::new();
        for run in std::iter::once(&self.current)
            .chain(&self.previous)
            .flat_map(|r| &r.runs)
        {
            keep.insert(run_path(dir, &run.checksum)?);
            if let Some(sum) = &run.directory {
                keep.insert(directory_path(dir, sum)?);
            }
        }
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path
                .file_name()
                .is_some_and(|s| s.to_string_lossy().starts_with(".reroute-pending-"))
            {
                fs::remove_file(path)?;
                continue;
            }
            if let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| {
                    n.strip_prefix("run-")
                        .or_else(|| n.strip_prefix("reroute-pages-"))
                })
                .and_then(|n| n.strip_suffix(".gz"))
                && run_path(dir, name).is_ok()
                && !keep.contains(&path)
            {
                fs::remove_file(path)?;
            }
        }
        let mut retained = 0u64;
        for path in keep {
            retained = retained
                .checked_add(path.metadata()?.len())
                .context("run size overflow")?;
        }
        Ok(retained)
    }
}
