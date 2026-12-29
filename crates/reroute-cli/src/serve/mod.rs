//! `rustroute serve`: a bounded HTTP JSON service over one graph, on axum and tokio.
//!
//! Each request pins one immutable graph revision. Searches are CPU-bound, so they run on
//! tokio's blocking pool, at most `--workers` at a time. Every request is admitted against a
//! fixed capacity (`--workers` plus `--queue`); past it the server answers 503 at once instead
//! of letting latency grow. Every search runs under a deadline. A live store, if given, is
//! recompiled in the background, and each request pins one snapshot. With `RUSTROUTE_API_KEY`
//! set, feeds can be published over HTTP. SIGTERM or SIGINT stop accepting, let in-flight
//! requests finish, and cancel the rest after a grace period.

mod api;

use super::{
    predict::{Sources, TypicalFlag},
    write_json,
};
use anyhow::Result;
use axum::{
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use clap::Args;
use jiff::Timestamp;
use reroute_route_core::{
    Graph, Mode, Policy, Profile, SearchMemory, TripContext,
    live::{Live, Report, Store},
};
use serde_json::json;
use std::{
    io,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::{Notify, Semaphore},
};

/// The environment variable holding the key that guards the live endpoints.
const API_KEY_ENV: &str = "RUSTROUTE_API_KEY";

#[derive(Args)]
pub(super) struct ServeArgs {
    /// A graph file, or a revision directory with --graph-store.
    graph: PathBuf,
    /// Follow the CURRENT manifest in the graph directory.
    #[arg(long)]
    graph_store: bool,
    #[arg(long, default_value_t = 1000)]
    graph_refresh_ms: u64,
    /// Address to listen on. Port 0 picks a free port; the bound address is printed.
    #[arg(long, default_value = "127.0.0.1:8091")]
    listen: String,
    /// Searches running at once. Defaults to the available parallelism.
    #[arg(long)]
    workers: Option<usize>,
    /// Admitted requests waiting for a worker before new ones get 503.
    #[arg(long, default_value_t = 32)]
    queue: usize,
    /// Upper bound on any search. A request may ask for less with `?timeout_ms=`.
    #[arg(long, default_value_t = 10_000)]
    timeout_ms: u64,
    /// Memory in MiB for the roads that running searches have looked at, all together. A search
    /// that needs more gets 503. Only requests with their own profile, trip context or departure
    /// time come near it, because the others leap over most roads.
    #[arg(long, default_value_t = 8192)]
    search_memory_mib: usize,
    /// Time allowed to receive a request body.
    #[arg(long, default_value_t = 5_000)]
    read_timeout_ms: u64,
    #[arg(long, default_value_t = 1 << 20)]
    max_body: usize,
    /// Serve live data from this store, recompiled in the background. Feeds can be published
    /// into it with `POST /live/feeds` when `RUSTROUTE_API_KEY` is set.
    #[arg(long, value_name = "DIR")]
    live: Option<PathBuf>,
    #[arg(long, default_value_t = 5_000)]
    live_refresh_ms: u64,
    /// After a stop signal, wait this long for in-flight requests before cancelling them.
    #[arg(long, default_value_t = 30)]
    grace_s: u64,
    #[command(flatten)]
    typical: TypicalFlag,
}

type Policies<'g> = [Policy<'g>; 3];

// Policies borrow mapped tables. The owner must outlive all three, even when a search
// finishes after the HTTP connection or another graph becomes current.
self_cell::self_cell! {
    struct Prepared {
        owner: Arc<crate::store::Revision>,
        #[covariant]
        dependent: Policies,
    }
}

pub(super) struct Prebuilt {
    live: Option<Arc<Live>>,
    prepared: Prepared,
}

impl Prebuilt {
    fn build(revision: Arc<crate::store::Revision>, live: Option<Arc<Live>>) -> Result<Self> {
        let prepared = Prepared::try_new(revision, |r| -> Result<_> {
            let policy = |mode| -> Result<_> {
                let p = r
                    .graph
                    .policy(&Profile::new(mode), &TripContext::default())?;
                Ok(match &live {
                    Some(l) => p.with_live(Arc::clone(l)),
                    None => p,
                })
            };
            Ok([policy(Mode::Car)?, policy(Mode::Bike)?, policy(Mode::Walk)?])
        })?;
        Ok(Self { live, prepared })
    }

    fn revision(&self) -> &Arc<crate::store::Revision> {
        self.prepared.borrow_owner()
    }

    fn graph(&self) -> &Graph {
        &self.revision().graph
    }

    fn sources(&self, state: &AppState) -> Sources {
        Sources {
            typical: state.sources.typical.clone(),
            store: self.live.as_ref().and(state.sources.store.clone()),
            revision: self.live.as_ref().map(|l| l.report().revision),
        }
    }

    pub(super) fn get(&self, mode: Mode) -> &Policy<'_> {
        &self.prepared.borrow_dependent()[match mode {
            Mode::Car => 0,
            Mode::Bike => 1,
            Mode::Walk => 2,
        }]
    }
}

#[derive(Default)]
struct Reload {
    desired: Option<u64>,
    error: Option<String>,
    retired: std::sync::Weak<crate::store::Revision>,
}

struct AppState {
    reload: Mutex<Reload>,
    /// The graph file's stem, e.g. `romania` for `romania.rr`, so clients can tell servers apart.
    name: String,
    store: Option<Store>,
    prebuilt: RwLock<Arc<Prebuilt>>,
    /// Typical speeds and the live store for requests with `depart_at`.
    sources: Sources,
    timeout: Duration,
    read_timeout: Duration,
    memory: Arc<SearchMemory>,
    max_body: usize,
    draining: AtomicBool,
    cancel: Arc<AtomicBool>,
    /// Requests admitted and not yet answered.
    inflight: AtomicUsize,
    /// Admitted requests allowed at once: workers plus queue.
    capacity: usize,
    /// One permit per search running on the blocking pool.
    searches: Arc<Semaphore>,
    /// The key for the live endpoints; `None` disables them.
    api_key: Option<String>,
    /// Serialises publishing, rolling back and recompiling the live store.
    live_writes: Mutex<()>,
}

impl AppState {
    /// The snapshot a request pins for its whole lifetime.
    fn pin(&self) -> Arc<Prebuilt> {
        Arc::clone(&self.prebuilt.read().expect("prebuilt lock"))
    }
}

/// Compile the store's current revision for now, or `None` while nothing is published yet.
fn compile(graph: &Graph, store: &Store) -> Result<Option<Live>> {
    let Some(number) = store.current()? else {
        return Ok(None);
    };
    let revision = store.read(number)?;
    Ok(Some(Live::compile(graph, &revision, Timestamp::now())))
}

/// Two compiles of one revision differ only when observations became active or expired.
fn same(a: &Report, b: &Report) -> bool {
    (a.revision, a.active, a.pending, a.expired) == (b.revision, b.active, b.pending, b.expired)
}

/// Recompile the store's current revision and swap in new policies when the effective
/// observations changed: a new revision, or observations that expired or became active.
fn refresh(state: &AppState) -> Result<()> {
    let Some(store) = &state.store else {
        return Ok(());
    };
    let _writing = state.live_writes.lock().expect("live write lock");
    let current = state.pin();
    let live = compile(current.graph(), store)?;
    let unchanged = match (&current.live, &live) {
        (Some(a), Some(b)) => same(a.report(), b.report()),
        (None, None) => true,
        _ => false,
    };
    if unchanged {
        return Ok(());
    }
    let next = Prebuilt::build(Arc::clone(current.revision()), live.map(Arc::new))?;
    let revision = next.live.as_ref().map(|l| l.report().revision);
    let previous = std::mem::replace(
        &mut *state.prebuilt.write().expect("prebuilt lock"),
        Arc::new(next),
    );
    if previous.live.as_ref().map(|l| l.report().revision) != revision {
        tracing::info!(revision, "live revision published");
    }
    Ok(())
}

pub(super) fn run(args: &ServeArgs) -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(serve(args))
}

/// The `OpenAPI` document of the server, for `rustroute openapi`.
pub(super) fn openapi() -> utoipa::openapi::OpenApi {
    api::router().1
}

fn prepare(revision: crate::store::Revision, store: Option<&Store>) -> Result<Prebuilt> {
    let graph = &revision.graph;
    let live = store
        .map(|s| compile(graph, s))
        .transpose()?
        .flatten()
        .map(Arc::new);
    let _ = graph.snap(
        reroute_route_core::Coord::from_degrees(0., 0.),
        Mode::Car,
        0.,
    );
    Prebuilt::build(Arc::new(revision), live)
}

fn reload(state: &AppState, dir: &std::path::Path) -> Result<()> {
    let manifest = crate::store::current(dir)?;
    {
        let mut status = state.reload.lock().expect("reload lock");
        status.desired = Some(manifest.number);
        // Keep at most two graph generations resident, even if a slow client holds a body open.
        if status.retired.strong_count() > 0 {
            return Ok(());
        }
    }
    if state.pin().revision().number == manifest.number {
        return Ok(());
    }
    let revision = manifest.open(dir)?;
    let _writing = state.live_writes.lock().expect("live write lock");
    let next = prepare(revision, state.store.as_ref())?;
    let latest = state
        .store
        .as_ref()
        .map(Store::current)
        .transpose()?
        .flatten();
    if latest == next.live.as_ref().map(|l| l.report().revision)
        && crate::store::current(dir)?.number == manifest.number
    {
        let previous = std::mem::replace(
            &mut *state.prebuilt.write().expect("prebuilt lock"),
            Arc::new(next),
        );
        state.reload.lock().expect("reload lock").retired = Arc::downgrade(previous.revision());
        tracing::info!(
            revision = manifest.number,
            previous = previous.revision().number,
            "graph reloaded"
        );
    }
    Ok(())
}

fn watch(state: Arc<AppState>, dir: PathBuf, every: Duration) {
    tokio::spawn(async move {
        while !state.draining.load(Ordering::SeqCst) {
            tokio::time::sleep(every).await;
            let state = Arc::clone(&state);
            let dir = dir.clone();
            if let Err(e) = tokio::task::spawn_blocking(move || {
                let error = reload(&state, &dir).err().map(|e| format!("{e:#}"));
                let mut status = state.reload.lock().expect("reload lock");
                if error != status.error
                    && let Some(message) = &error
                {
                    tracing::warn!(message, "keeping the last graph");
                }
                status.error = error;
            })
            .await
            {
                tracing::warn!("graph reload failed: {e}");
            }
        }
    });
}

async fn serve(args: &ServeArgs) -> Result<()> {
    let revision = crate::store::Revision::start(&args.graph, args.graph_store)?;
    let store = args.live.as_deref().map(Store::open).transpose()?;
    let initial = prepare(revision, store.as_ref())?;
    let api_key = std::env::var(API_KEY_ENV).ok().filter(|k| !k.is_empty());
    match &api_key {
        Some(k) if k.len() < 16 => {
            tracing::warn!("{API_KEY_ENV} is shorter than 16 characters");
        }
        Some(_) => tracing::info!("live endpoints enabled"),
        None => tracing::info!("live endpoints disabled: {API_KEY_ENV} is not set"),
    }
    let workers = args
        .workers
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, usize::from))
        .max(1);
    let state = Arc::new(AppState {
        reload: Mutex::default(),
        name: args
            .graph
            .file_stem()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned()),
        store,
        prebuilt: RwLock::new(Arc::new(initial)),
        sources: Sources {
            typical: args.typical.load()?,
            store: args.live.clone(),
            revision: None,
        },
        timeout: Duration::from_millis(args.timeout_ms),
        read_timeout: Duration::from_millis(args.read_timeout_ms),
        memory: Arc::new(SearchMemory::new(args.search_memory_mib << 20)),
        max_body: args.max_body,
        draining: AtomicBool::new(false),
        cancel: Arc::new(AtomicBool::new(false)),
        inflight: AtomicUsize::new(0),
        capacity: workers + args.queue,
        searches: Arc::new(Semaphore::new(workers)),
        api_key,
        live_writes: Mutex::new(()),
    });

    if args.graph_store {
        watch(
            Arc::clone(&state),
            args.graph.clone(),
            Duration::from_millis(args.graph_refresh_ms.max(10)),
        );
    }
    if state.store.is_some() {
        let state = Arc::clone(&state);
        let every = Duration::from_millis(args.live_refresh_ms.max(10));
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(every);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticks.tick().await;
            while !state.draining.load(Ordering::SeqCst) {
                ticks.tick().await;
                let s = Arc::clone(&state);
                match tokio::task::spawn_blocking(move || refresh(&s)).await {
                    Ok(Ok(())) => (),
                    Ok(Err(e)) => {
                        tracing::warn!("live refresh failed, keeping the last snapshot: {e:#}");
                    }
                    Err(e) => tracing::warn!("live refresh panicked: {e}"),
                }
            }
        });
    }

    let app = api::router()
        .0
        .layer(middleware::from_fn_with_state(Arc::clone(&state), admit))
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind(&args.listen).await?;
    let address = listener.local_addr()?;
    // Announce the address only once the listener accepts connections.
    write_json(
        io::stdout().lock(),
        &json!({"listening": address.to_string()}),
    )?;
    tracing::info!(%address, workers, queue = args.queue, "serving");

    let force = Arc::new(Notify::new());
    let stop = stop_signal(
        Arc::clone(&state),
        Duration::from_secs(args.grace_s),
        Arc::clone(&force),
    );
    let server = axum::serve(listener, app).with_graceful_shutdown(stop);
    tokio::select! {
        result = server => result?,
        () = force.notified() => tracing::warn!("stopped with requests still open"),
    }
    tracing::info!("stopped");
    Ok(())
}

/// Resolves on the first SIGTERM or SIGINT, which stops accepting connections. After the grace
/// period, or on a second signal, running searches are cancelled; a second later the server
/// stops waiting for connections that are still open.
async fn stop_signal(state: Arc<AppState>, grace: Duration, force: Arc<Notify>) {
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        tracing::warn!("cannot listen for stop signals");
        return std::future::pending().await;
    };
    tokio::select! {
        _ = term.recv() => (),
        _ = int.recv() => (),
    }
    tracing::info!("stop requested: draining");
    state.draining.store(true, Ordering::SeqCst);
    tokio::spawn(async move {
        tokio::select! {
            () = tokio::time::sleep(grace) => (),
            _ = term.recv() => tracing::warn!("second stop signal: cancelling searches"),
            _ = int.recv() => tracing::warn!("second stop signal: cancelling searches"),
        }
        state.cancel.store(true, Ordering::SeqCst);
        // Cancelled searches end within milliseconds; give their answers time to go out.
        tokio::time::sleep(Duration::from_secs(1)).await;
        force.notify_one();
    });
}

/// Releases an admission slot when the request ends, even if the client went away.
struct Admitted(Arc<AppState>);

impl Drop for Admitted {
    fn drop(&mut self) {
        self.0.inflight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Admission and CORS for every request. CORS preflights and the `OpenAPI` document bypass
/// admission; everything else takes a slot or gets 503.
async fn admit(State(state): State<Arc<AppState>>, mut request: Request, next: Next) -> Response {
    let started = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let mut response = if method == Method::OPTIONS {
        preflight()
    } else if path == "/openapi.json" {
        next.run(request).await
    } else if state.inflight.fetch_add(1, Ordering::SeqCst) >= state.capacity {
        state.inflight.fetch_sub(1, Ordering::SeqCst);
        tracing::warn!("overloaded: rejecting a request");
        api::ApiError::overloaded().into_response()
    } else {
        let _slot = Admitted(Arc::clone(&state));
        let snapshot = state.pin();
        let number = snapshot.revision().number;
        request.extensions_mut().insert(snapshot);
        let mut response = next.run(request).await;
        if method == Method::GET || matches!(path.as_str(), "/route" | "/matrix" | "/trip") {
            response
                .headers_mut()
                .insert("x-graph-revision", number.into());
        }
        response
    };
    response.headers_mut().insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("X-Graph-Revision"),
    );
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    tracing::debug!(
        %method,
        path,
        status = response.status().as_u16(),
        ms = started.elapsed().as_millis() as u64,
        "request"
    );
    response
}

fn preflight() -> Response {
    (
        StatusCode::NO_CONTENT,
        [
            (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, POST, OPTIONS"),
            (
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                "Content-Type, Authorization",
            ),
            (header::ACCESS_CONTROL_MAX_AGE, "86400"),
        ],
    )
        .into_response()
}
