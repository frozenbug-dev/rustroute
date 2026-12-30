//! `rustroute serve`: answers equal the CLI, overload and deadlines map to 503 and 504, live
//! revisions swap in atomically under load, feeds published over HTTP need the API key, the
//! `OpenAPI` document covers every endpoint, and SIGTERM drains in-flight requests.
#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use reroute_route_osm::{BuildOptions, build};
use serde_json::{Value, json};

const INPUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/streets.osm.pbf"
);
const BIKE: &str =
    r#"{"schema":1,"mode":"bike","locations":[[0,0],[0.002,0]],"radius_m":5,"explain":true}"#;

fn graph(dir: &Path) -> PathBuf {
    let path = dir.join("graph.rr");
    build(
        Path::new(INPUT),
        &BuildOptions {
            temp_dir: dir,
            sort_bytes: 1 << 20,
            strict: false,
        },
    )
    .unwrap()
    .save(&path)
    .unwrap();
    path
}

fn publish(dir: &Path, observations: &Value) {
    let feed = dir.join("feed.json");
    let body = json!({"schema": 1, "source": "test", "issued_at": "2026-01-01T00:00:00Z",
                      "observations": observations});
    fs::write(&feed, body.to_string()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_reroute"))
        .args(["live", "publish", feed.to_str().unwrap(), "--store"])
        .arg(dir.join("live"))
        .arg("--graph")
        .arg(dir.join("graph.rr"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Server {
    child: Child,
    address: String,
}

impl Server {
    fn start(graph: &Path, extra: &[&str]) -> Self {
        Self::start_with(graph, extra, None)
    }

    fn start_with(graph: &Path, extra: &[&str], api_key: Option<&str>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_reroute"));
        command.env_remove("RUSTROUTE_API_KEY");
        if let Some(key) = api_key {
            command.env("RUSTROUTE_API_KEY", key);
        }
        let mut child = command
            .arg("serve")
            .arg(graph)
            .args(["--listen", "127.0.0.1:0"])
            .args(extra)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        Self {
            child,
            address: ready["listening"].as_str().unwrap().to_owned(),
        }
    }

    fn connect(&self) -> TcpStream {
        let stream = TcpStream::connect(&self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        stream
    }

    fn call(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
        self.call_with(method, path, body, "")
    }

    /// Send a request with extra header lines (each ending in CRLF).
    fn call_with(&self, method: &str, path: &str, body: &str, extra: &str) -> (u16, Value) {
        let (status, _, body) = self.exchange(method, path, body, extra);
        (status, body)
    }

    fn exchange(&self, method: &str, path: &str, body: &str, extra: &str) -> (u16, String, Value) {
        let mut stream = self.connect();
        let head = head(method, path, body).replacen("\r\n\r\n", &format!("\r\n{extra}\r\n"), 1);
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        read_raw(stream)
    }

    fn signal(&self, name: &str) {
        let ok = Command::new("kill")
            .args([name, &self.child.id().to_string()])
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn head(method: &str, path: &str, body: &str) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\nHost: test\r\nContent-Type: application/json\r\n\
         Connection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
}

fn read_response(stream: TcpStream) -> (u16, Value) {
    let (status, _, body) = read_raw(stream);
    (status, body)
}

/// The status, the header block (lower-cased) and the JSON body of a response.
fn read_raw(mut stream: TcpStream) -> (u16, String, Value) {
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (headers, body) = text.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (
        status,
        headers.to_ascii_lowercase(),
        serde_json::from_str(body).unwrap_or(Value::Null),
    )
}

fn ways(route: &Value) -> Vec<i64> {
    route["trace"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["span"]["way"].as_i64().unwrap())
        .collect()
}

#[test]
fn answers_equal_the_cli_and_errors_map_to_status_codes() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let server = Server::start(&g, &[]);

    let (status, health) = server.call("GET", "/health", "");
    assert_eq!((status, health["status"].as_str()), (200, Some("ok")));
    assert_eq!(health["graph_format"], 4);
    assert_eq!(health["graph"], "graph");

    // The prebuilt default policy and the CLI's fresh one give the same answer.
    let request = dir.path().join("bike.json");
    fs::write(&request, BIKE).unwrap();
    let cli = Command::new(env!("CARGO_BIN_EXE_reroute"))
        .arg("route")
        .arg(&g)
        .arg("--request")
        .arg(&request)
        .output()
        .unwrap();
    assert!(cli.status.success());
    let cli: Value = serde_json::from_slice(&cli.stdout).unwrap();
    let (status, headers, served) = server.exchange("POST", "/route", BIKE, "");
    assert_eq!(status, 200, "{served}");
    assert!(headers.contains("content-type: application/json"));
    assert_eq!(served, cli);

    let matrix = json!({"schema": 1, "mode": "bike", "radius_m": 5, "stop_behavior": "reset_at_service",
        "stops": [{"id": "a", "location": [0, 0]}, {"id": "b", "location": [0.002, 0]}]});
    let (status, m) = server.call("POST", "/matrix", &matrix.to_string());
    assert_eq!(status, 200, "{m}");
    assert_eq!(m["duration_ms"][0][1], served["duration_ms"]);

    // A departure-time request builds its own prediction instead of the prebuilt policy.
    let timed = r#"{"schema":1,"mode":"bike","locations":[[0,0],[0.002,0]],"radius_m":5,
        "depart_at":"2026-12-16T01:00:00Z","context":{"timezone":"Europe/Bucharest"}}"#;
    let (status, body) = server.call("POST", "/route", timed);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["time_model"], "time_dependent");
    assert_eq!(
        body["arrive_at"].as_str().map(|a| &a[..13]),
        Some("2026-12-16T01")
    );

    // A deadline that has already passed cancels the search.
    let (status, body) = server.call("POST", "/route?timeout_ms=0", BIKE);
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (504, Some("cancelled"))
    );
    let (status, body) = server.call("POST", "/route", "{\"schema\":1}");
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (400, Some("invalid_request"))
    );
    let (status, _) = server.call("GET", "/nowhere", "");
    assert_eq!(status, 404);
    let unreachable = r#"{"schema":1,"mode":"car","locations":[[0,0],[5,5]],"radius_m":5}"#;
    let (status, body) = server.call("POST", "/route", unreachable);
    assert_eq!(status, 422, "{body}");
}

#[test]
fn requesting_steps_and_lanes_together_matches_each_section_alone() {
    let dir = tempfile::tempdir().unwrap();
    let server = Server::start(&graph(dir.path()), &[]);
    // The car needs the announced roundabout exit and fork for lane selection.
    for mode in ["car", "bike", "walk"] {
        let route = |steps: bool, lanes: bool| {
            let request = json!({"schema": 1, "mode": mode, "radius_m": 5,
                "locations": [[0.2, 0], [0.217, 0.0005]], "steps": steps, "lanes": lanes});
            let (status, body) = server.call("POST", "/route", &request.to_string());
            assert_eq!(status, 200, "{body}");
            body
        };
        let both = route(true, true);
        assert!(both["legs"][0]["steps"].is_array());
        assert!(both["lanes"]["traversals"].is_array());
        for (steps, lanes) in [(true, false), (false, true), (false, false)] {
            let mut expected = both.clone();
            let fields = expected.as_object_mut().unwrap();
            if !steps {
                fields.remove("legs");
            }
            if !lanes {
                fields.remove("lanes");
            }
            assert_eq!(route(steps, lanes), expected, "{mode}");
        }
    }
}

#[test]
fn a_search_over_the_memory_limit_answers_503_and_the_server_lives_on() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let server = Server::start(&g, &["--search-memory-mib", "0"]);
    for (path, body) in [
        ("/route", BIKE.to_owned()),
        (
            "/matrix",
            json!({"schema": 1, "mode": "bike", "radius_m": 5, "stop_behavior": "reset_at_service",
                "stops": [{"id": "a", "location": [0, 0]}, {"id": "b", "location": [0.002, 0]}]})
            .to_string(),
        ),
    ] {
        let (status, body) = server.call("POST", path, &body);
        assert_eq!(
            (status, body["error"]["code"].as_str()),
            (503, Some("search_too_large"))
        );
    }
    let (status, _) = server.call("GET", "/health", "");
    assert_eq!(status, 200);
}

#[test]
fn a_full_queue_answers_503_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let server = Server::start(
        &g,
        &[
            "--workers",
            "1",
            "--queue",
            "0",
            "--read-timeout-ms",
            "3000",
        ],
    );
    // The only slot is held by a request whose body never arrives.
    let mut stalled = server.connect();
    stalled
        .write_all(head("POST", "/route", BIKE).as_bytes())
        .unwrap();
    thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    let (status, body) = server.call("GET", "/health", "");
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (503, Some("overloaded"))
    );
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn live_revisions_swap_atomically_under_concurrent_requests() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    publish(
        dir.path(),
        &json!([{"id": "ghost", "type": "closure", "way": 99999, "direction": "both"}]),
    );
    let live = dir.path().join("live");
    let server = Server::start(
        &g,
        &["--live", live.to_str().unwrap(), "--live-refresh-ms", "20"],
    );
    let (_, first) = server.call("POST", "/route", BIKE);
    assert_eq!(first["live"]["revision"], 1);
    let before = ways(&first);
    assert_eq!(before, [10, 11]);

    thread::scope(|scope| {
        let clients: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let mut seen = Vec::new();
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while Instant::now() < deadline {
                        let (status, r) = server.call("POST", "/route", BIKE);
                        assert_eq!(status, 200, "{r}");
                        let revision = r["live"]["revision"].as_u64().unwrap();
                        // Every answer comes from one snapshot: its revision decides the way.
                        let expected: &[i64] = if revision == 1 { &[10, 11] } else { &[12, 13] };
                        assert_eq!(ways(&r), expected, "revision {revision}");
                        seen.push(revision);
                        if revision == 2 {
                            break;
                        }
                    }
                    seen
                })
            })
            .collect();
        thread::sleep(Duration::from_millis(100));
        publish(
            dir.path(),
            &json!([{"id": "works-11", "type": "closure", "modes": ["bike"], "way": 11,
                     "direction": "both"}]),
        );
        for client in clients {
            let seen = client.join().unwrap();
            assert_eq!(seen.last(), Some(&2));
            assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
        }
    });
    let (_, health) = server.call("GET", "/health", "");
    assert_eq!(health["live"]["revision"], 2);
}

#[test]
fn sigterm_finishes_in_flight_requests_then_exits() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let mut server = Server::start(&g, &["--workers", "2"]);
    // A request that has been accepted but not yet fully sent is in flight.
    let mut stream = server.connect();
    stream
        .write_all(head("POST", "/route", BIKE).as_bytes())
        .unwrap();
    thread::sleep(Duration::from_millis(200));
    server.signal("-TERM");
    thread::sleep(Duration::from_millis(200));
    stream.write_all(BIKE.as_bytes()).unwrap();
    let (status, body) = read_response(stream);
    assert_eq!(status, 200, "{body}");
    // New connections are refused once draining.
    assert!(TcpStream::connect(&server.address).is_err());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(exit) = server.child.try_wait().unwrap() {
            assert!(exit.success(), "{exit}");
            break;
        }
        assert!(Instant::now() < deadline, "server did not exit");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn trips_and_the_openapi_document_are_served() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let server = Server::start(&g, &[]);
    let trip = json!({
        "schema": 1, "from": [0.2400, 0], "to": [0.2418, 0], "modes": ["car", "walk"],
        "radius_m": 20,
        "transfers": [
            {"id": "p1", "location": [0.2410, 0], "park_s": 60},
            {"id": "p2", "location": [0.2422, 0], "park_s": 60}
        ]
    });
    let (status, body) = server.call("POST", "/trip", &trip.to_string());
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["transfer"]["id"], "p1");
    assert_eq!(body["legs"][1]["mode"], "walk");

    let (status, headers, api) = server.exchange("GET", "/openapi.json", "", "");
    assert_eq!(status, 200);
    assert!(
        headers.contains("access-control-allow-origin: *"),
        "{headers}"
    );
    assert_eq!(api["openapi"], "3.1.0");
    for path in [
        "/health",
        "/route",
        "/matrix",
        "/trip",
        "/live",
        "/live/feeds",
        "/live/rollback",
        "/live/features",
    ] {
        assert!(api["paths"][path].is_object(), "{path} missing");
    }
    let (status, headers, _) = server.exchange("OPTIONS", "/route", "", "");
    assert_eq!(status, 204);
    assert!(
        headers.contains("access-control-allow-headers: content-type, authorization"),
        "{headers}"
    );
}

#[test]
fn feeds_published_over_http_need_the_api_key() {
    let dir = tempfile::tempdir().unwrap();
    let g = graph(dir.path());
    let live = dir.path().join("live");
    let feed = json!({"schema": 1, "source": "test", "issued_at": "2026-01-01T00:00:00Z",
        "observations": [{"id": "works-11", "type": "closure", "modes": ["bike"], "way": 11,
                          "direction": "both"}]})
    .to_string();
    let key = "0123456789abcdef-test";
    let auth = format!("Authorization: Bearer {key}\r\n");

    // Without a key on the server, publishing is refused outright.
    let closed = Server::start(&g, &["--live", live.to_str().unwrap()]);
    let (status, body) = closed.call_with("POST", "/live/feeds", &feed, &auth);
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (403, Some("forbidden"))
    );
    drop(closed);

    let server = Server::start_with(&g, &["--live", live.to_str().unwrap()], Some(key));
    let (status, headers, body) = server.exchange("POST", "/live/feeds", &feed, "");
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (401, Some("unauthorized"))
    );
    assert!(headers.contains("www-authenticate: bearer"), "{headers}");
    let wrong = "Authorization: Bearer 0123456789abcdef-tesT\r\n";
    let (status, _) = server.call_with("POST", "/live/feeds", &feed, wrong);
    assert_eq!(status, 401);
    let (status, body) = server.call_with("POST", "/live/feeds", "{\"schema\":1}", &auth);
    assert_eq!(
        (status, body["error"]["code"].as_str()),
        (400, Some("invalid_request"))
    );

    let (status, headers, nothing) = server.exchange("GET", "/live/features", "", "");
    assert_eq!(status, 200);
    assert!(
        headers.contains("content-type: application/geo+json"),
        "{headers}"
    );
    assert_eq!(nothing["features"], json!([]));
    assert!(nothing["live"].is_null());

    let (_, before) = server.call("POST", "/route", BIKE);
    assert_eq!(ways(&before), [10, 11]);
    let (status, published) = server.call_with("POST", "/live/feeds", &feed, &auth);
    assert_eq!(status, 200, "{published}");
    assert_eq!(published["revision"], 1);
    // The next request already sees the new revision, without waiting for a refresh.
    let (_, after) = server.call("POST", "/route", BIKE);
    assert_eq!(after["live"]["revision"], 1);
    assert_eq!(ways(&after), [12, 13]);
    // Both directions of way 11 are closed, and drawn as closures.
    let (_, features) = server.call("GET", "/live/features", "");
    assert_eq!(features["live"]["revision"], 1);
    let kinds: Vec<_> = features["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["properties"]["way"].as_i64(),
                f["properties"]["kind"].as_str(),
            )
        })
        .collect();
    assert!(kinds.len() >= 2, "{kinds:?}");
    assert!(
        kinds.iter().all(|k| *k == (Some(11), Some("closure"))),
        "{kinds:?}"
    );

    let empty = json!({"schema": 1, "source": "test", "issued_at": "2026-01-01T00:01:00Z",
        "observations": []})
    .to_string();
    let (status, second) = server.call_with("POST", "/live/feeds", &empty, &auth);
    assert_eq!((status, second["revision"].as_u64()), (200, Some(2)));
    let (status, rolled) = server.call_with("POST", "/live/rollback", "{\"revision\":1}", &auth);
    assert_eq!(status, 200, "{rolled}");
    assert_eq!(rolled["store"]["current"], 1);
    let (status, state) = server.call("GET", "/live", "");
    assert_eq!(status, 200);
    assert_eq!(state["live"]["revision"], 1);
    assert_eq!(state["store"]["revisions"], json!([1, 2]));
}

fn graph_command(dir: &Path, args: &[&str], success: bool) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_reroute"))
        .args(["graph", "--store"])
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.success(),
        success,
        "{args:?} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    if success {
        serde_json::from_slice(&output.stdout).unwrap()
    } else {
        Value::Null
    }
}

fn managed_index(store: &Path, published: &Value) -> PathBuf {
    store.join(format!(
        "source-{}.idx",
        published["active"]["base"].as_str().unwrap()
    ))
}

#[test]
fn managed_index_follows_the_extract_and_scan_is_explicit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let g = graph(dir);
    let store = dir.join("graphs");
    let original = graph_command(
        &store,
        &[
            "publish",
            g.to_str().unwrap(),
            "--source",
            "fixture",
            "--sequence",
            "0",
        ],
        true,
    );
    let index = managed_index(&store, &original);
    let edit = dir.join("edit.osc");
    fs::write(
        &edit,
        r#"<osmChange version="0.6"><delete><way id="11"/></delete></osmChange>"#,
    )
    .unwrap();
    let updated = Path::new(INPUT).with_file_name("updated.osm.pbf");
    let apply = |base: &str, extra: &[&str], ok| {
        let mut args = vec![
            "update",
            edit.to_str().unwrap(),
            "--source",
            "fixture",
            "--sequence",
            "1",
            "--base",
            base,
        ];
        args.extend_from_slice(extra);
        graph_command(&store, &args, ok)
    };
    apply(updated.to_str().unwrap(), &[], false);
    assert!(!index.exists());
    let scan = apply(INPUT, &["--scan"], true);
    assert!(!index.exists());
    graph_command(&store, &["rollback"], true);
    let indexed = apply(INPUT, &[], true);
    assert_eq!(scan["active"]["hash"], indexed["active"]["hash"]);
    assert!(index.is_file());
    let other = dir.join("other.rr");
    build(
        &updated,
        &BuildOptions {
            temp_dir: dir,
            sort_bytes: 1 << 20,
            strict: false,
        },
    )
    .unwrap()
    .save(&other)
    .unwrap();
    let publish_other = || graph_command(&store, &["publish", other.to_str().unwrap()], true);
    publish_other();
    assert!(index.is_file());
    publish_other();
    assert!(!index.exists());
}

fn wait_revision(server: &Server, revision: u64) {
    let start = Instant::now();
    loop {
        let (_, status) = server.call("GET", "/health", "");
        if status["graph_revision"] == revision {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(8), "{status}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn graph_updates_pin_requests_and_rollback_the_source_cursor() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let g = graph(dir);
    let store = dir.join("graphs");
    graph_command(
        &store,
        &[
            "publish",
            g.to_str().unwrap(),
            "--source",
            "fixture",
            "--sequence",
            "9",
        ],
        true,
    );
    publish(
        dir,
        &json!([{"id":"works","type":"closure","modes":["car"],"way":11,"direction":"both"}]),
    );
    let live = dir.join("live");
    let server = Server::start(
        &store,
        &[
            "--live",
            live.to_str().unwrap(),
            "--graph-store",
            "--graph-refresh-ms",
            "10",
            "--read-timeout-ms",
            "15000",
        ],
    );
    let mut stalled = server.connect();
    stalled
        .write_all(head("POST", "/route", BIKE).as_bytes())
        .unwrap();
    let start = Instant::now();
    while server.call("GET", "/health", "").1["inflight"] != 2 {
        assert!(start.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(10));
    }
    let file = dir.join("edit.osc");
    fs::write(
        &file,
        r#"<osmChange version="0.6"><delete><way id="11"/></delete></osmChange>"#,
    )
    .unwrap();
    let update = |seq: &str, ok| {
        graph_command(
            &store,
            &[
                "update",
                file.to_str().unwrap(),
                "--source",
                "fixture",
                "--base",
                INPUT,
                "--sequence",
                seq,
            ],
            ok,
        )
    };
    update("11", false);
    let published = update("10", true);
    let index = managed_index(&store, &published);
    let indexed_at = fs::metadata(&index).unwrap().modified().unwrap();
    assert_eq!(update("10", true), published);
    wait_revision(&server, 2);
    let (_, headers, now) = server.exchange("POST", "/route", BIKE, "");
    assert!(headers.contains("x-graph-revision: 2"));
    assert_eq!(now["live"]["quarantined"].as_array().unwrap().len(), 1);
    assert_eq!(ways(&now), [12, 13]);
    stalled.write_all(BIKE.as_bytes()).unwrap();
    let (_, headers, then) = read_raw(stalled);
    assert!(headers.contains("x-graph-revision: 1"));
    assert_eq!(then["live"]["quarantined"], json!([]));
    assert_eq!(ways(&then), [10, 11]);
    let moved = r#"<osmChange version="0.6"><modify><node id="3" lat="0.003" lon="0.001"/></modify></osmChange>"#;
    fs::write(&file, moved).unwrap();
    update("10", false);
    update("11", true);
    wait_revision(&server, 3);
    assert_eq!(ways(&server.call("POST", "/route", BIKE).1), [12, 13]);
    let rolled = graph_command(&store, &["rollback"], true);
    assert_eq!(rolled["active"], published["active"]);
    wait_revision(&server, 4);
    let replayed = update("11", true);
    assert_eq!(fs::metadata(index).unwrap().modified().unwrap(), indexed_at);
    assert_eq!(replayed["active"]["hash"], rolled["previous"]["hash"]);
    wait_revision(&server, 5);
    assert!(!store.join("graph-1.rr").exists());
    fs::write(&file, "<osmChange version='0.6'><modify>").unwrap();
    update("12", false);
    assert_eq!(graph_command(&store, &["status"], true), replayed);
    fs::write(store.join("CURRENT"), b"invalid").unwrap();
    assert_eq!(ways(&server.call("POST", "/route", BIKE).1), [12, 13]);
}

#[test]
fn graph_store_fails_closed_and_keeps_mapped_revisions() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let graph = graph(dir);
    let store = dir.join("graphs");
    let file = graph.to_str().unwrap();
    graph_command(&store, &["--max-mib", "0", "publish", file], false);
    assert!(!store.join("CURRENT").exists());
    graph_command(
        &store,
        &["--reserve-mib", "99999999999", "publish", file],
        false,
    );
    let first = graph_command(&store, &["publish", file], true);
    let lease = fs::File::open(store.join("graph-1.rr")).unwrap();
    lease.lock_shared().unwrap();
    let bad = dir.join("bad.rr");
    fs::write(&bad, b"truncated").unwrap();
    graph_command(&store, &["publish", bad.to_str().unwrap()], false);
    assert_eq!(graph_command(&store, &["status"], true), first);
    graph_command(&store, &["publish", file], true);
    graph_command(&store, &["publish", file], true);
    assert!(store.join("graph-1.rr").exists());
    drop(lease);
    let interrupted = store.join(".rr-pending-abcdef");
    fs::create_dir(&interrupted).unwrap();
    fs::write(interrupted.join("spill"), b"unfinished").unwrap();
    graph_command(&store, &["gc"], true);
    assert!(!interrupted.exists());
    assert!(!store.join("graph-1.rr").exists());

    // Damage before startup. The server falls back to the last good graph, reports the
    // failed generation, then follows a new publication without a restart.
    fs::rename(bad, store.join("graph-3.rr")).unwrap();
    let server = Server::start(&store, &["--graph-store", "--graph-refresh-ms", "10"]);
    let start = Instant::now();
    loop {
        let (_, status) = server.call("GET", "/health", "");
        assert_eq!(status["graph_revision"], 2);
        if status["graph_reload_error"].is_string() {
            assert_eq!(status["desired_graph_revision"], 3);
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
    graph_command(&store, &["rollback"], true);
    wait_revision(&server, 4);
    assert_eq!(ways(&server.call("POST", "/route", BIKE).1), [10, 11]);
}

#[test]
fn update_summaries_are_disposable_and_collected_with_their_revision() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let g = graph(dir);
    let file = dir.join("edit.osc");
    fs::write(
        &file,
        r#"<osmChange version="0.6"><delete><way id="11"/></delete></osmChange>"#,
    )
    .unwrap();
    let mut expected = None;
    for variant in ["warm", "damaged", "missing", "legacy"] {
        let store = dir.join(variant);
        let mut published = graph_command(
            &store,
            &[
                "publish",
                g.to_str().unwrap(),
                "--source",
                "fixture",
                "--sequence",
                "9",
            ],
            true,
        );
        let cache = store.join("graph-1.summary");
        assert!(cache.is_file());
        match variant {
            "damaged" => fs::write(&cache, b"wrong graph").unwrap(),
            "missing" => fs::remove_file(&cache).unwrap(),
            "legacy" => {
                published["active"]
                    .as_object_mut()
                    .unwrap()
                    .remove("summary");
                fs::write(
                    store.join("CURRENT"),
                    serde_json::to_vec(&published).unwrap(),
                )
                .unwrap();
                fs::remove_file(&cache).unwrap();
            }
            _ => {}
        }
        let updated = graph_command(
            &store,
            &[
                "update",
                file.to_str().unwrap(),
                "--source",
                "fixture",
                "--base",
                INPUT,
                "--sequence",
                "10",
            ],
            true,
        );
        assert!(updated["active"]["summary"].is_string());
        assert!(store.join("graph-2.summary").is_file());
        let bytes = fs::read(store.join("graph-2.rr")).unwrap();
        assert_eq!(&bytes, expected.get_or_insert_with(|| bytes.clone()));
        graph_command(&store, &["publish", g.to_str().unwrap()], true);
        assert!(!cache.exists());
        assert!(store.join("graph-2.summary").is_file());
    }
}
