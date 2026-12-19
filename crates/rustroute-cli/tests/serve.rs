//! `rustroute serve`: answers equal the CLI, overload and deadlines map to 503 and 504, live
//! revisions swap in atomically under load, and SIGTERM drains in-flight requests.
#![cfg(unix)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustroute_osm::{BuildOptions, build};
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
    let out = Command::new(env!("CARGO_BIN_EXE_rustroute"))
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
        let mut child = Command::new(env!("CARGO_BIN_EXE_rustroute"))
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
        let mut stream = self.connect();
        stream
            .write_all(head(method, path, body).as_bytes())
            .unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        read_response(stream)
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
         Content-Length: {}\r\n\r\n",
        body.len()
    )
}

fn read_response(mut stream: TcpStream) -> (u16, Value) {
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (headers, body) = text.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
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
    assert_eq!(health["graph_format"], 2);

    // The prebuilt default policy and the CLI's fresh one give the same answer.
    let request = dir.path().join("bike.json");
    fs::write(&request, BIKE).unwrap();
    let cli = Command::new(env!("CARGO_BIN_EXE_rustroute"))
        .arg("route")
        .arg(&g)
        .arg("--request")
        .arg(&request)
        .output()
        .unwrap();
    assert!(cli.status.success());
    let cli: Value = serde_json::from_slice(&cli.stdout).unwrap();
    let (status, served) = server.call("POST", "/route", BIKE);
    assert_eq!(status, 200, "{served}");
    for field in [
        "duration_ms",
        "distance_mm",
        "weight",
        "geometry",
        "snaps",
        "trace",
    ] {
        assert_eq!(served[field], cli[field], "{field}");
    }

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
    // The only worker waits on a client that never sends its request.
    thread::sleep(Duration::from_millis(100));
    let _stalled = server.connect();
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
