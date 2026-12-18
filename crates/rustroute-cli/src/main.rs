//! `rustroute`: routing on OpenStreetMap data.
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, Subcommand};
use rustroute_core::{Coord, Diagnostics, Graph, Mode, SegmentId, Snap, Traversal};
use rustroute_osm::BuildOptions;
use serde::{Deserialize, Serialize};
use serde_json::json;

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
    /// Extract a static routing graph.
    Build {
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
    },
    /// Verify the version, checksum, geometry and restriction chains.
    Validate { graph: PathBuf },
    /// Find a fastest static path between two longitude,latitude points.
    Route(RouteArgs),
}

#[derive(Args)]
struct RouteArgs {
    graph: PathBuf,
    /// Read a schema 1 trip in JSON.
    #[arg(long, conflicts_with_all = ["from", "to", "mode", "radius_m", "connected"])]
    request: Option<PathBuf>,
    #[arg(
        long, value_name = "LON,LAT", value_parser = parse_point,
        allow_hyphen_values = true, required_unless_present = "request"
    )]
    from: Option<[f64; 2]>,
    #[arg(
        long, value_name = "LON,LAT", value_parser = parse_point,
        allow_hyphen_values = true, required_unless_present = "request"
    )]
    to: Option<[f64; 2]>,
    #[arg(long, value_parser = ["car", "bike", "walk"])]
    mode: Option<String>,
    /// Maximum distance from each point to the network. Defaults to 100 m.
    #[arg(long)]
    radius_m: Option<f64>,
    /// Prefer a pair of snaps in the same weakly connected component.
    #[arg(long)]
    connected: bool,
    /// Write JSON to a file. Defaults to stdout.
    #[arg(short, long)]
    output: Option<PathBuf>,
}

fn parse_point(raw: &str) -> Result<[f64; 2]> {
    let (a, b) = raw.split_once(',').context("expected longitude,latitude")?;
    Ok([a.parse()?, b.parse()?])
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema: u32,
    mode: Mode,
    locations: [[f64; 2]; 2],
    radius_m: Option<f64>,
    #[serde(default)]
    connected: bool,
}

fn coordinate([lon, lat]: [f64; 2]) -> Result<Coord> {
    ensure!(
        (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat),
        "invalid longitude,latitude"
    );
    Ok(Coord::from_degrees(lat, lon))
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

#[derive(Serialize)]
struct Response<'a> {
    schema: u32,
    mode: Mode,
    connected: bool,
    source_sha256: String,
    diagnostics: &'a Diagnostics,
    distance_mm: u64,
    duration_ms: u64,
    weight: u64,
    geometry: LineString<'a>,
    snaps: Option<[Snap; 2]>,
    trace: &'a [Traversal],
    settled: usize,
}

#[derive(Serialize)]
struct LineString<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    coordinates: &'a [[f64; 2]],
}

fn route(args: &RouteArgs) -> Result<()> {
    let request = if let Some(path) = &args.request {
        serde_json::from_reader(
            File::open(path).with_context(|| format!("opening {}", path.display()))?,
        )?
    } else {
        Request {
            schema: 1,
            mode: match args.mode.as_deref() {
                Some("bike") => Mode::Bike,
                Some("walk") => Mode::Walk,
                _ => Mode::Car,
            },
            locations: [
                args.from.context("missing origin")?,
                args.to.context("missing destination")?,
            ],
            radius_m: args.radius_m,
            connected: args.connected,
        }
    };
    ensure!(request.schema == 1, "unsupported request schema");
    let [a, b] = request.locations;
    let (from, to) = (coordinate(a)?, coordinate(b)?);
    let radius = request.radius_m.unwrap_or(100.);
    ensure!(radius.is_finite() && radius >= 0., "invalid snap radius");
    let graph = Graph::open(&args.graph)?;
    let result = if request.connected {
        graph.route_connected(from, to, request.mode, radius)?
    } else {
        graph.route(from, to, request.mode, radius)?
    };
    let response = Response {
        schema: 1,
        mode: result.mode,
        connected: request.connected,
        source_sha256: graph.source_sha256(),
        diagnostics: graph.diagnostics(),
        distance_mm: result.distance_mm,
        duration_ms: result.duration_ms,
        weight: result.duration_ms,
        geometry: LineString {
            kind: "LineString",
            coordinates: &result.geometry,
        },
        snaps: result.snaps,
        trace: &result.trace,
        settled: result.settled,
    };
    if let Some(output) = &args.output {
        protect(&args.graph, output)?;
        if let Some(path) = &args.request {
            protect(path, output)?;
        }
        let mut file = tempfile::NamedTempFile::new_in(parent(output))?;
        write_json(&mut file, &response)?;
        file.persist(output)?;
        Ok(())
    } else {
        write_json(io::stdout().lock(), &response)
    }
}

fn summary(g: &Graph) -> serde_json::Value {
    json!({
        "vertices": g.vertices().len(),
        "segments": g.segments().len(),
        "arcs": g.arc_count(),
        "restriction_sequences": g.restrictions().len(),
        "source_sha256": g.source_sha256(),
        "diagnostics": g.diagnostics()
    })
}

fn way_segments(g: &Graph, id: i64) -> Result<serde_json::Value> {
    let mut parts = Vec::new();
    for (i, s) in g
        .segments()
        .iter()
        .enumerate()
        .filter(|(_, s)| s.span.way == id)
    {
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
            return write_json(io::stdout().lock(), &rustroute_osm::survey(input)?);
        }
        let counts = rustroute_osm::count(input)?;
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
    match Cli::parse().command {
        Command::Inspect { input, survey, way } => inspect(&input, survey, way),
        Command::Validate { graph } => {
            write_json(io::stdout().lock(), &summary(&Graph::open(&graph)?))
        }
        Command::Build {
            osm,
            output,
            sort_mib,
            tmp_dir,
            strict,
        } => {
            protect(&osm, &output)?;
            let sort_bytes = sort_mib
                .checked_mul(1 << 20)
                .context("invalid sort budget")?;
            let graph = rustroute_osm::build(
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
        Command::Route(args) => route(&args),
    }
}
