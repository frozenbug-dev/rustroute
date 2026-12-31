//! Schema 1 stop matrices and evaluated or base graph exports.
use super::{
    live::LiveFlags,
    parent,
    predict::{Sources, TypicalFlag, own_policy, prepare, time_model},
    protect,
    route::{Failure, coordinate, read_json, report},
    serve::Prebuilt,
    write_json,
};
use anyhow::{Context, Result, ensure};
use clap::{Args, ValueEnum};
use reroute_route_core::{
    Cancel, CellStatus, Graph, Mode, Profile, Snap, TripContext,
    live::{Live, Report},
    predict::PredictionReport,
};
use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf, sync::Arc};
use utoipa::ToSchema;

/// Dense matrices beyond this many cells should be split into row blocks by the caller.
const MAX_CELLS: usize = 4_000_000;

#[derive(Args)]
pub(super) struct MatrixArgs {
    graph: PathBuf,
    /// Read a schema 1 matrix request in JSON.
    #[arg(long)]
    request: PathBuf,
    #[command(flatten)]
    live: LiveFlags,
    #[command(flatten)]
    typical: TypicalFlag,
    /// Write JSON to a file. Defaults to stdout.
    #[arg(short, long)]
    output: Option<PathBuf>,
}

/// A stop: an identifier echoed in the response and a `[longitude, latitude]` position.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = MatrixStop)]
struct Stop {
    id: String,
    location: [f64; 2],
}

/// `reset_at_service` allows each source to depart in any legal direction without turn history.
/// `continue_on_arrival` prefers to keep going in the direction a route enters each source
/// from the previous distinct stop in `stops`. Consecutive stops at the same snapped position
/// share an approach. The first stop has no incoming direction. Selecting or reordering rows
/// and columns leaves the approach unchanged. Cell costs exclude the incoming leg.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum StopBehavior {
    ResetAtService,
    ContinueOnArrival,
}

/// A schema 1 matrix request: costs from every source to every destination.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = MatrixRequest)]
pub(super) struct Request {
    /// Always 1.
    schema: u32,
    mode: Mode,
    stops: Vec<Stop>,
    /// Indices into `stops`. Defaults to all stops.
    sources: Option<Vec<usize>>,
    /// Indices into `stops`. Defaults to all stops.
    destinations: Option<Vec<usize>>,
    /// How far a stop may be snapped to the network, in metres. Defaults to 100.
    radius_m: Option<f64>,
    profile: Option<Profile>,
    #[serde(default)]
    context: TripContext,
    stop_behavior: StopBehavior,
    /// Every source leaves at this RFC3339 instant; cells are earliest arrivals.
    depart_at: Option<String>,
    horizon_min: Option<u32>,
}

impl Request {
    fn ids(&self, indices: &[usize]) -> Vec<&str> {
        indices.iter().map(|&i| self.stops[i].id.as_str()).collect()
    }
}

/// A stop and where it was snapped, or null when it could not be.
#[derive(Serialize, ToSchema)]
#[schema(as = MatrixStopSnap)]
struct StopOut<'a> {
    id: &'a str,
    snap: Option<Snap>,
}

/// The answer to a matrix request. Every table has one row per source and one column per
/// destination; a null cell has no path (see `status`).
#[derive(Serialize, ToSchema)]
#[schema(as = MatrixResponse)]
pub(super) struct Response<'a> {
    schema: u32,
    mode: Mode,
    objective: &'static str,
    stop_behavior: StopBehavior,
    snapshot: Snapshot,
    stops: Vec<StopOut<'a>>,
    sources: Vec<&'a str>,
    destinations: Vec<&'a str>,
    weight: Vec<Vec<Option<u64>>>,
    duration_ms: Vec<Vec<Option<u64>>>,
    distance_mm: Vec<Vec<Option<u64>>>,
    status: Vec<Vec<CellStatus>>,
}

/// What the matrix was computed against.
#[derive(Serialize, ToSchema)]
#[schema(as = MatrixSnapshot)]
struct Snapshot {
    source_sha256: String,
    graph_format: u32,
    profile_sha256: String,
    time_model: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prediction: Option<PredictionReport>,
}

pub(super) fn run(args: &MatrixArgs) -> Result<()> {
    report(matrix(args))
}

fn matrix(args: &MatrixArgs) -> Result<()> {
    let request: Request = read_json(&args.request)?;
    let graph = Graph::open(&args.graph).context(Failure::GraphError)?;
    let timed = request.depart_at.is_some();
    ensure!(
        !(timed && args.live.live_at.is_some()),
        "--live-at does not apply to departure-time matrices"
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
    let response = answer(&graph, request, live, &Cancel::default(), None, &sources)?;
    (|| {
        if let Some(output) = &args.output {
            protect(&args.graph, output)?;
            protect(&args.request, output)?;
            let mut file = tempfile::NamedTempFile::new_in(parent(output))?;
            write_json(&mut file, &response)?;
            file.persist(output)?;
            Ok(())
        } else {
            write_json(io::stdout().lock(), &response)
        }
    })()
    .context(Failure::OutputError)
}

/// Answer one schema 1 matrix request against an open graph. Shared by the CLI and server.
pub(super) fn answer(
    graph: &Graph,
    mut request: Request,
    live: Option<Arc<Live>>,
    cancel: &Cancel,
    cached: Option<&Prebuilt>,
    timing: &Sources,
) -> Result<serde_json::Value> {
    ensure!(request.schema == 1, "unsupported request schema");
    ensure!(!request.stops.is_empty(), "at least one stop is required");
    let all: Vec<usize> = (0..request.stops.len()).collect();
    let sources = request.sources.clone().unwrap_or_else(|| all.clone());
    let destinations = request.destinations.clone().unwrap_or(all);
    ensure!(
        sources
            .iter()
            .chain(&destinations)
            .all(|&i| i < request.stops.len()),
        "stop index out of range"
    );
    ensure!(
        sources.len().saturating_mul(destinations.len()) <= MAX_CELLS,
        "matrix exceeds {MAX_CELLS} cells; request row blocks"
    );
    let coords = request
        .stops
        .iter()
        .map(|s| coordinate(s.location))
        .collect::<Result<Vec<_>>>()?;
    let builtin = request.profile.is_none()
        && request.context == TripContext::default()
        && request.depart_at.is_none();
    let prediction = prepare(
        graph,
        request.mode,
        (request.depart_at.as_deref(), request.horizon_min),
        &mut request.context,
        timing,
    )?;
    let profile = request
        .profile
        .take()
        .unwrap_or_else(|| Profile::new(request.mode));
    ensure!(profile.base == request.mode, "profile base must match mode");
    let radius = request.radius_m.unwrap_or(100.);
    ensure!(radius.is_finite() && radius >= 0., "invalid snap radius");
    let owned;
    let policy = match cached {
        Some(p) if builtin => p.get(request.mode),
        _ => {
            owned = own_policy(graph, &profile, &request.context, prediction.as_ref(), live)?;
            &owned
        }
    };
    let live_report = policy.live().map(|l| l.report().clone());
    let m = match request.stop_behavior {
        StopBehavior::ResetAtService => {
            policy.matrix_until(&coords, &sources, &destinations, radius, cancel)
        }
        StopBehavior::ContinueOnArrival => {
            policy.matrix_continuing_until(&coords, &sources, &destinations, radius, cancel)
        }
    }
    .context(Failure::SearchError)?;
    let pick = |f: fn(&reroute_route_core::Cost) -> u64| {
        m.cells
            .iter()
            .map(|row| row.iter().map(|c| c.cost.as_ref().map(f)).collect())
            .collect()
    };
    let response = Response {
        schema: 1,
        mode: request.mode,
        objective: if prediction.is_some() {
            "arrival"
        } else {
            "weight"
        },
        stop_behavior: request.stop_behavior,
        snapshot: Snapshot {
            source_sha256: graph.source_sha256(),
            graph_format: graph.format_version(),
            profile_sha256: profile.digest(),
            time_model: time_model(prediction.as_ref()),
            live: live_report,
            prediction: prediction.as_ref().map(|p| p.report().clone()),
        },
        stops: request
            .stops
            .iter()
            .zip(&m.snaps)
            .map(|(s, &snap)| StopOut { id: &s.id, snap })
            .collect(),
        sources: request.ids(&sources),
        destinations: request.ids(&destinations),
        weight: pick(|c| c.weight),
        duration_ms: pick(|c| c.ms),
        distance_mm: pick(|c| c.mm),
        status: m
            .cells
            .iter()
            .map(|row| row.iter().map(|c| c.status).collect())
            .collect(),
    };
    Ok(serde_json::to_value(&response)?)
}

#[derive(Clone, Copy, ValueEnum)]
pub(super) enum View {
    /// Topology, attributes and restriction sequences, without evaluating a policy.
    Base,
    /// Legal states and transitions for one mode, profile and context.
    Evaluated,
}

#[derive(Args)]
pub(super) struct ExportArgs {
    graph: PathBuf,
    #[arg(long, value_enum)]
    view: View,
    /// Mode for the evaluated view. Defaults to the profile base, else car.
    #[arg(long, value_parser = ["car", "bike", "walk"])]
    mode: Option<String>,
    /// Schema 1 routing profile for the evaluated view.
    #[arg(long)]
    profile: Option<PathBuf>,
    /// Trip context for the evaluated view.
    #[arg(long)]
    context: Option<PathBuf>,
    #[command(flatten)]
    live: LiveFlags,
    /// Output directory. It is replaced atomically.
    #[arg(short, long)]
    output: PathBuf,
}

pub(super) fn export(args: &ExportArgs) -> Result<()> {
    protect(&args.graph, &args.output)?;
    let graph = Graph::open(&args.graph)?;
    match args.view {
        View::Base => {
            ensure!(
                args.mode.is_none()
                    && args.profile.is_none()
                    && args.context.is_none()
                    && args.live.live.is_none(),
                "--mode, --profile, --context and --live apply to the evaluated view"
            );
            graph.export_base(&args.output)?;
        }
        View::Evaluated => {
            let profile: Option<Profile> = args.profile.as_deref().map(read_json).transpose()?;
            let mode = match args.mode.as_deref() {
                Some("bike") => Mode::Bike,
                Some("walk") => Mode::Walk,
                Some("car") => Mode::Car,
                _ => profile.as_ref().map_or(Mode::Car, |p| p.base),
            };
            let profile = profile.unwrap_or_else(|| Profile::new(mode));
            ensure!(profile.base == mode, "profile base must match mode");
            let context: TripContext = args
                .context
                .as_deref()
                .map(read_json)
                .transpose()?
                .unwrap_or_default();
            let policy = graph.policy(&profile, &context)?;
            let (policy, _) = args.live.attach(&graph, policy, &context)?;
            policy.export_evaluated(&args.output, &profile, &context)?;
        }
    }
    let manifest = std::fs::read_to_string(args.output.join("manifest.json"))?;
    let tables: serde_json::Value = serde_json::from_str(&manifest)?;
    write_json(io::stdout().lock(), &tables["tables"])
}
