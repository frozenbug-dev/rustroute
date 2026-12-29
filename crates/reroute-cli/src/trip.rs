//! Schema 1 combined trips: a vehicle leg, one transfer, a second leg.
use super::{
    live::LiveFlags,
    parent, protect,
    route::{Failure, coordinate, read_json, report},
    write_json,
};
use anyhow::{Context, Result, ensure};
use clap::Args;
use reroute_route_core::{
    Cancel, Cost, Graph, Mode, Policy, Profile, Route, SpeedLimit, TripContext,
    guidance::Step,
    lanes::LanePath,
    live::{Live, Report},
    trip::{Candidate, TransferPoint, combined},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, io, path::PathBuf, sync::Arc};
use utoipa::ToSchema;

#[derive(Args)]
pub(super) struct TripArgs {
    graph: PathBuf,
    /// Read a schema 1 trip request in JSON.
    #[arg(long)]
    request: PathBuf,
    #[command(flatten)]
    live: LiveFlags,
    /// Write JSON to a file. Defaults to stdout.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Also write the legs and transfer points as a `GeoJSON` `FeatureCollection`.
    #[arg(long)]
    geojson: Option<PathBuf>,
}

/// A place where the vehicle can be left.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = TripTransfer)]
struct Transfer {
    /// Identifier echoed in the response.
    id: String,
    location: [f64; 2],
    /// Time to park and leave the vehicle.
    #[serde(default)]
    park_s: f64,
    /// Price in the same currency as `value_of_time_per_hour`.
    #[serde(default)]
    fee: f64,
    #[serde(default = "yes")]
    available: bool,
}

fn yes() -> bool {
    true
}

/// A schema 1 combined trip: ride or drive to a transfer point, leave the vehicle, continue
/// in the second mode.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = TripRequest)]
pub(super) struct Request {
    schema: u32,
    from: [f64; 2],
    to: [f64; 2],
    /// The vehicle mode, then the mode after the transfer.
    modes: [Mode; 2],
    transfers: Vec<Transfer>,
    #[serde(default)]
    value_of_time_per_hour: Option<f64>,
    #[serde(default)]
    max_second_leg_m: Option<f64>,
    radius_m: Option<f64>,
    #[serde(default)]
    profiles: Option<[Profile; 2]>,
    #[serde(default)]
    context: TripContext,
    #[serde(default)]
    steps: bool,
    #[serde(default)]
    lanes: bool,
}

#[derive(Serialize, ToSchema)]
#[schema(as = TripLeg)]
struct Leg<'a> {
    mode: Mode,
    weight: u64,
    duration_ms: u64,
    distance_mm: u64,
    /// `GeoJSON` `LineString` of the leg.
    #[schema(value_type = Object)]
    geometry: Value,
    trace: &'a [reroute_route_core::Traversal],
    /// Posted limits along `geometry`, on a car leg only.
    #[serde(skip_serializing_if = "Option::is_none")]
    speed_limits: Option<Vec<SpeedLimit>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    steps: Option<Vec<Step>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lanes: Option<LanePath>,
}

/// The answer to a trip request.
#[derive(Serialize, ToSchema)]
#[schema(as = TripResponse)]
pub(super) struct Response<'a> {
    schema: u32,
    modes: [Mode; 2],
    source_sha256: String,
    time_model: &'static str,
    /// Cost of the whole trip, both legs and the transfer.
    total: Cost,
    transfer: TransferOut<'a>,
    vehicle: Vehicle<'a>,
    /// Every transfer point with its priced cost or the reason it was not usable.
    candidates: &'a [Candidate],
    legs: [Leg<'a>; 2],
    live: Option<Report>,
}

/// The chosen transfer point.
#[derive(Serialize, ToSchema)]
#[schema(as = TripTransferChosen)]
struct TransferOut<'a> {
    id: &'a str,
    location: [f64; 2],
    park_s: f64,
    fee: f64,
}

/// Where the vehicle is left: this trip does not return for it.
#[derive(Serialize, ToSchema)]
#[schema(as = TripVehicle)]
struct Vehicle<'a> {
    mode: Mode,
    left_at: &'a str,
}

pub(super) fn run(args: &TripArgs) -> Result<()> {
    report(trip(args))
}

fn trip(args: &TripArgs) -> Result<()> {
    let request: Request = read_json(&args.request)?;
    let graph = Graph::open(&args.graph).context(Failure::GraphError)?;
    let live = args.live.pinned(&graph, &request.context)?;
    let (response, plan) = answer(&graph, request, live.as_ref(), &Cancel::default())?;
    if let Some(path) = &args.geojson {
        protect(&args.graph, path)?;
        write_json(fs::File::create(path)?, &plan)?;
    }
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

/// Answer one schema 1 trip request against an open graph, with an optional pinned live
/// snapshot. Returns the response and the legs and transfer points as `GeoJSON`. Shared by the
/// CLI and the server.
pub(super) fn answer(
    graph: &Graph,
    mut request: Request,
    live: Option<&Arc<Live>>,
    cancel: &Cancel,
) -> Result<(Value, Value)> {
    ensure!(request.schema == 1, "unsupported request schema");
    ensure!(
        request.modes[0] != Mode::Walk,
        "the first leg needs a vehicle"
    );
    ensure!(!request.transfers.is_empty(), "no transfer points");
    let radius = request.radius_m.unwrap_or(100.);
    ensure!(radius.is_finite() && radius >= 0., "invalid snap radius");
    ensure!(
        request
            .max_second_leg_m
            .is_none_or(|m| m.is_finite() && m >= 0.),
        "max_second_leg_m must be nonnegative"
    );
    let vot = request.value_of_time_per_hour;
    ensure!(
        vot.is_none_or(|v| v.is_finite() && v > 0.),
        "value_of_time_per_hour must be positive"
    );
    let points = transfer_points(&request.transfers, vot)?;
    let [p1, p2] = request
        .profiles
        .take()
        .unwrap_or_else(|| request.modes.map(Profile::new));
    ensure!(
        p1.base == request.modes[0] && p2.base == request.modes[1],
        "profile bases must match modes"
    );
    let first = attach(graph.policy(&p1, &request.context)?, live).with_cancel(cancel.clone());
    let second = attach(graph.policy(&p2, &request.context)?, live).with_cancel(cancel.clone());
    let max = request.max_second_leg_m.map(|m| (m * 1000.).round() as u64);
    let plan = combined(
        &first,
        &second,
        coordinate(request.from)?,
        coordinate(request.to)?,
        &points,
        radius,
        max,
    )
    .context(Failure::SearchError)?;
    let chosen = &request.transfers[plan.chosen];
    let response = Response {
        schema: 1,
        modes: request.modes,
        source_sha256: graph.source_sha256(),
        time_model: "snapshot",
        total: plan.total,
        transfer: TransferOut {
            id: &chosen.id,
            location: chosen.location,
            park_s: chosen.park_s,
            fee: chosen.fee,
        },
        // Custody: the vehicle stays where it was left; this trip does not return for it.
        vehicle: Vehicle {
            mode: request.modes[0],
            left_at: &chosen.id,
        },
        candidates: &plan.candidates,
        legs: [
            leg(&plan.legs[0], request.modes[0], &first, &request),
            leg(&plan.legs[1], request.modes[1], &second, &request),
        ],
        live: live.map(|l| l.report().clone()),
    };
    let response = serde_json::to_value(&response)?;
    let plan = geojson(
        &request,
        &plan.legs,
        plan.total,
        &plan.candidates,
        plan.chosen,
    );
    Ok((response, plan))
}

fn attach<'g>(policy: Policy<'g>, live: Option<&Arc<Live>>) -> Policy<'g> {
    match live {
        Some(l) => policy.with_live(Arc::clone(l)),
        None => policy,
    }
}

/// Validate transfers and convert parking time and fees into duration and weight.
fn transfer_points(transfers: &[Transfer], vot: Option<f64>) -> Result<Vec<TransferPoint>> {
    let mut points = Vec::with_capacity(transfers.len());
    for t in transfers {
        ensure!(
            t.park_s.is_finite() && t.park_s >= 0. && t.fee.is_finite() && t.fee >= 0.,
            "transfer {}: park_s and fee must be non-negative",
            t.id
        );
        ensure!(
            t.fee == 0. || vot.is_some(),
            "a fee needs value_of_time_per_hour"
        );
        points.push(TransferPoint {
            id: t.id.clone(),
            location: coordinate(t.location)?,
            dwell_ms: (t.park_s * 1000.).round() as u64,
            cost_weight: vot.map_or(0, |v| (t.fee / v * 3_600_000.).round() as u64),
            available: t.available,
        });
    }
    Ok(points)
}

fn leg<'a>(route: &'a Route, mode: Mode, policy: &Policy<'_>, request: &Request) -> Leg<'a> {
    let steps = request.steps.then(|| policy.directions(route));
    Leg {
        mode,
        weight: route.weight,
        duration_ms: route.duration_ms,
        distance_mm: route.distance_mm,
        geometry: json!({"type": "LineString", "coordinates": route.geometry}),
        trace: &route.trace,
        speed_limits: policy.speed_limits(route),
        lanes: request
            .lanes
            .then(|| policy.lane_path_with_steps(route, steps.as_deref())),
        steps,
    }
}

/// Legs coloured as vehicles 0 and 1 in the viewer overlay, with labelled transfer points.
fn geojson(
    request: &Request,
    legs: &[Route; 2],
    total: Cost,
    candidates: &[Candidate],
    chosen: usize,
) -> Value {
    let mut features: Vec<Value> = legs
        .iter()
        .enumerate()
        .map(|(i, r)| {
            json!({"type": "Feature",
                   "properties": {"vehicle": i, "mode": request.modes[i], "duration_ms": r.duration_ms,
                                  "distance_mm": r.distance_mm},
                   "geometry": {"type": "LineString", "coordinates": r.geometry}})
        })
        .collect();
    for (i, (t, c)) in request.transfers.iter().zip(candidates).enumerate() {
        let label = if i == chosen {
            format!("{} (park)", t.id)
        } else {
            t.id.clone()
        };
        features.push(json!({"type": "Feature",
            "properties": if i == chosen {
                json!({"stop": label, "status": c.status, "depot": true})
            } else {
                json!({"stop": label, "status": c.status})
            },
            "geometry": {"type": "Point", "coordinates": t.location}}));
    }
    for (label, at) in [("start", request.from), ("destination", request.to)] {
        features.push(json!({"type": "Feature", "properties": {"stop": label},
            "geometry": {"type": "Point", "coordinates": at}}));
    }
    json!({"type": "FeatureCollection", "total": total, "features": features})
}
