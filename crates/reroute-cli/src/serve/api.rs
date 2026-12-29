//! The HTTP endpoints and their `OpenAPI` description.
//!
//! Bodies are read and parsed here rather than by axum's extractors, so that every failure,
//! including a body over the limit or one that arrives too slowly, answers with the schema 1
//! error body.

use super::{AppState, Prebuilt, refresh};
use crate::{matrix, route, trip};
use anyhow::Result;
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use reroute_route_core::{
    Cancel, RouteError,
    live::{Feed, Report, StoreStatus},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use utoipa::{
    Modify, OpenApi, ToSchema,
    openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme},
};
use utoipa_axum::{router::OpenApiRouter, routes};

#[derive(OpenApi)]
#[openapi(
    info(
        title = "rustroute",
        description = "Routes, matrices and combined trips by car, bike and on foot over one \
                       OpenStreetMap graph, with live traffic. Coordinates are \
                       `[longitude, latitude]` in WGS84 degrees, distances millimetres and \
                       durations milliseconds. Every request and response carries `schema: 1`."
    ),
    modifiers(&ApiKey),
    tags(
        (name = "routing", description = "Routes, matrices and combined trips."),
        (name = "live", description = "Live traffic, closures and weather. Publishing needs \
                                       the server's API key."),
        (name = "service", description = "Health and readiness."),
    )
)]
struct ApiDoc;

/// The `api_key` bearer scheme guarding the live write endpoints.
struct ApiKey;

impl Modify for ApiKey {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "api_key",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some(
                        "The value of `RUSTROUTE_API_KEY` on the server, sent as \
                         `Authorization: Bearer <key>`.",
                    ))
                    .build(),
            ),
        );
    }
}

/// The routes with their state type, and the `OpenAPI` document describing them.
pub(super) fn router() -> (Router<Arc<AppState>>, utoipa::openapi::OpenApi) {
    let (router, api) = OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(health))
        .routes(routes!(route_handler))
        .routes(routes!(matrix_handler))
        .routes(routes!(trip_handler))
        .routes(routes!(live_status))
        .routes(routes!(live_features))
        .routes(routes!(live_publish))
        .routes(routes!(live_rollback))
        .split_for_parts();
    let document = Bytes::from(serde_json::to_vec(&api).expect("OpenAPI document serializes"));
    let router = router
        .route(
            "/openapi.json",
            get(move || async move { ([(header::CONTENT_TYPE, "application/json")], document) }),
        )
        .fallback(|| async {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "not_found",
                "unknown path; the API is described at GET /openapi.json",
            )
        });
    (router, api)
}

/// A schema 1 error.
#[derive(Serialize, ToSchema)]
#[schema(as = Error)]
struct ErrorBody {
    schema: u32,
    error: ErrorDetail,
}

#[derive(Serialize, ToSchema)]
struct ErrorDetail {
    /// Machine-readable: `invalid_request`, `unauthorized`, `forbidden`, `not_found`,
    /// `live_disabled`, `rebuild_required`, `overloaded`, `search_too_large`, `cancelled`, or a
    /// routing failure such as `no_path` or `no_origin_snap`.
    code: String,
    message: String,
}

/// An error answer: a status and the schema 1 error body.
pub(super) struct ApiError {
    status: StatusCode,
    code: String,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.to_owned(),
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request", message)
    }

    pub(super) fn overloaded() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "overloaded",
            "server busy, retry later",
        )
    }

    /// Map an answer's failure: routing failures carry their own code.
    fn from_answer(e: &anyhow::Error) -> Self {
        let message = format!("{e:#}");
        match e.downcast_ref::<RouteError>() {
            Some(RouteError::Cancelled) => {
                Self::new(StatusCode::GATEWAY_TIMEOUT, "cancelled", message)
            }
            Some(RouteError::SearchTooLarge) => {
                Self::new(StatusCode::SERVICE_UNAVAILABLE, "search_too_large", message)
            }
            Some(RouteError::RebuildRequired) => {
                Self::new(StatusCode::CONFLICT, "rebuild_required", message)
            }
            Some(code) => {
                let code = serde_json::to_value(code)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "route_error".to_owned());
                Self::new(StatusCode::UNPROCESSABLE_ENTITY, &code, message)
            }
            None => Self::invalid(message),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorBody {
            schema: 1,
            error: ErrorDetail {
                code: self.code,
                message: self.message,
            },
        };
        let mut response = (self.status, Json(body)).into_response();
        let headers = response.headers_mut();
        match self.status {
            StatusCode::SERVICE_UNAVAILABLE => {
                headers.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
            }
            StatusCode::UNAUTHORIZED => {
                headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            }
            _ => (),
        }
        response
    }
}

type Answer<T = Json<Value>> = Result<T, ApiError>;

/// Read the whole body within the read timeout and the size limit.
async fn read_body(state: &AppState, headers: &HeaderMap, body: Body) -> Result<Bytes, ApiError> {
    let too_large = || {
        ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "invalid_request",
            "request body too large",
        )
    };
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|n| n > state.max_body) {
        return Err(too_large());
    }
    match tokio::time::timeout(
        state.read_timeout,
        axum::body::to_bytes(body, state.max_body),
    )
    .await
    {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(e)) if format!("{e:#}").contains("length limit") => Err(too_large()),
        Ok(Err(e)) => Err(ApiError::invalid(format!("reading the body: {e}"))),
        Err(_) => Err(ApiError::new(
            StatusCode::REQUEST_TIMEOUT,
            "invalid_request",
            "timed out reading the request body",
        )),
    }
}

async fn read_json<T: serde::de::DeserializeOwned>(
    state: &AppState,
    headers: &HeaderMap,
    body: Body,
) -> Result<T, ApiError> {
    let bytes = read_body(state, headers, body).await?;
    serde_json::from_slice(&bytes).map_err(|e| ApiError::invalid(e.to_string()))
}

/// The search deadline: the server's limit, or less with `?timeout_ms=`.
fn deadline(state: &AppState, query: Option<&str>) -> Duration {
    query
        .unwrap_or("")
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == "timeout_ms")
        .and_then(|(_, v)| v.parse().ok())
        .map_or(state.timeout, |ms| {
            state.timeout.min(Duration::from_millis(ms))
        })
}

/// Run a search on the blocking pool once a worker is free, with a deadline counted from
/// when the request arrived and the snapshot pinned at that moment.
async fn search<T, F>(
    prebuilt: Arc<Prebuilt>,
    state: &Arc<AppState>,
    started: Instant,
    timeout: Duration,
    work: F,
) -> Answer<T>
where
    T: Send + 'static,
    F: FnOnce(&AppState, &Cancel, &Prebuilt) -> Result<T> + Send + 'static,
{
    let permit = Arc::clone(&state.searches)
        .acquire_owned()
        .await
        .map_err(|_| ApiError::overloaded())?;
    let cancel = Cancel {
        deadline: Some(started + timeout),
        flag: Some(Arc::clone(&state.cancel)),
        memory: Some(Arc::clone(&state.memory)),
    };
    let state = Arc::clone(state);
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work(&state, &cancel, &prebuilt)
    })
    .await
    .map_err(|e| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("search failed: {e}"),
        )
    })?;
    result.map_err(|e| ApiError::from_answer(&e))
}

/// Server health and readiness.
#[derive(Serialize, ToSchema)]
struct Health {
    /// `ok`, or `draining` once a stop signal arrived.
    status: &'static str,
    /// The graph file's name without `.rr`, e.g. `romania`.
    graph: String,
    source_sha256: String,
    graph_format: u32,
    /// Publication pinned by this request, or zero in single-file mode.
    graph_revision: u64,
    /// Most recent publication seen by the background reader.
    desired_graph_revision: Option<u64>,
    /// Reason the previous graph is still serving after a failed reload.
    graph_reload_error: Option<String>,
    /// OSM replication sequence of the active graph, when configured.
    source_sequence: Option<u64>,
    /// The live snapshot requests are served from, if the server has a live store.
    live: Option<Report>,
    /// Requests admitted and not yet answered, including this one.
    inflight: usize,
}

/// Health
///
/// Whether the server is up or draining, which graph it serves and the live snapshot in use.
#[utoipa::path(get, path = "/health", tag = "service",
    responses(
        (status = 200, description = "The server is up.", body = Health),
        (status = 503, description = "Too many requests in flight.", body = ErrorBody),
    ))]
async fn health(
    Extension(snapshot): Extension<Arc<Prebuilt>>,
    State(state): State<Arc<AppState>>,
) -> Json<Health> {
    let reload = state.reload.lock().expect("reload lock");
    Json(Health {
        status: if state.draining.load(Ordering::SeqCst) {
            "draining"
        } else {
            "ok"
        },
        graph: state.name.clone(),
        source_sha256: snapshot.graph().source_sha256(),
        graph_revision: snapshot.revision().number,
        desired_graph_revision: reload.desired,
        graph_reload_error: reload.error.clone(),
        source_sequence: snapshot.revision().sequence,
        graph_format: snapshot.graph().format_version(),
        live: snapshot.live.as_ref().map(|l| l.report().clone()),
        inflight: state.inflight.load(Ordering::SeqCst),
    })
}

/// Query parameters shared by the search endpoints.
#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)] // Documents the query string; `deadline` parses it.
struct SearchParams {
    /// Cancel the search after this many milliseconds (504). Never more than the server's
    /// `--timeout-ms`.
    timeout_ms: Option<u64>,
}

/// Route
///
/// A route between two points by car, bike or on foot.
/// Add `steps` for turn-by-turn guidance, `lanes` for the lane on every traversal, a
/// `profile` for custom rules and `depart_at` for a time-dependent earliest arrival.
#[utoipa::path(post, path = "/route", tag = "routing", operation_id = "route",
    params(SearchParams),
    request_body(content = route::Request, example = json!({
        "schema": 1, "mode": "car", "locations": [[26.0963, 44.4378], [26.1180, 44.4268]],
        "connected": true, "steps": true
    })),
    responses(
        (status = 200, description = "The route.", body = route::Response),
        (status = 400, description = "Malformed JSON, unknown fields, a bad profile or context.", body = ErrorBody),
        (status = 409, description = "The request needs a newer graph format.", body = ErrorBody),
        (status = 413, description = "The body exceeds the server's limit.", body = ErrorBody),
        (status = 422, description = "No route: `no_path`, `no_origin_snap`, `no_destination_snap`, ...", body = ErrorBody),
        (status = 503, description = "Too many requests in flight; retry after a second.", body = ErrorBody),
        (status = 504, description = "The search passed its deadline.", body = ErrorBody),
    ))]
async fn route_handler(
    Extension(snapshot): Extension<Arc<Prebuilt>>,
    State(state): State<Arc<AppState>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Body,
) -> Answer<Response> {
    let started = Instant::now();
    let timeout = deadline(&state, query.as_deref());
    let request: route::Request = read_json(&state, &headers, body).await?;
    search(
        snapshot,
        &state,
        started,
        timeout,
        move |state, cancel, prebuilt| {
            route::answer(
                prebuilt.graph(),
                request,
                prebuilt.live.clone(),
                &route::Options {
                    explain: false,
                    astar: true,
                    cancel: cancel.clone(),
                    sources: prebuilt.sources(state),
                },
                Some(prebuilt),
                |response| Ok(serde_json::to_vec(response)?),
            )
        },
    )
    .await
    .map(|body| ([(header::CONTENT_TYPE, "application/json")], body).into_response())
}

/// Matrix
///
/// Costs from every source stop to every destination stop.
/// Cells equal the routes between the same points. Up to 4 million cells per request.
#[utoipa::path(post, path = "/matrix", tag = "routing", operation_id = "matrix",
    params(SearchParams),
    request_body(content = matrix::Request, example = json!({
        "schema": 1, "mode": "bike", "stop_behavior": "reset_at_service",
        "stops": [
            {"id": "universitate", "location": [26.1012, 44.4355]},
            {"id": "unirii", "location": [26.1030, 44.4268]},
            {"id": "victoriei", "location": [26.0866, 44.4523]}
        ]
    })),
    responses(
        (status = 200, description = "The matrix.", body = matrix::Response),
        (status = 400, description = "Malformed JSON, unknown fields, a bad profile or context.", body = ErrorBody),
        (status = 413, description = "The body exceeds the server's limit.", body = ErrorBody),
        (status = 503, description = "Too many requests in flight; retry after a second.", body = ErrorBody),
        (status = 504, description = "The search passed its deadline.", body = ErrorBody),
    ))]
async fn matrix_handler(
    Extension(snapshot): Extension<Arc<Prebuilt>>,
    State(state): State<Arc<AppState>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Body,
) -> Answer {
    let started = Instant::now();
    let timeout = deadline(&state, query.as_deref());
    let request: matrix::Request = read_json(&state, &headers, body).await?;
    search(
        snapshot,
        &state,
        started,
        timeout,
        move |state, cancel, prebuilt| {
            matrix::answer(
                prebuilt.graph(),
                request,
                prebuilt.live.clone(),
                cancel,
                Some(prebuilt),
                &prebuilt.sources(state),
            )
            .map(Json)
        },
    )
    .await
}

/// Combined trip
///
/// Drive or ride to a transfer point, leave the vehicle, and continue in the second mode.
/// Every transfer point is priced with one matrix per leg and the best is routed. Typical
/// uses are park and walk (`["car", "walk"]`) and bike and walk (`["bike", "walk"]`). Trip
/// searches do not stop at the deadline.
#[utoipa::path(post, path = "/trip", tag = "routing", operation_id = "trip",
    request_body(content = trip::Request, example = json!({
        "schema": 1, "from": [26.086, 44.45], "to": [26.0998, 44.4318],
        "modes": ["car", "walk"], "value_of_time_per_hour": 30, "max_second_leg_m": 1500,
        "transfers": [
            {"id": "universitate", "location": [26.1012, 44.4355], "park_s": 240, "fee": 8},
            {"id": "unirii", "location": [26.1030, 44.4268], "park_s": 180, "fee": 6}
        ]
    })),
    responses(
        (status = 200, description = "The trip.", body = trip::Response),
        (status = 400, description = "Malformed JSON, unknown fields or invalid transfers.", body = ErrorBody),
        (status = 413, description = "The body exceeds the server's limit.", body = ErrorBody),
        (status = 422, description = "No transfer point works.", body = ErrorBody),
        (status = 503, description = "Too many requests in flight; retry after a second.", body = ErrorBody),
    ))]
async fn trip_handler(
    Extension(snapshot): Extension<Arc<Prebuilt>>,
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Answer {
    let started = Instant::now();
    let request: trip::Request = read_json(&state, &headers, body).await?;
    let timeout = state.timeout;
    search(
        snapshot,
        &state,
        started,
        timeout,
        move |_, cancel, prebuilt| {
            trip::answer(prebuilt.graph(), request, prebuilt.live.as_ref(), cancel)
                .map(|(response, _)| Json(response))
        },
    )
    .await
}

/// The live store's revisions and the snapshot in use.
#[derive(Serialize, ToSchema)]
struct LiveStatus {
    store: StoreStatus,
    live: Option<Report>,
}

/// Live status
///
/// The live store's revisions and the snapshot requests are served from.
#[utoipa::path(get, path = "/live", tag = "live", operation_id = "liveStatus",
    responses(
        (status = 200, description = "The store and the snapshot in use.", body = LiveStatus),
        (status = 409, description = "The server has no live store (`--live`).", body = ErrorBody),
    ))]
async fn live_status(
    Extension(snapshot): Extension<Arc<Prebuilt>>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<LiveStatus>, ApiError> {
    let store = live_store(&state)?;
    let status = store
        .status()
        .map_err(|e| ApiError::invalid(format!("{e:#}")))?;
    Ok(Json(LiveStatus {
        store: status,
        live: snapshot.live.as_ref().map(|l| l.report().clone()),
    }))
}

/// Live features
///
/// The arcs the live snapshot closes or slows, as `GeoJSON` to draw on a map.
/// A `FeatureCollection` of `LineString`s in the direction of travel, each with `kind`
/// (`closure` or `speed`), `way`, `reverse`, `speed_kmh`, the `observations` behind it and a
/// suggested `stroke` colour. Its `live` member is the snapshot's report, or `null` while
/// nothing is published.
#[utoipa::path(get, path = "/live/features", tag = "live", operation_id = "liveFeatures",
    responses(
        (status = 200, description = "The affected arcs as GeoJSON.", body = Object,
         content_type = "application/geo+json"),
        (status = 409, description = "The server has no live store (`--live`).", body = ErrorBody),
    ))]
async fn live_features(
    Extension(snapshot): Extension<Arc<Prebuilt>>,
    State(state): State<Arc<AppState>>,
) -> Result<Response, ApiError> {
    live_store(&state)?;
    let prebuilt = snapshot;
    let Json(collection) = blocking(move || {
        Ok(match &prebuilt.live {
            Some(live) => crate::live::features(prebuilt.graph(), live),
            None => serde_json::json!({"type": "FeatureCollection", "live": null, "features": []}),
        })
    })
    .await?;
    Ok((
        [(header::CONTENT_TYPE, "application/geo+json")],
        Json(collection),
    )
        .into_response())
}

/// A newly published revision.
#[derive(Serialize, ToSchema)]
struct Published {
    revision: u64,
    parent: Option<u64>,
    /// Observations in the new revision, after merging with the previous one.
    observations: usize,
    /// The snapshot requests are served from from now on.
    live: Option<Report>,
}

/// Publish a feed
///
/// Merge a feed into the current revision and publish the next one.
/// Observations replace earlier ones with the same id and keep the rest. The new revision
/// applies to requests that arrive after this call returns.
#[utoipa::path(post, path = "/live/feeds", tag = "live", operation_id = "publishFeed",
    request_body(content = Feed, example = json!({
        "schema": 1, "source": "city-feed", "issued_at": "2026-12-19T07:00:00Z",
        "observations": [
            {"id": "roadworks-berzei", "type": "closure", "modes": ["car"], "way": 231_253_159,
             "direction": "forward", "valid_until": "2026-12-19T18:00:00Z", "reason": "roadworks"},
            {"id": "queue-kogalniceanu", "type": "speed", "modes": ["car"], "way": 170_778_293,
             "direction": "forward", "speed_kmh": 8, "observed_at": "2026-12-19T07:55:00Z"}
        ]
    })),
    security(("api_key" = [])),
    responses(
        (status = 200, description = "The published revision.", body = Published),
        (status = 400, description = "The feed is invalid.", body = ErrorBody),
        (status = 401, description = "Missing or wrong API key.", body = ErrorBody),
        (status = 403, description = "Live updates are disabled: the server has no `RUSTROUTE_API_KEY`.", body = ErrorBody),
        (status = 409, description = "The server has no live store (`--live`).", body = ErrorBody),
        (status = 413, description = "The body exceeds the server's limit.", body = ErrorBody),
    ))]
async fn live_publish(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<Published>, ApiError> {
    authorize(&state, &headers)?;
    live_store(&state)?;
    let bytes = read_body(&state, &headers, body).await?;
    let feed = Feed::parse(&bytes).map_err(|e| ApiError::invalid(format!("{e:#}")))?;
    let state = Arc::clone(&state);
    blocking(move || {
        let store = state.store.as_ref().expect("checked above");
        let revision = {
            let _writing = state.live_writes.lock().expect("live write lock");
            store.publish(&feed)?
        };
        refresh(&state)?;
        tracing::info!(
            revision = revision.revision,
            source = feed.source,
            "feed published over HTTP"
        );
        Ok(Published {
            revision: revision.revision,
            parent: revision.parent,
            observations: revision.observations.len(),
            live: state.pin().live.as_ref().map(|l| l.report().clone()),
        })
    })
    .await
}

/// Which revision to make current.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct Rollback {
    revision: u64,
}

/// Roll back
///
/// Point the store back at an earlier revision.
#[utoipa::path(post, path = "/live/rollback", tag = "live", operation_id = "rollback",
    request_body = Rollback,
    security(("api_key" = [])),
    responses(
        (status = 200, description = "The store and the snapshot in use.", body = LiveStatus),
        (status = 400, description = "Unknown revision.", body = ErrorBody),
        (status = 401, description = "Missing or wrong API key.", body = ErrorBody),
        (status = 403, description = "Live updates are disabled: the server has no `RUSTROUTE_API_KEY`.", body = ErrorBody),
        (status = 409, description = "The server has no live store (`--live`).", body = ErrorBody),
    ))]
async fn live_rollback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<LiveStatus>, ApiError> {
    authorize(&state, &headers)?;
    live_store(&state)?;
    let Rollback { revision } = read_json(&state, &headers, body).await?;
    let state = Arc::clone(&state);
    blocking(move || {
        let store = state.store.as_ref().expect("checked above");
        {
            let _writing = state.live_writes.lock().expect("live write lock");
            store.rollback(revision)?;
        }
        refresh(&state)?;
        tracing::info!(revision, "live store rolled back over HTTP");
        Ok(LiveStatus {
            store: store.status()?,
            live: state.pin().live.as_ref().map(|l| l.report().clone()),
        })
    })
    .await
}

fn live_store(state: &AppState) -> Result<&reroute_route_core::live::Store, ApiError> {
    state.store.as_ref().ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "live_disabled",
            "the server was started without --live",
        )
    })
}

/// Check `Authorization: Bearer <key>` against `RUSTROUTE_API_KEY`.
fn authorize(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    let Some(key) = &state.api_key else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "live updates over HTTP are disabled: set RUSTROUTE_API_KEY on the server",
        ));
    };
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if given.is_some_and(|g| same_key(g.as_bytes(), key.as_bytes())) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "send the API key as Authorization: Bearer <key>",
        ))
    }
}

/// Compare keys in time independent of where they differ, so timing does not leak a prefix.
fn same_key(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Run store work off the async threads; its errors are the client's (bad revision, bad feed).
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<Json<T>, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("live update failed: {e}"),
            )
        })?
        .map(Json)
        .map_err(|e| ApiError::invalid(format!("{e:#}")))
}
