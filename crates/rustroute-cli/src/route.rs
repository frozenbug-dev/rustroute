//! Schema 1 file and flag interfaces share validation and response handling.
use super::{
    live::LiveFlags,
    parent,
    predict::{Sources, TypicalFlag, own_policy, prepare, time_model},
    protect,
    serve::Prebuilt,
    write_json,
};
use anyhow::{Context, Result, ensure};
use clap::Args;
use rustroute_core::{
    Cancel, Coord, Coverage, Diagnostics, Graph, Mode, Profile, RouteError, Snap, Traversal,
    TripContext,
    guidance::Step,
    lanes::{LaneChoice, LanePath},
    live::{Live, Report},
    predict::PredictionReport,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};
use utoipa::ToSchema;

// Independent CLI switches, one per optional response section.
#[allow(clippy::struct_excessive_bools)]
#[derive(Args)]
pub(super) struct RouteArgs {
    graph: PathBuf,
    /// Read a schema 1 trip in JSON.
    #[arg(long, conflicts_with_all = ["from", "to", "mode", "radius_m", "connected", "profile", "context", "steps", "lanes", "depart_at", "horizon_min"])]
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
    /// Find the earliest arrival when leaving at this RFC3339 instant, with typical speeds and
    /// live observations evaluated when each road is reached.
    #[arg(long)]
    depart_at: Option<String>,
    /// How far ahead live observations count for a departure-time route. Defaults to 60.
    #[arg(long, requires = "depart_at")]
    horizon_min: Option<u32>,
    #[command(flatten)]
    typical: TypicalFlag,
    /// Search algorithm. A* returns the same costs as Dijkstra and settles fewer states.
    #[arg(long, value_parser = ["astar", "dijkstra"], default_value = "astar")]
    search: String,
    /// Write JSON to a file. Defaults to stdout.
    #[arg(short, long)]
    output: Option<PathBuf>,
}

fn parse_point(raw: &str) -> Result<[f64; 2]> {
    let (a, b) = raw.split_once(',').context("expected longitude,latitude")?;
    Ok([a.parse()?, b.parse()?])
}

/// A schema 1 route request between two points.
// Mirrors the boolean fields of the schema 1 request.
#[allow(clippy::struct_excessive_bools)]
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = RouteRequest)]
pub(super) struct Request {
    /// Always 1.
    schema: u32,
    mode: Mode,
    /// Origin and destination as `[longitude, latitude]` in WGS84 degrees.
    locations: [[f64; 2]; 2],
    /// How far a point may be snapped to the network, in metres. Defaults to 100.
    radius_m: Option<f64>,
    /// Custom routing rules. Its `base` must equal `mode`.
    profile: Option<Profile>,
    #[serde(default)]
    context: TripContext,
    /// Add the rules that applied to every traversal.
    #[serde(default)]
    explain: bool,
    /// Snap only to arcs in the network's largest connected part.
    #[serde(default)]
    connected: bool,
    /// Add a leg with turn-by-turn steps, intersections and lane guidance.
    #[serde(default)]
    steps: bool,
    /// Choose a lane or strip per traversal and return the route drawn in it.
    #[serde(default)]
    lanes: bool,
    /// RFC3339 departure for a time-dependent earliest-arrival route.
    depart_at: Option<String>,
    /// Minutes after `depart_at` that live observations still apply.
    horizon_min: Option<u32>,
}

pub(super) fn coordinate([lon, lat]: [f64; 2]) -> Result<Coord> {
    ensure!(
        (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat),
        "invalid longitude,latitude"
    );
    Ok(Coord::from_degrees(lat, lon))
}

/// The answer to a route request.
#[derive(Serialize, ToSchema)]
#[schema(as = RouteResponse)]
pub(super) struct Response<'a> {
    schema: u32,
    mode: Mode,
    connected: bool,
    source_sha256: String,
    graph_format: u32,
    time_model: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    prediction: Option<&'a PredictionReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arrive_at: Option<String>,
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

/// The lane chosen on every traversal and the route drawn in those lanes.
#[derive(Serialize, ToSchema)]
#[schema(as = RouteLanes)]
struct Lanes<'a> {
    geometry: LineString<'a>,
    changes: usize,
    conflicts: usize,
    traversals: &'a [LaneChoice],
}

/// Turn-by-turn steps for the route.
#[derive(Serialize, ToSchema)]
#[schema(as = RouteLeg)]
struct Leg {
    distance_mm: u64,
    duration_ms: u64,
    steps: Vec<Step>,
}

/// A `GeoJSON` `LineString` of `[longitude, latitude]` positions.
#[derive(Serialize, ToSchema)]
struct LineString<'a> {
    /// Always `LineString`.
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
        depart_at: args.depart_at.clone(),
        horizon_min: args.horizon_min,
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
    let graph = Graph::open(&args.graph).context(Failure::GraphError)?;
    // A departure-time route reads the live store as a timeline instead of one snapshot.
    let timed = request.depart_at.is_some();
    ensure!(
        !(timed && args.live.live_at.is_some()),
        "--live-at does not apply to departure-time routes"
    );
    let live = if timed {
        None
    } else {
        args.live.pinned(&graph, &request.context)?
    };
    let sources = Sources {
        typical: args.typical.load()?,
        store: args.live.live.clone(),
        revision: args.live.live_revision,
    };
    let explain = args.explain || request.explain;
    let response = answer(
        &graph,
        request,
        live,
        &Options {
            explain,
            astar: args.search == "astar",
            cancel: Cancel::default(),
            sources,
        },
        None,
    )?;
    publish(args, &response).context(Failure::OutputError)
}

/// Per-call settings that are not part of the schema 1 request.
pub(super) struct Options {
    pub explain: bool,
    pub astar: bool,
    pub cancel: Cancel,
    pub sources: Sources,
}

/// Answer one schema 1 route request against an open graph. Shared by the CLI and server.
pub(super) fn answer(
    graph: &Graph,
    mut request: Request,
    live: Option<Arc<Live>>,
    options: &Options,
    cached: Option<&Prebuilt>,
) -> Result<Value> {
    ensure!(request.schema == 1, "unsupported request schema");
    let builtin = request.profile.is_none()
        && request.context == TripContext::default()
        && request.depart_at.is_none();
    let prediction = prepare(
        graph,
        request.mode,
        (request.depart_at.as_deref(), request.horizon_min),
        &mut request.context,
        &options.sources,
    )?;
    let profile = request
        .profile
        .unwrap_or_else(|| Profile::new(request.mode));
    ensure!(profile.base == request.mode, "profile base must match mode");
    let [a, b] = request.locations;
    let (from, to) = (coordinate(a)?, coordinate(b)?);
    let radius = request.radius_m.unwrap_or(100.);
    ensure!(radius.is_finite() && radius >= 0., "invalid snap radius");
    // A prebuilt policy serves requests with the built-in profile and default context.
    let owned;
    let policy = match cached {
        Some(p) if builtin && options.astar => p.get(request.mode),
        _ => {
            owned = own_policy(graph, &profile, &request.context, prediction.as_ref(), live)?
                .with_acceleration(options.astar);
            &owned
        }
    };
    let report = policy.live().map(|l| l.report().clone());
    let result = policy
        .route_until(
            from,
            to,
            radius,
            request.connected,
            options.explain || request.explain,
            &options.cancel,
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
        time_model: time_model(prediction.as_ref()),
        prediction: prediction.as_ref().map(|p| p.report()),
        arrive_at: prediction.as_ref().and_then(|p| {
            p.depart()
                .checked_add(jiff::SignedDuration::from_millis(result.duration_ms as i64))
                .ok()
                .map(|t| t.to_string())
        }),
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
        live: report,
        settled: result.settled,
    };
    Ok(serde_json::to_value(&response)?)
}

fn publish(args: &RouteArgs, response: &Value) -> Result<()> {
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
