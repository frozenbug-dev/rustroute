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
use reroute_route_core::{
    Cancel, Coord, Coverage, Diagnostics, Graph, Heading, Mode, Profile, Route, RouteError, Snap,
    SpeedLimit, Traversal, TripContext,
    guidance::Step,
    lanes::{LaneChoice, LanePath},
    live::{Live, Report},
    predict::PredictionReport,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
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
    #[arg(long, conflicts_with_all = ["from", "to", "via", "mode", "radius_m", "heading_deg", "connected", "profile", "context", "steps", "lanes", "depart_at", "horizon_min"])]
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
    /// Pass through this point between origin and destination. Repeat for more, in order.
    /// The router prefers to continue in the direction of arrival.
    #[arg(long, value_name = "LON,LAT", value_parser = parse_point, allow_hyphen_values = true)]
    via: Vec<[f64; 2]>,
    #[arg(long, value_parser = ["car", "bike", "walk"])]
    mode: Option<String>,
    /// Maximum distance from each point to the network. Defaults to 100 m.
    #[arg(long)]
    radius_m: Option<f64>,
    /// Direction of travel at the origin only, in degrees clockwise from true north (0 to <360).
    #[arg(long, visible_alias = "heading", allow_negative_numbers = true)]
    heading_deg: Option<f64>,
    /// Snap all points to a single weakly connected component.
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
    /// Search algorithm. A* falls back to Dijkstra for discounted snapshot weights.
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

/// Most points one route request may visit, origin and destination included.
const MAX_LOCATIONS: usize = 25;

/// A schema 1 route request from an origin through optional via points to a destination.
// Mirrors the boolean fields of the schema 1 request.
#[allow(clippy::struct_excessive_bools)]
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = RouteRequest)]
pub(super) struct Request {
    /// Always 1.
    schema: u32,
    mode: Mode,
    /// Supply 2 to 25 WGS84 `[longitude, latitude]` points in order. At each via point the
    /// router prefers to continue in the direction of arrival, preserving turn and access
    /// restrictions. The route reports one leg per pair.
    #[schema(min_items = 2, max_items = 25)]
    locations: Vec<[f64; 2]>,
    /// How far a point may be snapped to the network, in metres. Defaults to 100.
    radius_m: Option<f64>,
    /// Direction of travel at the origin only, in degrees clockwise from true north.
    /// Prefer nearby roads that allow this direction and avoid starting against it.
    /// If there is no route, retry without the heading.
    #[schema(minimum = 0, exclusive_maximum = 360)]
    heading_deg: Option<f64>,
    /// Custom routing rules. Its `base` must equal `mode`.
    profile: Option<Profile>,
    #[serde(default)]
    context: TripContext,
    /// Add the rules that applied to every traversal.
    #[serde(default)]
    explain: bool,
    /// Snap all points to a single weakly connected component.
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

impl Request {
    fn snap_inputs(&self) -> Result<(Vec<Coord>, f64, Option<Heading>)> {
        ensure!(
            (2..=MAX_LOCATIONS).contains(&self.locations.len()),
            "locations must hold 2 to {MAX_LOCATIONS} points"
        );
        let points = self
            .locations
            .iter()
            .map(|&p| coordinate(p))
            .collect::<Result<Vec<_>>>()?;
        let radius = self.radius_m.unwrap_or(100.);
        ensure!(radius.is_finite() && radius >= 0., "invalid snap radius");
        let heading = self
            .heading_deg
            .map(|deg| Heading::from_degrees(deg).context("heading_deg must be in [0, 360)"))
            .transpose()?;
        Ok((points, radius, heading))
    }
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
    /// Where each location was snapped, in request order.
    snaps: Option<Vec<Snap>>,
    trace: &'a [Traversal],
    /// Posted limits along `geometry`, for a car only. Stretches without a known limit are
    /// left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    speed_limits: Option<Vec<SpeedLimit>>,
    /// One per pair of consecutive locations, each from its departure to its arrival.
    #[serde(skip_serializing_if = "Option::is_none")]
    legs: Option<Vec<Leg>>,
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

/// Turn-by-turn steps for one leg of the route. Geometry indices count in the whole route.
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
        locations: std::iter::once(args.from.context("missing origin")?)
            .chain(args.via.iter().copied())
            .chain([args.to.context("missing destination")?])
            .collect(),
        radius_m: args.radius_m,
        heading_deg: args.heading_deg,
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
    answer(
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
        |response| publish(args, response).context(Failure::OutputError),
    )
}

/// Per-call settings that are not part of the schema 1 request.
pub(super) struct Options {
    pub explain: bool,
    pub astar: bool,
    pub cancel: Cancel,
    pub sources: Sources,
}

/// Encode while the response can still borrow the route, policy and request. The CLI writes
/// directly to its output and the server fills the HTTP body on the search worker.
pub(super) fn answer<T>(
    graph: &Graph,
    mut request: Request,
    live: Option<Arc<Live>>,
    options: &Options,
    cached: Option<&Prebuilt>,
    encode: impl FnOnce(&Response<'_>) -> Result<T>,
) -> Result<T> {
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
    let mode = request.mode;
    let profile = request.profile.take().unwrap_or_else(|| Profile::new(mode));
    ensure!(profile.base == request.mode, "profile base must match mode");
    let (points, radius, heading) = request.snap_inputs()?;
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
    let legs = policy
        .route_through_with_heading(
            &points,
            radius,
            request.connected,
            options.explain || request.explain,
            heading,
            &options.cancel,
        )
        .context(Failure::SearchError)?
        .into_iter()
        .map(|route| {
            let steps = request.steps.then(|| policy.directions(&route));
            Routed {
                lanes: request
                    .lanes
                    .then(|| policy.lane_path_with_steps(&route, steps.as_deref())),
                steps,
                speed_limits: policy.speed_limits(&route),
                route,
            }
        })
        .collect();
    let joined = join(legs);
    let response = Response {
        lanes: joined.lanes.as_ref().map(|p| Lanes {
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
                .checked_add(jiff::SignedDuration::from_millis(joined.duration_ms as i64))
                .ok()
                .map(|t| t.to_string())
        }),
        context: &request.context,
        profile_sha256: profile.digest(),
        coverage: policy.coverage(),
        schema: 1,
        mode: request.mode,
        connected: request.connected,
        source_sha256: graph.source_sha256(),
        diagnostics: graph.diagnostics(),
        distance_mm: joined.distance_mm,
        duration_ms: joined.duration_ms,
        weight: joined.weight,
        geometry: LineString {
            kind: "LineString",
            coordinates: &joined.geometry,
        },
        snaps: joined.snaps,
        trace: &joined.trace,
        speed_limits: joined.speed_limits,
        legs: joined.legs,
        live: report,
        settled: joined.settled,
    };
    encode(&response)
}

/// One leg as routed, with its lanes and steps when asked for and a car's speed limits.
struct Routed {
    route: Route,
    lanes: Option<LanePath>,
    steps: Option<Vec<Step>>,
    speed_limits: Option<Vec<SpeedLimit>>,
}

/// The legs of a route put end to end.
struct Joined {
    distance_mm: u64,
    duration_ms: u64,
    weight: u64,
    settled: usize,
    geometry: Vec<[f64; 2]>,
    trace: Vec<Traversal>,
    speed_limits: Option<Vec<SpeedLimit>>,
    snaps: Option<Vec<Snap>>,
    lanes: Option<LanePath>,
    legs: Option<Vec<Leg>>,
}

/// Joins legs into one route. A leg starts where the previous one ended, so that shared point is
/// kept once, and each leg's geometry indices move to count in the joined geometry.
fn join(legs: Vec<Routed>) -> Joined {
    let stationary = legs.iter().all(|l| l.route.trace.is_empty());
    let mut out = Joined {
        distance_mm: 0,
        duration_ms: 0,
        weight: 0,
        settled: 0,
        geometry: Vec::new(),
        trace: Vec::new(),
        speed_limits: None,
        snaps: Some(Vec::with_capacity(legs.len() + 1)),
        lanes: None,
        legs: None,
    };
    for (i, leg) in legs.into_iter().enumerate() {
        let route = leg.route;
        let skip = usize::from(
            out.geometry.last().is_some() && out.geometry.last() == route.geometry.first(),
        );
        let offset = out.geometry.len() - skip;
        out.geometry
            .extend_from_slice(&route.geometry[skip.min(route.geometry.len())..]);
        out.trace.extend(route.trace);
        if let Some(limits) = leg.speed_limits {
            let all = out.speed_limits.get_or_insert_with(Vec::new);
            for mut limit in limits {
                limit.geometry_range = limit.geometry_range.map(|g| g + offset);
                limit.append_to(all);
            }
        }
        out.distance_mm += route.distance_mm;
        out.duration_ms += route.duration_ms;
        out.weight += route.weight;
        out.settled += route.settled;
        out.snaps = match (out.snaps.take(), route.snaps) {
            (Some(mut all), Some([a, b])) => {
                if i == 0 {
                    all.push(a);
                }
                all.push(b);
                Some(all)
            }
            _ => None,
        };
        // A repeated waypoint has no lane and must not pull the offset line
        // back to the road centre.
        if let Some(lanes) = leg.lanes
            && (!lanes.traversals.is_empty() || (stationary && i == 0))
        {
            let all = out.lanes.get_or_insert_with(|| LanePath {
                traversals: Vec::new(),
                geometry: Vec::new(),
                changes: 0,
                conflicts: 0,
            });
            let skip = usize::from(
                all.geometry.last().is_some() && all.geometry.last() == lanes.geometry.first(),
            );
            all.geometry
                .extend_from_slice(&lanes.geometry[skip.min(lanes.geometry.len())..]);
            all.traversals.extend(lanes.traversals);
            all.changes += lanes.changes;
            all.conflicts += lanes.conflicts;
        }
        if let Some(mut steps) = leg.steps {
            for step in &mut steps {
                step.geometry_range = step.geometry_range.map(|g| g + offset);
                for x in &mut step.intersections {
                    x.geometry_index += offset;
                }
            }
            out.legs.get_or_insert_with(Vec::new).push(Leg {
                distance_mm: route.distance_mm,
                duration_ms: route.duration_ms,
                steps,
            });
        }
    }
    out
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
