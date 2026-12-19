//! Schema 1 file and flag interfaces share validation and response handling.
use super::{live::LiveFlags, parent, protect, write_json};
use anyhow::{Context, Result, ensure};
use clap::Args;
use rustroute_core::{
    Coord, Coverage, Diagnostics, Graph, Mode, Profile, RouteError, Snap, Traversal, TripContext,
    guidance::Step,
    lanes::{LaneChoice, LanePath},
    live::Report,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

// Independent CLI switches, one per optional response section.
#[allow(clippy::struct_excessive_bools)]
#[derive(Args)]
pub(super) struct RouteArgs {
    graph: PathBuf,
    /// Read a schema 1 trip in JSON.
    #[arg(long, conflicts_with_all = ["from", "to", "mode", "radius_m", "connected", "profile", "context", "steps", "lanes"])]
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
    /// Read a schema 1 routing profile. Defaults to the built-in mode.
    #[arg(long)]
    profile: Option<PathBuf>,
    /// Read trip context (purpose, instant, timezone, wet and strict).
    #[arg(long)]
    context: Option<PathBuf>,
    /// Include matched rules, road facts and cost components in the trace.
    #[arg(long)]
    explain: bool,
    /// Include turn-by-turn steps, intersections and lane guidance.
    #[arg(long)]
    steps: bool,
    /// Choose a lane or strip for every traversal and return the route drawn in it.
    #[arg(long)]
    lanes: bool,
    #[command(flatten)]
    live: LiveFlags,
    /// Write JSON to a file. Defaults to stdout.
    #[arg(short, long)]
    output: Option<PathBuf>,
}

fn parse_point(raw: &str) -> Result<[f64; 2]> {
    let (a, b) = raw.split_once(',').context("expected longitude,latitude")?;
    Ok([a.parse()?, b.parse()?])
}

// Mirrors the boolean fields of the schema 1 request.
#[allow(clippy::struct_excessive_bools)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema: u32,
    mode: Mode,
    locations: [[f64; 2]; 2],
    radius_m: Option<f64>,
    profile: Option<Profile>,
    #[serde(default)]
    context: TripContext,
    #[serde(default)]
    explain: bool,
    #[serde(default)]
    connected: bool,
    #[serde(default)]
    steps: bool,
    #[serde(default)]
    lanes: bool,
}

pub(super) fn coordinate([lon, lat]: [f64; 2]) -> Result<Coord> {
    ensure!(
        (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat),
        "invalid longitude,latitude"
    );
    Ok(Coord::from_degrees(lat, lon))
}

#[derive(Serialize)]
struct Response<'a> {
    schema: u32,
    mode: Mode,
    connected: bool,
    source_sha256: String,
    graph_format: u32,
    time_model: &'static str,
    context: &'a TripContext,
    coverage: &'a Coverage,
    profile_sha256: String,
    diagnostics: &'a Diagnostics,
    distance_mm: u64,
    duration_ms: u64,
    weight: u64,
    geometry: LineString<'a>,
    snaps: Option<[Snap; 2]>,
    trace: &'a [Traversal],
    #[serde(skip_serializing_if = "Option::is_none")]
    legs: Option<[Leg; 1]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lanes: Option<Lanes<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<Report>,
    settled: usize,
}

#[derive(Serialize)]
struct Lanes<'a> {
    geometry: LineString<'a>,
    changes: usize,
    conflicts: usize,
    traversals: &'a [LaneChoice],
}

#[derive(Serialize)]
struct Leg {
    distance_mm: u64,
    duration_ms: u64,
    steps: Vec<Step>,
}

#[derive(Serialize)]
struct LineString<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    coordinates: &'a [[f64; 2]],
}

pub(super) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    const LIMIT: u64 = 1 << 20;
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "JSON input exceeds 1 MiB");
    Ok(serde_json::from_slice(&bytes)?)
}

fn request(args: &RouteArgs) -> Result<Request> {
    if let Some(path) = &args.request {
        return read_json(path);
    }
    let profile: Option<Profile> = args.profile.as_deref().map(read_json).transpose()?;
    let mode = match args.mode.as_deref() {
        Some("bike") => Mode::Bike,
        Some("walk") => Mode::Walk,
        Some("car") => Mode::Car,
        _ => profile.as_ref().map_or(Mode::Car, |p| p.base),
    };
    Ok(Request {
        schema: 1,
        mode,
        profile,
        locations: [
            args.from.context("missing origin")?,
            args.to.context("missing destination")?,
        ],
        radius_m: args.radius_m,
        connected: args.connected,
        context: args
            .context
            .as_deref()
            .map(read_json)
            .transpose()?
            .unwrap_or_default(),
        explain: args.explain,
        steps: args.steps,
        lanes: args.lanes,
    })
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Failure {
    GraphError,
    SearchError,
    OutputError,
    InvalidRequest,
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::GraphError => "opening graph",
            Self::SearchError => "finding route",
            Self::OutputError => "writing output",
            Self::InvalidRequest => "invalid request",
        })
    }
}

pub(super) fn run(args: &RouteArgs) -> Result<()> {
    report(route(args))
}

/// Print a schema 1 error to stdout for a failed command, then return the failure.
pub(super) fn report(result: Result<()>) -> Result<()> {
    if let Err(e) = &result {
        let code = if let Some(error) = e.downcast_ref::<RouteError>() {
            json!(error)
        } else {
            json!(
                e.downcast_ref::<Failure>()
                    .unwrap_or(&Failure::InvalidRequest)
            )
        };
        write_json(
            io::stdout().lock(),
            &json!({"schema":1,"error":{"code":code,"message":format!("{e:#}")}}),
        )?;
    }
    result
}

fn route(args: &RouteArgs) -> Result<()> {
    let request = request(args)?;
    ensure!(request.schema == 1, "unsupported request schema");
    let profile = request
        .profile
        .unwrap_or_else(|| Profile::new(request.mode));
    ensure!(profile.base == request.mode, "profile base must match mode");
    let [a, b] = request.locations;
    let (from, to) = (coordinate(a)?, coordinate(b)?);
    let radius = request.radius_m.unwrap_or(100.);
    ensure!(radius.is_finite() && radius >= 0., "invalid snap radius");
    let graph = Graph::open(&args.graph).context(Failure::GraphError)?;
    let policy = graph.policy(&profile, &request.context)?;
    let (policy, live) = args.live.attach(&graph, policy, &request.context)?;
    let result = policy
        .route(
            from,
            to,
            radius,
            request.connected,
            args.explain || request.explain,
        )
        .context(Failure::SearchError)?;
    let lane_path: Option<LanePath> = request.lanes.then(|| policy.lane_path(&result));
    let response = Response {
        lanes: lane_path.as_ref().map(|p| Lanes {
            geometry: LineString {
                kind: "LineString",
                coordinates: &p.geometry,
            },
            changes: p.changes,
            conflicts: p.conflicts,
            traversals: &p.traversals,
        }),
        graph_format: graph.format_version(),
        time_model: "snapshot",
        context: &request.context,
        profile_sha256: profile.digest(),
        coverage: policy.coverage(),
        schema: 1,
        mode: result.mode,
        connected: request.connected,
        source_sha256: graph.source_sha256(),
        diagnostics: graph.diagnostics(),
        distance_mm: result.distance_mm,
        duration_ms: result.duration_ms,
        weight: result.weight,
        geometry: LineString {
            kind: "LineString",
            coordinates: &result.geometry,
        },
        snaps: result.snaps,
        trace: &result.trace,
        legs: request.steps.then(|| {
            [Leg {
                distance_mm: result.distance_mm,
                duration_ms: result.duration_ms,
                steps: policy.directions(&result),
            }]
        }),
        live,
        settled: result.settled,
    };
    publish(args, &response).context(Failure::OutputError)
}

fn publish(args: &RouteArgs, response: &Response<'_>) -> Result<()> {
    if let Some(output) = &args.output {
        protect(&args.graph, output)?;
        for path in [&args.request, &args.profile, &args.context]
            .into_iter()
            .flatten()
        {
            protect(path, output)?;
        }
        let mut file = tempfile::NamedTempFile::new_in(parent(output))?;
        write_json(&mut file, response)?;
        file.persist(output)?;
        Ok(())
    } else {
        write_json(io::stdout().lock(), response)
    }
}
