use anyhow::{Context, Result};
use clap::Subcommand;
use reroute_osm::{Changes, Index, Keys, Kind, Snapshot, Store};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    time::Instant,
};
#[derive(Subcommand)]
pub(super) enum Command {
    /// Count PBF elements or survey road tags.
    Inspect {
        input: PathBuf,
        #[arg(long)]
        survey: bool,
    },
    /// Export affected objects and their old and new geometry dependencies as JSON.
    Impact {
        pbf: PathBuf,
        index: PathBuf,
        store: PathBuf,
        /// Supply the exact files used by the latest osm apply, oldest first.
        #[arg(required = true)]
        change: Vec<PathBuf>,
        #[arg(long, default_value_t = 100000)]
        limit: usize,
        /// Only expand members of these relation types. Repeat for multiple types.
        #[arg(long)]
        relation_type: Vec<String>,
    },
    /// Bind an empty store to an extract and replication checkpoint.
    Init {
        pbf: PathBuf,
        index: PathBuf,
        store: PathBuf,
        #[arg(long)]
        source: String,
        #[arg(long)]
        sequence: u64,
    },
    /// Publish one revision from consecutive local OSC or gzipped OSC files.
    Apply {
        /// Peak logical size of retained and staged source runs in MiB.
        #[arg(long)]
        max_mib: Option<u64>,
        store: PathBuf,
        /// Supply one file per sequence, oldest first.
        #[arg(required = true)]
        change: Vec<PathBuf>,
        #[arg(long)]
        source: String,
        /// Replication sequence of the last file.
        #[arg(long)]
        sequence: u64,
    },
    /// Merge current replication runs without moving the sequence or checkpoints.
    Compact {
        store: PathBuf,
        /// Checkpoint only this bucket from osm status, keeping it outside future automatic merges.
        #[arg(long)]
        bucket: Option<i64>,
        /// Maximum retained plus staged compressed run bytes in MiB.
        #[arg(long)]
        max_mib: Option<u64>,
    },
    /// Register or advance a consumer after its output is durable.
    Checkpoint {
        store: PathBuf,
        name: String,
        sequence: u64,
    },
    /// Stop retaining a checkpoint for a consumer.
    Release { store: PathBuf, name: String },
    /// Inspect retained source revisions.
    Status { store: PathBuf },
    /// Read a PBF once and publish packed objects and the shared index together.
    Ingest {
        pbf: PathBuf,
        directory: PathBuf,
        #[arg(long, default_value_t = 256)]
        sort_mib: usize,
        #[arg(long, default_value_t = 16)]
        group: i64,
    },
    /// Build a compressed reverse index. Grouping trades reads for disk space.
    Index {
        pbf: PathBuf,
        index: PathBuf,
        #[arg(long, default_value_t = 256)]
        sort_mib: usize,
        #[arg(long, default_value_t = 1)]
        group: i64,
    },
    /// Pack a PBF or an existing object store into independently readable pages.
    Pack {
        pbf: PathBuf,
        index: PathBuf,
        output: PathBuf,
    },
    /// Check the entire base and index.
    Verify { pbf: PathBuf, index: PathBuf },
    /// Measure direct parent lookup and object decoding for a batch of nodes.
    Probe {
        pbf: PathBuf,
        index: PathBuf,
        #[arg(long, requires = "sequence")]
        store: Option<PathBuf>,
        #[arg(long, requires = "store")]
        sequence: Option<u64>,
        #[arg(required = true)]
        nodes: Vec<i64>,
    },
}
fn budget(mib: usize) -> Result<usize> {
    mib.checked_mul(1 << 20)
        .ok_or_else(|| anyhow::anyhow!("sort budget overflow"))
}
pub(super) fn run(command: Command) -> Result<()> {
    let start = Instant::now();
    let result = match command {
        Command::Inspect { input, survey } => return super::inspect(&input, survey, None),
        Command::Impact {
            pbf,
            index,
            store,
            change,
            limit,
            relation_type,
        } => {
            return export_impact(&pbf, &index, &store, &change, limit, &relation_type);
        }
        Command::Init {
            pbf,
            index,
            store,
            source,
            sequence,
        } => serde_json::to_value(Store::init(
            &store,
            &Index::open(&pbf, &index)?,
            source,
            sequence,
        )?)?,
        Command::Apply {
            max_mib,
            store,
            change,
            source,
            sequence,
        } => serde_json::to_value(Store::apply_batch(
            &store,
            &source,
            sequence,
            &change,
            max_mib.map_or(u64::MAX, |m| m.saturating_mul(1 << 20)),
        )?)?,
        Command::Compact {
            store,
            max_mib,
            bucket,
        } => serde_json::to_value(Store::compact_partition(
            &store,
            max_mib.map_or(u64::MAX, |m| m.saturating_mul(1 << 20)),
            bucket,
        )?)?,
        Command::Checkpoint {
            store,
            name,
            sequence,
        } => serde_json::to_value(Store::checkpoint(&store, name, Some(sequence))?)?,
        Command::Release { store, name } => {
            serde_json::to_value(Store::checkpoint(&store, name, None)?)?
        }
        Command::Status { store } => serde_json::to_value(Store::status(&store)?)?,
        Command::Ingest {
            pbf,
            directory,
            sort_mib,
            group,
        } => serde_json::to_value(Index::ingest(&pbf, &directory, budget(sort_mib)?, group)?)?,
        Command::Index {
            pbf,
            index,
            sort_mib,
            group,
        } => serde_json::to_value(Index::build(
            &pbf,
            &index,
            budget(sort_mib)?,
            group,
            reroute_osm::RULES,
            reroute_osm::rules,
        )?)?,
        Command::Pack { pbf, index, output } => {
            serde_json::json!({"bytes":Index::pack_objects(&pbf,&index,&output)?})
        }
        Command::Verify { pbf, index } => {
            let mut idx = Index::open(&pbf, &index)?;
            idx.verify()?;
            serde_json::json!({"source":idx.source()})
        }
        Command::Probe {
            pbf,
            index,
            nodes,
            store,
            sequence,
        } => probe(&pbf, &index, nodes, store, sequence)?,
    };
    serde_json::to_writer(
        io::stdout().lock(),
        &serde_json::json!({"seconds":start.elapsed().as_secs_f64(),"result":result}),
    )?;
    Ok(())
}

fn probe(
    pbf: &Path,
    index: &Path,
    nodes: Vec<i64>,
    store: Option<PathBuf>,
    sequence: Option<u64>,
) -> Result<serde_json::Value> {
    let mut idx = Index::open(pbf, index)?;
    let ids = nodes.into_iter().map(|n| (Kind::Node, n)).collect::<Keys>();
    let changes = if let (Some(store), Some(seq)) = (store, sequence) {
        Store::reader(&store, &idx, seq)?
    } else {
        reroute_osm::Reader::default()
    };
    let mut snapshot = Snapshot {
        index: &mut idx,
        changes: &changes,
    };
    let parents = snapshot.parents(&ids)?;
    let objects = snapshot.objects(&parents)?;
    Ok(
        serde_json::json!({"parents":objects.len(),"pbf_bytes":if idx.packed(){0}else{idx.bytes_read},"object_bytes":if idx.packed(){idx.bytes_read}else{0},"blocks":idx.blocks_read}),
    )
}

fn export_impact(
    pbf: &Path,
    index: &Path,
    store: &Path,
    change: &[PathBuf],
    limit: usize,
    relation_type: &[String],
) -> Result<()> {
    let mut idx = Index::open(pbf, index)?;
    let status = Store::status(store)?;
    let sequence = status.current.sequence;
    let previous = sequence
        .checked_sub(change.len() as u64)
        .context("invalid batch length")?;
    let mut files = change
        .iter()
        .map(File::open)
        .collect::<io::Result<Vec<_>>>()?;
    let (before, after) = Store::batch_readers(
        store,
        idx.source(),
        &status.source,
        previous,
        sequence,
        &Store::batch_digest(&mut files)?,
    )?;
    let mut edited = Keys::new();
    Changes::stream_files(files, |(key, _), _| {
        edited.insert(key);
        anyhow::ensure!(edited.len() <= limit, "too many edits");
        Ok(())
    })?;
    let impact = idx.impact(&before, &after, &edited, limit, relation_type)?;
    serde_json::to_writer(io::stdout().lock(), &impact)?;
    Ok(())
}
