//! `rustroute`: routing on OpenStreetMap data.
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
mod live;
mod matrix;
mod osm;
mod predict;
mod route;
mod serve;
mod store;
mod trip;
use live::LiveArgs;
use matrix::{ExportArgs, MatrixArgs};
use reroute_route_core::{Graph, SegmentId};
use reroute_route_osm::BuildOptions;
use route::RouteArgs;
use serde::Serialize;
use serde_json::json;
use serve::ServeArgs;
use trip::TripArgs;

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
    /// Build, inspect or compare vector tile archives.
    #[command(subcommand)]
    Tile(reroute_tile_build::Command),
    /// Manage indexed OSM sources and change revisions.
    #[command(subcommand)]
    Osm(osm::Command),
    /// Publish, update or roll back an immutable graph revision.
    Graph(store::Args),
    /// Count PBF elements or inspect a routing graph.
    Inspect {
        input: PathBuf,
        /// Count OSM road, lane, cycleway and restriction tags in a PBF.
        #[arg(long, conflicts_with = "way")]
        survey: bool,
        /// Output graph segments and shapes for an OSM way ID.
        #[arg(long)]
        way: Option<i64>,
    },
    /// Extract a routing graph.
    Build(Build),
    /// Check every byte of a graph, its geometry and its restriction chains.
    Validate { graph: PathBuf },
    /// Find a least-weight path between two longitude,latitude points.
    Route(RouteArgs),
    /// Compute weight, duration and distance between stops for an optimizer.
    Matrix(MatrixArgs),
    /// Write the graph as CSV tables for external solvers.
    Export(ExportArgs),
    /// Answer route and matrix requests over HTTP from one shared graph.
    Serve(ServeArgs),
    /// Print the `OpenAPI` document of `serve`'s HTTP API.
    Openapi,
    /// Plan a combined trip: drive or ride, park at the best transfer point, walk on.
    Trip(TripArgs),
    /// Publish, inspect and roll back live traffic, closure and weather revisions.
    Live(LiveArgs),
}

#[derive(clap::Args)]
struct Build {
    osm: PathBuf,
    #[arg(short, long)]
    output: PathBuf,
    /// Combined target size for external sort buffers (MiB).
    #[arg(long, default_value_t = 256)]
    sort_mib: usize,
    /// Parent for private spill files. Defaults to the output directory.
    #[arg(long)]
    tmp_dir: Option<PathBuf>,
    /// Fail on missing nodes, unsupported conditions or incomplete restrictions.
    #[arg(long)]
    strict: bool,
}
fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn protect(input: &Path, output: &Path) -> Result<()> {
    if output.exists() {
        ensure!(
            input.canonicalize()? != output.canonicalize()?,
            "output must differ from input"
        );
    }
    fs::create_dir_all(parent(output))?;
    Ok(())
}

fn write_json(out: impl Write, data: &impl Serialize) -> Result<()> {
    let mut w = BufWriter::new(out);
    serde_json::to_writer(&mut w, data)?;
    w.write_all(b"\n")?;
    w.flush()?;
    Ok(())
}

fn summary(g: &Graph) -> serde_json::Value {
    json!({
        "format": g.format_version(),
        "vertices": g.active_vertices().count(),
        "segments": g.active_segments().count(),
        "arcs": g.arc_count(),
        "restriction_sequences": g.restrictions().len(),
        "capacity": g.capacity(),
        "source_sha256": g.source_sha256(),
        "diagnostics": g.diagnostics()
    })
}

fn way_segments(g: &Graph, id: i64) -> Result<serde_json::Value> {
    let mut parts = Vec::new();
    for (i, s) in g.way_segments(id) {
        let shape: Vec<_> = g
            .shape(SegmentId(i as u32))
            .iter()
            .map(|p| p.position())
            .collect();
        parts.push(json!({
            "id": i,
            "span": s.span,
            "from_node": g.vertices()[s.from.0 as usize].node,
            "to_node": g.vertices()[s.to.0 as usize].node,
            "speeds_kmh": s.speeds,
            "facts": g.facts(SegmentId(i as u32)),
            "length_mm": s.length_mm,
            "geometry": {"type": "LineString", "coordinates": shape}
        }));
    }
    ensure!(!parts.is_empty(), "way {id} absent from graph");
    Ok(serde_json::Value::Array(parts))
}

fn inspect(input: &Path, survey: bool, way: Option<i64>) -> Result<()> {
    if Graph::is_graph(input).with_context(|| format!("opening {}", input.display()))? {
        ensure!(!survey, "--survey requires a PBF");
        let g = Graph::open(input)?;
        let mut result = summary(&g);
        if let Some(id) = way {
            result["way"] = way_segments(&g, id)?;
        }
        write_json(io::stdout().lock(), &result)?;
    } else {
        ensure!(way.is_none(), "--way requires a graph");
        if survey {
            return write_json(io::stdout().lock(), &reroute_route_osm::survey(input)?);
        }
        let counts = reroute_route_osm::count(input)?;
        tracing::info!(
            nodes = counts.nodes,
            ways = counts.ways,
            relations = counts.relations,
            "counted"
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    dispatch(Cli::parse().command)
}
fn dispatch(command: Command) -> Result<()> {
    match command {
        Command::Tile(command) => reroute_tile_build::run(command),
        Command::Osm(command) => osm::run(command),
        Command::Graph(args) => store::run(args),
        Command::Inspect { input, survey, way } => inspect(&input, survey, way),
        Command::Validate { graph } => {
            write_json(io::stdout().lock(), &summary(&Graph::verify(&graph)?))
        }
        Command::Build(Build {
            osm,
            output,
            sort_mib,
            tmp_dir,
            strict,
        }) => {
            protect(&osm, &output)?;
            let sort_bytes = sort_mib
                .checked_mul(1 << 20)
                .context("invalid sort budget")?;
            let graph = reroute_route_osm::build(
                &osm,
                &BuildOptions {
                    sort_bytes,
                    temp_dir: tmp_dir.as_deref().unwrap_or_else(|| parent(&output)),
                    strict,
                },
            )?;
            graph.save(&output)?;
            write_json(io::stdout().lock(), &summary(&graph))
        }
        Command::Route(args) => route::run(&args),
        Command::Matrix(args) => matrix::run(&args),
        Command::Export(args) => matrix::export(&args),
        Command::Live(args) => live::run(&args),
        Command::Trip(args) => trip::run(&args),
        Command::Serve(args) => serve::run(&args),
        Command::Openapi => write_json(io::stdout().lock(), &serve::openapi()),
    }
}
