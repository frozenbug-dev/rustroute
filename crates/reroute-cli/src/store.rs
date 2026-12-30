//! A single writer publishes immutable graphs. A shared lock on each open file keeps even
//! a slow reader in another process visible to collection and disk accounting.
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use reroute_route_core::Graph;
use reroute_route_osm::{BuildOptions, Changes};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

#[derive(clap::Args)]
pub(super) struct Args {
    /// Dedicated graph directory.
    #[arg(long)]
    store: Option<PathBuf>,
    /// Maximum logical size of retained graphs, managed indexes and update journals in MiB.
    #[arg(long)]
    max_mib: Option<u64>,
    /// Leave at least this much free space on the graph volume at publication, in MiB.
    #[arg(long, default_value_t = 0)]
    reserve_mib: u64,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Extract a routing graph.
    Build(super::Build),
    /// Check a graph and all its tables.
    Validate { graph: PathBuf },
    /// Inspect a graph.
    Inspect {
        input: PathBuf,
        #[arg(long)]
        way: Option<i64>,
    },
    /// Install a complete RR file. Supply both source options to enable OSM updates.
    Publish {
        graph: PathBuf,
        #[arg(long, requires = "sequence")]
        source: Option<String>,
        #[arg(long, requires = "source")]
        sequence: Option<u64>,
    },
    /// Apply the next local osmChange file or a shared batch against the original extract.
    Update(Update),
    /// Reactivate the previous graph and replication checkpoint.
    Rollback,
    /// Remove obsolete files no longer pinned by readers.
    Gc,
    /// Show the active and rollback generations.
    Status,
}

#[derive(clap::Args)]
struct Update {
    /// One .osc or .osc.gz per sequence in chronological order. Multiple files require --source-store.
    #[arg(required = true, num_args = 1..)]
    change: Vec<PathBuf>,
    /// Original PBF or its packed object file with --index.
    #[arg(long)]
    base: PathBuf,
    /// Scan the PBF on every update instead of caching an index.
    #[arg(long, conflicts_with_all=["index","source_store"])]
    scan: bool,
    /// Use a prebuilt reroute-osm index instead of the store's compact index.
    #[arg(long)]
    index: Option<PathBuf>,
    /// Use the shared source revision published by reroute-osm apply.
    #[arg(long)]
    source_store: Option<PathBuf>,
    #[arg(long)]
    source: String,
    /// Replication sequence of the last file.
    #[arg(long)]
    sequence: u64,
    #[arg(long, default_value_t = 256)]
    sort_mib: usize,
    #[arg(long)]
    tmp_dir: Option<PathBuf>,
    #[arg(long)]
    strict: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Root {
    id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified: Option<Verified>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    overlay_proof: Option<String>,
    base: String,
    batch: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    shared: bool,
    hash: String,
    source: Option<String>,
    sequence: Option<u64>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Manifest {
    pub number: u64,
    active: Root,
    previous: Option<Root>,
}

pub(super) struct Revision {
    pub graph: Graph,
    pub number: u64,
    pub sequence: Option<u64>,
    _lease: Option<File>,
}

fn path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("graph-{id}.rr"))
}

pub(super) fn current(dir: &Path) -> Result<Manifest> {
    Ok(serde_json::from_reader(File::open(dir.join("CURRENT"))?)?)
}

impl Manifest {
    pub(super) fn open(&self, dir: &Path) -> Result<Revision> {
        self.active.open(dir, self.number)
    }
}

// Cache validation only for the exact immutable inode published by this store.
// Copies, metadata changes and older manifests go through full verification.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Verified {
    dev: u64,
    ino: u64,
    len: u64,
    ctime: i64,
    nsec: i64,
}
fn verified(file: &File) -> Result<Option<Verified>> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata()?;
        Ok(Some(Verified {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            ctime: m.ctime(),
            nsec: m.ctime_nsec(),
        }))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = file;
        Ok(None)
    }
}

impl Root {
    fn open(&self, dir: &Path, number: u64) -> Result<Revision> {
        let path = path(dir, self.id);
        let file = File::open(&path)?;
        file.lock_shared()?;
        let graph = if self.verified.is_some() && self.verified == verified(&file)? {
            Graph::open(&path)?
        } else {
            Graph::verify(&path)?
        };
        ensure!(
            graph.source_sha256() == self.hash,
            "graph fingerprint mismatch"
        );
        Ok(Revision {
            graph,
            number,
            sequence: self.sequence,
            _lease: Some(file),
        })
    }
}

impl Revision {
    pub(super) fn start(dir: &Path, follow: bool) -> Result<Self> {
        if !follow {
            return Ok(Self {
                graph: Graph::open(dir)?,
                number: 0,
                sequence: None,
                _lease: None,
            });
        }
        let manifest = current(dir)?;
        match manifest.open(dir) {
            Ok(active) => Ok(active),
            Err(error) => {
                let Some(old) = manifest.previous else {
                    return Err(error);
                };
                tracing::warn!(%error, "starting on the previous graph");
                old.open(dir, old.id)
            }
        }
    }
}

fn summary_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("graph-{id}.summary"))
}

fn summary_digest(file: &mut File) -> Result<String> {
    file.rewind()?;
    let mut sha = Sha256::new();
    io::copy(file, &mut sha)?;
    Ok(format!("{:x}", sha.finalize()))
}

/// Consecutive revisions usually touch only a few class and cell counters.
/// Compare against a private clone in bounded pieces so unchanged pages stay shared.
struct SummaryWriter<'a> {
    output: Limited<'a>,
    buffer: Vec<u8>,
    cloned: u64,
    at: u64,
}

impl Write for SummaryWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.at >= self.cloned {
            return self.output.write(data);
        }
        let len = data
            .len()
            .min(self.buffer.len())
            .min((self.cloned - self.at) as usize);
        let old = &mut self.buffer[..len];
        self.output.file.read_exact(old)?;
        self.output.file.seek_relative(-(len as i64))?;
        for (prior, next) in old.chunks(4096).zip(data[..len].chunks(4096)) {
            if prior == next {
                self.output.file.seek_relative(next.len() as i64)?;
                self.output.remaining -= next.len() as u64;
            } else {
                self.output.write_all(next)?;
            }
        }
        self.at += len as u64;
        Ok(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

fn seed_summary(file: &File, previous: Option<PathBuf>, limit: u64) -> Result<u64> {
    #[cfg(target_os = "linux")]
    if let Some(path) = previous
        && let Ok(source) = File::open(path)
        && source.metadata()?.len() <= limit
        && rustix::fs::ioctl_ficlone(file, &source).is_ok()
    {
        return Ok(file.metadata()?.len());
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (file, previous, limit);
    Ok(0)
}

fn cache_summary(
    graph: &Graph,
    dir: &Path,
    number: u64,
    budget: Budget,
    previous: Option<u64>,
) -> Option<String> {
    // Leave room for CURRENT even when the optional cache exceeds the budget.
    let write = || -> Result<String> {
        let mut tmp = stage(dir)?;
        let remaining = budget.remaining(dir)?.saturating_sub(4096);
        let cloned = seed_summary(
            tmp.as_file(),
            previous.map(|id| summary_path(dir, id)),
            remaining,
        )?;
        let file = tmp.as_file_mut();
        graph.write_update_summary(SummaryWriter {
            output: Limited { file, remaining },
            buffer: vec![0; 1 << 20],
            cloned,
            at: 0,
        })?;
        let size = file.stream_position()?;
        file.set_len(size)?;
        let digest = summary_digest(tmp.as_file_mut())?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(summary_path(dir, number))?;
        Ok(digest)
    };
    write()
        .map_err(|error| tracing::warn!(%error,"skipping graph update cache"))
        .ok()
}

fn restore_summary(graph: &mut Graph, dir: &Path, root: &Root) -> Result<()> {
    if let Some(expected) = &root.summary
        && root.verified.is_some()
        && root.verified == verified(&File::open(path(dir, root.id))?)?
    {
        let mut file = File::open(summary_path(dir, root.id))?;
        ensure!(
            &summary_digest(&mut file)? == expected,
            "graph summary checksum mismatch"
        );
        file.rewind()?;
        graph.read_update_summary(file)?;
    }
    Ok(())
}

fn journal(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("graph-{id}.json.gz"))
}

fn collect(dir: &Path, manifest: &Manifest) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        // Collection runs only under the writer lock. No other update can still be
        // sorting in a private staging directory left behind by a killed publisher.
        if name.to_str().is_some_and(|s| s.starts_with(".rr-pending-")) {
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else if entry.file_type()?.is_file() {
                fs::remove_file(entry.path())?;
            }
            continue;
        }
        // A managed index belongs to the underlying extract. Revisions and
        // rollback can share it until neither root refers to that extract.
        if let Some(base) = name
            .to_str()
            .and_then(|n| n.strip_prefix("source-"))
            .and_then(|n| n.strip_suffix(".idx"))
            && base.len() == 64
            && base.bytes().all(|b| b.is_ascii_hexdigit())
        {
            if base != manifest.active.base
                && manifest.previous.as_ref().is_none_or(|p| p.base != base)
                && entry.file_type()?.is_file()
            {
                fs::remove_file(entry.path())?;
            }
            continue;
        }
        let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_prefix("graph-"))
            .and_then(|n| {
                n.strip_suffix(".rr")
                    .or_else(|| n.strip_suffix(".json.gz"))
                    .or_else(|| n.strip_suffix(".summary"))
            })
            .and_then(|n| n.parse::<u64>().ok())
        else {
            continue;
        };
        if id == manifest.active.id
            || manifest.previous.as_ref().is_some_and(|p| p.id == id)
            || (entry.path() != path(dir, id)
                && entry.path() != journal(dir, id)
                && entry.path() != summary_path(dir, id))
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let file = File::options().read(true).write(true).open(entry.path())?;
        if file.try_lock().is_ok() {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn usage(dir: &Path) -> Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

struct Limited<'a> {
    file: &'a mut File,
    remaining: u64,
}

impl Write for Limited<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() as u64 > self.remaining {
            return Err(io::Error::other("graph store size limit exceeded"));
        }
        let count = self.file.write(data)?;
        self.remaining -= count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[derive(Clone, Copy)]
struct Budget {
    limit: u64,
    reserve: u64,
}

impl Budget {
    fn new(args: &Args) -> Result<Self> {
        let bytes = |n: u64| n.checked_mul(1 << 20).context("invalid size limit");
        Ok(Self {
            limit: args.max_mib.map_or(Ok(u64::MAX), bytes)?,
            reserve: bytes(args.reserve_mib)?,
        })
    }

    fn remaining(self, dir: &Path) -> Result<u64> {
        let logical = self.limit.saturating_sub(usage(dir)?);
        if self.reserve == 0 {
            return Ok(logical);
        }
        let stat = rustix::fs::statvfs(dir)?;
        let available = stat.f_bavail.saturating_mul(stat.f_frsize);
        let free = available
            .checked_sub(self.reserve)
            .context("free space below graph reserve")?;
        Ok(free.min(logical))
    }
}

fn stage(dir: &Path) -> Result<NamedTempFile> {
    Ok(tempfile::Builder::new()
        .prefix(".rr-pending-")
        .tempfile_in(dir)?)
}

fn commit(dir: &Path, next: &Manifest, budget: Budget) -> Result<()> {
    let mut tmp = stage(dir)?;
    super::write_json(
        Limited {
            file: tmp.as_file_mut(),
            remaining: budget.remaining(dir)?,
        },
        next,
    )?;
    tmp.as_file().sync_all()?;
    budget.remaining(dir)?;
    let directory = File::open(dir)?;
    directory.sync_all()?;
    tmp.persist(dir.join("CURRENT"))?;
    directory.sync_all()?;
    if let Err(e) = collect(dir, next) {
        tracing::warn!(%e, "published, cleanup deferred");
    }
    Ok(())
}

fn existing(dir: &Path) -> Result<Option<Manifest>> {
    if dir.join("CURRENT").try_exists()? {
        let old = current(dir)?;
        collect(dir, &old)?;
        Ok(Some(old))
    } else {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            ensure!(
                entry.file_name() == "LOCK",
                "use an empty directory for a new graph store"
            );
        }
        Ok(None)
    }
}

fn install(graph: &Path, dir: &Path, number: u64, budget: Budget) -> Result<Graph> {
    let mut file = File::open(graph)?;
    let mut tmp = stage(dir)?;
    let remaining = budget.remaining(dir)?;
    ensure!(
        file.metadata()?.len() <= remaining,
        "graph store size limit exceeded"
    );
    #[cfg(target_os = "linux")]
    let cloned = rustix::fs::ioctl_ficlone(tmp.as_file(), &file).is_ok();
    #[cfg(not(target_os = "linux"))]
    let cloned = false;
    if !cloned {
        io::copy(
            &mut file,
            &mut Limited {
                file: tmp.as_file_mut(),
                remaining,
            },
        )?;
    }
    tmp.as_file().sync_all()?;
    let verified_graph = Graph::verify(tmp.path())?;
    tmp.persist_noclobber(path(dir, number))?;
    Ok(verified_graph)
}

fn publish(
    graph: &Path,
    dir: &Path,
    number: u64,
    budget: Budget,
    source: Option<String>,
    sequence: Option<u64>,
) -> Result<Root> {
    let installed = install(graph, dir, number, budget)?;
    let hash = installed.source_sha256();
    let summary = source
        .as_ref()
        .and_then(|_| cache_summary(&installed, dir, number, budget, None));
    Ok(Root {
        id: number,
        summary,
        overlay_proof: None,
        verified: verified(&File::open(path(dir, number))?)?,
        base: hash.clone(),
        batch: None,
        shared: false,
        hash,
        source,
        sequence,
    })
}

fn writer_lock(dir: &Path) -> Result<File> {
    let writer = File::options()
        .create(true)
        .append(true)
        .open(dir.join("LOCK"))?;
    writer
        .try_lock()
        .context("another graph publisher is active")?;
    Ok(writer)
}

pub(super) fn run(args: Args) -> Result<()> {
    match args.action {
        Action::Build(build) => return super::dispatch(super::Command::Build(build)),
        Action::Validate { graph } => return super::dispatch(super::Command::Validate { graph }),
        Action::Inspect { input, way } => return super::inspect(&input, false, way),
        _ => {}
    }
    let dir = args
        .store
        .as_ref()
        .context("--store is required for graph revisions")?;
    if matches!(args.action, Action::Status) {
        return super::write_json(io::stdout().lock(), &current(dir)?);
    }
    fs::create_dir_all(dir)?;
    let _writer = writer_lock(dir)?;
    let old = existing(dir)?;
    let number = old
        .as_ref()
        .map_or(0, |m| m.number)
        .checked_add(1)
        .context("revision overflow")?;
    let budget = Budget::new(&args)?;
    let active = match args.action {
        Action::Status | Action::Build(_) | Action::Inspect { .. } | Action::Validate { .. } => {
            unreachable!()
        }
        Action::Gc => return super::write_json(io::stdout().lock(), &old),
        Action::Rollback => {
            let previous = old
                .as_ref()
                .and_then(|m| m.previous.clone())
                .context("no previous graph")?;
            previous.open(dir, number)?;
            if previous.batch.is_some() && !previous.shared {
                Changes::load(&journal(dir, previous.id))?
                    .verify(&previous.base, &previous.hash)?;
            }
            previous
        }
        Action::Update(update) => {
            let manifest = old.as_ref().context("publish the initial graph first")?;
            let root = &manifest.active;
            ensure!(
                root.source.as_ref() == Some(&update.source),
                "replication source mismatch"
            );
            let sequence = root.sequence.context("missing replication sequence")?;
            ensure!(
                update.change.len() == 1 || update.source_store.is_some(),
                "multiple changes require --source-store"
            );
            let mut files = update
                .change
                .iter()
                .map(File::open)
                .collect::<io::Result<Vec<_>>>()?;
            let digest = reroute_osm::Store::batch_digest(&mut files)?;
            if update.sequence == sequence && root.batch.as_ref() == Some(&digest) {
                return super::write_json(io::stdout().lock(), manifest);
            }
            ensure!(
                sequence.checked_add(files.len() as u64) == Some(update.sequence),
                "expected one change per sequence after {sequence}"
            );
            update.apply(dir, manifest, number, budget, digest, files)?
        }
        Action::Publish {
            graph,
            source,
            sequence,
        } => publish(&graph, dir, number, budget, source, sequence)?,
    };
    let next = Manifest {
        number,
        active,
        previous: old.map(|m| m.active),
    };
    if let Err(e) = commit(dir, &next, budget) {
        // A failed directory sync can happen after publication. Only discard files when
        // CURRENT still points to the prior revision or is absent on first publication.
        if next.active.id == number
            && (!dir.join("CURRENT").try_exists()? || current(dir)?.number < number)
        {
            let _ = fs::remove_file(path(dir, number));
            let _ = fs::remove_file(journal(dir, number));
            let _ = fs::remove_file(summary_path(dir, number));
        }
        return Err(e);
    }
    super::write_json(io::stdout().lock(), &next)
}

impl Update {
    fn source_index(
        &self,
        dir: &Path,
        base: &str,
        options: &BuildOptions<'_>,
        budget: Budget,
    ) -> Result<Option<PathBuf>> {
        if self.scan {
            return Ok(None);
        }
        if let Some(index) = &self.index {
            return Ok(Some(index.clone()));
        }
        if self.base.is_dir() {
            return Ok(Some(self.base.join("base.idx")));
        }
        ensure!(
            base.len() == 64 && base.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid base digest"
        );
        let index = dir.join(format!("source-{base}.idx"));
        if !index.try_exists()? {
            let pending = tempfile::Builder::new()
                .prefix(".rr-pending-")
                .tempdir_in(dir)?;
            let target = pending.path().join("source.idx");
            let remaining = budget.remaining(dir)?;
            tracing::info!("building compact reroute-osm index for subsequent updates");
            let report = reroute_osm::Index::build_in(
                &self.base,
                &target,
                Some(options.temp_dir),
                options.sort_bytes,
                16,
                reroute_osm::RULES,
                reroute_osm::rules,
            )?;
            ensure!(
                report.source == base,
                "source PBF does not match the published graph"
            );
            ensure!(
                report.bytes <= remaining,
                "source index exceeds graph store budget"
            );
            budget.remaining(dir)?;
            fs::rename(target, &index)?;
            File::open(dir)?.sync_all()?;
            tracing::info!(
                bytes = report.bytes,
                blocks = report.blocks,
                "installed source index"
            );
        }
        Ok(Some(index))
    }

    fn apply(
        &self,
        dir: &Path,
        manifest: &Manifest,
        number: u64,
        budget: Budget,
        digest: String,
        files: Vec<File>,
    ) -> Result<Root> {
        let root = &manifest.active;
        let mut changes = if self.source_store.is_none() && root.batch.is_some() {
            ensure!(!root.shared, "previous graph requires --source-store");
            Changes::load(&journal(dir, root.id))?
        } else {
            Changes::default()
        };
        ensure!(
            budget.remaining(dir)? >= 4096,
            "insufficient graph store budget"
        );
        let mut revision = manifest.open(dir)?;
        if let Err(error) = restore_summary(&mut revision.graph, dir, root) {
            tracing::warn!(%error,"rebuilding graph update cache");
        }
        let scratch = tempfile::Builder::new()
            .prefix(".rr-pending-")
            .tempdir_in(self.tmp_dir.as_deref().unwrap_or(dir))?;
        let options = BuildOptions {
            sort_bytes: self
                .sort_mib
                .checked_mul(1 << 20)
                .context("invalid sort budget")?,
            temp_dir: scratch.path(),
            strict: self.strict,
        };
        let index = self.source_index(dir, &root.base, &options, budget)?;
        let mut overlay_proof = None;
        let graph = if let Some(store) = &self.source_store {
            let readers = reroute_osm::Store::batch_readers(
                store,
                &root.base,
                &self.source,
                root.sequence.context("missing replication sequence")?,
                self.sequence,
                &digest,
            )?;
            if let Some(proof) = &root.overlay_proof {
                readers.0.reuse(&root.base, &root.hash, proof)?;
            }
            let updated = reroute_route_osm::update_shared_files(
                &self.base,
                index
                    .as_deref()
                    .context("shared updates require an index")?,
                &root.base,
                revision.graph,
                &readers,
                files,
                &options,
            )?;
            overlay_proof = readers.1.proof(&root.base, &updated.source_sha256());
            updated
        } else {
            reroute_route_osm::update_with_index(
                &self.base,
                index.as_deref(),
                &root.base,
                revision.graph,
                &mut changes,
                Changes::from_file(files.into_iter().next().context("missing change")?)?,
                &options,
            )?
        };
        let journal_file = if self.source_store.is_none() {
            let mut tmp = stage(dir)?;
            changes.save(Limited {
                file: tmp.as_file_mut(),
                remaining: budget.remaining(dir)?,
            })?;
            tmp.as_file().sync_all()?;
            Some(tmp)
        } else {
            None
        };
        let output = path(dir, number);
        let limit = budget.remaining(dir)?;
        ensure!(!output.try_exists()?, "graph output already exists");
        let hash = graph.source_sha256();
        graph.save_checked_revision(&output, &path(dir, root.id), limit)?;
        let summary = cache_summary(&graph, dir, number, budget, Some(root.id));
        drop(graph);
        if let Some(tmp) = journal_file {
            tmp.persist_noclobber(journal(dir, number))?;
        }
        Ok(Root {
            id: number,
            verified: verified(&File::open(&output)?)?,
            summary,
            overlay_proof,
            hash,
            base: root.base.clone(),
            source: Some(self.source.clone()),
            sequence: Some(self.sequence),
            batch: Some(digest),
            shared: self.source_store.is_some(),
        })
    }
}
