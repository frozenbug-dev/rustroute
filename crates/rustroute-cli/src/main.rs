//! `rustroute`: routing on OpenStreetMap data.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// mimalloc copes better than the system allocators with many threads allocating and freeing.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print element counts for an OSM PBF file.
    Inspect {
        /// Input OSM PBF file.
        osm: PathBuf,
    },
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    match Cli::parse().command {
        Command::Inspect { osm } => {
            let counts = rustroute_osm::count(&osm)?;
            tracing::info!(
                nodes = counts.nodes,
                ways = counts.ways,
                relations = counts.relations,
                "counted"
            );
        }
    }
    Ok(())
}
