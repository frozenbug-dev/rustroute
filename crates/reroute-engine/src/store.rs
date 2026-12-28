//! An atomic source cursor. Runs of equal age merge like carries in a binary counter.
//! Readers materialize a snapshot under a shared lock, then release the files.
use crate::{Changes, Index};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Seek, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Run {
    level: u32,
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
impl Run {
    fn load(&self, dir: &Path) -> Result<Changes> {
        let path = run_path(dir, &self.checksum)?;
        ensure!(
            digest(&mut File::open(&path)?)? == self.checksum,
            "damaged source run"
        );
        Changes::load(&path)
    }
    fn write(dir: &Path, changes: &Changes, level: u32, remaining: u64) -> Result<Self> {
        let mut tmp = stage(dir)?;
        changes.save(BudgetWriter {
            file: tmp.as_file_mut(),
            remaining,
        })?;
        tmp.as_file().sync_all()?;
        tmp.as_file_mut().rewind()?;
        let checksum = digest(tmp.as_file_mut())?;
        let path = run_path(dir, &checksum)?;
        if path.try_exists()? {
            ensure!(
                digest(&mut File::open(path)?)? == checksum,
                "damaged source run"
            );
        } else {
            tmp.persist_noclobber(path)?;
        }
        Ok(Self { level, checksum })
    }
}
impl Revision {
    fn load(&self, dir: &Path) -> Result<Changes> {
        let mut changes = Changes::default();
        for run in &self.runs {
            changes.merge(run.load(dir)?);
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
        ensure!(store.version == 1, "unsupported source store");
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
    /// Check the exact input and return the overlay immediately before this batch.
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
    /// Resolve an exact change file against the checkpoint it advanced.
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
        let _lock = lock(dir, true)?;
        let mut store = Self::read(dir)?;
        ensure!(store.source == source, "wrong replication source");
        let retained = store.collect(dir)?;
        let mut file = File::open(path)?;
        let checksum = digest(&mut file)?;
        if sequence == store.current.sequence {
            ensure!(
                store.current.digest.as_ref() == Some(&checksum),
                "conflicting replication batch"
            );
            return Ok(store);
        }
        ensure!(
            store.current.sequence.checked_add(1) == Some(sequence),
            "noncontiguous replication sequence"
        );
        for (name, checkpoint) in &store.consumers {
            ensure!(
                *checkpoint == store.current.sequence,
                "consumer {name} is still at {checkpoint}"
            );
        }
        let mut changes = Changes::from_file(file)?;
        let mut runs = store.current.runs.clone();
        let mut level = 0;
        while runs.last().is_some_and(|r| r.level == level) {
            let mut older = runs.pop().context("missing source run")?.load(dir)?;
            older.merge(changes);
            changes = older;
            level += 1;
        }
        runs.push(Run::write(
            dir,
            &changes,
            level,
            max_bytes.saturating_sub(retained),
        )?);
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
    fn collect(&self, dir: &Path) -> Result<u64> {
        let keep = std::iter::once(&self.current)
            .chain(&self.previous)
            .flat_map(|r| &r.runs)
            .map(|r| run_path(dir, &r.checksum))
            .collect::<Result<BTreeSet<_>>>()?;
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
                .and_then(|n| n.strip_prefix("run-"))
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
