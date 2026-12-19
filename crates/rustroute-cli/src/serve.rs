//! `rustroute serve`: a bounded HTTP/1.1 JSON service over one graph.
//!
//! One graph is opened once and shared read-only. A fixed pool of workers answers requests
//! from a bounded queue; when the queue is full the acceptor answers 503 at once instead of
//! letting latency grow. Every search runs under a deadline. A live store, if given, is
//! recompiled in the background and each request pins one snapshot. SIGTERM or SIGINT stop
//! accepting, let in-flight requests finish, and cancel the rest after a grace period.

use super::{
    matrix,
    predict::{Sources, TypicalFlag},
    route, write_json,
};
use anyhow::{Context, Result, bail};
use clap::Args;
use jiff::Timestamp;
use rustroute_core::{
    Cancel, Graph, Mode, Policy, Profile, RouteError, TripContext,
    live::{Live, Store},
};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{SyncSender, TrySendError, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Args)]
pub(super) struct ServeArgs {
    graph: PathBuf,
    /// Address to listen on. Port 0 picks a free port; the bound address is printed.
    #[arg(long, default_value = "127.0.0.1:8091")]
    listen: String,
    /// Worker threads. Defaults to the available parallelism.
    #[arg(long)]
    workers: Option<usize>,
    /// Accepted connections waiting for a worker before new ones get 503.
    #[arg(long, default_value_t = 32)]
    queue: usize,
    /// Upper bound on any search. A request may ask for less with `?timeout_ms=`.
    #[arg(long, default_value_t = 10_000)]
    timeout_ms: u64,
    /// Time allowed to receive a request.
    #[arg(long, default_value_t = 5_000)]
    read_timeout_ms: u64,
    #[arg(long, default_value_t = 1 << 20)]
    max_body: usize,
    /// Serve live data from this store, recompiled in the background.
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

/// Policies for the built-in profiles and default context, one per mode, compiled against one
/// live snapshot. Building a policy costs tens of milliseconds on a country graph, so requests
/// that use the defaults pin these instead.
pub(super) struct Prebuilt {
    live: Option<Arc<Live>>,
    policies: [Policy<'static>; 3],
}

impl Prebuilt {
    fn build(graph: &'static Graph, live: Option<Arc<Live>>) -> Result<Self> {
        let policy = |mode| -> Result<Policy<'static>> {
            let p = graph.policy(&Profile::new(mode), &TripContext::default())?;
            Ok(match &live {
                Some(l) => p.with_live(Arc::clone(l)),
                None => p,
            })
        };
        Ok(Self {
            policies: [policy(Mode::Car)?, policy(Mode::Bike)?, policy(Mode::Walk)?],
            live,
        })
    }

    pub(super) fn get(&self, mode: Mode) -> &Policy<'static> {
        &self.policies[match mode {
            Mode::Car => 0,
            Mode::Bike => 1,
            Mode::Walk => 2,
        }]
    }
}

struct State {
    graph: &'static Graph,
    store: Option<Store>,
    prebuilt: RwLock<Arc<Prebuilt>>,
    /// Typical speeds and the live store for requests with `depart_at`.
    sources: Sources,
    timeout: Duration,
    read_timeout: Duration,
    max_body: usize,
    draining: AtomicBool,
    cancel: Arc<AtomicBool>,
    inflight: AtomicUsize,
}

fn compile(state_graph: &Graph, store: &Store) -> Result<Live> {
    let revision = store.pin(None)?;
    Ok(Live::compile(state_graph, &revision, Timestamp::now()))
}

pub(super) fn run(args: &ServeArgs) -> Result<()> {
    // The graph lives as long as the process; leaking it lets workers borrow it freely.
    let graph: &'static Graph = Box::leak(Box::new(
        Graph::open(&args.graph).with_context(|| format!("opening {}", args.graph.display()))?,
    ));
    let store = args.live.as_deref().map(Store::open).transpose()?;
    let live = store
        .as_ref()
        .map(|s| compile(graph, s).map(Arc::new))
        .transpose()?;
    // Build the spatial index now rather than on the first request.
    let _ = graph.snap(rustroute_core::Coord::from_degrees(0., 0.), Mode::Car, 0.);
    let state = Arc::new(State {
        graph,
        store,
        prebuilt: RwLock::new(Arc::new(Prebuilt::build(graph, live)?)),
        sources: Sources {
            typical: args.typical.load()?,
            store: args.live.clone(),
            revision: None,
        },
        timeout: Duration::from_millis(args.timeout_ms),
        read_timeout: Duration::from_millis(args.read_timeout_ms),
        max_body: args.max_body,
        draining: AtomicBool::new(false),
        cancel: Arc::new(AtomicBool::new(false)),
        inflight: AtomicUsize::new(0),
    });
    let listener = TcpListener::bind(&args.listen)?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;

    if state.store.is_some() {
        let state = Arc::clone(&state);
        let every = Duration::from_millis(args.live_refresh_ms.max(10));
        thread::spawn(move || refresh(&state, every));
    }
    {
        let state = Arc::clone(&state);
        let grace = Duration::from_secs(args.grace_s);
        let mut signals = signal_hook::iterator::Signals::new([
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGINT,
        ])?;
        thread::spawn(move || {
            for (n, _) in signals.forever().enumerate() {
                if n == 0 {
                    tracing::info!("stop requested: draining");
                    state.draining.store(true, Ordering::SeqCst);
                    let state = Arc::clone(&state);
                    thread::spawn(move || {
                        thread::sleep(grace);
                        state.cancel.store(true, Ordering::SeqCst);
                    });
                } else {
                    tracing::warn!("second stop signal: cancelling searches");
                    state.cancel.store(true, Ordering::SeqCst);
                }
            }
        });
    }

    let (tx, rx) = sync_channel::<TcpStream>(args.queue);
    let rx = Arc::new(std::sync::Mutex::new(rx));
    let workers: Vec<_> = (0..args
        .workers
        .unwrap_or_else(|| thread::available_parallelism().map_or(4, usize::from))
        .max(1))
        .map(|_| {
            let (rx, state) = (Arc::clone(&rx), Arc::clone(&state));
            thread::spawn(move || {
                loop {
                    let next = rx.lock().expect("queue lock").recv();
                    let Ok(stream) = next else { break };
                    state.inflight.fetch_add(1, Ordering::SeqCst);
                    if let Err(e) = handle(&state, stream) {
                        tracing::debug!("connection: {e:#}");
                    }
                    state.inflight.fetch_sub(1, Ordering::SeqCst);
                }
            })
        })
        .collect();
    // Announce the address only once the workers are waiting for connections.
    write_json(
        io::stdout().lock(),
        &json!({"listening": address.to_string()}),
    )?;
    tracing::info!(%address, "serving");
    accept(&state, &listener, &tx);
    // Refuse new connections while the workers drain.
    drop(listener);
    drop(tx);
    for w in workers {
        let _ = w.join();
    }
    tracing::info!("stopped");
    Ok(())
}

fn accept(state: &State, listener: &TcpListener, tx: &SyncSender<TcpStream>) {
    while !state.draining.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if stream.set_nonblocking(false).is_err() {
                    continue;
                }
                match tx.try_send(stream) {
                    Ok(()) => (),
                    Err(TrySendError::Full(mut stream)) => {
                        tracing::warn!("overloaded: rejecting a connection");
                        // Swallow what the client already sent: closing a socket with unread
                        // input resets it, and the client would never see the 503.
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
                        let _ = stream.read(&mut [0; 16 << 10]);
                        let _ = reply(
                            &mut stream,
                            503,
                            &error("overloaded", "server busy, retry later"),
                        );
                    }
                    Err(TrySendError::Disconnected(_)) => return,
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => tracing::warn!("accept: {e}"),
        }
    }
}

/// Two compiles of one revision differ only when observations became active or expired.
fn same(a: &rustroute_core::live::Report, b: &rustroute_core::live::Report) -> bool {
    (a.revision, a.active, a.pending, a.expired) == (b.revision, b.active, b.pending, b.expired)
}

/// Recompile the current revision regularly: a new revision, or observations that expired
/// or became active since the last compile.
fn refresh(state: &State, every: Duration) {
    let Some(store) = &state.store else {
        return;
    };
    while !state.draining.load(Ordering::SeqCst) {
        thread::sleep(every);
        let current = Arc::clone(&state.prebuilt.read().expect("prebuilt lock"));
        let next = compile(state.graph, store).and_then(|live| {
            // Rebuild only when the effective observations changed, not on every tick.
            if current
                .live
                .as_ref()
                .is_some_and(|l| same(l.report(), live.report()))
            {
                return Ok(None);
            }
            Prebuilt::build(state.graph, Some(Arc::new(live))).map(Some)
        });
        match next {
            Ok(None) => (),
            Ok(Some(next)) => {
                let revision = next.live.as_ref().map(|l| l.report().revision);
                let previous = std::mem::replace(
                    &mut *state.prebuilt.write().expect("prebuilt lock"),
                    Arc::new(next),
                );
                if previous.live.as_ref().map(|l| l.report().revision) != revision {
                    tracing::info!(revision, "live revision published");
                }
            }
            Err(e) => tracing::warn!("live refresh failed, keeping the last snapshot: {e:#}"),
        }
    }
}

fn error(code: &str, message: &str) -> Value {
    json!({"schema": 1, "error": {"code": code, "message": message}})
}

fn reply(stream: &mut TcpStream, status: u16, body: &Value) -> Result<()> {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Content",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Internal Server Error",
    };
    let bytes = if status == 204 {
        Vec::new()
    } else {
        serde_json::to_vec(body)?
    };
    let retry = if status == 503 {
        "Retry-After: 1\r\n"
    } else {
        ""
    };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Content-Type\r\n\
         {retry}Connection: close\r\n\r\n",
        bytes.len()
    )?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}

struct Request {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    body: Vec<u8>,
}

fn read_request(state: &State, stream: &TcpStream) -> Result<Result<Request, (u16, Value)>> {
    stream.set_read_timeout(Some(state.read_timeout))?;
    let mut reader = BufReader::new(stream.take(16 << 10));
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        bail!("malformed request line");
    };
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 {
            bail!("connection closed in headers");
        }
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((k, v)) = header.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            length = v.trim().parse().context("bad content-length")?;
        }
    }
    if length > state.max_body {
        return Ok(Err((
            413,
            error("invalid_request", "request body too large"),
        )));
    }
    let mut body = vec![0; length];
    let buffered = reader.buffer().len().min(length);
    body[..buffered].copy_from_slice(&reader.buffer()[..buffered]);
    reader.consume(buffered);
    let mut rest = reader.into_inner().into_inner();
    rest.read_exact(&mut body[buffered..])?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let query = query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    Ok(Ok(Request {
        method: method.to_owned(),
        path: path.to_owned(),
        query,
        body,
    }))
}

fn handle(state: &State, mut stream: TcpStream) -> Result<()> {
    let started = Instant::now();
    let request = match read_request(state, &stream)? {
        Ok(r) => r,
        Err((status, body)) => return reply(&mut stream, status, &body),
    };
    let (status, body) = respond(state, &request, started);
    tracing::debug!(
        method = request.method,
        path = request.path,
        status,
        ms = started.elapsed().as_millis() as u64,
        "request"
    );
    reply(&mut stream, status, &body)
}

fn respond(state: &State, request: &Request, started: Instant) -> (u16, Value) {
    let timeout = request
        .query
        .iter()
        .find(|(k, _)| k == "timeout_ms")
        .and_then(|(_, v)| v.parse().ok())
        .map_or(state.timeout, |ms| {
            state.timeout.min(Duration::from_millis(ms))
        });
    let cancel = Cancel {
        deadline: Some(started + timeout),
        flag: Some(Arc::clone(&state.cancel)),
    };
    // Pin one snapshot for the whole request; a refresh swaps in a new one for later requests.
    let prebuilt = Arc::clone(&state.prebuilt.read().expect("prebuilt lock"));
    let live = prebuilt.live.clone();
    let result = match (request.method.as_str(), request.path.as_str()) {
        ("OPTIONS", _) => return (204, Value::Null),
        ("GET", "/health") => {
            return (
                200,
                json!({
                    "status": if state.draining.load(Ordering::SeqCst) { "draining" } else { "ok" },
                    "source_sha256": state.graph.source_sha256(),
                    "graph_format": state.graph.format_version(),
                    "live": live.as_ref().map(|l| l.report()),
                    "inflight": state.inflight.load(Ordering::SeqCst),
                }),
            );
        }
        ("POST", "/route") => serde_json::from_slice(&request.body)
            .map_err(anyhow::Error::from)
            .and_then(|r| {
                route::answer(
                    state.graph,
                    r,
                    live,
                    &route::Options {
                        explain: false,
                        astar: true,
                        cancel: cancel.clone(),
                        sources: state.sources.clone(),
                    },
                    Some(&prebuilt),
                )
            }),
        ("POST", "/matrix") => serde_json::from_slice(&request.body)
            .map_err(anyhow::Error::from)
            .and_then(|r| {
                matrix::answer(
                    state.graph,
                    r,
                    live,
                    &cancel,
                    Some(&prebuilt),
                    &state.sources,
                )
            }),
        _ => {
            return (
                404,
                error("not_found", "use POST /route, POST /matrix or GET /health"),
            );
        }
    };
    match result {
        Ok(body) => (200, body),
        Err(e) => {
            let message = format!("{e:#}");
            match e.downcast_ref::<RouteError>() {
                Some(RouteError::Cancelled) => (504, error("cancelled", &message)),
                Some(RouteError::RebuildRequired) => (409, error("rebuild_required", &message)),
                Some(code) => (
                    422,
                    json!({"schema": 1, "error": {"code": code, "message": message}}),
                ),
                None => (400, error("invalid_request", &message)),
            }
        }
    }
}
